//! The interprocedural fixed point: function summaries in reverse topological order of the
//! strongly connected components, and the allocation site of each call edge.

mod conditions;

pub use conditions::ConditionSite;

use conditions::{
    condition_limit_site, generic_target_witness, give_up_conditions, merge_condition_sites,
    offer_conditions,
};

use crate::graph::{
    CallEdge, CallGraph, CallTarget, EdgeId, FunctionNode, NodeId, RefinedCallEffect, SourceSpan,
};
use crate::names::{FrameName, NameId};
use crate::witness::{WitnessFrame, WitnessStore};
use heapguard_models::{
    AbstractPredicate, AbstractSize, AllocationKind, EffectSummary, ExtendedEffects, HeapEffects,
    UnresolvedReason,
};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

/// Concrete or transitive allocation site recorded in a function summary or call edge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllocationSite {
    /// How the site allocates.
    pub kind: AllocationKind,
    /// The heap effects of the site.
    pub effects: EffectSummary,
    /// The bytes of one allocation.
    pub size: AbstractSize,
    /// When the site allocates.
    pub condition: AbstractPredicate,
    /// The call chain from the site to the allocation.
    pub witness: crate::graph::WitnessId,
    /// The location of the site.
    pub span: SourceSpan,
    /// The name of the function that the site calls.
    pub target: NameId,
    /// The call edges between the site and the allocation.
    pub call_edges: usize,
    /// The site runs only while unwinding.
    pub is_unwind_path: bool,
    /// The facts behind the condition, such as the capacity that the call exceeds.
    pub detail: Option<String>,
    /// The effects of the site on paths that are not cold: none when the call runs only on the
    /// way to a panic or an `Err` return or in a `#[cold]` function of the workspace, or reaches
    /// allocations only through such paths.
    pub hot_effects: EffectSummary,
    /// True if the hot paths of the site hold none of the effects that its kind reports: no
    /// allocation or reallocation for an allocation, no unknown effect for an unknown, no
    /// deallocation for a deallocation.
    pub cold: bool,
}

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
    const fn priority_of(cold: bool, call_edges: usize) -> UnknownPriority {
        (cold, call_edges)
    }

    const fn priority(&self) -> UnknownPriority {
        Self::priority_of(self.cold, self.call_edges)
    }

    /// True if an unknown site of `priority` comes before `best`, if any.
    fn comes_before(priority: UnknownPriority, best: Option<&Self>) -> bool {
        best.is_none_or(|best| priority < best.priority())
    }
}

/// Per-function interprocedural allocation effect summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionSummary {
    /// The node of the function.
    pub node_id: NodeId,
    /// The heap effects of the function and its calls.
    pub effects: EffectSummary,
    /// `effects` without those of cold call sites (see `AllocationSite::hot_effects`).
    pub hot_effects: EffectSummary,
    /// Full extended effect profile (heap + atomics, locks, blocking, panics, I/O, FFI).
    pub extended_effects: ExtendedEffects,
    /// Representative primary allocation site (shortest witness) for transitive callers.
    pub primary_site: Option<AllocationSite>,
    /// The shortest path to a call whose effects are unknown, when `effects` are incomplete
    /// (the primary site prefers a known allocation).
    #[serde(default)]
    pub unknown_site: Option<UnknownSite>,
    /// The conditions under which `effects` are the effects of the function, by condition:
    /// empty unless the function is polymorphic. `effects.incomplete` is for real unknowns only.
    #[serde(default)]
    pub conditions: Box<[ConditionSite]>,
    /// A model, a cached summary or an assumption gives the effects.
    pub is_model_derived: bool,
    /// True when hydrated from a cross-crate summary cache rather than a Layer 1/2 model.
    #[serde(default)]
    pub is_cached_summary: bool,
}

/// The most calls that a witness follows below its first frame, by default: a witness of a deeper
/// path shows its first calls only. A witness copies the frames of the witness of its callee, so
/// the bound keeps the memory of the witnesses in proportion to the number of calls, however deep
/// the walk runs; 32 calls are more than a person follows.
const DEFAULT_MAX_WITNESS_DEPTH: usize = 32;

