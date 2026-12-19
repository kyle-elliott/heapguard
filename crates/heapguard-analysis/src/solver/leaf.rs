//! The sites of the calls whose callee is no node of the graph: an unresolved callee or a
//! condition that the caller does not carry, which are unknown, and a `dyn` call that a trait
//! contract describes ([`CallTarget::Contract`](crate::graph::CallTarget::Contract)).

use super::{AllocationSite, call_frames};
use crate::contract::ContractEffect;
use crate::graph::CallEdge;
use crate::names::{FrameName, NameId};
use crate::witness::{WitnessFrame, WitnessStore};
use heapguard_models::{
    AbstractPredicate, AbstractSize, AllocationKind, EffectSummary, UnresolvedReason,
};

/// The site of a call without a known callee, named `target`, unknown for `reason`.
pub(super) fn unresolved_site(
    edge: &CallEdge,
    caller_name: NameId,
    target: NameId,
    reason: UnresolvedReason,
    witnesses: &mut WitnessStore,
) -> AllocationSite {
    let w_id = witnesses.insert(
        call_frames(caller_name, edge)
            .chain(std::iter::once(WitnessFrame::named(FrameName::Unresolved(
                target, reason,
            ))))
            .collect(),
        1,
    );
    AllocationSite {
        kind: AllocationKind::Unknown,
        effects: EffectSummary::unknown(),
        size: AbstractSize::Unknown,
        condition: reason.to_predicate(),
        witness: w_id,
        span: edge.span.clone(),
        target,
        call_edges: 1,
        is_unwind_path: edge.is_unwind_path,
        detail: Some(reason.label().to_owned()),
        hot_effects: EffectSummary::unknown(),
        cold: false,
    }
}

/// The site of the call `edge` of the caller named `caller_name`, which a contract of the effect
/// `effect` describes: the effects that an impl that keeps the contract may have, with the
/// contract as the last frame of its witness.
pub(super) fn contract_site(
    edge: &CallEdge,
    caller_name: NameId,
    effect: ContractEffect,
    witnesses: &mut WitnessStore,
) -> AllocationSite {
    let target = edge.callee_name.name();
    let witness = witnesses.insert(
        call_frames(caller_name, edge)
            .chain(std::iter::once(WitnessFrame::named(FrameName::Contract(
                target, effect,
            ))))
            .collect(),
        1,
    );
    let effects = effect.effects();
    AllocationSite {
        kind: effects.classify(false),
        effects,
        size: AbstractSize::Unknown,
        condition: AbstractPredicate::TraitContract,
        witness,
        span: edge.span.clone(),
        target,
        call_edges: 1,
        is_unwind_path: edge.is_unwind_path,
        detail: None,
        hot_effects: effects,
        cold: false,
    }
}
