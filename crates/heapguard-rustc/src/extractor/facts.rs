//! The facts of types and functions that the walk asks: layouts, drop glue that frees heap
//! memory, allocation-free markers and the functions of the standard library that never
//! allocate.

use super::names::Names;
use crate::rustc_util::{
    SysrootCrate, assoc_named, instantiated_fn_sig, is_alloc_or_std_crate, is_concrete_monomorphic,
    is_core_or_std_crate, is_smart_ptr_adt, normalize_projection,
};
use heapguard_models::{
    CallTypeContext, CollectTarget, CompanionKind, ElemCloneSource, is_stdlib_panic_path,
};
use rustc_hir::def_id::DefId;
use rustc_middle::ty::{self, GenericArgs, Instance, Ty, TyCtxt, TyKind, TypingEnv};
use rustc_span::sym;
use rustc_target::spec::{Env, Os};

pub(super) fn peel_refs_and_box<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> Ty<'tcx> {
    let mut cur = ty.peel_refs();
    while let TyKind::Adt(adt, args) = cur.kind() {
        if is_smart_ptr_adt(tcx, *adt)
            && let Some(inner) = args.types().next()
        {
            cur = inner.peel_refs();
            continue;
        }
        break;
    }
    cur
}

/// Returns true when `ty` is concrete enough for `layout_of` and `needs_drop` queries without
/// risking a delayed ICE on un-revealed async/RPIT opaque types or aliases.
fn is_concrete_ty(ty: Ty<'_>) -> bool {
    use ty::TypeVisitableExt;
    is_concrete_monomorphic(ty) && !ty.has_opaque_types() && !ty.has_aliases()
}

/// Safely query `tcx.layout_of` only when the type contains no generic params,
/// escaping bound vars, inference vars, placeholders, opaque `impl Trait` types,
/// un-normalized aliases, or type errors — preventing `rustc_ty_utils::layout`
/// from emitting a delayed ICE on un-revealed async/RPIT opaque types
/// (e.g. `rmcp::ServerHandler::handle_request::{opaque#0}`).
pub(super) fn safe_layout_of<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
) -> Option<ty::layout::TyAndLayout<'tcx>> {
    if !is_concrete_ty(ty) {
        return None;
    }
    tcx.layout_of(typing_env.as_query_input(ty)).ok()
}

pub(super) fn build_call_type_context<'tcx>(
    tcx: TyCtxt<'tcx>,
    names: &Names<'tcx>,
    typing_env: TypingEnv<'tcx>,
    instance: Instance<'tcx>,
    def_path: &str,
) -> CallTypeContext {
    let mut ctx = CallTypeContext::default();
    let def_id = instance.def_id();

    if tcx.is_diagnostic_item(sym::iterator_collect_fn, def_id)
        && let Some(target_ty) = instance.args.types().nth(1)
    {
        match target_ty.kind() {
            TyKind::Adt(adt, adt_args) if tcx.is_diagnostic_item(sym::Vec, adt.did()) => {
                ctx.collect_target = Some(CollectTarget::Vec);
                if let Some(elem_ty) = adt_args.types().next() {
                    populate_elem_layout(tcx, names, typing_env, elem_ty, &mut ctx);
                }
                return ctx;
            }
            TyKind::Adt(adt, _) if is_other_modeled_collect_target(tcx, adt.did()) => {
                ctx.collect_target = Some(CollectTarget::OtherModeled);
            }
            _ => {
                ctx.collect_target = Some(CollectTarget::Unmodeled);
            }
        }
    }

    if is_zero_alloc_string_from(tcx, instance) {
        ctx.zero_alloc_buffer_move = true;
    }

    if is_str_to_string(tcx, instance) {
        ctx.str_to_string = true;
        return ctx;
    }

    if is_cow_to_owned_method(tcx, def_id, def_path)
        && let Some(borrowed_ty) = instance.args.types().next()
    {
        match borrowed_ty.kind() {
            TyKind::Str => {}
            TyKind::Slice(elem_ty) => {
                populate_elem_layout(tcx, names, typing_env, *elem_ty, &mut ctx);
                return ctx;
            }
            TyKind::Adt(adt, _)
                if is_core_or_std_crate(tcx, adt.did())
                    && tcx
                        .opt_item_name(adt.did())
                        .is_some_and(|n| matches!(n.as_str(), "Path" | "OsStr" | "CStr")) => {}
            _ => {
                ctx.cow_borrowed_is_unmodeled = true;
            }
        }
    }

    // The one type argument of `RawVecInner<A>`, which optimized MIR calls once it inlines
    // `RawVec<T, A>`, is the allocator: the layout of the element is an argument of the call.
    if def_path.starts_with("alloc::raw_vec::RawVecInner") {
        return ctx;
    }
    let Some(first_ty) = instance.args.types().next() else {
        return ctx;
    };
    populate_elem_layout(tcx, names, typing_env, first_ty, &mut ctx);
    ctx
}

