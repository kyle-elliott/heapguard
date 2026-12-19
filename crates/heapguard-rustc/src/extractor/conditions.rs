//! The conditions of polymorphic bodies: the calls through their type parameters that only an
//! instance resolves, which the walk makes [`CallTarget::Condition`]s of the caller.
//!
//! [`CallTarget::Condition`]: heapguard_analysis::CallTarget::Condition

use super::MirExtractor;
use crate::identity::NameSource;
use crate::identity::ids::{self, item_id};
use heapguard_analysis::{Condition, ConditionId, ConditionKind};
use rustc_hir::def_id::DefId;
use rustc_middle::ty::{GenericArgs, Instance, Ty};

impl<'tcx> MirExtractor<'_, 'tcx> {
    /// The condition of a call of the trait method `method` with the arguments `args`, which no
    /// instance resolves while they hold type parameters, named `name`.
    pub(super) fn trait_method_condition(
        &mut self,
        method: DefId,
        args: GenericArgs<'tcx>,
        name: heapguard_analysis::NameId,
    ) -> ConditionId {
        let item = Instance::new_raw(method, args);
        let id = ids::instance_id(self.tcx, item);
        if let Some(existing) = self.graph.conditions.id_of(id) {
            return existing;
        }
        let trait_method = self.intern(NameSource::Item(method));
        let on = args
            .types()
            .next()
            .map_or(name, |self_ty| self.intern(NameSource::Type(self_ty)));
        let kind = ConditionKind::TraitMethod(item_id(self.tcx, method));
        self.graph.conditions.intern(id, || Condition {
            id,
            kind,
            name,
            trait_method: Some(trait_method),
            on,
            expr: None,
        })
    }

    /// The condition of the drop of a value of `ty`, whose destructor a type parameter decides,
    /// and its name (`drop(T)`).
    pub(super) fn drop_condition(
        &mut self,
        ty: Ty<'tcx>,
    ) -> (ConditionId, heapguard_analysis::NameId) {
        let id = ids::drop_glue(self.tcx, ty);
        let name = self.intern(NameSource::DropOf(ty));
        if let Some(existing) = self.graph.conditions.id_of(id) {
            return (existing, name);
        }
        let on = self.intern(NameSource::Type(ty));
        let condition = self.graph.conditions.intern(id, || Condition {
            id,
            kind: ConditionKind::Drop,
            name,
            trait_method: None,
            on,
            expr: None,
        });
        (condition, name)
    }
}
