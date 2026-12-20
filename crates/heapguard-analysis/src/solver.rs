//! The interprocedural fixed point: function summaries in reverse topological order of the
//! strongly connected components, and the allocation site of each call edge.

mod conditions;
mod contracts;
mod extended;
mod leaf;
mod unknown;

pub use conditions::ConditionSite;
pub use extended::{ExtendedSite, WITNESSED_EFFECTS};
pub use unknown::UnknownSite;

use conditions::{
    condition_limit_site, generic_target_witness, give_up_conditions, merge_condition_sites,
    offer_conditions,
};
use contracts::RoundContracts;
use extended::{local_extended_sites, offer_extended_sites};
use leaf::{contract_site, unresolved_site};
use unknown::{local_unknown_site, unknown_through_edge, unknowns_of};

use crate::contract::ContractId;
use crate::graph::{
    CallEdge, CallGraph, CallTarget, EdgeId, FunctionNode, NodeId, RefinedCallEffect, SourceSpan,
    WitnessId,
};
use crate::names::{FrameName, NameId};
use crate::witness::{WitnessFrame, WitnessStore};
use heapguard_models::{
    AbstractPredicate, AbstractSize, AllocationKind, EffectSummary, ExtendedEffects, HeapEffects,
    UnresolvedReason,
};
use rustc_hash::{FxBuildHasher, FxHashMap};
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
    /// The shortest path to a call of each witnessed effect of `extended_effects`
    /// ([`WITNESSED_EFFECTS`]), at most one per effect.
    pub extended_sites: Box<[ExtendedSite]>,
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
    /// The trait contracts that `effects` rest on: those of the `dyn` calls that a contract
    /// describes on the paths of the function, sorted.
    #[serde(default)]
    pub contracts: Box<[ContractId]>,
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
    let mut summaries: FxHashMap<NodeId, FunctionSummary> =
        FxHashMap::with_capacity_and_hasher(graph.nodes().len(), FxBuildHasher);
    let mut edge_sites: FxHashMap<EdgeId, AllocationSite> = FxHashMap::default();
    let mut hot_unknown_sites: FxHashMap<EdgeId, AllocationSite> = FxHashMap::default();
    // The condition sites of one function in one round, before their merge.
    let mut conditions: Vec<ConditionSite> = Vec::new();
    let mut contracts = RoundContracts::new(graph);
    // The witnessed extended effects of one function in one round.
    let mut extended_sites: Vec<ExtendedSite> = Vec::new();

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
                contracts.start(node);
                extended_sites.clear();
                extended_sites.extend_from_slice(&summaries[&node_id].extended_sites);

                for &edge_id in graph.outgoing_edges(node_id) {
                    let edge = graph.edge(edge_id);
                    new_extended |= edge.extended_effects;
                    for callee_id in edge.callee.targets() {
                        if let Some(callee_sum) = summaries.get(callee_id) {
                            new_extended |= callee_sum.extended_effects;
                        }
                    }
                    offer_extended_sites(
                        edge,
                        node.name,
                        node.is_cold,
                        &summaries,
                        &mut witnesses,
                        config,
                        &mut extended_sites,
                    );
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
                    contracts.offer(edge, &summaries);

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
                changed |= contracts.finish(cur);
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
                if *cur.extended_sites != *extended_sites {
                    cur.extended_sites = extended_sites.as_slice().into();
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
            let w_id = local_witness(
                node,
                fact.head_span.as_ref(),
                &fact.witness_tail,
                initial_edges,
                witnesses,
            );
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
        let w_id = local_witness(node, None, &[], 0, witnesses);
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
        extended_sites: local_extended_sites(node, witnesses),
        primary_site,
        unknown_site,
        conditions: Box::default(),
        contracts: node.contracts.clone(),
        is_model_derived: node.is_model_derived,
        is_cached_summary: node.cached_call_edges.is_some(),
    }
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

/// The witness of a path of the function of `node` itself, for any effect: the function at
/// `head_span` (else at its own span), then the frames `tail` below it, which `call_edges` calls
/// run through: the path of an allocator terminal, a model, a C library function, or a summary of
/// another crate.
fn local_witness(
    node: &FunctionNode,
    head_span: Option<&SourceSpan>,
    tail: &[WitnessFrame],
    call_edges: usize,
    witnesses: &mut WitnessStore,
) -> WitnessId {
    let mut frames = Vec::with_capacity(1 + tail.len());
    frames.push(WitnessFrame::with_span(
        FrameName::Fn(node.name),
        head_span.unwrap_or(&node.span).clone(),
    ));
    for frame in tail {
        WitnessStore::push_frame_dedup(&mut frames, frame.clone());
    }
    witnesses.insert(frames, call_edges)
}

/// The frames of the call `edge` of the caller named `caller_name` before its callee: the caller
/// at the call, then the frames of a summary between the caller and the callee
/// ([`CallEdge::summary_frames`]).
fn call_frames(caller_name: NameId, edge: &CallEdge) -> impl Iterator<Item = WitnessFrame> + '_ {
    let summary = edge.summary_frames.as_deref().unwrap_or(&[]);
    std::iter::once(WitnessFrame::with_span(
        FrameName::Fn(caller_name),
        edge.span.clone(),
    ))
    .chain(summary.iter().cloned())
}

/// The witness of the call `edge` of the caller named `caller_name` through `callee`, the witness
/// of the callee and its call edges, and the call edges of the new witness: the frames of the call,
/// then those of the callee, the call counted when `counts_edge`. The witness of a callee in the
/// caller's cycle may run through this call again: the witness from the call on is the call's,
/// without the cycle.
fn witness_through_call(
    edge: &CallEdge,
    caller_name: NameId,
    callee: (WitnessId, usize),
    counts_edge: bool,
    witnesses: &mut WitnessStore,
    config: &SolverConfig,
) -> (WitnessId, usize) {
    let (callee_witness, callee_edges) = callee;
    let caller_frame = WitnessFrame::with_span(FrameName::Fn(caller_name), edge.span.clone());
    if let Some(witness) =
        witnesses.starting_with(&caller_frame, callee_witness, config.max_witness_depth)
    {
        return (witness, witnesses.get(witness).call_edges);
    }
    let witness = witnesses.prepend_frames(
        call_frames(caller_name, edge),
        callee_witness,
        counts_edge,
        config.max_witness_depth,
    );
    (witness, if counts_edge { callee_edges + 1 } else { 0 })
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
        CallTarget::Contract(_, effect) => {
            Some(contract_site(edge, caller_name, *effect, witnesses))
        }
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
    let (base_witness, total_edges) = if let Some(ps) = callee_primary {
        witness_through_call(
            edge,
            caller_name,
            (ps.witness, ps.call_edges),
            counts_edge,
            witnesses,
            config,
        )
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
