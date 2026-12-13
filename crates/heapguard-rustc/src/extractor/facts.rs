//! The facts of types and functions that the walk asks: layouts, drop glue that frees heap
//! memory, allocation-free markers and the functions of the standard library that never
//! allocate.

use super::names::Names;
use crate::rustc_util::{
    assoc_named, instantiated_fn_sig, is_alloc_or_std_crate, is_concrete_monomorphic,
    is_core_or_std_crate, is_smart_ptr_adt, normalize_projection,
};
use heapguard_models::{
    CallTypeContext, CollectTarget, CompanionKind, ElemCloneSource, is_stdlib_panic_path,
};
use rustc_hash::FxHashSet;
use rustc_hir::def_id::DefId;
use rustc_middle::ty::{self, GenericArgs, Instance, Ty, TyCtxt, TyKind, TypingEnv};
use rustc_span::sym;
use rustc_target::spec::{Env, Os};

/// The types of `core`, `alloc` and `std` whose drop never drops a value of their type
/// parameters: the lock guards, which release the lock (`std::sync` and `std::sync::nonpoison`),
/// the borrows of a `RefCell`, the `BinaryHeap` borrow `PeekMut`, which restores the heap order,
/// a `Weak` reference, which frees only the allocation of a value that the last `Arc` or `Rc`
/// has dropped, and `MaybeUninit`. `ManuallyDrop`, `PhantomData` and references are told by
/// their kind.
const NON_OWNING_STD_ADTS: [&str; 12] = [
    "MutexGuard",
    "MappedMutexGuard",
    "RwLockReadGuard",
    "RwLockWriteGuard",
    "MappedRwLockReadGuard",
    "MappedRwLockWriteGuard",
    "ReentrantLockGuard",
    "Ref",
    "RefMut",
    "PeekMut",
    "Weak",
    "MaybeUninit",
];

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

/// Collects non-stdlib `Drop::drop` destructors reachable when a value of `ty` is dropped.
///
/// Each entry is `(drop_fn_def_id, drop_args, definite)`, where `definite` is true when the
/// destructor is guaranteed to run whenever `ty` is dropped (not behind an enum, collection,
/// or shared pointer).
pub(super) fn collect_custom_destructors<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
) -> Vec<(DefId, GenericArgs<'tcx>, bool)> {
    if !ty.needs_drop(tcx, typing_env) {
        return Vec::new();
    }
    let drop_method = tcx
        .lang_items()
        .drop_trait()
        .and_then(|drop_trait| assoc_named(tcx, drop_trait, "drop"));
    let Some(drop_method) = drop_method else {
        return Vec::new();
    };
    let mut visited = None;
    let mut out = Vec::new();
    collect_custom_destructors_rec(
        tcx,
        typing_env,
        drop_method,
        ty,
        true,
        0,
        &mut visited,
        &mut out,
    );
    out
}

