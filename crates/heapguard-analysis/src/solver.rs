//! The interprocedural fixed point: function summaries in reverse topological order of the
//! strongly connected components, and the allocation site of each call edge.

use crate::graph::{
    CallEdge, CallGraph, CallTarget, EdgeId, NodeId, RefinedCallEffect, SourceSpan,
};
use crate::witness::{WitnessFrame, WitnessStore};
use heapguard_models::{
    AbstractCount, AbstractPredicate, AbstractSize, AllocationKind, EffectSummary, ExtendedEffects,
    HeapEffects,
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
    /// How many allocations one execution makes.
    pub multiplicity: AbstractCount,
    /// The call chain from the site to the allocation.
    pub witness: crate::graph::WitnessId,
    /// The location of the site.
    pub span: SourceSpan,
    /// The name of the function that the site calls.
    pub target_name: String,
    /// The call edges between the site and the allocation.
    pub call_edges: usize,
    /// The site runs only while unwinding.
    pub is_unwind_path: bool,
    /// The facts behind the condition, such as the capacity that the call exceeds.
    pub detail: Option<String>,
    /// The effects of the site on paths that are not cold: none when the call runs only on the
    /// way to a panic or an `Err` return, or reaches allocations only through such paths.
    pub hot_effects: EffectSummary,
    /// True if the site has effects but no hot ones (`hot_effects` is allocation-free).
    pub cold: bool,
}

