//! The shims that the compiler builds only for an instance, which the walk of a polymorphic body
//! reaches without their MIR (`tcx.instance_mir` of a shim with type parameters aborts): their
//! calls, as the compiler builds them for each instance, so the calls through the type
//! parameters stay conditions of the body instead of an unknown.

use super::conditions::BodylessSite;
use super::resolve::CallSite;
use super::{MirExtractor, WorkItem};
use crate::indirect::LocalIndirectFacts;
use crate::rustc_util::{is_concrete_monomorphic, unwrap_closure_shim};
use rustc_middle::ty::{InstanceKind, ShimKind, TyKind};
use rustc_span::DUMMY_SP;

impl<'tcx> MirExtractor<'_, 'tcx> {
    /// Records the calls of the shim `item` when it has type parameters and its calls are known
    /// without its MIR: `FnOnce::call_once` of a `Fn` or `FnMut` closure calls the closure and
    /// drops it, and the `Clone` of a tuple or a closure clones each field. False for any other
    /// instance: the walk reads its MIR, or it is unknown.
    pub(super) fn walk_polymorphic_shim(&mut self, item: &WorkItem<'tcx>) -> bool {
        let InstanceKind::Shim(kind) = item.instance.def else {
            return false;
        };
        if is_concrete_monomorphic(item.instance) {
            return false;
        }
        let tcx = self.tcx;
        let node = item.node_id;
        let facts = LocalIndirectFacts::none();
        let site = CallSite {
            caller: item.instance,
            typing_env: item.typing_env,
            args: &[],
            facts: &facts,
            span: DUMMY_SP,
            chain: &item.chain,
            spec_depth: item.spec_depth,
            arg_values: None,
        };
        let at = BodylessSite {
            span: self.graph.node(node).span.clone(),
            frames: None,
            cold: false,
            must: true,
        };
        match kind {
            ShimKind::ClosureOnce { .. } => {
                let Some(closure_ty) = item.instance.args.types().next() else {
                    return false;
                };
                let closure = unwrap_closure_shim(item.instance);
                let resolved = self.finalize_resolved_instance(&site, closure, item.typing_env);
                self.record_bodyless_call(node, &site, resolved, &at, true, false);
                for target in self.drop_targets(&site, closure_ty) {
                    self.record_bodyless_call(
                        node,
                        &site,
                        target.resolved,
                        &at,
                        target.definite,
                        target.glue,
                    );
                }
            }
            ShimKind::Clone(clone, self_ty) => {
                if matches!(self_ty.kind(), TyKind::FnDef(..) | TyKind::FnPtr(..)) {
                    return true;
                }
                let fields = match *self_ty.kind() {
                    TyKind::Tuple(fields) => fields,
                    TyKind::Closure(_, args) => args.as_closure().upvar_tys(),
                    _ => return false,
                };
                for field in fields {
                    let resolved = self.resolve_fn_def(&site, clone, tcx.mk_args(&[field.into()]));
                    self.record_bodyless_call(node, &site, resolved, &at, true, false);
                }
            }
            _ => return false,
        }
        true
    }
}
