//! The facts of types and functions that the walk asks: layouts, drop glue that frees heap
//! memory, allocation-free markers and the functions of the standard library that never
//! allocate.

use super::names::Names;
use crate::rustc_util::{
    SysrootCrate, assoc_named, instantiated_fn_sig, is_alloc_or_std_crate, is_concrete_monomorphic,
    is_core_or_std_crate, normalize_projection,
};
use heapguard_models::{
    CallTypeContext, CollectTarget, CompanionKind, CorePurity, ElemCloneSource, core_purity,
    is_pure_stdlib_path, is_stdlib_panic_path,
};
use rustc_hir::def_id::DefId;
use rustc_middle::ty::print::with_no_visible_paths;
use rustc_middle::ty::{self, GenericArgs, Instance, Ty, TyCtxt, TyKind, TypingEnv};
use rustc_span::sym;
use rustc_target::spec::{Env, Os};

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
    pub(super) fn item(
        def_id: DefId,
        args: GenericArgs<'tcx>,
        receiver_arg: Option<usize>,
    ) -> Self {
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

/// Whether the function `def_id` of the standard library (or of `std_detect`), printed as
/// `def_path` and instantiated with `args`, never uses the heap: a panic, a pure path of the
/// models, or a `core` function whose path or type arguments rule out an allocating
/// implementation.
pub(super) fn is_known_pure_stdlib<'tcx>(
    tcx: TyCtxt<'tcx>,
    def_id: DefId,
    def_path: &str,
    args: Option<GenericArgs<'tcx>>,
) -> bool {
    // NEVER treat a higher-order combinator as pure when instantiated with a closure, fn item,
    // coroutine, or function pointer, whatever its path: its MIR shows the allocations inside the
    // callback (`opt.map(|x| Box::new(x))`).
    if args.is_some_and(|generic_args| generic_args.types().any(is_callable)) {
        return false;
    }
    let Some(krate) = SysrootCrate::of(tcx, def_id.krate) else {
        return tcx.crate_name(def_id.krate).as_str() == "std_detect";
    };
    // Cold panic and abort helpers, and the abort messages on their way.
    if krate.is_stdlib()
        && (is_stdlib_panic_path(def_path) || is_panic_output_write(tcx, def_path, args))
    {
        return true;
    }
    match krate {
        SysrootCrate::Core => match core_purity(def_path) {
            CorePurity::BodyDecides => false,
            CorePurity::Pure => true,
            CorePurity::PureForCoreTypes => args.is_none_or(|generic_args| {
                generic_args
                    .types()
                    .all(|t| is_pure_core_primitive_ty(tcx, t, 0))
            }),
        },
        SysrootCrate::Alloc => is_pure_stdlib_path(def_path),
        SysrootCrate::Std => {
            is_pure_stdlib_path(def_path)
                || is_pure_eager_storage(tcx, def_path, args)
                || is_pure_dir_entry_query(tcx, def_path)
        }
        SysrootCrate::ProcMacro => false,
    }
}

/// Whether `ty`, behind references, is a closure, a coroutine, a function item or a function
/// pointer.
fn is_callable(ty: Ty<'_>) -> bool {
    matches!(
        ty.peel_refs().kind(),
        TyKind::Closure(..)
            | TyKind::Coroutine(..)
            | TyKind::CoroutineClosure(..)
            | TyKind::FnDef(..)
            | TyKind::FnPtr(..)
    )
}

/// A method of the `const`-initialized thread-local `EagerStorage<T>`, which never allocates or
/// registers a destructor when `!mem::needs_drop::<T>()` (guarded by
/// `if const { mem::needs_drop::<T>() }`).
fn is_pure_eager_storage<'tcx>(
    tcx: TyCtxt<'tcx>,
    def_path: &str,
    args: Option<GenericArgs<'tcx>>,
) -> bool {
    def_path.contains("::thread::local_impl::EagerStorage::")
        && args
            .and_then(|generic_args| generic_args.types().next())
            .is_some_and(|ty| {
                is_concrete_ty(ty) && !ty.needs_drop(tcx, TypingEnv::fully_monomorphized())
            })
}

/// `io::Write::write_fmt` into the panic output of `std` on unix (`sys::stdio::panic_output`, the
/// private `std::sys::stdio::unix::Stderr`, whose `write` is a `write(2)`): `rtabort!` and
/// `rtprintpanic!` format a runtime message there on the way to an abort, which the walk treats
/// like the panic entry points. `def_path` is the path in `std` ([`Names::def_path`]), also where
/// the crate prints the trait of `core` (`core::io::Write`); the writer is named by the module
/// that defines it, which no re-export changes.
fn is_panic_output_write<'tcx>(
    tcx: TyCtxt<'tcx>,
    def_path: &str,
    args: Option<GenericArgs<'tcx>>,
) -> bool {
    def_path == "std::io::Write::write_fmt"
        && args
            .and_then(|generic_args| generic_args.types().next())
            .is_some_and(|writer| {
                matches!(writer.kind(), TyKind::Adt(adt, _)
                    if with_no_visible_paths!(tcx.def_path_str(adt.did()))
                        == "std::sys::stdio::unix::Stderr")
            })
}

/// `DirEntry::metadata` and `DirEntry::file_type` on Linux with glibc: an `fstatat` of the entry
/// name in the open directory, and the `d_type` of the entry or that metadata. Other targets
/// build the path of the entry.
fn is_pure_dir_entry_query(tcx: TyCtxt<'_>, def_path: &str) -> bool {
    matches!(
        def_path,
        "std::fs::DirEntry::metadata" | "std::fs::DirEntry::file_type"
    ) && tcx.sess.target.os == Os::Linux
        && tcx.sess.target.env != Env::Musl
}

/// Whether `ty` is built solely from primitive types and pure `core` containers, so any `core`
/// trait implementation on it must live in `core` and cannot allocate. A type of `core` is named
/// by the module that defines it, which a re-export by a dependency does not hide.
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
            let path = with_no_visible_paths!(tcx.def_path_str(adt.did()));
            if path.contains("::alloc::") || path.contains("::fmt::") || path.contains("::task::") {
                return false;
            }
            args.types()
                .all(|t| is_pure_core_primitive_ty(tcx, t, depth + 1))
        }
        _ => false,
    }
}
