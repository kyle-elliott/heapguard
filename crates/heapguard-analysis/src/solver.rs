//! The interprocedural fixed point: function summaries in reverse topological order of the
//! strongly connected components, and the allocation site of each call edge.

use crate::graph::{
    CallEdge, CallGraph, CallTarget, EdgeId, FunctionNode, IncompleteReason, NodeId,
    RefinedCallEffect, SourceSpan,
};
use crate::names::{FrameName, NameId};
use crate::witness::{WitnessFrame, WitnessStore};
use heapguard_models::{
    AbstractPredicate, AbstractSize, AllocationKind, EffectSummary, ExtendedEffects, HeapEffects,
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
    /// way to a panic or an `Err` return or in a `#[cold]` function, or reaches allocations only
    /// through such paths.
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
type UnknownPriority = (bool, bool, usize);

impl UnknownSite {
    /// The order of an unknown site with `cold`, `condition` and `call_edges`: hot before cold,
    /// then a drop of a type parameter after every other unknown, then fewer call edges.
    const fn priority_of(
        cold: bool,
        condition: &AbstractPredicate,
        call_edges: usize,
    ) -> UnknownPriority {
        (cold, condition.is_type_parameter_drop(), call_edges)
    }

    const fn priority(&self) -> UnknownPriority {
        Self::priority_of(self.cold, &self.condition, self.call_edges)
    }

    /// True if an unknown site of `priority` comes before `best`, if any.
    fn comes_before(priority: UnknownPriority, best: Option<&Self>) -> bool {
        best.is_none_or(|best| priority < best.priority())
    }
}

/// The condition of an unknown that the summary of another crate holds below a known
/// allocation: the cache keeps only the primary witness, so the report of that crate names the
/// unknown call.
const CACHED_UNKNOWN: &str = "unknown in the summary of another crate";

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
    /// Why `effects` are incomplete; `None` when they are complete.
    #[serde(default)]
    pub incomplete_reason: Option<IncompleteReason>,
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
}