#[expect(
    clippy::too_many_arguments,
    reason = "recursive walk threads tcx, env, cached drop_method, depth, visited set, and output vec"
)]
fn collect_custom_destructors_rec<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    drop_method: DefId,
    ty: Ty<'tcx>,
    definite: bool,
    depth: usize,
    visited: &mut Option<FxHashSet<Ty<'tcx>>>,
    out: &mut Vec<(DefId, GenericArgs<'tcx>, bool)>,
) {
    if depth > 16 || (depth > 0 && !ty.needs_drop(tcx, typing_env)) {
        return;
    }
    if depth > 0 && !visited.get_or_insert_with(FxHashSet::default).insert(ty) {
        return;
    }
    match ty.kind() {
        TyKind::Adt(adt, args) => {
            let in_std = crate::rustc_util::is_stdlib_crate(tcx, adt.did());
            if adt.is_manually_drop()
                || adt.is_phantom_data()
                || (in_std
                    && tcx
                        .opt_item_name(adt.did())
                        .is_some_and(|n| NON_OWNING_STD_ADTS.contains(&n.as_str())))
            {
                return;
            }
            if let Some(dtor) = adt.destructor(tcx)
                && !crate::rustc_util::is_stdlib_crate(tcx, dtor.did)
            {
                let drop_args = tcx.mk_args(&[ty::GenericArg::from(ty)]);
                out.push((drop_method, drop_args, definite));
            }
            if adt.is_union() {
                return;
            }
            if in_std {
                // The other stdlib wrappers (`Box`, `Option`, `Result`, `Vec`, `Arc`, `Mutex`,
                // ...) drop values of their generic type parameters; avoid walking private
                // raw-pointer fields. Only a `Box` drops its value whenever it is dropped: an
                // enum or a collection may hold none, and an `Arc` or `Rc` drops it only as the
                // last reference.
                let child_definite = definite && adt.is_box();
                for inner_ty in args.types() {
                    collect_custom_destructors_rec(
                        tcx,
                        typing_env,
                        drop_method,
                        inner_ty,
                        child_definite,
                        depth + 1,
                        visited,
                        out,
                    );
                }
            } else {
                let child_definite = definite && adt.is_struct();
                for field in adt.all_fields() {
                    let raw_fty = field.ty(tcx, *args);
                    let fty = tcx
                        .try_normalize_erasing_regions(typing_env, raw_fty)
                        .unwrap_or_else(|_| raw_fty.skip_normalization());
                    collect_custom_destructors_rec(
                        tcx,
                        typing_env,
                        drop_method,
                        fty,
                        child_definite,
                        depth + 1,
                        visited,
                        out,
                    );
                }
            }
        }
        TyKind::Tuple(elems) => {
            for elem in *elems {
                collect_custom_destructors_rec(
                    tcx,
                    typing_env,
                    drop_method,
                    elem,
                    definite,
                    depth + 1,
                    visited,
                    out,
                );
            }
        }
        TyKind::Array(elem, _) | TyKind::Slice(elem) => {
            collect_custom_destructors_rec(
                tcx,
                typing_env,
                drop_method,
                *elem,
                false,
                depth + 1,
                visited,
                out,
            );
        }
        TyKind::Closure(_, args) => {
            collect_custom_destructors_rec(
                tcx,
                typing_env,
                drop_method,
                args.as_closure().tupled_upvars_ty(),
                definite,
                depth + 1,
                visited,
                out,
            );
        }
        _ => {}
    }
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
        ctx.is_elem_zst = Some(layout.is_zst());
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
    pub(super) def_id: DefId,
    pub(super) args: GenericArgs<'tcx>,
    /// Index in the outer call's arguments holding the `fn(..)` receiver, when the companion
    /// calls a closure/fn parameter directly (`Vec::resize_with`).
    pub(super) receiver_arg: Option<usize>,
    /// The companion calls the `fn() -> T` initializer of the `LazyLock` that argument
    /// `receiver_arg` points to: the initializer of that `static`.
    pub(super) lazy_static_init: bool,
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
                out.push(CompanionCall {
                    def_id: next_fn,
                    args: tcx.mk_args(&[iter_ty.into()]),
                    receiver_arg: None,
                    lazy_static_init: false,
                });
            }
        }
        CompanionKind::IntoIterNext { arg_idx } => {
            let sig = instantiated_fn_sig(tcx, instance);
            if let Some(&into_iter_ty) = sig.inputs().get(arg_idx)
                && !is_pure_core_primitive_ty(tcx, into_iter_ty, 0)
                && let Some(into_iter_trait) = tcx.get_diagnostic_item(sym::IntoIterator)
            {
                if let Some(into_iter_fn) = assoc_named(tcx, into_iter_trait, "into_iter") {
                    out.push(CompanionCall {
                        def_id: into_iter_fn,
                        args: tcx.mk_args(&[into_iter_ty.into()]),
                        receiver_arg: None,
                        lazy_static_init: false,
                    });
                }
                if let Some(into_iter_assoc) = assoc_named(tcx, into_iter_trait, "IntoIter")
                    && let Some(iter_trait) = tcx.get_diagnostic_item(sym::Iterator)
                    && let Some(next_fn) = assoc_named(tcx, iter_trait, "next")
                    && let Some(iter_ty) =
                        normalize_projection(tcx, typing_env, into_iter_assoc, into_iter_ty)
                    && !is_pure_core_primitive_ty(tcx, iter_ty, 0)
                {
                    out.push(CompanionCall {
                        def_id: next_fn,
                        args: tcx.mk_args(&[iter_ty.into()]),
                        receiver_arg: None,
                        lazy_static_init: false,
                    });
                }
            }
        }
        CompanionKind::FnMutArg { arg_idx, .. } => {
            let sig = instantiated_fn_sig(tcx, instance);
            if let Some(&f_ty) = sig.inputs().get(arg_idx)
                && let Some(fn_mut_trait) = tcx.lang_items().fn_mut_trait()
                && let Some(call_mut_fn) = assoc_named(tcx, fn_mut_trait, "call_mut")
            {
                let (self_ty, args_ty) =
                    dyn_fn_mut_call(tcx, fn_mut_trait, f_ty).unwrap_or((f_ty, tcx.types.unit));
                out.push(CompanionCall {
                    def_id: call_mut_fn,
                    args: tcx.mk_args(&[self_ty.into(), args_ty.into()]),
                    receiver_arg: Some(arg_idx),
                    lazy_static_init: false,
                });
            }
        }
        CompanionKind::FnOnceArg { arg_idx } => {
            let sig = instantiated_fn_sig(tcx, instance);
            if let Some(&f_ty) = sig.inputs().get(arg_idx)
                && let Some((def_id, args)) = fn_once_call(tcx, instance, f_ty)
            {
                out.push(CompanionCall {
                    def_id,
                    args,
                    receiver_arg: Some(arg_idx),
                    lazy_static_init: false,
                });
            }
        }
        CompanionKind::LazyInit => {
            // `LazyLock<T, F>` holds its initializer, so no argument is the callee; a
            // `fn() -> T` resolves through the `static` that argument 0 points to.
            if let Some(f_ty) = instance.args.types().nth(1)
                && let Some((def_id, args)) = fn_once_call(tcx, instance, f_ty)
            {
                let lazy_static_init = f_ty.is_fn_ptr();
                out.push(CompanionCall {
                    def_id,
                    args,
                    receiver_arg: lazy_static_init.then_some(0),
                    lazy_static_init,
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
                out.push(CompanionCall {
                    def_id: clone_fn,
                    args: tcx.mk_args(&[elem_ty.into()]),
                    receiver_arg: None,
                    lazy_static_init: false,
                });
            }
        }
    }
    out
}

