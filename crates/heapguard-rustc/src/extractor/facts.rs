//! The facts of types and functions that the walk asks: layouts, drop glue that frees heap
//! memory, allocation-free markers and the companion calls of modeled calls.

use super::resolve::CompanionJoin;
use crate::models::is_pure_core_type;
use crate::rustc_util::{
    assoc_named, instantiated_fn_sig, is_alloc_or_std_crate, is_concrete_monomorphic,
    normalize_projection_of_params,
};
use heapguard_models::{CompanionKind, ElemCloneSource};
use rustc_hir::def_id::DefId;
use rustc_middle::ty::{self, GenericArgs, Instance, Ty, TyCtxt, TyKind, TypingEnv};
use rustc_span::sym;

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
pub(crate) fn safe_layout_of<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
) -> Option<ty::layout::TyAndLayout<'tcx>> {
    if !is_concrete_ty(ty) {
        return None;
    }
    tcx.layout_of(typing_env.as_query_input(ty)).ok()
}

/// A callback, iterator step, element clone or element drop invoked by a modeled standard-library
/// call.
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
    /// How the companion joins the modeled call; a call that formatting sets up, which no model
    /// makes, joins in full.
    pub(super) join: CompanionJoin,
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
            join: CompanionJoin::Full,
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
    /// The drop of a value of this type, which needs a drop: the calls of its drop glue, as for
    /// the drop of a local ([`MirExtractor::drop_targets`](super::MirExtractor::drop_targets)).
    Drop(Ty<'tcx>),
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

/// Pushes onto `out` the user-supplied iterator, closure, or element `Clone` calls that a modeled
/// standard-library operation invokes internally, and the drops of the elements that it removes,
/// driven directly by [`CompanionKind`] from `heapguard-models`.
pub(super) fn modeled_companion_callees<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    instance: Instance<'tcx>,
    companion: CompanionKind,
    out: &mut Vec<CompanionCall<'tcx>>,
) {
    match companion {
        CompanionKind::None => {}
        CompanionKind::IteratorNext => {
            if let Some(iter_ty) = instance.args.types().next()
                && !is_pure_core_type(tcx, iter_ty, 0)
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
                && !is_pure_core_type(tcx, into_iter_ty, 0)
                && let Some(into_iter_trait) = tcx.get_diagnostic_item(sym::IntoIterator)
            {
                if let Some(into_iter_fn) = assoc_named(tcx, into_iter_trait, "into_iter") {
                    out.push(CompanionCall::item(
                        into_iter_fn,
                        tcx.mk_args(&[into_iter_ty.into()]),
                        None,
                    ));
                }
                // The iterator of a type parameter is a condition (`<<I as IntoIterator>::IntoIter
                // as Iterator>::next`).
                if let Some(into_iter_assoc) = assoc_named(tcx, into_iter_trait, "IntoIter")
                    && let Some(iter_trait) = tcx.get_diagnostic_item(sym::Iterator)
                    && let Some(next_fn) = assoc_named(tcx, iter_trait, "next")
                    && let Some(iter_ty) = normalize_projection_of_params(
                        tcx,
                        typing_env,
                        into_iter_assoc,
                        into_iter_ty,
                    )
                    && !is_pure_core_type(tcx, iter_ty, 0)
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
                        join: CompanionJoin::Full,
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
                    join: CompanionJoin::Full,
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
                && !is_pure_core_type(tcx, elem_ty, 0)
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
        // A type without drop glue (`u8`, a `T: Copy`) adds nothing: `Vec<u8>::clear` stays free.
        CompanionKind::ElemDrop { type_args } => {
            for elem_ty in instance.args.types().take(type_args) {
                push_drop(tcx, typing_env, elem_ty, out);
            }
        }
        CompanionKind::IterDrop { arg_idx, items } => {
            iter_drops(tcx, typing_env, instance, arg_idx, items, out);
        }
        CompanionKind::HashKey { eq } => hash_key_calls(tcx, instance, eq, out),
        CompanionKind::OrdKey => {
            if let Some(key) = instance.args.types().next()
                && !is_pure_core_type(tcx, key, 0)
                && let Some(ord) = tcx.get_diagnostic_item(sym::Ord)
                && let Some(cmp) = assoc_named(tcx, ord, "cmp")
            {
                out.push(CompanionCall::item(cmp, tcx.mk_args(&[key.into()]), None));
            }
        }
    }
}

/// Pushes onto `out` the drop of `<I as IntoIterator>::IntoIter`, and with `items` of
/// `<I as IntoIterator>::Item`, for the `IntoIterator` input `arg_idx` of `instance`: of an
/// `I: Iterator` (`self` of `collect`), `I` and its `Item`.
fn iter_drops<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    instance: Instance<'tcx>,
    arg_idx: usize,
    items: bool,
    out: &mut Vec<CompanionCall<'tcx>>,
) {
    let sig = instantiated_fn_sig(tcx, instance);
    let (Some(&into_iter_ty), Some(into_iter_trait)) = (
        sig.inputs().get(arg_idx),
        tcx.get_diagnostic_item(sym::IntoIterator),
    ) else {
        return;
    };
    let assocs: &[&str] = if items {
        &["IntoIter", "Item"]
    } else {
        &["IntoIter"]
    };
    for &name in assocs {
        if let Some(assoc) = assoc_named(tcx, into_iter_trait, name)
            && let Some(dropped) =
                normalize_projection_of_params(tcx, typing_env, assoc, into_iter_ty)
        {
            push_drop(tcx, typing_env, dropped, out);
        }
    }
}

/// Pushes onto `out` the hash of the key `K` with the hasher `S` of the table that `instance`
/// returns (`collect`, `from_iter`) or that its receiver points to (`insert`, `reserve`),
/// `<S as BuildHasher>::hash_one(&key)`, and with `eq` its comparison `<K as PartialEq>::eq`.
/// The hash and the comparison of a primitive key with the hasher of the standard library run
/// only `core` code.
fn hash_key_calls<'tcx>(
    tcx: TyCtxt<'tcx>,
    instance: Instance<'tcx>,
    eq: bool,
    out: &mut Vec<CompanionCall<'tcx>>,
) {
    let sig = instantiated_fn_sig(tcx, instance);
    let receiver = sig
        .inputs()
        .first()
        .and_then(|&receiver| match *receiver.kind() {
            TyKind::Ref(_, table, _) => Some(table),
            _ => None,
        });
    let Some((table_args, hasher_idx)) =
        hash_table(tcx, sig.output()).or_else(|| hash_table(tcx, receiver?))
    else {
        return;
    };
    let (Some(key), Some(hasher)) = (
        table_args.types().next(),
        table_args.types().nth(hasher_idx),
    ) else {
        return;
    };
    let primitive_key = is_pure_core_type(tcx, key, 0);
    if !(primitive_key && is_std_random_state(tcx, hasher))
        && let Some(build_hasher) = tcx.get_diagnostic_item(sym::BuildHasher)
        && let Some(hash_one) = assoc_named(tcx, build_hasher, "hash_one")
    {
        let key_ref = Ty::new_ref(tcx, tcx.lifetimes.re_erased, key, ty::Mutability::Not);
        out.push(CompanionCall::item(
            hash_one,
            tcx.mk_args(&[hasher.into(), key_ref.into()]),
            None,
        ));
    }
    if eq
        && !primitive_key
        && let Some(partial_eq) = tcx.lang_items().partial_eq_trait()
        && let Some(eq_fn) = assoc_named(tcx, partial_eq, "eq")
    {
        out.push(CompanionCall::item(
            eq_fn,
            tcx.mk_args(&[key.into(), key.into()]),
            None,
        ));
    }
}