fn populate_elem_layout<'tcx>(
    tcx: TyCtxt<'tcx>,
    names: &Names<'tcx>,
    typing_env: TypingEnv<'tcx>,
    elem_ty: Ty<'tcx>,
    ctx: &mut CallTypeContext,
) {
    if let Some(layout) = safe_layout_of(tcx, typing_env, elem_ty)
        && layout.is_sized()
    {
        ctx.elem_size = Some(layout.size.bytes());
    } else {
        // `elem_type_name` is only formatted for symbolic sizes when the byte size is unknown.
        ctx.elem_type_name = Some(names.ty(elem_ty));
    }
}

fn is_string_adt(tcx: TyCtxt<'_>, adt_did: DefId) -> bool {
    if tcx.is_diagnostic_item(sym::String, adt_did) {
        return true;
    }
    is_alloc_or_std_crate(tcx, adt_did) && tcx.opt_item_name(adt_did) == Some(sym::String)
}

fn is_cow_to_owned_method(tcx: TyCtxt<'_>, def_id: DefId, def_path: &str) -> bool {
    is_alloc_or_std_crate(tcx, def_id)
        && tcx
            .opt_item_name(def_id)
            .is_some_and(|n| matches!(n.as_str(), "to_mut" | "into_owned"))
        && def_path.contains("Cow::")
}

fn is_other_modeled_collect_target(tcx: TyCtxt<'_>, adt_did: DefId) -> bool {
    is_string_adt(tcx, adt_did) || tcx.is_diagnostic_item(sym::HashMap, adt_did)
}

/// Whether `instance` is `<str as ToString>::to_string`: the blanket `impl<T: Display + ?Sized>
/// ToString for T` with `T = str`.
fn is_str_to_string<'tcx>(tcx: TyCtxt<'tcx>, instance: Instance<'tcx>) -> bool {
    let def_id = instance.def_id();
    tcx.opt_item_name(def_id) == Some(sym::to_string)
        && instance
            .args
            .types()
            .next()
            .is_some_and(|self_ty| matches!(self_ty.kind(), TyKind::Str))
        && tcx
            .opt_associated_item(def_id)
            .and_then(|item| item.trait_item_def_id())
            .and_then(|trait_item| tcx.trait_of_assoc(trait_item))
            .is_some_and(|trait_id| {
                is_alloc_or_std_crate(tcx, trait_id)
                    && tcx
                        .opt_item_name(trait_id)
                        .is_some_and(|name| name.as_str() == "ToString")
            })
}

/// Whether `instance` is `<String as From<Box<str>>>::from` or `<String as From<String>>::from`,
/// which moves ownership of an existing buffer without allocating.
fn is_zero_alloc_string_from<'tcx>(tcx: TyCtxt<'tcx>, instance: Instance<'tcx>) -> bool {
    let def_id = instance.def_id();
    if tcx.opt_item_name(def_id) != Some(sym::from) {
        return false;
    }
    let sig = instantiated_fn_sig(tcx, instance);
    let TyKind::Adt(out_adt, _) = sig.output().kind() else {
        return false;
    };
    if !is_string_adt(tcx, out_adt.did()) {
        return false;
    }
    let [src_ty] = sig.inputs() else {
        return false;
    };
    match src_ty.kind() {
        TyKind::Adt(src_adt, _) if is_string_adt(tcx, src_adt.did()) => true,
        TyKind::Adt(src_adt, src_args) if src_adt.is_box() => src_args
            .types()
            .next()
            .is_some_and(|inner| matches!(inner.kind(), TyKind::Str)),
        _ => false,
    }
}

/// A callback, iterator step, or element clone invoked by a modeled standard-library call.
#[derive(Debug, Clone, Copy)]
pub(super) struct CompanionCall<'tcx> {
    /// The function that the companion calls.
    pub(super) callee: CompanionCallee<'tcx>,
    /// Index in the outer call's arguments of the receiver, when the companion calls a closure
    /// or function parameter (`Vec::resize_with`) or reads the `LazyLock` that it points to.
    pub(super) receiver_arg: Option<usize>,
    /// The companion runs only while unwinding (the drop of the elements that hashbrown's rehash
    /// leaves when the hasher panics).
    pub(super) unwind_only: bool,
}

impl<'tcx> CompanionCall<'tcx> {
    /// The call of the function item `def_id` with `args`, on the receiver argument
    /// `receiver_arg`.
    fn item(def_id: DefId, args: GenericArgs<'tcx>, receiver_arg: Option<usize>) -> Self {
        Self {
            callee: CompanionCallee::Item(def_id, args),
            receiver_arg,
            unwind_only: false,
        }
    }
}