/// The most conditions that one function keeps, by default ([`SolverConfig::max_conditions`]): a
/// function with more is unknown (`condition limit reached`). Measured over 411 crates, 8 of
/// 143,118 polymorphic functions have more than 256 conditions (a visitor of 373 methods among
/// them) and none more than 512 once the conditions too large to keep are unknowns.
pub const DEFAULT_MAX_CONDITIONS: usize = 512;

/// Configuration for the interprocedural fixed-point solver.
#[derive(Debug, Clone)]
pub struct SolverConfig {
    /// Count the calls that run only while unwinding.
    pub include_unwind_paths: bool,
    /// Count drop glue.
    pub include_drops: bool,
    /// The most frames of one witness.
    pub max_witness_depth: usize,
    /// The most rounds of the fixed point of one strongly connected component.
    pub max_scc_iterations: usize,
    /// The most conditions of one function: a function with more is unknown.
    pub max_conditions: usize,
}

impl Default for SolverConfig {
    fn default() -> Self {
        Self {
            include_unwind_paths: false,
            include_drops: true,
            max_witness_depth: DEFAULT_MAX_WITNESS_DEPTH,
            max_scc_iterations: 64,
            max_conditions: DEFAULT_MAX_CONDITIONS,
        }
    }
}

/// Complete output of the interprocedural fixed-point analysis.
#[derive(Debug, Clone)]
pub struct AnalysisResult {
    /// The summary of each function.
    pub summaries: FxHashMap<NodeId, FunctionSummary>,
    /// The allocation site of each call edge that may allocate.
    pub edge_sites: FxHashMap<EdgeId, AllocationSite>,
    /// The unknown site of each call edge whose site in `edge_sites` is a cold allocation while
    /// the call reaches an unknown effect on a hot path: the site of the call where cold sites are
    /// left out.
    pub hot_unknown_sites: FxHashMap<EdgeId, AllocationSite>,
    /// The witnesses that the sites name.
    pub witnesses: WitnessStore,
    /// The most frames of one witness ([`SolverConfig::max_witness_depth`]).
    pub max_witness_depth: usize,
}

