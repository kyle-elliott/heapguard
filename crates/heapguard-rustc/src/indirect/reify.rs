//! The functions that a function item or a closure names, and those that its reification to a
//! function pointer makes.

use crate::cha::resolve_local_cha_targets;
use crate::rustc_util::resolve_env;
use rustc_middle::ty::{self, Instance, Ty, TyCtxt, TyKind, TypingEnv};

/// The functions that a reified function pointer points to.
pub(super) enum ReifiedFns<'tcx> {
    /// The instance of the function item or closure.
    One(Instance<'tcx>),
    /// The method of each impl of a trait that Rust privacy closes, for the method of a type
    /// parameter (`<T as Job>::execute` in a generic function).
    Impls(Vec<Instance<'tcx>>),
}

impl<'tcx> ReifiedFns<'tcx> {
    /// The functions.
    pub(super) fn as_slice(&self) -> &[Instance<'tcx>] {
        match self {
            Self::One(inst) => std::slice::from_ref(inst),
            Self::Impls(insts) => insts,
        }
    }
}

/// The instance that the function item or closure type `ty` names, when it resolves.
pub(super) fn resolve_fn_def_instance<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
) -> Option<Instance<'tcx>> {
    match ty.kind() {
        TyKind::FnDef(def_id, args_binder) => {
            let args = args_binder.skip_binder();
            let (env, _) = resolve_env(args, typing_env);
            if let Ok(Some(inst)) = Instance::try_resolve(tcx, env, *def_id, args)
                && !matches!(inst.def, ty::InstanceKind::Virtual(_, _))
            {
                return Some(inst);
            }
        }
        TyKind::Closure(def_id, args) => {
            return Some(Instance::new_raw(*def_id, *args));
        }
        _ => {}
    }
    None
}

/// The functions that the reification of the function item or closure type `ty` makes: its
/// instance, or, for the method of a type parameter whose trait Rust privacy closes, the method
/// of each impl of the trait, as a call of the method resolves them
/// ([`resolve_local_cha_targets`]): the generic method of a generic impl stands for each of its
/// instances.
pub(super) fn reified_fns<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
) -> Option<ReifiedFns<'tcx>> {
    if let Some(inst) = resolve_fn_def_instance(tcx, typing_env, ty) {
        return Some(ReifiedFns::One(inst));
    }
    let TyKind::FnDef(def_id, args) = *ty.kind() else {
        return None;
    };
    let args = args.skip_binder();
    let (env, _) = resolve_env(args, typing_env);
    let targets = resolve_local_cha_targets(tcx, def_id, args, env)?;
    Some(ReifiedFns::Impls(
        targets.into_iter().map(|(inst, _)| inst).collect(),
    ))
}