/// The function that a companion call reaches.
#[derive(Debug, Clone, Copy)]
pub(super) enum CompanionCallee<'tcx> {
    /// A function item with its arguments.
    Item(DefId, GenericArgs<'tcx>),
    /// The `fn() -> T` initializer (of this type) of the `LazyLock` that argument `receiver_arg`
    /// points to: the initializer of that `static`.
    LazyStaticInit(Ty<'tcx>),
    /// A function pointer of this type that argument `receiver_arg` holds, alone or in an
    /// `Option`.
    FnPointer(Ty<'tcx>),
}

/// `<F as FnOnce<A>>::call_once` of the callable `f_ty` that `instance` takes, with the argument
/// tuple `A` of the `Fn*` bound of `f_ty` in the predicates of `instance`.
fn fn_once_call<'tcx>(
    tcx: TyCtxt<'tcx>,
    instance: Instance<'tcx>,
    f_ty: Ty<'tcx>,
) -> Option<(DefId, GenericArgs<'tcx>)> {
    let lang = tcx.lang_items();
    let fn_once = lang.fn_once_trait()?;
    let fn_traits = [Some(fn_once), lang.fn_mut_trait(), lang.fn_trait()];
    let args_tuple = tcx
        .clauses_of(instance.def_id())
        .instantiate(tcx, instance.args)
        .clauses
        .into_iter()
        .find_map(|clause| {
            let pred = clause.skip_normalization().as_trait_clause()?;
            if !fn_traits.contains(&Some(pred.def_id())) {
                return None;
            }
            let pred = tcx.instantiate_bound_regions_with_erased(pred);
            (pred.self_ty() == f_ty).then(|| pred.trait_ref.args.type_at(1))
        })?;
    Some((
        assoc_named(tcx, fn_once, "call_once")?,
        tcx.mk_args(&[f_ty.into(), args_tuple.into()]),
    ))
}

/// The user-supplied iterator, closure, or element `Clone` calls that a modeled standard-library
/// operation invokes internally, driven directly by [`CompanionKind`] from `heapguard-models`.
pub(super) fn modeled_companion_callees<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    instance: Instance<'tcx>,
    companion: CompanionKind,
) -> Vec<CompanionCall<'tcx>> {
    let mut out = Vec::new();
    match companion {
        CompanionKind::None => {}
        CompanionKind::IteratorNext => {
            if let Some(iter_ty) = instance.args.types().next()
                && !is_pure_core_primitive_ty(tcx, iter_ty, 0)
                && let Some(iter_trait) = tcx.get_diagnostic_item(sym::Iterator)
                && let Some(next_fn) = assoc_named(tcx, iter_trait, "next")
            {
                out.push(CompanionCall::item(
                    next_fn,
                    tcx.mk_args(&[iter_ty.into()]),
                    None,
                ));
            }
        }
        CompanionKind::IntoIterNext { arg_idx } => {
            let sig = instantiated_fn_sig(tcx, instance);
            if let Some(&into_iter_ty) = sig.inputs().get(arg_idx)
                && !is_pure_core_primitive_ty(tcx, into_iter_ty, 0)
                && let Some(into_iter_trait) = tcx.get_diagnostic_item(sym::IntoIterator)
            {
                if let Some(into_iter_fn) = assoc_named(tcx, into_iter_trait, "into_iter") {
                    out.push(CompanionCall::item(
                        into_iter_fn,
                        tcx.mk_args(&[into_iter_ty.into()]),
                        None,
                    ));
                }
                if let Some(into_iter_assoc) = assoc_named(tcx, into_iter_trait, "IntoIter")
                    && let Some(iter_trait) = tcx.get_diagnostic_item(sym::Iterator)
                    && let Some(next_fn) = assoc_named(tcx, iter_trait, "next")
                    && let Some(iter_ty) =
                        normalize_projection(tcx, typing_env, into_iter_assoc, into_iter_ty)
                    && !is_pure_core_primitive_ty(tcx, iter_ty, 0)
                {
                    out.push(CompanionCall::item(
                        next_fn,
                        tcx.mk_args(&[iter_ty.into()]),
                        None,
                    ));
                }
            }
        }
        CompanionKind::FnMutArg { arg_idx, .. } => {
            let sig = instantiated_fn_sig(tcx, instance);
            if let Some(&f_ty) = sig.inputs().get(arg_idx)
                && let Some((def_id, self_ty, args_ty)) =
                    dyn_closure_call(tcx, f_ty).or_else(|| {
                        let fn_mut_trait = tcx.lang_items().fn_mut_trait()?;
                        let call_mut_fn = assoc_named(tcx, fn_mut_trait, "call_mut")?;
                        Some((call_mut_fn, f_ty, tcx.types.unit))
                    })
            {
                out.push(CompanionCall::item(
                    def_id,
                    tcx.mk_args(&[self_ty.into(), args_ty.into()]),
                    Some(arg_idx),
                ));
            }
        }
        CompanionKind::FnOnceArg { arg_idx } => {
            let sig = instantiated_fn_sig(tcx, instance);
            if let Some(&f_ty) = sig.inputs().get(arg_idx)
                && let Some((def_id, args)) = fn_once_call(tcx, instance, f_ty)
            {
                out.push(CompanionCall::item(def_id, args, Some(arg_idx)));
            }
        }
        CompanionKind::LazyInit => {
            // `LazyLock<T, F>` holds its initializer, so no argument is the callee; a
            // `fn() -> T` resolves through the `static` that argument 0 points to.
            if let Some(f_ty) = instance.args.types().nth(1)
                && let Some((def_id, args)) = fn_once_call(tcx, instance, f_ty)
            {
                out.push(if f_ty.is_fn_ptr() {
                    CompanionCall {
                        callee: CompanionCallee::LazyStaticInit(f_ty),
                        receiver_arg: Some(0),
                        unwind_only: false,
                    }
                } else {
                    CompanionCall::item(def_id, args, None)
                });
            }
        }
        CompanionKind::HashTableRehash {
            hasher_arg,
            drop_arg,
        } => {
            let sig = instantiated_fn_sig(tcx, instance);
            if let Some(&hasher_ty) = sig.inputs().get(hasher_arg)
                && let Some((def_id, self_ty, args_ty)) = dyn_closure_call(tcx, hasher_ty)
            {
                out.push(CompanionCall::item(
                    def_id,
                    tcx.mk_args(&[self_ty.into(), args_ty.into()]),
                    Some(hasher_arg),
                ));
            }
            if let Some(drop_arg) = drop_arg
                && let Some(&drop_ty) = sig.inputs().get(drop_arg)
                && let TyKind::Adt(option, option_args) = drop_ty.kind()
                && tcx.is_diagnostic_item(sym::Option, option.did())
                && let Some(fn_ty) = option_args.types().next()
                && fn_ty.is_fn_ptr()
            {
                out.push(CompanionCall {
                    callee: CompanionCallee::FnPointer(fn_ty),
                    receiver_arg: Some(drop_arg),
                    unwind_only: true,
                });
            }
        }
        CompanionKind::ElemClone { source, .. } => {
            let elem_ty = match source {
                ElemCloneSource::FirstTypeArg => instance.args.types().next(),
                ElemCloneSource::InputParam(idx) => instantiated_fn_sig(tcx, instance)
                    .inputs()
                    .get(idx)
                    .copied(),
                ElemCloneSource::InputSliceElem(idx) => instantiated_fn_sig(tcx, instance)
                    .inputs()
                    .get(idx)
                    .and_then(|ty| match ty.peel_refs().kind() {
                        TyKind::Slice(inner) => Some(*inner),
                        _ => None,
                    }),
            };
            if let Some(elem_ty) = elem_ty
                && !is_pure_core_primitive_ty(tcx, elem_ty, 0)
                && let Some(clone_trait) = tcx.get_diagnostic_item(sym::Clone)
                && let Some(clone_fn) = assoc_named(tcx, clone_trait, "clone")
            {
                out.push(CompanionCall::item(
                    clone_fn,
                    tcx.mk_args(&[elem_ty.into()]),
                    None,
                ));
            }
        }
    }
    out
}