/// Solve interprocedural heap allocation effects over `graph` in reverse topological SCC order.
///
/// # Panics
///
/// When the graph holds `u32::MAX` witnesses.
#[must_use]
pub fn solve(graph: &CallGraph, config: &SolverConfig) -> AnalysisResult {
    let mut witnesses = WitnessStore::new();
    let mut summaries: FxHashMap<NodeId, FunctionSummary> = FxHashMap::default();
    let mut edge_sites: FxHashMap<EdgeId, AllocationSite> = FxHashMap::default();
    let mut hot_unknown_sites: FxHashMap<EdgeId, AllocationSite> = FxHashMap::default();
    // The condition sites of one function in one round, before their merge.
    let mut conditions: Vec<ConditionSite> = Vec::new();

    // 1. Initialize every node with its local facts (allocator terminals / stdlib models / caches).
    for node in graph.nodes() {
        summaries.insert(node.id, local_summary(node, &mut witnesses));
    }

    // 2. Compute SCCs in reverse topological order (callees before callers) and iterate to fixed point.
    let scc_decomp = graph.scc_decomposition();
    for scc in scc_decomp.components() {
        let mut iter = 0usize;
        loop {
            iter += 1;
            let mut changed = false;
            let mut conditions_changed = false;

            for &node_id in scc {
                let node = graph.node(node_id);
                // Semantic models & terminals have authoritative local summaries; do not traverse into them.
                if node.is_model_derived || graph.outgoing_edges(node_id).is_empty() {
                    continue;
                }

                let mut new_effects = node.local_effects;
                let mut new_hot = node.local_hot_effects();
                let mut new_extended = node.base_extended_effects();
                let mut best_site: Option<AllocationSite> =
                    summaries[&node_id].primary_site.clone();
                let mut best_unknown = summaries[&node_id].unknown_site.clone();
                conditions.clear();

                for &edge_id in graph.outgoing_edges(node_id) {
                    let edge = graph.edge(edge_id);
                    new_extended |= edge.extended_effects;
                    for callee_id in edge.callee.targets() {
                        if let Some(callee_sum) = summaries.get(callee_id) {
                            new_extended |= callee_sum.extended_effects;
                        }
                    }
                    if edge.is_unwind_path && !config.include_unwind_paths {
                        continue;
                    }
                    if edge.is_drop && !config.include_drops {
                        continue;
                    }

                    // Check abstract-interpretation refinement first!
                    if matches!(
                        edge.refined_effect,
                        Some(RefinedCallEffect::ProvenAllocationFree { .. })
                    ) {
                        continue;
                    }

                    // A polymorphic caller takes the conditions of the call as its own: the walk
                    // instantiated the callee with the caller's arguments, so they are over the
                    // caller's type parameters. For any other caller, or a call of a generic
                    // function without its type arguments, they are unknowns of the call.
                    let carries = node.is_polymorphic && !edge.generic_target;
                    if carries {
                        offer_conditions(edge, node.is_cold, &summaries, &mut conditions);
                    }

                    let edge_eval = evaluate_edge(
                        edge,
                        node.name,
                        node.is_cold,
                        carries,
                        graph,
                        &summaries,
                        &mut witnesses,
                        config,
                    );

                    if let Some(site) = edge_eval {
                        // A call that allocates only on cold paths and reaches an unknown on a
                        // hot one: the hot unknown is the site of the call without cold sites.
                        let hot_unknown_behind_cold =
                            !edge.unknowns_only && site.cold && site.hot_effects.incomplete;
                        // The unknown through the call, when it comes before the best one: any
                        // unknown for a call that joins only its unknowns or has a hot unknown
                        // behind a cold allocation, whose site leads to it.
                        let unknown = if site.effects.incomplete {
                            unknown_through_edge(
                                edge,
                                &site,
                                node.name,
                                carries,
                                graph,
                                &summaries,
                                &mut witnesses,
                                config,
                                if edge.unknowns_only || hot_unknown_behind_cold {
                                    None
                                } else {
                                    best_unknown.as_ref()
                                },
                            )
                        } else {
                            None
                        };
                        let hot_unknown_site =
                            if hot_unknown_behind_cold && let Some(hot_unknown) = &unknown {
                                unknowns_of(site.clone(), Some(hot_unknown))
                            } else {
                                None
                            };
                        if let Some(unknown_site) = hot_unknown_site {
                            hot_unknown_sites.insert(edge_id, unknown_site);
                        } else if !hot_unknown_sites.is_empty() {
                            // A later round of the cycle may make the allocation hot.
                            hot_unknown_sites.remove(&edge_id);
                        }
                        let site = if edge.unknowns_only {
                            let Some(site) = unknowns_of(site, unknown.as_ref()) else {
                                continue;
                            };
                            site
                        } else {
                            site
                        };
                        if let Some(unknown) = unknown
                            && UnknownSite::comes_before(unknown.priority(), best_unknown.as_ref())
                        {
                            best_unknown = Some(unknown);
                        }
                        if edge.always_executed {
                            // Sequential accumulation on guaranteed-executed normal-path edges
                            new_effects = new_effects.seq(site.effects);
                            new_hot = new_hot.seq(site.hot_effects);
                        } else {
                            // Conditional/branch edge: `may` unions, `must` does NOT accumulate
                            new_effects = new_effects.seq_conditional(site.effects);
                            new_hot = new_hot.seq_conditional(site.hot_effects);
                        }
                        new_extended |= ExtendedEffects::from(site.effects.may);
                        edge_sites.insert(edge_id, site.clone());
                        best_site = Some(pick_better_site(best_site, site));
                    }
                }

                merge_condition_sites(&mut conditions);
                if conditions.len() > config.max_conditions {
                    // More conditions than a function keeps: the function is unknown.
                    conditions.clear();
                    new_effects.incomplete = true;
                    new_hot.incomplete = true;
                    if let Some(limit) =
                        condition_limit_site(node, best_unknown.as_ref(), &mut witnesses)
                    {
                        best_unknown = Some(limit);
                    }
                }

                let cur = summaries.get_mut(&node_id).unwrap();
                if *cur.conditions != *conditions {
                    cur.conditions = conditions.as_slice().into();
                    changed = true;
                    conditions_changed = true;
                }
                if cur.effects != new_effects || cur.hot_effects != new_hot {
                    cur.effects = new_effects;
                    cur.hot_effects = new_hot;
                    changed = true;
                }
                if cur.extended_effects != new_extended {
                    cur.extended_effects = new_extended;
                    changed = true;
                }
                if cur.unknown_site != best_unknown {
                    cur.unknown_site = best_unknown;
                    changed = true;
                }
                if cur.primary_site.is_none() && best_site.is_some() {
                    cur.primary_site = best_site;
                    changed = true;
                } else if let (Some(old), Some(new)) = (&cur.primary_site, &best_site)
                    && site_priority(new) < site_priority(old)
                {
                    cur.primary_site = Some(new.clone());
                    changed = true;
                }
            }

            if !changed {
                break;
            }
            if iter >= config.max_scc_iterations {
                if conditions_changed {
                    // The conditions of the cycle did not settle: its functions are unknown.
                    for &node_id in scc {
                        give_up_conditions(graph.node(node_id), &mut summaries, &mut witnesses);
                    }
                }
                break;
            }
        }
    }

    AnalysisResult {
        summaries,
        edge_sites,
        hot_unknown_sites,
        witnesses,
        max_witness_depth: config.max_witness_depth,
    }
}

