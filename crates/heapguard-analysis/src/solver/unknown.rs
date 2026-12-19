//! The unknown effects of a function: the shortest path to a call whose effects are unknown, its
//! own (a call without a body, a summary of another crate) and through its calls.

use super::conditions::generic_target_witness;
use super::{
    AllocationSite, FunctionSummary, SolverConfig, call_frames, is_cold_site, local_witness,
};
use crate::graph::{CallEdge, CallGraph, CallTarget, FunctionNode, NodeId};
use crate::names::NameId;
use crate::witness::WitnessStore;
use heapguard_models::{AbstractPredicate, AbstractSize, AllocationKind, EffectSummary};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

/// The shortest path from a function to a call whose effects are unknown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnknownSite {
    /// The call chain from the function to the unknown call.
    pub witness: crate::graph::WitnessId,
    /// Why the effects of the call are unknown, such as unresolved dynamic dispatch.
    pub condition: AbstractPredicate,
    /// The call edges between the function and the unknown call.
    pub call_edges: usize,
    /// True if the path runs only on the way to a panic or an `Err` return, or in a `#[cold]`
    /// function.
    pub cold: bool,
}

/// The order of unknown sites: lower comes first.
type UnknownPriority = (bool, usize);

impl UnknownSite {
    /// The order of an unknown site with `cold` and `call_edges`: hot before cold, then fewer
    /// call edges.
    pub(super) const fn priority_of(cold: bool, call_edges: usize) -> UnknownPriority {
        (cold, call_edges)
    }

    pub(super) const fn priority(&self) -> UnknownPriority {
        Self::priority_of(self.cold, self.call_edges)
    }

    /// True if an unknown site of `priority` comes before `best`, if any.
    pub(super) fn comes_before(priority: UnknownPriority, best: Option<&Self>) -> bool {
        best.is_none_or(|best| priority < best.priority())
    }
}

/// The unknown site of a function's own unknown effects: the unknown that its summary of another
/// crate holds apart from a known allocation ([`FunctionNode::local_unknown`]), else its primary
/// site, which is the unknown, cold when its hot paths have no unknown effect.
pub(super) fn local_unknown_site(
    node: &FunctionNode,
    primary_site: Option<&AllocationSite>,
    witnesses: &mut WitnessStore,
) -> Option<UnknownSite> {
    let Some(unknown) = &node.local_unknown else {
        return primary_site.map(|site| UnknownSite {
            witness: site.witness,
            condition: site.condition.clone(),
            call_edges: site.call_edges,
            cold: !site.hot_effects.incomplete,
        });
    };
    Some(UnknownSite {
        witness: local_witness(
            node,
            unknown.head_span.as_ref(),
            &unknown.witness_tail,
            unknown.call_edges,
            witnesses,
        ),
        condition: unknown.condition.clone(),
        call_edges: unknown.call_edges,
        cold: unknown.cold,
    })
}

/// The unknown site of a caller through `edge`, whose site `site` is incomplete, when it comes
/// before `best`. A call that does not `carry` the conditions of its callees reaches them as
/// unknowns.
#[expect(
    clippy::too_many_arguments,
    reason = "the call, its site, the caller and the solver state that the unknown reads"
)]
pub(super) fn unknown_through_edge(
    edge: &CallEdge,
    site: &AllocationSite,
    caller_name: NameId,
    carries: bool,
    graph: &CallGraph,
    summaries: &FxHashMap<NodeId, FunctionSummary>,
    witnesses: &mut WitnessStore,
    config: &SolverConfig,
    best: Option<&UnknownSite>,
) -> Option<UnknownSite> {
    if let CallTarget::Unresolved(_) | CallTarget::Condition(_) = edge.callee {
        // The unknown is the callee of the edge.
        let call_edges = 1;
        let priority = UnknownSite::priority_of(site.cold, call_edges);
        return UnknownSite::comes_before(priority, best).then(|| UnknownSite {
            witness: site.witness,
            condition: site.condition.clone(),
            call_edges,
            cold: site.cold,
        });
    }
    // A site without unknown effects on its hot paths has no hot unknown.
    let hot_site = site.hot_effects.incomplete;
    let unknown = edge
        .callee
        .targets()
        .iter()
        .filter_map(|target| {
            let callee = summaries.get(target)?;
            Some((callee, callee.unknown_site.as_ref()?))
        })
        .min_by_key(|(_, unknown)| unknown.priority());
    let condition = if carries {
        None
    } else {
        edge.callee
            .targets()
            .iter()
            .filter_map(|&target| Some((target, summaries.get(&target)?.first_condition()?)))
            .min_by_key(|(_, condition)| condition.priority())
    };
    let condition_first = match (&unknown, &condition) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some((_, unknown)), Some((_, condition))) => {
            (condition.cold, condition.call_edges as usize) < (unknown.cold, unknown.call_edges)
        }
    };
    if condition_first {
        let (target, condition) = condition?;
        let cold = !hot_site || condition.cold;
        let call_edges = condition.call_edges as usize + 1;
        if !UnknownSite::comes_before(UnknownSite::priority_of(cold, call_edges), best) {
            return None;
        }
        let (witness, call_edges) = generic_target_witness(
            graph,
            summaries,
            target,
            call_frames(caller_name, edge),
            witnesses,
            config,
        )?;
        return Some(UnknownSite {
            witness,
            condition: AbstractPredicate::UnresolvedGenericTarget,
            call_edges,
            cold,
        });
    }
    let (callee, unknown) = unknown?;
    let cold = !hot_site || unknown.cold;
    let call_edges = unknown.call_edges + 1;
    if !UnknownSite::comes_before(UnknownSite::priority_of(cold, call_edges), best) {
        return None;
    }
    // The site of a direct call already prepends the caller to the callee's primary witness.
    let witness = if matches!(edge.callee, CallTarget::Direct(_))
        && callee
            .primary_site
            .as_ref()
            .is_some_and(|primary| primary.witness == unknown.witness)
    {
        site.witness
    } else {
        witnesses.prepend_frames(
            call_frames(caller_name, edge),
            unknown.witness,
            true,
            config.max_witness_depth,
        )
    };
    Some(UnknownSite {
        witness,
        condition: unknown.condition.clone(),
        call_edges,
        cold,
    })
}

/// The site of the unknowns of `site`, the site of a call that joins only its unknowns or reaches
/// an unknown on a hot path behind a cold allocation, whose shortest path to an unknown is
/// `unknown`: none when the call is complete. Its kind ranks below every allocation, so the
/// allocation of a modeled call at the same site stays the witness.
pub(super) fn unknowns_of(
    site: AllocationSite,
    unknown: Option<&UnknownSite>,
) -> Option<AllocationSite> {
    if !site.effects.incomplete {
        return None;
    }
    let effects = EffectSummary::unknown();
    let hot_effects = if site.hot_effects.incomplete {
        effects
    } else {
        EffectSummary::bottom()
    };
    Some(AllocationSite {
        kind: AllocationKind::Unknown,
        effects,
        size: AbstractSize::Unknown,
        condition: unknown.map_or(AbstractPredicate::Unknown, |u| u.condition.clone()),
        witness: unknown.map_or(site.witness, |u| u.witness),
        call_edges: unknown.map_or(site.call_edges, |u| u.call_edges),
        detail: None,
        hot_effects,
        cold: is_cold_site(effects, hot_effects),
        ..site
    })
}
