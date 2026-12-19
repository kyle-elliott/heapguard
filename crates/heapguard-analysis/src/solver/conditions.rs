//! The conditions of the functions in the fixed point: the condition sites of a polymorphic
//! caller, their merge and limit, and the witness of the path of a function to a condition.

use super::{AnalysisResult, FunctionSummary, SolverConfig, UnknownSite};
use crate::condition::ConditionId;
use crate::graph::{CallEdge, CallGraph, CallTarget, EdgeId, FunctionNode, NodeId, WitnessId};
use crate::names::FrameName;
use crate::witness::{WitnessFrame, WitnessStore};
use heapguard_models::{AbstractPredicate, UnresolvedReason};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

/// The shortest path of a function to one of its conditions: a call through the type parameters
/// of a polymorphic body that only an instance resolves ([`CallTarget::Condition`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConditionSite {
    /// The condition.
    pub condition: ConditionId,
    /// The first call of the path: its callee is the condition, or a function that has it.
    pub via: EdgeId,
    /// The callee of `via` that has the condition, for a call of several callees; none otherwise.
    pub via_node: Option<NodeId>,
    /// The call edges between the function and the condition.
    pub call_edges: u32,
    /// Every path to the condition runs only on the way to a panic or an `Err` return, or in a
    /// `#[cold]` function: `--ignore-cold` leaves it out.
    pub cold: bool,
    /// Every normal execution of the function reaches the condition, so the `must` effects of
    /// its settlement are the function's.
    pub must: bool,
}

impl ConditionSite {
    /// The order of condition sites of one condition: hot before cold, then fewer call edges.
    pub(super) const fn priority(&self) -> (bool, u32) {
        (self.cold, self.call_edges)
    }
}

impl FunctionSummary {
    /// The site of `condition`, when the function has it.
    #[must_use]
    pub fn condition(&self, condition: ConditionId) -> Option<&ConditionSite> {
        self.conditions
            .binary_search_by_key(&condition, |site| site.condition)
            .ok()
            .map(|index| &self.conditions[index])
    }

    /// The condition that a witness shows first: hot before cold, then fewer call edges.
    pub(super) fn first_condition(&self) -> Option<&ConditionSite> {
        self.conditions.iter().min_by_key(|site| site.priority())
    }
}

impl AnalysisResult {
    /// The frames of the path of `node` to its condition `site`, from the function to the call
    /// through the type parameters, which the last frame names.
    #[must_use]
    pub fn condition_witness(
        &self,
        graph: &CallGraph,
        node: NodeId,
        site: &ConditionSite,
    ) -> Vec<WitnessFrame> {
        let name = graph.conditions.get(site.condition).name;
        condition_frames(
            graph,
            &self.summaries,
            node,
            site,
            FrameName::Fn(name),
            self.max_witness_depth,
        )
    }
}

/// Adds to `out` the condition sites of the call `edge` of a polymorphic caller that is cold when
/// `caller_cold`: the condition that the call is, or those of its callees, one call edge further.
pub(super) fn offer_conditions(
    edge: &CallEdge,
    caller_cold: bool,
    summaries: &FxHashMap<NodeId, FunctionSummary>,
    out: &mut Vec<ConditionSite>,
) {
    let cold = edge.is_cold || caller_cold;
    match &edge.callee {
        CallTarget::Condition(condition) => out.push(ConditionSite {
            condition: *condition,
            via: edge.id,
            via_node: None,
            call_edges: 1,
            cold,
            must: edge.always_executed,
        }),
        CallTarget::Unresolved(_) => {}
        CallTarget::Direct(_) | CallTarget::Indirect(_) => {
            let several = matches!(edge.callee, CallTarget::Indirect(_));
            for &target in edge.callee.targets() {
                let Some(callee) = summaries.get(&target) else {
                    continue;
                };
                out.extend(callee.conditions.iter().map(|site| ConditionSite {
                    condition: site.condition,
                    via: edge.id,
                    via_node: several.then_some(target),
                    call_edges: site.call_edges.saturating_add(1),
                    cold: cold || site.cold,
                    must: edge.always_executed && site.must,
                }));
            }
        }
    }
}