/// The call method of the trait object of a `&dyn Fn(A..)` or `&mut dyn FnMut(A..)` parameter
/// `f_ty` (`Fn::call` or `FnMut::call_mut`), the trait object, and the argument tuple. The call
/// is virtual: its resolution devirtualizes it to the type that the call site unsized to the
/// trait object.
fn dyn_closure_call<'tcx>(
    tcx: TyCtxt<'tcx>,
    f_ty: Ty<'tcx>,
) -> Option<(DefId, Ty<'tcx>, Ty<'tcx>)> {
    let TyKind::Ref(_, object_ty, _) = *f_ty.kind() else {
        return None;
    };
    let TyKind::Dynamic(predicates, _) = object_ty.kind() else {
        return None;
    };
    let principal = tcx.instantiate_bound_regions_with_erased(predicates.principal()?);
    let lang = tcx.lang_items();
    let method = if lang.fn_trait() == Some(principal.def_id) {
        "call"
    } else if lang.fn_mut_trait() == Some(principal.def_id) {
        "call_mut"
    } else {
        return None;
    };
    Some((
        assoc_named(tcx, principal.def_id, method)?,
        object_ty,
        principal.args.type_at(0),
    ))
}

pub(super) fn has_alloc_free_marker(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    #[expect(
        deprecated,
        reason = "`get_all_attrs` is the query that returns the parsed doc comments and aliases"
    )]
    for attr in tcx.get_all_attrs(def_id) {
        match attr {
            rustc_attr_ir::Attribute::Parsed(rustc_attr_ir::AttributeKind::DocComment {
                comment,
                ..
            }) => {
                let s = comment.as_str();
                if s.contains("@heapguard:alloc_free") || s.contains("heapguard::alloc_free") {
                    return true;
                }
            }
            rustc_attr_ir::Attribute::Parsed(rustc_attr_ir::AttributeKind::Doc(doc))
                if doc.aliases.keys().any(|sym| {
                    matches!(
                        sym.as_str(),
                        "heapguard::alloc_free" | "heapguard:alloc_free"
                    )
                }) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

pub(super) fn is_heap_owning_drop_ty<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
) -> bool {
    let TyKind::Adt(adt_def, args) = ty.kind() else {
        return false;
    };
    let did = adt_def.did();
    if !is_alloc_or_std_crate(tcx, did) {
        return false;
    }
    let is_vec_or_box = adt_def.is_box() || tcx.is_diagnostic_item(sym::Vec, did);
    let is_heap_container = is_vec_or_box
        || is_string_adt(tcx, did)
        || tcx.is_diagnostic_item(sym::Arc, did)
        || tcx.is_diagnostic_item(sym::Rc, did)
        || tcx.is_diagnostic_item(sym::HashMap, did)
        || tcx.is_diagnostic_item(sym::HashSet, did)
        || tcx.is_diagnostic_item(sym::BTreeMap, did)
        || tcx.opt_item_name(did).is_some_and(|s| {
            matches!(
                s.as_str(),
                "VecDeque" | "BTreeSet" | "BinaryHeap" | "PathBuf" | "OsString" | "CString"
            )
        });
    if !is_heap_container {
        return false;
    }
    if is_vec_or_box
        && let Some(elem_ty) = args.types().next()
        && let Some(layout) = safe_layout_of(tcx, typing_env, elem_ty)
        && layout.is_sized()
        && layout.is_zst()
    {
        return false;
    }
    true
}

pub(super) fn is_known_pure_stdlib<'tcx>(
    tcx: TyCtxt<'tcx>,
    def_id: DefId,
    def_path: &str,
    args: Option<GenericArgs<'tcx>>,
) -> bool {
    // Cold panic/abort helpers and OS synchronization wait/wake primitives do not heap-allocate.
    let krate = SysrootCrate::of(tcx, def_id.krate);
    if (krate.is_some_and(SysrootCrate::is_stdlib) && is_stdlib_panic_path(def_path))
        || def_path.starts_with("std::sys::sync::")
        || def_path.starts_with("std::sys::pal::")
        || def_path.starts_with("std::sys::io::error::")
    {
        return true;
    }

    // `const`-initialized thread-local `EagerStorage<T>` never allocates or registers a
    // destructor when `!mem::needs_drop::<T>()` (guarded by `if const { mem::needs_drop::<T>() }`).
    if krate == Some(SysrootCrate::Std)
        && def_path.contains("::thread::local_impl::EagerStorage::")
        && let Some(generic_args) = args
        && let Some(first_ty) = generic_args.types().next()
        && is_concrete_ty(first_ty)
        && !first_ty.needs_drop(tcx, TypingEnv::fully_monomorphized())
    {
        return true;
    }

    // Pure std::time::Instant / SystemTime / Path slice inspection / Condvar wake / stdio handles
    if krate == Some(SysrootCrate::Std)
        && (def_path.starts_with("std::time::Instant::")
            || def_path.starts_with("<std::time::Instant as ")
            || def_path.starts_with("std::time::SystemTime::")
            || def_path.starts_with("<std::time::SystemTime as ")
            || def_path.starts_with("<std::path::Components")
            || def_path.starts_with("std::path::Components::")
            || def_path.starts_with("<std::path::Display")
            || ((def_path.starts_with("<std::io::Stdout as ")
                || def_path.starts_with("<std::io::Stderr as ")
                || def_path.starts_with("<std::io::Stdin as "))
                && (def_path.ends_with("::as_raw_handle") || def_path.ends_with("::as_raw_fd")))
            || ((def_path.starts_with("<std::fs::File as ")
                || def_path.starts_with("<&std::fs::File as "))
                && def_path.ends_with("::seek"))
            || matches!(
                def_path,
                "std::sync::Condvar::notify_all"
                    | "std::sync::Condvar::notify_one"
                    | "std::sync::condvar::Condvar::notify_all"
                    | "std::sync::condvar::Condvar::notify_one"
                    | "std::thread::sleep"
                    | "std::thread::current"
                    | "std::thread::park_timeout"
                    | "std::thread::available_parallelism"
                    | "std::thread::Thread::name"
                    | "std::sys::thread::windows::Thread::join"
                    | "std::sys::thread::unix::Thread::join"
                    | "std::os::windows::io::OwnedHandle::try_clone"
                    | "std::io::stdout"
                    | "std::io::stderr"
                    | "std::io::stdin"
                    | "std::io::stdio::stdout"
                    | "std::io::stdio::stderr"
                    | "std::io::stdio::stdin"
                    | "std::io::Stdout::lock"
                    | "std::io::Stderr::lock"
                    | "std::io::Stdin::lock"
                    | "std::io::stdio::Stdout::lock"
                    | "std::io::stdio::Stderr::lock"
                    | "std::io::stdio::Stdin::lock"
                    | "std::path::compare_components"
                    | "std::path::PathBuf::pop"
                    | "std::sys::path::windows_prefix::parse_prefix"
                    | "std::process::id"
                    | "std::process::exit"
                    | "std::process::abort"
                    | "std::process::Command::env_clear"
                    | "std::process::Child::wait"
                    | "std::sys::random::hashmap_random_keys"
                    | "std::sys::random::linux::hashmap_random_keys"
                    | "std::sys::alloc::windows::get_process_heap"
                    | "std::sys::io::is_terminal::windows::handle_is_console"
                    | "std::fs::File::sync_all"
                    | "std::fs::File::sync_data"
                    | "std::fs::File::try_lock"
                    | "std::fs::Metadata::modified"
                    | "std::fs::File::metadata"
                    | "std::fs::File::set_len"
                    | "std::fs::File::set_permissions"
                    | "std::sys::fs::set_permissions"
                    | "std::sys::fs::hard_link"
                    | "std::sys::fs::windows::File::read"
                    | "std::sys::process::unix::common::Command::stdin"
                    | "std::sys::process::unix::common::Command::stdout"
                    | "std::sys::process::unix::common::Command::stderr"
                    | "std::net::TcpListener::set_nonblocking"
                    | "std::net::TcpStream::set_nodelay"
                    | "std::panic::set_backtrace_style"
                    | "std::panic::take_hook"
            ))
    {
        return true;
    }

    // On Linux with glibc, `DirEntry::metadata` is an `fstatat` of the entry name in the open
    // directory and `file_type` the `d_type` of the entry or that metadata. Other targets build
    // the path of the entry.
    if krate == Some(SysrootCrate::Std)
        && matches!(
            def_path,
            "std::fs::DirEntry::metadata" | "std::fs::DirEntry::file_type"
        )
        && tcx.sess.target.os == Os::Linux
        && tcx.sess.target.env != Env::Musl
    {
        return true;
    }

    if krate == Some(SysrootCrate::Alloc)
        && matches!(
            def_path,
            "alloc::wtf8::Wtf8Buf::into_string" | "alloc::raw_vec::handle_error"
        )
    {
        return true;
    }

    // NEVER treat a higher-order combinator as pure when instantiated with a closure, fn item,
    // coroutine, or function pointer — traverse into its MIR so allocations inside the callback
    // (e.g. `opt.map(|x| Box::new(x))`) are soundly discovered!
    if let Some(generic_args) = args {
        let has_callable_arg = generic_args.types().any(|t| {
            matches!(
                t.peel_refs().kind(),
                TyKind::Closure(..)
                    | TyKind::Coroutine(..)
                    | TyKind::CoroutineClosure(..)
                    | TyKind::FnDef(..)
                    | TyKind::FnPtr(..)
            )
        });
        if has_callable_arg {
            return false;
        }
    }

    let Some(krate) = krate else {
        return tcx.crate_name(def_id.krate).as_str() == "std_detect";
    };
    if krate == SysrootCrate::Core {
        // A `std` crate prints a `core` item through the `std` facade (`std::fmt::write`), a
        // `no_std` crate under `core`.
        let module_path = def_path
            .strip_prefix("core::")
            .or_else(|| def_path.strip_prefix("std::"));
        if def_path.contains("::alloc::")
            || def_path.ends_with("::collect")
            || def_path.ends_with("::from_iter")
            || def_path.ends_with("::clone")
            || def_path.ends_with("::drop_in_place")
            || def_path.contains("::ops::function::")
            || def_path.ends_with("::fmt::Display::fmt")
            || def_path.ends_with("::fmt::Debug::fmt")
            || def_path.contains("::future::Future::poll")
            || module_path
                .is_some_and(|path| path == "fmt::write" || path.starts_with("fmt::Write::"))
        {
            return false;
        }
        if is_always_pure_core_leaf(def_path) {
            return true;
        }
        // `core` cannot depend on `alloc` or `std`: a non-generic `core` function or one
        // instantiated solely with primitive / pure-`core` types cannot invoke an allocating
        // trait implementation. Generic `core` functions with user, `alloc`, or type-parameter
        // arguments (`Into::into`, `Option::unwrap_or_default`, `Iterator::count`,
        // `FromResidual::from_residual`, ...) walk their MIR instead.
        return args.is_none_or(|ga| ga.types().all(|t| is_pure_core_primitive_ty(tcx, t, 0)));
    }

    if !matches!(krate, SysrootCrate::Alloc | SysrootCrate::Std) {
        return false;
    }
    if is_known_pure_stdlib_trait_impl(def_path) {
        return true;
    }
    let norm = heapguard_models::normalize_def_path_cow(def_path);
    is_known_pure_normalized_stdlib(&norm)
}