/// The summary of a function's own effects, before its calls: those of an allocator terminal, a
/// model, a cached summary, or a function without a body.
fn local_summary(node: &FunctionNode, witnesses: &mut WitnessStore) -> FunctionSummary {
    let mut primary_site = None;
    let node_hot = node.local_hot_effects();
    let node_cold = is_cold_site(node.local_effects, node_hot);
    let initial_edges = node.cached_call_edges.unwrap_or(0);

    if let Some(fact) = &node.local_fact {
        if !node.local_effects.is_allocation_free() {
            let mut frames = Vec::with_capacity(1 + fact.witness_tail.len());
            frames.push(WitnessFrame::with_span(
                FrameName::Fn(node.name),
                fact.head_span.as_ref().unwrap_or(&node.span).clone(),
            ));
            for tail in &fact.witness_tail {
                WitnessStore::push_frame_dedup(&mut frames, tail.clone());
            }
            let w_id = witnesses.insert(frames, initial_edges);
            primary_site = Some(AllocationSite {
                kind: fact.kind,
                effects: node.local_effects,
                size: fact.size.clone(),
                condition: fact.predicate.clone(),
                witness: w_id,
                span: node.span.clone(),
                target: node.name,
                call_edges: initial_edges,
                is_unwind_path: false,
                detail: None,
                hot_effects: node_hot,
                cold: node_cold,
            });
        }
    } else if !node.has_body && !node.is_model_derived && node.local_effects.incomplete {
        let frames = vec![WitnessFrame::with_span(
            FrameName::Fn(node.name),
            node.span.clone(),
        )];
        let w_id = witnesses.insert(frames, 0);
        primary_site = Some(AllocationSite {
            kind: AllocationKind::Unknown,
            effects: node.local_effects,
            size: AbstractSize::Unknown,
            condition: AbstractPredicate::OpaqueExternal,
            witness: w_id,
            span: node.span.clone(),
            target: node.name,
            call_edges: 0,
            is_unwind_path: false,
            detail: None,
            hot_effects: node_hot,
            cold: node_cold,
        });
    }
    let unknown_site = if node.local_effects.incomplete {
        local_unknown_site(node, primary_site.as_ref(), witnesses)
    } else {
        None
    };

    FunctionSummary {
        node_id: node.id,
        effects: node.local_effects,
        hot_effects: node_hot,
        extended_effects: node.base_extended_effects(),
        primary_site,
        unknown_site,
        conditions: Box::default(),
        is_model_derived: node.is_model_derived,
        is_cached_summary: node.cached_call_edges.is_some(),
    }
}