impl Default for SolverConfig {
    fn default() -> Self {
        Self {
            include_unwind_paths: false,
            include_drops: true,
            max_witness_depth: DEFAULT_MAX_WITNESS_DEPTH,
            max_scc_iterations: 64,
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
                let mut unresolved = local_unknowns_unresolved(node);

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

                    let edge_eval = evaluate_edge(
                        edge,
                        node.name,
                        node.is_cold,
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
                            unresolved = unresolved
                                || edge_unknowns_unresolved(edge, node.is_polymorphic, &summaries);
                            unknown_through_edge(
                                edge,
                                &site,
                                node.name,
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

                let cur = summaries.get_mut(&node_id).unwrap();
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
                let new_reason = incomplete_reason(new_effects.incomplete, unresolved);
                if cur.incomplete_reason != new_reason {
                    cur.incomplete_reason = new_reason;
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

            if !changed || iter >= config.max_scc_iterations {
                break;
            }
        }
    }

    AnalysisResult {
        summaries,
        edge_sites,
        hot_unknown_sites,
        witnesses,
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
    let unknown_site = node.local_effects.incomplete.then(|| {
        local_unknown_site(
            node.name,
            &node.span,
            primary_site.as_ref(),
            !node_hot.incomplete,
            witnesses,
        )
    });

    FunctionSummary {
        node_id: node.id,
        effects: node.local_effects,
        hot_effects: node_hot,
        extended_effects: node.base_extended_effects(),
        primary_site,
        unknown_site,
        incomplete_reason: incomplete_reason(
            node.local_effects.incomplete,
            local_unknowns_unresolved(node),
        ),
        is_model_derived: node.is_model_derived,
        is_cached_summary: node.cached_call_edges.is_some(),
    }
}

/// The reason of incomplete effects: unresolved when some unknown stays unknown in every
/// instance, else the type parameters of the polymorphic body.
const fn incomplete_reason(incomplete: bool, unresolved: bool) -> Option<IncompleteReason> {
    match (incomplete, unresolved) {
        (false, _) => None,
        (true, true) => Some(IncompleteReason::Unresolved),
        (true, false) => Some(IncompleteReason::TypeParameter),
    }
}

/// True if the function's own effects hold an unknown that its instances do not resolve: all
/// but the cached summary of a polymorphic body whose unknowns are its type parameters.
fn local_unknowns_unresolved(node: &FunctionNode) -> bool {
    node.local_effects.incomplete
        && !(node.is_polymorphic
            && node.local_incomplete_reason == Some(IncompleteReason::TypeParameter))
}

/// True if the incomplete call `edge` of a caller holds an unknown that the caller's instances do
/// not resolve. Only a polymorphic caller resolves anything: a call through its type parameters,
/// or a polymorphic callee whose unknowns are its type parameters (the caller's instances call
/// the callee's instances).
fn edge_unknowns_unresolved(
    edge: &CallEdge,
    polymorphic_caller: bool,
    summaries: &FxHashMap<NodeId, FunctionSummary>,
) -> bool {
    match edge.callee {
        CallTarget::Unresolved(reason) => !(polymorphic_caller && reason.is_type_parameter()),
        CallTarget::Direct(_) | CallTarget::Indirect(_) => {
            edge.callee.targets().iter().any(|target| {
                summaries
                    .get(target)
                    .is_some_and(|callee| match callee.incomplete_reason {
                        Some(IncompleteReason::Unresolved) => true,
                        Some(IncompleteReason::TypeParameter) => !polymorphic_caller,
                        None => false,
                    })
            })
        }
    }
}

/// The unknown site of a function's own unknown effects: its primary site when that is unknown,
/// else the frame of the function (a summary of another crate that also allocates), cold when
/// `cold`.
fn local_unknown_site(
    name: NameId,
    span: &SourceSpan,
    primary_site: Option<&AllocationSite>,
    cold: bool,
    witnesses: &mut WitnessStore,
) -> UnknownSite {
    if let Some(site) = primary_site.filter(|site| site.kind == AllocationKind::Unknown) {
        return UnknownSite {
            witness: site.witness,
            condition: site.condition.clone(),
            call_edges: site.call_edges,
            cold: site.cold,
        };
    }
    let witness = witnesses.insert(
        vec![WitnessFrame::with_span(FrameName::Fn(name), span.clone())],
        0,
    );
    UnknownSite {
        witness,
        condition: AbstractPredicate::Custom(CACHED_UNKNOWN.to_owned()),
        call_edges: 0,
        cold,
    }
}

/// The unknown site of a caller through `edge`, whose site `site` is incomplete, when it comes
/// before `best`.
fn unknown_through_edge(
    edge: &CallEdge,
    site: &AllocationSite,
    caller_name: NameId,
    summaries: &FxHashMap<NodeId, FunctionSummary>,
    witnesses: &mut WitnessStore,
    config: &SolverConfig,
    best: Option<&UnknownSite>,
) -> Option<UnknownSite> {
    if let CallTarget::Unresolved(_) = edge.callee {
        // The unknown is the callee of the edge.
        let call_edges = 1;
        let priority = UnknownSite::priority_of(site.cold, &site.condition, call_edges);
        return UnknownSite::comes_before(priority, best).then(|| UnknownSite {
            witness: site.witness,
            condition: site.condition.clone(),
            call_edges,
            cold: site.cold,
        });
    }
    let (callee, unknown) = edge
        .callee
        .targets()
        .iter()
        .filter_map(|target| {
            let callee = summaries.get(target)?;
            Some((callee, callee.unknown_site.as_ref()?))
        })
        .min_by_key(|(_, unknown)| unknown.priority())?;
    // A site without unknown effects on its hot paths has no hot unknown.
    let cold = !site.hot_effects.incomplete || unknown.cold;
    let call_edges = unknown.call_edges + 1;
    if !UnknownSite::comes_before(
        UnknownSite::priority_of(cold, &unknown.condition, call_edges),
        best,
    ) {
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
        witnesses.prepend_frame(
            WitnessFrame::with_span(FrameName::Fn(caller_name), edge.span.clone()),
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
/// effects: none on a cold edge or in a cold caller.
fn evaluate_edge(
    edge: &CallEdge,
    caller_name: NameId,
    caller_cold: bool,
    graph: &CallGraph,
    summaries: &FxHashMap<NodeId, FunctionSummary>,
    witnesses: &mut WitnessStore,
    config: &SolverConfig,
) -> Option<AllocationSite> {
    let mut site = evaluate_callee(edge, caller_name, graph, summaries, witnesses, config)?;
    if edge.is_cold || caller_cold {
        site.hot_effects = EffectSummary::bottom();
    }
    site.cold = is_cold_site(site.effects, site.hot_effects);
    Some(site)
}

fn evaluate_callee(
    edge: &CallEdge,
    caller_name: NameId,
    graph: &CallGraph,
    summaries: &FxHashMap<NodeId, FunctionSummary>,
    witnesses: &mut WitnessStore,
    config: &SolverConfig,
) -> Option<AllocationSite> {
    match &edge.callee {
        CallTarget::Unresolved(reason) => {
            let target = edge.callee_name.name();
            let w_id = witnesses.insert(
                vec![
                    WitnessFrame::with_span(FrameName::Fn(caller_name), edge.span.clone()),
                    WitnessFrame::named(FrameName::Unresolved(target, *reason)),
                ],
                1,
            );
            Some(AllocationSite {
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
            })
        }
        CallTarget::Direct(callee_id) => evaluate_direct_callee(
            edge,
            *callee_id,
            caller_name,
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

fn evaluate_direct_callee(
    edge: &CallEdge,
    callee_id: NodeId,
    caller_name: NameId,
    graph: &CallGraph,
    summaries: &FxHashMap<NodeId, FunctionSummary>,
    witnesses: &mut WitnessStore,
    config: &SolverConfig,
) -> Option<AllocationSite> {
    let callee_sum = summaries.get(&callee_id)?;
    if callee_sum.effects.is_allocation_free() {
        return None;
    }
    let target = graph.node(callee_id).name;
    let counts_edge = !callee_sum.is_model_derived || callee_sum.is_cached_summary;
    let callee_primary = callee_sum.primary_site.as_ref();
    let caller_frame = WitnessFrame::with_span(FrameName::Fn(caller_name), edge.span.clone());
    // The primary witness of a callee in the caller's cycle may run through this call again: the
    // witness from the call on is the call's, without the cycle.
    let cycle_free = callee_primary.and_then(|ps| {
        witnesses.starting_with(&caller_frame, ps.witness, config.max_witness_depth)
    });
    let (base_witness, total_edges) = if let Some(witness) = cycle_free {
        (witness, witnesses.get(witness).call_edges)
    } else if let Some(ps) = callee_primary {
        let witness = witnesses.prepend_frame(
            caller_frame,
            ps.witness,
            counts_edge,
            config.max_witness_depth,
        );
        (witness, if counts_edge { ps.call_edges + 1 } else { 0 })
    } else {
        let witness = witnesses.insert(
            vec![caller_frame, WitnessFrame::named(FrameName::Fn(target))],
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
pub type SitePriority = (bool, bool, bool, u8, bool, usize);

/// Canonical priority ordering for selecting a representative allocation site at a span or
/// function summary: lower tuple wins (allocations before unknown sites, both before pure
/// deallocations, then hot before cold, `AllocationKind::priority_rank`, a drop of a type
/// parameter after every other unknown, shorter witness chain). So the primary site of a function
/// that may allocate is an allocation, as the sites of its callers classify the function.
#[must_use]
pub const fn site_priority(site: &AllocationSite) -> SitePriority {
    (
        matches!(site.kind, AllocationKind::Deallocation),
        matches!(site.kind, AllocationKind::Unknown),
        site.cold,
        site.kind.priority_rank(),
        site.condition.is_type_parameter_drop(),
        site.call_edges,
    )
}

fn pick_better_site(current: Option<AllocationSite>, candidate: AllocationSite) -> AllocationSite {
    match current {
        Some(existing) if site_priority(&existing) <= site_priority(&candidate) => existing,
        _ => candidate,
    }
}