/// Per-function interprocedural allocation effect summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionSummary {
    /// The node of the function.
    pub node_id: NodeId,
    /// The instance key of the function.
    pub key: String,
    /// The name of the function in diagnostics.
    pub display_name: String,
    /// The heap effects of the function and its calls.
    pub effects: EffectSummary,
    /// `effects` without those of cold call sites (see `AllocationSite::hot_effects`).
    pub hot_effects: EffectSummary,
    /// Full extended effect profile (heap + atomics, locks, blocking, panics, I/O, FFI).
    pub extended_effects: ExtendedEffects,
    /// Representative primary allocation site (shortest witness) for transitive callers.
    pub primary_site: Option<AllocationSite>,
    /// All allocation sites observed inside this function.
    pub allocations: Vec<AllocationSite>,
    /// A model, a cached summary or an assumption gives the effects.
    pub is_model_derived: bool,
}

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
            max_witness_depth: 16,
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
    /// The reason of each call edge that is proven allocation-free.
    pub edge_proven_free: FxHashMap<EdgeId, String>,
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
    let mut edge_proven_free: FxHashMap<EdgeId, String> = FxHashMap::default();

    // 1. Initialize every node with its local facts (allocator terminals / stdlib models).
    for node in graph.nodes() {
        let mut primary_site = None;
        let mut allocations = Vec::new();
        let node_hot = if node.is_cold {
            EffectSummary::bottom()
        } else {
            node.local_effects
        };
        let node_cold = !node.local_effects.is_allocation_free() && node_hot.is_allocation_free();

        if let Some(fact) = &node.local_fact {
            if !node.local_effects.is_allocation_free() {
                let mut frames = Vec::with_capacity(1 + fact.witness_tail.len());
                frames.push(WitnessFrame::with_span(
                    node.display_name.clone(),
                    node.span.clone(),
                ));
                for tail in &fact.witness_tail {
                    WitnessStore::push_frame_dedup(&mut frames, WitnessFrame::named(tail.clone()));
                }
                let w_id = witnesses.insert(frames, 0);
                let site = AllocationSite {
                    kind: fact.kind,
                    effects: node.local_effects,
                    size: fact.size.clone(),
                    condition: fact.predicate.clone(),
                    multiplicity: AbstractCount::One,
                    witness: w_id,
                    span: node.span.clone(),
                    target_name: node.display_name.clone(),
                    call_edges: 0,
                    is_unwind_path: false,
                    detail: None,
                    hot_effects: node_hot,
                    cold: node_cold,
                };
                primary_site = Some(site.clone());
                allocations.push(site);
            }
        } else if !node.has_body && !node.is_model_derived && node.local_effects.incomplete {
            let frames = vec![WitnessFrame::with_span(
                node.display_name.clone(),
                node.span.clone(),
            )];
            let w_id = witnesses.insert(frames, 0);
            let site = AllocationSite {
                kind: AllocationKind::Unknown,
                effects: node.local_effects,
                size: AbstractSize::Unknown,
                condition: AbstractPredicate::OpaqueExternal,
                multiplicity: AbstractCount::One,
                witness: w_id,
                span: node.span.clone(),
                target_name: node.display_name.clone(),
                call_edges: 0,
                is_unwind_path: false,
                detail: None,
                hot_effects: node_hot,
                cold: node_cold,
            };
            primary_site = Some(site.clone());
            allocations.push(site);
        }

        summaries.insert(
            node.id,
            FunctionSummary {
                node_id: node.id,
                key: node.key.clone(),
                display_name: node.display_name.clone(),
                effects: node.local_effects,
                hot_effects: node_hot,
                extended_effects: node.base_extended_effects(),
                primary_site,
                allocations,
                is_model_derived: node.is_model_derived,
            },
        );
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
                let mut new_hot = if node.is_cold {
                    EffectSummary::bottom()
                } else {
                    node.local_effects
                };
                let mut new_extended = node.base_extended_effects();
                let mut best_site: Option<AllocationSite> =
                    summaries[&node_id].primary_site.clone();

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
                    if let Some(RefinedCallEffect::ProvenAllocationFree { reason }) =
                        &edge.refined_effect
                    {
                        edge_proven_free.insert(edge_id, reason.clone());
                        continue;
                    }

                    let edge_eval = evaluate_edge(
                        edge,
                        node.display_name.as_str(),
                        &summaries,
                        &mut witnesses,
                        config,
                    );

                    if let Some(site) = edge_eval {
                        if edge.always_executed {
                            // Sequential accumulation on guaranteed-executed normal-path edges
                            new_effects = new_effects.seq(site.effects);
                            if !node.is_cold {
                                new_hot = new_hot.seq(site.hot_effects);
                            }
                        } else {
                            // Conditional/branch edge: `may` unions, `must` does NOT accumulate
                            new_effects = new_effects.seq_conditional(site.effects);
                            if !node.is_cold {
                                new_hot = new_hot.seq_conditional(site.hot_effects);
                            }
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

        // Record final allocations vector for each node in this SCC
        for &node_id in scc {
            let node = graph.node(node_id);
            if node.is_model_derived {
                continue;
            }
            let mut sites = Vec::new();
            for &edge_id in graph.outgoing_edges(node_id) {
                if let Some(site) = edge_sites.get(&edge_id) {
                    sites.push(site.clone());
                }
            }
            if let Some(summary) = summaries.get_mut(&node_id) {
                summary.allocations = sites;
            }
        }
    }

    AnalysisResult {
        summaries,
        edge_sites,
        edge_proven_free,
        witnesses,
    }
}

/// The allocation site of a call edge, with its hot effects: none on a cold edge.
fn evaluate_edge(
    edge: &CallEdge,
    caller_name: &str,
    summaries: &FxHashMap<NodeId, FunctionSummary>,
    witnesses: &mut WitnessStore,
    config: &SolverConfig,
) -> Option<AllocationSite> {
    let mut site = evaluate_callee(edge, caller_name, summaries, witnesses, config)?;
    if edge.is_cold {
        site.hot_effects = EffectSummary::bottom();
    }
    site.cold = site.hot_effects.is_allocation_free();
    Some(site)
}

fn evaluate_callee(
    edge: &CallEdge,
    caller_name: &str,
    summaries: &FxHashMap<NodeId, FunctionSummary>,
    witnesses: &mut WitnessStore,
    config: &SolverConfig,
) -> Option<AllocationSite> {
    match &edge.callee {
        CallTarget::Unresolved(reason) => {
            let w_id = witnesses.insert(
                vec![
                    WitnessFrame::with_span(caller_name.to_owned(), edge.span.clone()),
                    WitnessFrame::named(format!("{} ({reason})", edge.callee_display)),
                ],
                1,
            );
            Some(AllocationSite {
                kind: AllocationKind::Unknown,
                effects: EffectSummary::unknown(),
                size: AbstractSize::Unknown,
                condition: reason.to_predicate(),
                multiplicity: AbstractCount::One,
                witness: w_id,
                span: edge.span.clone(),
                target_name: edge.callee_display.clone(),
                call_edges: 1,
                is_unwind_path: edge.is_unwind_path,
                detail: Some(reason.label().to_owned()),
                hot_effects: EffectSummary::unknown(),
                cold: false,
            })
        }
        CallTarget::Direct(callee_id) => {
            evaluate_direct_callee(edge, *callee_id, caller_name, summaries, witnesses, config)
        }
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
                    summaries,
                    witnesses,
                    config,
                ) {
                    site.cold = site.hot_effects.is_allocation_free();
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
    caller_name: &str,
    summaries: &FxHashMap<NodeId, FunctionSummary>,
    witnesses: &mut WitnessStore,
    config: &SolverConfig,
) -> Option<AllocationSite> {
    let callee_sum = summaries.get(&callee_id)?;
    if callee_sum.effects.is_allocation_free() {
        return None;
    }
    let callee_primary = callee_sum.primary_site.as_ref();
    let base_witness = match callee_primary {
        Some(ps) => witnesses.prepend_frame(
            WitnessFrame::with_span(caller_name.to_owned(), edge.span.clone()),
            ps.witness,
            !callee_sum.is_model_derived,
            config.max_witness_depth,
        ),
        None => witnesses.insert(
            vec![
                WitnessFrame::with_span(caller_name.to_owned(), edge.span.clone()),
                WitnessFrame::named(callee_sum.display_name.clone()),
            ],
            usize::from(!callee_sum.is_model_derived),
        ),
    };

    let callee_edges = callee_primary.map_or(0, |p| p.call_edges);
    let total_edges = if callee_sum.is_model_derived {
        0
    } else {
        callee_edges + 1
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

    let is_transitive = !callee_sum.is_model_derived && total_edges >= 1;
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
        multiplicity: callee_primary.map_or(AbstractCount::One, |p| p.multiplicity),
        witness: base_witness,
        span: edge.span.clone(),
        target_name: callee_sum.display_name.clone(),
        call_edges: total_edges,
        is_unwind_path: edge.is_unwind_path,
        detail,
        hot_effects,
        cold: false,
    })
}

/// Sort key returned by [`site_priority`]: lower values represent higher-priority sites.
pub type SitePriority = (bool, bool, u8, usize);

/// Canonical priority ordering for selecting a representative allocation site at a span or
/// function summary: lower tuple wins (allocating/unknown sites before pure deallocations, hot
/// before cold, `AllocationKind::priority_rank`, shorter witness chain).
#[must_use]
pub const fn site_priority(site: &AllocationSite) -> SitePriority {
    (
        matches!(site.kind, AllocationKind::Deallocation),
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