/// The unknown site of a function's own unknown effects: the unknown that its summary of another
/// crate holds apart from a known allocation ([`FunctionNode::local_unknown`]), else its primary
/// site, which is the unknown, cold when its hot paths have no unknown effect.
fn local_unknown_site(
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
    let mut frames = Vec::with_capacity(1 + unknown.witness_tail.len());
    frames.push(WitnessFrame::with_span(
        FrameName::Fn(node.name),
        unknown.head_span.as_ref().unwrap_or(&node.span).clone(),
    ));
    for tail in &unknown.witness_tail {
        WitnessStore::push_frame_dedup(&mut frames, tail.clone());
    }
    Some(UnknownSite {
        witness: witnesses.insert(frames, unknown.call_edges),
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
fn unknown_through_edge(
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
fn unknowns_of(site: AllocationSite, unknown: Option<&UnknownSite>) -> Option<AllocationSite> {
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

/// True if a site with `effects`, of which `hot_effects` run outside cold paths, is cold: its
/// hot paths hold none of the effects that its kind reports ([`EffectSummary::classify`]). A site
/// that allocates or reallocates is cold when its hot paths do neither, as its witness leads to
/// an allocation: a deallocation on its hot paths stays a diagnostic of the call that
/// deallocates, and an unknown effect on its hot paths is the site of the call in
/// [`AnalysisResult::hot_unknown_sites`]. A site that is unknown otherwise is cold when its hot
/// paths have no unknown effect, and a site that only deallocates when its hot paths do not
/// deallocate.
const fn is_cold_site(effects: EffectSummary, hot_effects: EffectSummary) -> bool {
    if effects.may.allocates_or_reallocates() {
        !hot_effects.may.allocates_or_reallocates()
    } else if effects.incomplete {
        !hot_effects.incomplete
    } else {
        !effects.may.is_empty() && hot_effects.may.is_empty()
    }
}

/// The allocation site of a call edge of a caller that is cold when `caller_cold`, with its hot
/// effects: none on a cold edge or in a cold caller. A call that `carries` the conditions of its
/// callees has no effect through them; any other call is unknown through them.
#[expect(
    clippy::too_many_arguments,
    reason = "the call, its caller and the solver state that the site reads"
)]
fn evaluate_edge(
    edge: &CallEdge,
    caller_name: NameId,
    caller_cold: bool,
    carries: bool,
    graph: &CallGraph,
    summaries: &FxHashMap<NodeId, FunctionSummary>,
    witnesses: &mut WitnessStore,
    config: &SolverConfig,
) -> Option<AllocationSite> {
    let mut site = evaluate_callee(
        edge,
        caller_name,
        carries,
        graph,
        summaries,
        witnesses,
        config,
    )?;
    if edge.is_cold || caller_cold {
        site.hot_effects = EffectSummary::bottom();
    }
    site.cold = is_cold_site(site.effects, site.hot_effects);
    Some(site)
}

/// The frames of the call `edge` of the caller named `caller_name` before its callee: the caller
/// at the call, then the frames of a summary between the caller and the callee
/// ([`CallEdge::summary_frames`]).
fn call_frames(caller_name: NameId, edge: &CallEdge) -> impl Iterator<Item = WitnessFrame> + '_ {
    std::iter::once(WitnessFrame::with_span(
        FrameName::Fn(caller_name),
        edge.span.clone(),
    ))
    .chain(
        edge.summary_frames
            .iter()
            .flat_map(|frames| frames.iter().cloned()),
    )
}

/// The site of a call without a known callee, named `target`, unknown for `reason`.
fn unresolved_site(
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

fn evaluate_callee(
    edge: &CallEdge,
    caller_name: NameId,
    carries: bool,
    graph: &CallGraph,
    summaries: &FxHashMap<NodeId, FunctionSummary>,
    witnesses: &mut WitnessStore,
    config: &SolverConfig,
) -> Option<AllocationSite> {
    match &edge.callee {
        CallTarget::Unresolved(reason) => Some(unresolved_site(
            edge,
            caller_name,
            edge.callee_name.name(),
            *reason,
            witnesses,
        )),
        // A condition of the caller has no effect of its own; one that the caller does not
        // carry is unknown.
        CallTarget::Condition(_) if carries => None,
        CallTarget::Condition(condition) => Some(unresolved_site(
            edge,
            caller_name,
            graph.conditions.get(*condition).name,
            UnresolvedReason::GenericIndirectTarget,
            witnesses,
        )),
        CallTarget::Direct(callee_id) => evaluate_direct_callee(
            edge,
            *callee_id,
            caller_name,
            carries,
            graph,
            summaries,
            witnesses,
            config,
        ),
        CallTarget::Indirect(targets) => {
            if targets.is_empty() {
                return None;
            }
            let mut combined: Option<(EffectSummary, EffectSummary)> = None;
            let mut chosen: Option<AllocationSite> = None;
            for &target_id in targets {
                if let Some(mut site) = evaluate_direct_callee(
                    edge,
                    target_id,
                    caller_name,
                    carries,
                    graph,
                    summaries,
                    witnesses,
                    config,
                ) {
                    site.cold = is_cold_site(site.effects, site.hot_effects);
                    combined = Some(match combined {
                        Some((effects, hot)) => {
                            (effects.join(site.effects), hot.join(site.hot_effects))
                        }
                        None => (site.effects, site.hot_effects),
                    });
                    chosen = Some(pick_better_site(chosen, site));
                } else {
                    let bottom = EffectSummary::bottom();
                    combined = Some(match combined {
                        Some((effects, hot)) => (effects.join(bottom), hot.join(bottom)),
                        None => (bottom, bottom),
                    });
                }
            }
            chosen.map(|mut s| {
                if let Some((effects, hot)) = combined {
                    s.effects = effects;
                    s.hot_effects = hot;
                    if s.kind == AllocationKind::Direct && !effects.must_allocate() {
                        s.kind = effects.classify(s.call_edges >= 1);
                    }
                }
                s
            })
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "the call, its callee, its caller and the solver state that the site reads"
)]
fn evaluate_direct_callee(
    edge: &CallEdge,
    callee_id: NodeId,
    caller_name: NameId,
    carries: bool,
    graph: &CallGraph,
    summaries: &FxHashMap<NodeId, FunctionSummary>,
    witnesses: &mut WitnessStore,
    config: &SolverConfig,
) -> Option<AllocationSite> {
    let callee_sum = summaries.get(&callee_id)?;
    // The conditions of a callee that the call does not carry are unknowns of the call.
    let foreign_conditions = !carries && !callee_sum.conditions.is_empty();
    if callee_sum.effects.is_allocation_free() && !foreign_conditions {
        return None;
    }
    let target = graph.node(callee_id).name;
    let counts_edge = !callee_sum.is_model_derived || callee_sum.is_cached_summary;
    // The witness of a call that is unknown through the conditions of its callee leads to the
    // first of them, unless the primary site of the callee allocates or is unknown already: like
    // an unknown site, a condition comes before a deallocation.
    let callee_primary = callee_sum.primary_site.as_ref().filter(|primary| {
        !foreign_conditions
            || primary.effects.may.allocates_or_reallocates()
            || primary.effects.incomplete
    });
    let caller_frame = WitnessFrame::with_span(FrameName::Fn(caller_name), edge.span.clone());
    // The primary witness of a callee in the caller's cycle may run through this call again: the
    // witness from the call on is the call's, without the cycle.
    let cycle_free = callee_primary.and_then(|ps| {
        witnesses.starting_with(&caller_frame, ps.witness, config.max_witness_depth)
    });
    let (base_witness, total_edges) = if let Some(witness) = cycle_free {
        (witness, witnesses.get(witness).call_edges)
    } else if let Some(ps) = callee_primary {
        let witness = witnesses.prepend_frames(
            call_frames(caller_name, edge),
            ps.witness,
            counts_edge,
            config.max_witness_depth,
        );
        (witness, if counts_edge { ps.call_edges + 1 } else { 0 })
    } else if foreign_conditions
        && let Some((witness, call_edges)) = generic_target_witness(
            graph,
            summaries,
            callee_id,
            call_frames(caller_name, edge),
            witnesses,
            config,
        )
    {
        (witness, call_edges)
    } else {
        let witness = witnesses.insert(
            call_frames(caller_name, edge)
                .chain(std::iter::once(WitnessFrame::named(FrameName::Fn(target))))
                .collect(),
            usize::from(counts_edge),
        );
        (witness, usize::from(counts_edge))
    };

    let mut effects = callee_sum.effects;
    let mut hot_effects = callee_sum.hot_effects;
    let mut size = callee_primary.map_or(AbstractSize::Unknown, |p| p.size.clone());
    let mut condition = callee_primary.map_or(AbstractPredicate::Unknown, |p| p.condition.clone());
    let mut detail = callee_primary.and_then(|p| p.detail.clone());

    let mut refined_kind_override = None;
    match &edge.refined_effect {
        Some(RefinedCallEffect::DefiniteAllocation {
            size: r_size,
            predicate: r_pred,
        }) => {
            effects = EffectSummary::definite(HeapEffects::ALLOCATE);
            hot_effects = if callee_sum.hot_effects.is_allocation_free() {
                EffectSummary::bottom()
            } else {
                effects
            };
            size = r_size.clone();
            condition = r_pred.clone();
            refined_kind_override = Some(AllocationKind::Direct);
        }
        Some(RefinedCallEffect::ConditionalAllocation {
            size: r_size,
            predicate: r_pred,
            detail: r_detail,
        }) => {
            effects.must = HeapEffects::empty();
            hot_effects.must = HeapEffects::empty();
            size = r_size.clone();
            condition = r_pred.clone();
            detail.clone_from(r_detail);
            refined_kind_override = Some(AllocationKind::Conditional);
        }
        Some(RefinedCallEffect::ProvenAllocationFree { .. }) | None => {}
    }
    if foreign_conditions {
        effects.incomplete = true;
        if callee_sum.conditions.iter().any(|site| !site.cold) {
            hot_effects.incomplete = true;
        }
        if callee_primary.is_none() {
            condition = AbstractPredicate::UnresolvedGenericTarget;
        }
    }

    let is_transitive = counts_edge && total_edges >= 1;
    let kind = if let Some(override_kind) = refined_kind_override {
        override_kind
    } else if !is_transitive && let Some(ps) = callee_primary {
        ps.kind
    } else {
        effects.classify(is_transitive)
    };

    Some(AllocationSite {
        kind,
        effects,
        size,
        condition,
        witness: base_witness,
        span: edge.span.clone(),
        target,
        call_edges: total_edges,
        is_unwind_path: edge.is_unwind_path,
        detail,
        hot_effects,
        cold: false,
    })
}

/// Sort key returned by [`site_priority`]: lower values represent higher-priority sites.
pub type SitePriority = (bool, bool, bool, u8, usize);

/// Canonical priority ordering for selecting a representative allocation site at a span or
/// function summary: lower tuple wins (allocations before unknown sites, both before pure
/// deallocations, then hot before cold, `AllocationKind::priority_rank`, shorter witness chain).
/// So the primary site of a function that may allocate is an allocation, as the sites of its
/// callers classify the function.
#[must_use]
pub const fn site_priority(site: &AllocationSite) -> SitePriority {
    (
        matches!(site.kind, AllocationKind::Deallocation),
        matches!(site.kind, AllocationKind::Unknown),
        site.cold,
        site.kind.priority_rank(),
        site.call_edges,
    )
}

fn pick_better_site(current: Option<AllocationSite>, candidate: AllocationSite) -> AllocationSite {
    match current {
        Some(existing) if site_priority(&existing) <= site_priority(&candidate) => existing,
        _ => candidate,
    }
}