/// The trait object and the argument tuple of the `FnMut::call_mut` of a `&mut dyn FnMut(A..)`
/// parameter `f_ty`. The call is virtual: its resolution devirtualizes it to the type that the
/// call site unsized to the trait object.
fn dyn_fn_mut_call<'tcx>(
    tcx: TyCtxt<'tcx>,
    fn_mut_trait: DefId,
    f_ty: Ty<'tcx>,
) -> Option<(Ty<'tcx>, Ty<'tcx>)> {
    let TyKind::Ref(_, object_ty, _) = *f_ty.kind() else {
        return None;
    };
    let TyKind::Dynamic(predicates, _) = object_ty.kind() else {
        return None;
    };
    let principal = tcx.instantiate_bound_regions_with_erased(predicates.principal()?);
    (principal.def_id == fn_mut_trait).then(|| (object_ty, principal.args.type_at(0)))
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
    let krate = tcx.crate_name(def_id.krate);
    let k = krate.as_str();
    if (matches!(k, "core" | "alloc" | "std") && is_stdlib_panic_path(def_path))
        || def_path.starts_with("std::sys::sync::")
        || def_path.starts_with("std::sys::pal::")
        || def_path.starts_with("std::sys::io::error::")
    {
        return true;
    }

    // `const`-initialized thread-local `EagerStorage<T>` never allocates or registers a
    // destructor when `!mem::needs_drop::<T>()` (guarded by `if const { mem::needs_drop::<T>() }`).
    if krate.as_str() == "std"
        && def_path.contains("::thread::local_impl::EagerStorage::")
        && let Some(generic_args) = args
        && let Some(first_ty) = generic_args.types().next()
        && is_concrete_ty(first_ty)
        && !first_ty.needs_drop(tcx, TypingEnv::fully_monomorphized())
    {
        return true;
    }

    // Pure std::time::Instant / SystemTime / Path slice inspection / Condvar wake / stdio handles
    if krate.as_str() == "std"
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
    if krate.as_str() == "std"
        && matches!(
            def_path,
            "std::fs::DirEntry::metadata" | "std::fs::DirEntry::file_type"
        )
        && tcx.sess.target.os == Os::Linux
        && tcx.sess.target.env != Env::Musl
    {
        return true;
    }

    if krate.as_str() == "alloc"
        && matches!(
            def_path,
            "alloc::ffi::c_str::CString::_from_vec_unchecked"
                | "alloc::ffi::CString::_from_vec_unchecked"
                | "alloc::ffi::c_str::CString::into_bytes"
                | "alloc::ffi::CString::into_bytes"
                | "alloc::wtf8::Wtf8Buf::into_string"
                | "alloc::raw_vec::handle_error"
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

    if krate.as_str() == "std_detect" {
        return true;
    }
    if krate.as_str() == "core" {
        if def_path.contains("::alloc::")
            || def_path.ends_with("::collect")
            || def_path.ends_with("::from_iter")
            || def_path.ends_with("::clone")
            || def_path.ends_with("::drop_in_place")
            || def_path.contains("::ops::function::")
            || def_path.ends_with("::fmt::Display::fmt")
            || def_path.ends_with("::fmt::Debug::fmt")
            || def_path.contains("::future::Future::poll")
            || def_path == "core::fmt::write"
            || def_path.starts_with("core::fmt::Write::")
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

    if !matches!(krate.as_str(), "alloc" | "std") {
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
            if tcx.crate_name(adt.did().krate).as_str() != "core" {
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