/// Pure trait-impl methods on concrete standard-library types (where normalizing `<T as Trait>::m`
/// would erase `T`).
fn is_known_pure_stdlib_trait_impl(def_path: &str) -> bool {
    if matches!(
        def_path,
        "<std::fs::File as std::os::unix::fs::FileExt>::read_at"
            | "<std::fs::File as std::os::unix::fs::FileExt>::write_at"
            | "<std::sys::stdio::unix::Stdout as std::io::Write>::write"
            | "<std::sys::stdio::unix::Stdout as std::io::Write>::write_vectored"
            | "<std::sys::stdio::unix::Stderr as std::io::Write>::write"
            | "<std::sys::stdio::unix::Stderr as std::io::Write>::write_vectored"
    ) {
        return true;
    }
    if (def_path.starts_with("<std::fs::File as ") || def_path.starts_with("<&std::fs::File as "))
        && (def_path.ends_with("::write")
            || def_path.ends_with("::write_all")
            || def_path.ends_with("::write_vectored")
            || def_path.ends_with("::flush")
            || def_path.ends_with("::read")
            || def_path.ends_with("::read_exact")
            || def_path.ends_with("::read_vectored"))
    {
        return true;
    }
    if (def_path.starts_with("<std::net::TcpStream as ")
        || def_path.starts_with("<&std::net::TcpStream as "))
        && (def_path.ends_with("::read")
            || def_path.ends_with("::read_exact")
            || def_path.ends_with("::write")
            || def_path.ends_with("::write_all")
            || def_path.ends_with("::flush"))
    {
        return true;
    }
    if def_path.starts_with("<std::process::ChildStdin as ")
        && (def_path.ends_with("::write")
            || def_path.ends_with("::write_all")
            || def_path.ends_with("::flush"))
    {
        return true;
    }
    if (def_path.starts_with("<std::process::ChildStdout as ")
        || def_path.starts_with("<std::process::ChildStderr as "))
        && (def_path.ends_with("::read") || def_path.ends_with("::read_exact"))
    {
        return true;
    }
    if (def_path.starts_with("<std::io::Stderr as ")
        || def_path.starts_with("<std::io::StderrLock<")
        || def_path.starts_with("<std::io::Stdout as ")
        || def_path.starts_with("<std::io::StdoutLock<"))
        && def_path.ends_with("::flush")
    {
        return true;
    }
    if (def_path.starts_with("<&std::string::String as ")
        || def_path.starts_with("<&alloc::string::String as "))
        && def_path.ends_with("::into_searcher")
    {
        return true;
    }
    false
}