/// The type arguments of `ty` when it is a `HashMap<K, V, S, A>` or a `HashSet<K, S, A>`, with the
/// index of the hasher `S` among them.
fn hash_table<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> Option<(GenericArgs<'tcx>, usize)> {
    let TyKind::Adt(table, args) = *ty.kind() else {
        return None;
    };
    let hasher_idx = if tcx.is_diagnostic_item(sym::HashMap, table.did()) {
        2
    } else if tcx.is_diagnostic_item(sym::HashSet, table.did()) {
        1
    } else {
        return None;
    };
    Some((args, hasher_idx))
}

/// Whether `ty` is `std::hash::RandomState`, the hasher of the standard library.
fn is_std_random_state(tcx: TyCtxt<'_>, ty: Ty<'_>) -> bool {
    matches!(ty.kind(), TyKind::Adt(adt, _)
        if tcx.crate_name(adt.did().krate) == sym::std
            && tcx.item_name(adt.did()).as_str() == "RandomState")
}

/// Pushes onto `out` the drop of a value of `ty` when `ty` needs one.
fn push_drop<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
    out: &mut Vec<CompanionCall<'tcx>>,
) {
    if ty.needs_drop(tcx, typing_env) {
        out.push(CompanionCall {
            callee: CompanionCallee::Drop(ty),
            receiver_arg: None,
            unwind_only: false,
            join: CompanionJoin::Full,
        });
    }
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

/// Whether `adt_did` is `String`.
fn is_string_adt(tcx: TyCtxt<'_>, adt_did: DefId) -> bool {
    tcx.is_diagnostic_item(sym::String, adt_did)
        || (is_alloc_or_std_crate(tcx, adt_did) && tcx.opt_item_name(adt_did) == Some(sym::String))
}
