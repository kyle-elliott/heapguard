//! The witnesses of the extended effects that a report witnesses ([`WITNESSED_EFFECTS`]): for each
//! such effect of a function, the shortest path to a call that has it, as the primary witness of a
//! function leads to an allocation. The paths extend through the calls by the same rule as the
//! allocation witness ([`witness_through_call`]), and follow every call whose effects join the
//! extended effects of the caller.

use super::{FunctionSummary, SolverConfig, call_frames, local_witness, witness_through_call};
use crate::graph::{CallEdge, FunctionNode, NodeId, WitnessId};
use crate::names::{FrameName, NameId};
use crate::witness::{WitnessFrame, WitnessStore};
use heapguard_models::ExtendedEffects;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

/// The extended effects that a report witnesses: an allocation of a foreign allocator, which an
/// allocation-free assertion denies under `--deny-foreign-alloc`.
pub const WITNESSED_EFFECTS: ExtendedEffects = ExtendedEffects::FOREIGN_ALLOC;

/// The shortest path from a function to a call that has one of its witnessed extended effects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtendedSite {
    /// The effect, one flag of [`WITNESSED_EFFECTS`].
    pub effect: ExtendedEffects,
    /// The call chain from the function to the call.
    pub witness: WitnessId,
    /// The call edges between the function and the call.
    pub call_edges: usize,
    /// True if the path runs only on the way to a panic or an `Err` return, or in a `#[cold]`
    /// function.
    pub cold: bool,
}

impl ExtendedSite {
    /// The order of the sites of one effect: hot before cold, then fewer call edges.
    const fn priority(&self) -> (bool, usize) {
        (self.cold, self.call_edges)
    }
}

/// Keeps `site` in `sites`, at most one per effect, when it comes before the site of its effect.
fn offer(sites: &mut Vec<ExtendedSite>, site: ExtendedSite) {
    match sites.iter_mut().find(|kept| kept.effect == site.effect) {
        Some(kept) if site.priority() < kept.priority() => *kept = site,
        Some(_) => {}
        None => sites.push(site),
    }
}

/// The sites of the witnessed effects of `node` itself: the path of its fact
/// ([`FunctionNode::local_extended_facts`]), else the function alone, so each witnessed effect of
/// the function has a witness.
pub(super) fn local_extended_sites(
    node: &FunctionNode,
    witnesses: &mut WitnessStore,
) -> Box<[ExtendedSite]> {
    let effects = node.local_extended & WITNESSED_EFFECTS;
    if effects.is_empty() {
        return Box::default();
    }
    effects
        .iter()
        .map(|effect| {
            let fact = node
                .local_extended_facts
                .iter()
                .find(|fact| fact.effect == effect);
            let call_edges = fact.map_or(0, |fact| fact.call_edges);
            ExtendedSite {
                effect,
                witness: local_witness(
                    node,
                    fact.and_then(|fact| fact.head_span.as_ref()),
                    fact.map_or(&[], |fact| &fact.witness_tail),
                    call_edges,
                    witnesses,
                ),
                call_edges,
                cold: fact.is_some_and(|fact| fact.cold) || node.is_cold,
            }
        })
        .collect()
}

/// Offers to `sites` the witnessed effects of the call `edge` of the caller named `caller_name`,
/// cold when `caller_cold`: through the site of each callee that has the effect, else, for an
/// effect of the call itself ([`CallEdge::extended_effects`]), the call alone.
pub(super) fn offer_extended_sites(
    edge: &CallEdge,
    caller_name: NameId,
    caller_cold: bool,
    summaries: &FxHashMap<NodeId, FunctionSummary>,
    witnesses: &mut WitnessStore,
    config: &SolverConfig,
    sites: &mut Vec<ExtendedSite>,
) {
    let cold = caller_cold || edge.is_cold;
    let mut through_callees = ExtendedEffects::empty();
    for callee_id in edge.callee.targets() {
        let Some(callee) = summaries.get(callee_id) else {
            continue;
        };
        let counts_edge = !callee.is_model_derived || callee.is_cached_summary;
        for site in &callee.extended_sites {
            through_callees |= site.effect;
            let (witness, call_edges) = witness_through_call(
                edge,
                caller_name,
                (site.witness, site.call_edges),
                counts_edge,
                witnesses,
                config,
            );
            offer(
                sites,
                ExtendedSite {
                    effect: site.effect,
                    witness,
                    call_edges,
                    cold: cold || site.cold,
                },
            );
        }
    }
    let of_call = edge.extended_effects & (WITNESSED_EFFECTS - through_callees);
    for effect in of_call.iter() {
        let frames = call_frames(caller_name, edge)
            .chain(std::iter::once(WitnessFrame::named(FrameName::Fn(
                edge.callee_name.name(),
            ))))
            .collect();
        offer(
            sites,
            ExtendedSite {
                effect,
                witness: witnesses.insert(frames, 1),
                call_edges: 1,
                cold,
            },
        );
    }
}