fn is_known_pure_normalized_stdlib(norm: &str) -> bool {
    if norm.starts_with("std::sys::cmath::") {
        return true;
    }
    matches!(
        norm,
        "alloc::vec::Vec::len"
            | "alloc::vec::Vec::capacity"
            | "alloc::vec::Vec::is_empty"
            | "alloc::vec::Vec::as_slice"
            | "alloc::vec::Vec::as_mut_slice"
            | "alloc::vec::Vec::as_ptr"
            | "alloc::vec::Vec::as_mut_ptr"
            | "alloc::vec::Vec::deref"
            | "alloc::vec::Vec::deref_mut"
            | "alloc::string::String::len"
            | "alloc::string::String::capacity"
            | "alloc::string::String::is_empty"
            | "alloc::string::String::as_str"
            | "alloc::string::String::as_bytes"
            | "alloc::string::String::deref"
            | "alloc::string::Drain::as_str"
            | "alloc::boxed::Box::deref"
            | "alloc::boxed::Box::deref_mut"
            | "alloc::sync::Arc::deref"
            | "alloc::rc::Rc::deref"
            | "alloc::ffi::c_str::CString::_from_vec_unchecked"
            | "alloc::ffi::c_str::CString::into_bytes"
            | "std::fs::File::set_times"
            | "std::fs::File::try_clone"
            | "std::sys::fs::windows::File::read_vectored"
            | "std::os::windows::io::BorrowedHandle::try_clone_to_owned"
            | "std::net::TcpListener::accept"
            | "std::net::TcpListener::local_addr"
            | "std::net::TcpStream::connect_timeout"
            | "std::net::TcpStream::try_clone"
            | "std::net::TcpStream::local_addr"
            | "std::net::TcpStream::peer_addr"
            | "std::net::TcpStream::peek"
            | "std::net::TcpStream::read_timeout"
            | "std::net::TcpStream::set_nonblocking"
            | "std::net::TcpStream::set_read_timeout"
            | "std::net::TcpStream::set_write_timeout"
            | "std::net::TcpStream::shutdown"
            | "std::net::TcpStream::write_timeout"
            | "std::net::UdpSocket::local_addr"
            | "std::net::UdpSocket::peek_from"
            | "std::net::UdpSocket::recv"
            | "std::net::UdpSocket::send"
            | "std::sys::net::connection::socket::UdpSocket::send_to"
            | "std::process::Child::kill"
            | "std::process::Child::try_wait"
            | "std::sync::Barrier::wait"
            | "std::io::BufWriter::flush_buf::BufGuard::remaining"
            | "std::hint::black_box"
            | "std::thread::park"
            | "std::thread::yield_now"
            | "std::thread::Thread::unpark"
            | "std::path::Path::new"
            | "std::path::Path::parent"
            | "std::path::Path::file_name"
            | "std::path::Path::file_stem"
            | "std::path::Path::file_prefix"
            | "std::path::Path::extension"
            | "std::path::Path::as_os_str"
            | "std::path::Path::display"
            | "std::path::Path::is_absolute"
            | "std::path::Path::is_relative"
            | "std::path::Path::has_root"
            | "std::path::Path::components"
            | "std::path::Path::ancestors"
            | "std::path::Path::iter"
            | "std::path::Path::_starts_with"
            | "std::path::Path::_ends_with"
            | "std::path::Path::_strip_prefix"
            | "std::path::PathBuf::as_path"
            | "std::path::PathBuf::deref"
            | "std::ffi::OsStr::to_str"
            | "std::ffi::OsStr::is_empty"
            | "std::ffi::OsStr::len"
            | "std::ffi::OsString::as_os_str"
            | "std::ffi::OsString::deref"
    )
}