/// Sorts `sites` by condition and keeps the first site of each condition by
/// [`ConditionSite::priority`], which reaches it on every execution when any of them does.
pub(super) fn merge_condition_sites(sites: &mut Vec<ConditionSite>) {
    sites.sort_unstable_by_key(|site| (site.condition, site.priority()));
    sites.dedup_by(|later, kept| {
        if later.condition == kept.condition {
            kept.must |= later.must;
            true
        } else {
            false
        }
    });
}

/// The unknown site of `node` when its conditions exceed the limit, if it comes before `best`.
pub(super) fn condition_limit_site(
    node: &FunctionNode,
    best: Option<&UnknownSite>,
    witnesses: &mut WitnessStore,
) -> Option<UnknownSite> {
    let priority = UnknownSite::priority_of(false, 0);
    UnknownSite::comes_before(priority, best).then(|| UnknownSite {
        witness: witnesses.insert(
            vec![WitnessFrame::with_span(
                FrameName::Unresolved(node.name, UnresolvedReason::ConditionLimit),
                node.span.clone(),
            )],
            0,
        ),
        condition: AbstractPredicate::ConditionLimit,
        call_edges: 0,
        cold: false,
    })
}

/// Makes `node` unknown in place of its conditions, which a cycle did not settle.
pub(super) fn give_up_conditions(
    node: &FunctionNode,
    summaries: &mut FxHashMap<NodeId, FunctionSummary>,
    witnesses: &mut WitnessStore,
) {
    let summary = summaries.get_mut(&node.id).unwrap();
    if summary.conditions.is_empty() {
        return;
    }
    summary.conditions = Box::default();
    summary.effects.incomplete = true;
    summary.hot_effects.incomplete = true;
    if let Some(limit) = condition_limit_site(node, summary.unknown_site.as_ref(), witnesses) {
        summary.unknown_site = Some(limit);
    }
}

/// The frames of the path of `node` to its condition `site`, from the function to the call
/// through the type parameters, whose frame is `last`; at most `max_depth` frames before it. The
/// path follows the first call of each site to the next function: its call edges decrease, so it
/// ends.
fn condition_frames(
    graph: &CallGraph,
    summaries: &FxHashMap<NodeId, FunctionSummary>,
    node: NodeId,
    site: &ConditionSite,
    last: FrameName,
    max_depth: usize,
) -> Vec<WitnessFrame> {
    let mut frames = Vec::with_capacity(site.call_edges as usize + 1);
    let mut at = node;
    let mut current = *site;
    while frames.len() < max_depth {
        let edge = graph.edge(current.via);
        frames.push(WitnessFrame::with_span(
            FrameName::Fn(graph.node(at).name),
            edge.span.clone(),
        ));
        if let Some(summary_frames) = &edge.summary_frames {
            frames.extend(summary_frames.iter().cloned());
        }
        let next = match &edge.callee {
            CallTarget::Direct(target) => *target,
            CallTarget::Indirect(_) => match current.via_node {
                Some(target) => target,
                None => break,
            },
            CallTarget::Condition(_) | CallTarget::Unresolved(_) => break,
        };
        let Some(next_site) = summaries
            .get(&next)
            .and_then(|summary| summary.condition(current.condition))
        else {
            break;
        };
        at = next;
        current = *next_site;
    }
    frames.push(WitnessFrame::named(last));
    frames
}

/// The witness of the first condition of the callee `callee` of a call that does not carry its
/// conditions, as an unknown of the caller `caller_frame`: the frames to the condition, which is
/// unknown as the generic target of an indirect call, and its call edges.
pub(super) fn generic_target_witness(
    graph: &CallGraph,
    summaries: &FxHashMap<NodeId, FunctionSummary>,
    callee: NodeId,
    caller_frame: WitnessFrame,
    witnesses: &mut WitnessStore,
    config: &SolverConfig,
) -> Option<(WitnessId, usize)> {
    let site = summaries.get(&callee)?.first_condition()?;
    let name = graph.conditions.get(site.condition).name;
    let mut frames = Vec::with_capacity(site.call_edges as usize + 2);
    frames.push(caller_frame);
    frames.extend(condition_frames(
        graph,
        summaries,
        callee,
        site,
        FrameName::Unresolved(name, UnresolvedReason::GenericIndirectTarget),
        config.max_witness_depth.saturating_sub(1),
    ));
    let call_edges = site.call_edges as usize + 1;
    Some((witnesses.insert(frames, call_edges), call_edges))
}
