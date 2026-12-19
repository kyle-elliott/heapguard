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
    /// A path reaches the condition, a drop, through a `drop_in_place` of its type
    /// ([`CallEdge::drop_glue`](crate::CallEdge::drop_glue)).
    pub drop_glue: bool,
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
            drop_glue: edge.drop_glue,
        }),
        CallTarget::Unresolved(_) | CallTarget::Contract(..) => {}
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
                    drop_glue: site.drop_glue,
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
            kept.drop_glue |= later.drop_glue;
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
            CallTarget::Condition(_) | CallTarget::Unresolved(_) | CallTarget::Contract(..) => {
                break;
            }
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
/// conditions, as an unknown of the call whose frames are `call_frames`: the frames to the
/// condition, which is unknown as the generic target of an indirect call, and its call edges.
pub(super) fn generic_target_witness(
    graph: &CallGraph,
    summaries: &FxHashMap<NodeId, FunctionSummary>,
    callee: NodeId,
    call_frames: impl IntoIterator<Item = WitnessFrame>,
    witnesses: &mut WitnessStore,
    config: &SolverConfig,
) -> Option<(WitnessId, usize)> {
    let site = summaries.get(&callee)?.first_condition()?;
    let name = graph.conditions.get(site.condition).name;
    let mut frames: Vec<WitnessFrame> = call_frames.into_iter().collect();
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

#[cfg(test)]
mod tests {
    use crate::condition::{Condition, ConditionId, ConditionKind};
    use crate::graph::LocalEffectFact;
    use crate::graph::{CallGraph, CallTarget, EdgeId, NodeId, SourceSpan};
    use crate::identity::{InstanceId, ItemId};
    use crate::names::{CompilerNames, FrameName, NameRenderer};
    use crate::solver::{AnalysisResult, SolverConfig, solve};
    use crate::witness::WitnessFrame;
    use heapguard_models::{
        AbstractPredicate, AbstractSize, AllocationKind, EffectSummary, HeapEffects,
        UnresolvedReason,
    };

    /// The names of graphs whose names are all static.
    struct NoCompilerNames;

    impl CompilerNames for NoCompilerNames {
        fn write_name(&self, _: u32, _: &mut String) {
            unreachable!("the tests name everything with a static text");
        }
    }

    /// A function named `name` with a body, polymorphic when `polymorphic`.
    fn function(graph: &mut CallGraph, name: &'static str, polymorphic: bool) -> NodeId {
        let instance = InstanceId([0, graph.nodes().len() as u64]);
        let name = graph.names.intern_static(name);
        let node = graph.get_or_insert_node(instance, name, None, true);
        let node_mut = graph.node_mut(node);
        node_mut.has_body = true;
        node_mut.is_polymorphic = polymorphic;
        node
    }

    /// The condition named `name`, a trait method or, for a name that starts with `drop`, a drop.
    fn condition(graph: &mut CallGraph, name: &'static str) -> ConditionId {
        let id = InstanceId([1, graph.conditions.all().len() as u64]);
        let is_drop = name.starts_with("drop");
        let name = graph.names.intern_static(name);
        let kind = if is_drop {
            ConditionKind::Drop
        } else {
            ConditionKind::TraitMethod(ItemId([2, u64::from(name.0)]))
        };
        graph.conditions.intern(id, || Condition {
            id,
            kind,
            name,
            trait_method: None,
            on: name,
            expr: None,
        })
    }

    /// A call from `from` to `callee` on `line`, on every path of `from`.
    fn call(graph: &mut CallGraph, from: NodeId, callee: CallTarget, line: u32) -> EdgeId {
        let span = SourceSpan {
            file: "lib.rs".into(),
            line,
            col: 5,
            byte_start: line * 10,
            byte_end: line * 10 + 5,
        };
        let name = graph.names.intern_static("call");
        let edge = graph.add_edge(from, callee, span, FrameName::Fn(name), false, false);
        graph.edge_mut(edge).always_executed = true;
        edge
    }

    /// The frames of `frames` as the report shows them, each with its line.
    fn rendered(graph: &CallGraph, frames: &[WitnessFrame]) -> Vec<(String, Option<u32>)> {
        let names = NameRenderer::new(&graph.names, &NoCompilerNames);
        frames
            .iter()
            .map(|frame| {
                (
                    names.frame(frame.name),
                    frame.span.as_ref().map(|span| span.line),
                )
            })
            .collect()
    }

    /// The frames of the condition `condition` of `node` in `result`.
    fn witness(
        graph: &CallGraph,
        result: &AnalysisResult,
        node: NodeId,
        condition: ConditionId,
    ) -> Vec<(String, Option<u32>)> {
        let site = result.summaries[&node]
            .condition(condition)
            .expect("the function has the condition");
        rendered(graph, &result.condition_witness(graph, node, site))
    }

    /// A polymorphic caller takes the conditions of its calls as its own: those of its callees
    /// one call further along the shortest path, which an indirect call reaches through one of
    /// its callees and a summary extends by its frames. A condition is cold when only cold calls
    /// reach it, and reached on every execution only through calls on every path. The function
    /// has no effect of its own: its conditions are not unknowns.
    #[test]
    fn polymorphic_callers_take_the_conditions_of_their_calls() {
        let mut graph = CallGraph::new();
        let root = function(&mut graph, "root::<T>", true);
        let mid = function(&mut graph, "mid::<T>", true);
        let far = function(&mut graph, "far::<T>", true);
        let leaf = function(&mut graph, "leaf::<T>", true);
        let free = function(&mut graph, "free::<T>", true);
        let other = function(&mut graph, "other::<T>", true);
        let clone = condition(&mut graph, "<T as Clone>::clone");
        let default = condition(&mut graph, "<T as Default>::default");
        let drop = condition(&mut graph, "drop(T)");

        // `root` reaches the clone through `mid` (2 calls) and through `far` and `leaf` (3).
        let to_mid = call(&mut graph, root, CallTarget::Direct(mid), 1);
        let mid_clone = call(&mut graph, mid, CallTarget::Condition(clone), 2);
        let inner = graph.names.intern_static("inner");
        graph.edge_mut(mid_clone).summary_frames =
            Some(vec![WitnessFrame::named(FrameName::Fn(inner))].into_boxed_slice());
        call(&mut graph, root, CallTarget::Direct(far), 3);
        call(&mut graph, far, CallTarget::Direct(leaf), 4);
        call(&mut graph, leaf, CallTarget::Condition(clone), 5);
        // The default only through one of the callees of an indirect call.
        let indirect = call(&mut graph, root, CallTarget::Indirect(vec![free, other]), 6);
        call(&mut graph, other, CallTarget::Condition(default), 7);
        // The drop only on a cold call that does not run on every path.
        let cold_drop = call(&mut graph, root, CallTarget::Condition(drop), 8);
        let cold_edge = graph.edge_mut(cold_drop);
        cold_edge.is_cold = true;
        cold_edge.always_executed = false;

        let result = solve(&graph, &SolverConfig::default());
        let summary = &result.summaries[&root];
        assert!(
            summary.effects.is_alloc_and_realloc_free() && summary.unknown_site.is_none(),
            "conditions are no unknowns: {summary:?}"
        );
        let sites: Vec<_> = summary
            .conditions
            .iter()
            .map(|site| {
                (
                    site.condition,
                    site.via,
                    site.via_node,
                    site.call_edges,
                    site.cold,
                    site.must,
                )
            })
            .collect();
        assert_eq!(
            sites,
            [
                (clone, to_mid, None, 2, false, true),
                (default, indirect, Some(other), 2, false, true),
                (drop, cold_drop, None, 1, true, false),
            ]
        );
        assert_eq!(
            witness(&graph, &result, root, clone),
            [
                ("root::<T>".to_owned(), Some(1)),
                ("mid::<T>".to_owned(), Some(2)),
                ("inner".to_owned(), None),
                ("<T as Clone>::clone".to_owned(), None),
            ]
        );
        assert_eq!(
            witness(&graph, &result, root, default),
            [
                ("root::<T>".to_owned(), Some(6)),
                ("other::<T>".to_owned(), Some(7)),
                ("<T as Default>::default".to_owned(), None),
            ]
        );
        assert!(result.summaries[&free].conditions.is_empty());
    }

    /// The conditions of a callee are over its own type parameters for a caller that is not
    /// polymorphic, or that reaches it without its type arguments (a function pointer to the
    /// generic function): they are an unknown of the call, whose witness leads to the condition.
    #[test]
    fn a_caller_that_does_not_carry_conditions_is_unknown_through_them() {
        for (case, caller_polymorphic, generic_target) in [
            ("monomorphic caller", false, false),
            ("generic target of a polymorphic caller", true, true),
        ] {
            let mut graph = CallGraph::new();
            let caller = function(&mut graph, "caller", caller_polymorphic);
            let generic = function(&mut graph, "callee::<T>", true);
            let clone = condition(&mut graph, "<T as Clone>::clone");
            let to_generic = call(&mut graph, caller, CallTarget::Direct(generic), 1);
            graph.edge_mut(to_generic).generic_target = generic_target;
            call(&mut graph, generic, CallTarget::Condition(clone), 2);

            let result = solve(&graph, &SolverConfig::default());
            let summary = &result.summaries[&caller];
            assert!(summary.conditions.is_empty(), "{case}: {summary:?}");
            assert!(summary.effects.incomplete, "{case}: {summary:?}");
            let unknown = summary.unknown_site.as_ref().expect("an unknown site");
            assert_eq!(
                unknown.condition,
                AbstractPredicate::UnresolvedGenericTarget,
                "{case}"
            );
            assert_eq!(
                rendered(&graph, &result.witnesses.get(unknown.witness).frames),
                [
                    ("caller".to_owned(), Some(1)),
                    ("callee::<T>".to_owned(), Some(2)),
                    (
                        "<T as Clone>::clone (generic target of an indirect call)".to_owned(),
                        None
                    ),
                ],
                "{case}"
            );
            // The call is an unknown diagnostic of the caller.
            assert!(
                result.edge_sites[&to_generic].effects.incomplete,
                "{case}: {:?}",
                result.edge_sites[&to_generic]
            );
        }
    }

    /// A call that does not carry the conditions of a callee that also deallocates (the drop of
    /// a `Box<T>`) is unknown through the conditions: its site leads to the first of them, not to
    /// the deallocation.
    #[test]
    fn a_condition_comes_before_a_deallocation_in_the_site_of_a_call() {
        let mut graph = CallGraph::new();
        let caller = function(&mut graph, "caller", false);
        let owned_drop = function(&mut graph, "owned_drop::<T>", true);
        let dealloc = function(&mut graph, "allocator::deallocate", false);
        let node = graph.node_mut(dealloc);
        node.is_model_derived = true;
        node.local_effects = EffectSummary::definite(HeapEffects::DEALLOCATE);
        node.local_fact = Some(LocalEffectFact {
            kind: AllocationKind::Deallocation,
            size: AbstractSize::Unknown,
            predicate: AbstractPredicate::Always,
            head_span: None,
            witness_tail: Vec::new(),
        });
        let drop = condition(&mut graph, "drop(T)");
        let to_drop = call(&mut graph, caller, CallTarget::Direct(owned_drop), 1);
        call(&mut graph, owned_drop, CallTarget::Condition(drop), 2);
        call(&mut graph, owned_drop, CallTarget::Direct(dealloc), 3);

        let result = solve(&graph, &SolverConfig::default());
        let site = &result.edge_sites[&to_drop];
        assert_eq!(site.kind, AllocationKind::Unknown, "{site:?}");
        assert_eq!(site.condition, AbstractPredicate::UnresolvedGenericTarget);
        assert!(site.effects.may_deallocate(), "{site:?}");
        assert_eq!(
            rendered(&graph, &result.witnesses.get(site.witness).frames),
            [
                ("caller".to_owned(), Some(1)),
                ("owned_drop::<T>".to_owned(), Some(2)),
                (
                    "drop(T) (generic target of an indirect call)".to_owned(),
                    None
                ),
            ]
        );
    }

    /// A function with more conditions than the limit is unknown, and so are its callers, which
    /// take none of its conditions.
    #[test]
    fn more_conditions_than_the_limit_make_the_function_unknown() {
        let mut graph = CallGraph::new();
        let caller = function(&mut graph, "caller::<T>", true);
        let many = function(&mut graph, "many::<T>", true);
        let few = function(&mut graph, "few::<T>", true);
        let clone = condition(&mut graph, "<T as Clone>::clone");
        let default = condition(&mut graph, "<T as Default>::default");
        call(&mut graph, caller, CallTarget::Direct(many), 1);
        call(&mut graph, many, CallTarget::Condition(clone), 2);
        call(&mut graph, many, CallTarget::Condition(default), 3);
        call(&mut graph, few, CallTarget::Condition(clone), 4);

        let config = SolverConfig {
            max_conditions: 1,
            ..SolverConfig::default()
        };
        let result = solve(&graph, &config);
        for node in [many, caller] {
            let summary = &result.summaries[&node];
            assert!(
                summary.conditions.is_empty() && summary.effects.incomplete,
                "{summary:?}"
            );
            assert_eq!(
                summary.unknown_site.as_ref().map(|site| &site.condition),
                Some(&AbstractPredicate::ConditionLimit),
                "{summary:?}"
            );
        }
        // A function within the limit keeps its conditions.
        let summary = &result.summaries[&few];
        assert!(
            !summary.effects.incomplete && summary.unknown_site.is_none(),
            "{summary:?}"
        );
        let conditions: Vec<_> = summary
            .conditions
            .iter()
            .map(|site| site.condition)
            .collect();
        assert_eq!(conditions, [clone]);
    }

    /// A call that settles a condition of a summary of another crate carries the first frames
    /// of the summary's path to it: a witness through the call shows them after the caller, for
    /// an allocation and for an unknown.
    #[test]
    fn the_frames_of_a_summary_follow_its_caller_in_witnesses_through_its_call() {
        for (case, allocates) in [("allocation", true), ("unknown", false)] {
            let mut graph = CallGraph::new();
            let instance = function(&mut graph, "dep::first::<String>", false);
            let inner = graph.names.intern_static("dep::inner::<String>");
            let callee = if allocates {
                let alloc = function(&mut graph, "<String as Clone>::clone", false);
                let tail = graph.names.intern_static("allocator::allocate");
                let node = graph.node_mut(alloc);
                node.is_model_derived = true;
                node.local_effects = EffectSummary::definite(HeapEffects::ALLOCATE);
                node.local_fact = Some(LocalEffectFact {
                    kind: AllocationKind::Direct,
                    size: AbstractSize::Exact(24),
                    predicate: AbstractPredicate::Always,
                    head_span: None,
                    witness_tail: vec![WitnessFrame::named(FrameName::Fn(tail))],
                });
                CallTarget::Direct(alloc)
            } else {
                CallTarget::Unresolved(UnresolvedReason::UninstantiableCondition)
            };
            let settle = call(&mut graph, instance, callee, 1);
            let clone = graph.names.intern_static("<T as Clone>::clone");
            let settle_edge = graph.edge_mut(settle);
            settle_edge.summary_frames =
                Some(vec![WitnessFrame::named(FrameName::Fn(inner))].into_boxed_slice());
            if !allocates {
                settle_edge.callee_name =
                    FrameName::Unresolved(clone, UnresolvedReason::UninstantiableCondition);
            }

            let result = solve(&graph, &SolverConfig::default());
            let site = result.summaries[&instance]
                .primary_site
                .as_ref()
                .expect("a primary site");
            let frames: Vec<String> = rendered(&graph, &result.witnesses.get(site.witness).frames)
                .into_iter()
                .map(|(name, _)| name)
                .collect();
            let expected: &[&str] = if allocates {
                &[
                    "dep::first::<String>",
                    "dep::inner::<String>",
                    "<String as Clone>::clone",
                    "allocator::allocate",
                ]
            } else {
                &[
                    "dep::first::<String>",
                    "dep::inner::<String>",
                    "<T as Clone>::clone (condition that the call cannot instantiate)",
                ]
            };
            assert_eq!(frames, expected, "{case}");
        }
    }

    /// The functions of a cycle share their conditions, each at its own distance, and the
    /// witness of a condition follows the cycle only as far as the condition. A cycle whose
    /// conditions do not settle within the rounds of the fixed point is unknown.
    #[test]
    fn a_cycle_shares_its_conditions_or_is_unknown() {
        let mut graph = CallGraph::new();
        let a = function(&mut graph, "a::<T>", true);
        let b = function(&mut graph, "b::<T>", true);
        let clone = condition(&mut graph, "<T as Clone>::clone");
        let drop = condition(&mut graph, "drop(T)");
        call(&mut graph, a, CallTarget::Direct(b), 1);
        call(&mut graph, b, CallTarget::Direct(a), 2);
        call(&mut graph, a, CallTarget::Condition(clone), 3);
        call(&mut graph, b, CallTarget::Condition(drop), 4);

        let result = solve(&graph, &SolverConfig::default());
        let distances = |node: NodeId| -> Vec<(ConditionId, u32)> {
            result.summaries[&node]
                .conditions
                .iter()
                .map(|site| (site.condition, site.call_edges))
                .collect()
        };
        assert_eq!(distances(a), [(clone, 1), (drop, 2)]);
        assert_eq!(distances(b), [(clone, 2), (drop, 1)]);
        assert_eq!(
            witness(&graph, &result, a, drop),
            [
                ("a::<T>".to_owned(), Some(1)),
                ("b::<T>".to_owned(), Some(4)),
                ("drop(T)".to_owned(), None),
            ]
        );

        let unsettled = solve(
            &graph,
            &SolverConfig {
                max_scc_iterations: 1,
                ..SolverConfig::default()
            },
        );
        for node in [a, b] {
            let summary = &unsettled.summaries[&node];
            assert!(
                summary.conditions.is_empty() && summary.effects.incomplete,
                "{summary:?}"
            );
            assert_eq!(
                summary.unknown_site.as_ref().map(|site| &site.condition),
                Some(&AbstractPredicate::ConditionLimit)
            );
        }
    }
}