/// Pure leaf `core` modules whose functions never invoke user trait methods on generic types
/// (excluding `mem::take`, which calls `Default::default`, and drop helpers — `drop_in_place` is
/// already filtered out by the caller).
fn is_always_pure_core_leaf(def_path: &str) -> bool {
    if def_path.starts_with("core::hint::")
        || def_path.starts_with("core::marker::")
        || def_path.starts_with("core::any::")
        || def_path.starts_with("core::sync::atomic::")
        || def_path.starts_with("core::arch::")
        || def_path.starts_with("core::simd::")
        || def_path.starts_with("core::pin::")
        || def_path.starts_with("core::ptr::")
    {
        return true;
    }
    if def_path.starts_with("core::mem::") {
        return !matches!(
            def_path,
            "core::mem::take"
                | "core::mem::drop"
                | "core::mem::manually_drop::ManuallyDrop::drop"
                | "core::mem::ManuallyDrop::drop"
        );
    }
    false
}

/// Whether `ty` is built solely from primitive types and pure `core` containers, so any `core`
/// trait implementation on it must live in `core` and cannot allocate.
fn is_pure_core_primitive_ty(tcx: TyCtxt<'_>, ty: Ty<'_>, depth: usize) -> bool {
    if depth > 6 {
        return false;
    }
    match ty.kind() {
        TyKind::Bool
        | TyKind::Char
        | TyKind::Int(_)
        | TyKind::Uint(_)
        | TyKind::Float(_)
        | TyKind::Str
        | TyKind::Never => true,
        TyKind::Ref(_, inner, _)
        | TyKind::RawPtr(inner, _)
        | TyKind::Slice(inner)
        | TyKind::Array(inner, _) => is_pure_core_primitive_ty(tcx, *inner, depth + 1),
        TyKind::Tuple(elems) => elems
            .iter()
            .all(|t| is_pure_core_primitive_ty(tcx, t, depth + 1)),
        TyKind::Adt(adt, args) => {
            if SysrootCrate::of(tcx, adt.did().krate) != Some(SysrootCrate::Core) {
                return false;
            }
            let path = tcx.def_path_str(adt.did());
            if path.contains("::alloc::") || path.contains("::fmt::") || path.contains("::task::") {
                return false;
            }
            args.types()
                .all(|t| is_pure_core_primitive_ty(tcx, t, depth + 1))
        }
        _ => false,
    }
}
