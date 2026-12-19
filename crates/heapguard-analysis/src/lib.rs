//! Interprocedural heap-allocation effect analysis engine for HeapGuard.
//!
//! This crate is completely compiler-independent (no `rustc_private`) and contains:
//! - Instance-sensitive call graph & Tarjan SCC decomposition (`graph`)
//! - Shortest-path witness arena (`witness`)
//! - Abstract interpretation domain for conditional allocations (`domain`)
//! - Interprocedural fixed-point solver (`solver`)

mod condition;
mod contract;
mod domain;
mod graph;
mod identity;
mod names;
mod solver;
mod witness;

#[doc(inline)]
pub use condition::{
    ArgExpr, ArgValue, Condition, ConditionExpr, ConditionId, ConditionKind, ConditionStore,
    ConstExpr, FloatWidth, IntWidth, TyExpr, UintWidth, ValueExpr,
};
#[doc(inline)]
pub use contract::{
    Contract, ContractEffect, ContractError, ContractId, ContractTable, UnknownContractEffect,
};
#[doc(inline)]
pub use domain::{
    AbstractEnv, AbstractValue, AbstractVec, BinArithOp, CfgInterpretOutput,
    CollectionEffectOutcome, CowState, DenseCfg, Interval, LenCapRelation, LocalId, LocalOrConst,
    MiniBlock, MiniBlockId, MiniCfg, MiniOp, SpareCapacity, SymKind, capacity_refinement,
    interpret_cfg,
};
#[doc(inline)]
pub use graph::{
    CallEdge, CallGraph, CallTarget, EdgeId, FunctionNode, LocalEffectFact, LocalExtendedFact,
    LocalUnknownFact, NodeId, RefinedCallEffect, SourceSpan, WitnessId,
};
#[doc(inline)]
pub use identity::{InstanceId, ItemId};
#[doc(inline)]
pub use names::{
    CompilerNames, CrateMark, FrameName, NameId, NameRenderer, NameStore, NameText,
    has_crate_marks, write_crate_mark, write_resolved_marks,
};
#[doc(inline)]
pub use solver::{
    AllocationSite, AnalysisResult, ConditionSite, DEFAULT_MAX_CONDITIONS, ExtendedSite,
    FunctionSummary, SitePriority, SolverConfig, UnknownSite, WITNESSED_EFFECTS, site_priority,
    solve,
};
#[doc(inline)]
pub use witness::{Witness, WitnessFrame, WitnessStore};

#[cfg(test)]
mod tests {
    use super::*;
    use heapguard_models::{
        AbstractPredicate, AbstractSize, AllocationKind, CollectionOp, EffectSummary, HeapEffects,
        UnresolvedReason,
    };

    /// The names of graphs whose names are all static.
    struct NoCompilerNames;

    impl CompilerNames for NoCompilerNames {
        fn write_name(&self, _: u32, _: &mut String) {
            unreachable!("the tests name every node with a static text");
        }
    }

    /// A node named `name`, with an instance of its own.
    fn add_node(graph: &mut CallGraph, name: &'static str, is_local: bool) -> NodeId {
        let instance = InstanceId([0, graph.nodes().len() as u64]);
        let name = graph.names.intern_static(name);
        graph.get_or_insert_node(instance, name, None, is_local)
    }

    /// A frame named `name`.
    fn frame(graph: &mut CallGraph, name: &'static str) -> WitnessFrame {
        WitnessFrame::named(FrameName::Fn(graph.names.intern_static(name)))
    }

    /// A call from `from` to `callee` at `span` that witnesses name `name`.
    fn add_edge(
        graph: &mut CallGraph,
        from: NodeId,
        callee: CallTarget,
        span: SourceSpan,
        name: &'static str,
    ) -> EdgeId {
        let name = FrameName::Fn(graph.names.intern_static(name));
        graph.add_edge(from, callee, span, name, false, false)
    }

    #[test]
    fn interprocedural_transitive_witness_and_depth() {
        let mut graph = CallGraph::new();

        // decode_instruction -> decode_operands -> Vec<Operand>::push (model)
        let decode_instr = add_node(&mut graph, "decode_instruction", true);
        let decode_ops = add_node(&mut graph, "decode_operands", true);
        let vec_push = add_node(&mut graph, "Vec<Operand>::push", false);

        graph.node_mut(decode_instr).has_body = true;
        graph.node_mut(decode_ops).has_body = true;
        let witness_tail = vec![
            frame(&mut graph, "RawVec::grow_one"),
            frame(&mut graph, "allocator::allocate"),
        ];
        {
            let push_node = graph.node_mut(vec_push);
            push_node.is_model_derived = true;
            push_node.local_effects =
                EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE);
            push_node.local_fact = Some(LocalEffectFact {
                kind: AllocationKind::Conditional,
                size: AbstractSize::Symbolic("sizeof(Operand)".into()),
                predicate: AbstractPredicate::CapacityExhausted,
                head_span: None,
                witness_tail,
            });
        }

        let e_top = add_edge(
            &mut graph,
            decode_instr,
            CallTarget::Direct(decode_ops),
            SourceSpan {
                file: "decoder.rs".into(),
                line: 12,
                col: 15,
                byte_start: 100,
                byte_end: 120,
            },
            "decode_operands",
        );
        add_edge(
            &mut graph,
            decode_ops,
            CallTarget::Direct(vec_push),
            SourceSpan {
                file: "decoder.rs".into(),
                line: 28,
                col: 9,
                byte_start: 200,
                byte_end: 220,
            },
            "Vec<Operand>::push",
        );

        let result = solve(&graph, &SolverConfig::default());
        let site = result
            .edge_sites
            .get(&e_top)
            .expect("should detect transitive allocation");
        assert_eq!(site.kind, AllocationKind::Transitive);
        assert!(site.effects.may_allocate());

        let witness = result.witnesses.get(site.witness);
        let renderer = NameRenderer::new(&graph.names, &NoCompilerNames);
        let names: Vec<String> = witness
            .frames
            .iter()
            .map(|f| renderer.frame(f.name))
            .collect();
        assert_eq!(
            names,
            vec![
                "decode_instruction",
                "decode_operands",
                "Vec<Operand>::push",
                "RawVec::grow_one",
                "allocator::allocate"
            ]
        );
    }

    #[test]
    fn recursive_scc_terminates_and_propagates() {
        let mut graph = CallGraph::new();
        let a = add_node(&mut graph, "a", true);
        let b = add_node(&mut graph, "b", true);
        let alloc = add_node(&mut graph, "Box::<u64>::new", false);

        graph.node_mut(a).has_body = true;
        graph.node_mut(b).has_body = true;
        let allocate = frame(&mut graph, "allocator::allocate");
        {
            let n = graph.node_mut(alloc);
            n.is_model_derived = true;
            n.local_effects = EffectSummary::definite(HeapEffects::ALLOCATE);
            n.local_fact = Some(LocalEffectFact {
                kind: AllocationKind::Direct,
                size: AbstractSize::Exact(8),
                predicate: AbstractPredicate::Always,
                head_span: None,
                witness_tail: vec![allocate],
            });
        }

        // Cycle: a -> b -> a, and b -> Box::new
        add_edge(
            &mut graph,
            a,
            CallTarget::Direct(b),
            SourceSpan::default(),
            "b",
        );
        add_edge(
            &mut graph,
            b,
            CallTarget::Direct(a),
            SourceSpan::default(),
            "a",
        );
        add_edge(
            &mut graph,
            b,
            CallTarget::Direct(alloc),
            SourceSpan::default(),
            "Box::<u64>::new",
        );

        let result = solve(&graph, &SolverConfig::default());
        assert!(result.summaries[&a].effects.may_allocate());
        assert!(result.summaries[&b].effects.may_allocate());
    }

    #[test]
    fn abstract_interpretation_proves_bounded_vec_loop_allocation_free() {
        // Models:
        //   let mut v = Vec::with_capacity(128);
        //   for i in 0..128 {
        //       v.push(i);        // MUST be proven Allocation-free!
        //   }
        //   v.push(128);          // MUST be flagged Conditional (capacity exhausted 128/128)!
        let e_with_cap = EdgeId(0);
        let e_loop_push = EdgeId(1);
        let e_overflow_push = EdgeId(2);

        let cfg = MiniCfg {
            entry: MiniBlockId(0),
            return_local: LocalId(0),
            blocks: vec![
                MiniBlock {
                    id: MiniBlockId(0),
                    ops: vec![
                        MiniOp::CollectionCall {
                            edge_id: e_with_cap,
                            op: CollectionOp::VecWithCapacity,
                            receiver: None,
                            dest: Some(LocalId(1)),
                            arg_int: None,
                            const_arg: Some(128),
                            elem_size: AbstractSize::Exact(8),
                        },
                        MiniOp::AssignRef {
                            dest: LocalId(2),
                            target: LocalId(1),
                        },
                    ],
                    successors: vec![MiniBlockId(1)],
                    loop_trip_count: None,
                    is_return: false,
                },
                MiniBlock {
                    id: MiniBlockId(1),
                    ops: vec![MiniOp::CollectionCall {
                        edge_id: e_loop_push,
                        op: CollectionOp::VecPush,
                        receiver: Some(LocalId(2)),
                        dest: None,
                        arg_int: None,
                        const_arg: None,
                        elem_size: AbstractSize::Exact(8),
                    }],
                    successors: vec![MiniBlockId(2)],
                    loop_trip_count: Some(Interval::exact(128)),
                    is_return: false,
                },
                MiniBlock {
                    id: MiniBlockId(2),
                    ops: vec![MiniOp::CollectionCall {
                        edge_id: e_overflow_push,
                        op: CollectionOp::VecPush,
                        receiver: Some(LocalId(2)),
                        dest: None,
                        arg_int: None,
                        const_arg: None,
                        elem_size: AbstractSize::Exact(8),
                    }],
                    successors: Vec::new(),
                    loop_trip_count: None,
                    is_return: true,
                },
            ],
        };

        let refinements = interpret_cfg(&cfg).refinements;

        // 1. Initial Vec::with_capacity(128) => definite 1024-byte allocation
        assert_eq!(
            refinements.get(&e_with_cap),
            Some(&RefinedCallEffect::DefiniteAllocation {
                size: AbstractSize::Exact(1024),
                predicate: AbstractPredicate::Always,
            })
        );

        // 2. Push inside 0..128 loop => PROVEN ALLOCATION-FREE!
        assert!(matches!(
            refinements.get(&e_loop_push),
            Some(RefinedCallEffect::ProvenAllocationFree { .. })
        ));

        // 3. Push 129th element => Conditional allocation · capacity exhausted (128/128)!
        assert!(matches!(
            refinements.get(&e_overflow_push),
            Some(RefinedCallEffect::ConditionalAllocation {
                predicate: AbstractPredicate::CapacityExhausted,
                detail: Some(d),
                ..
            }) if d.contains("128/128")
        ));
    }

    #[test]
    fn dynamic_dispatch_is_marked_unknown() {
        let mut graph = CallGraph::new();
        let caller = add_node(&mut graph, "run", true);
        graph.node_mut(caller).has_body = true;

        let edge = add_edge(
            &mut graph,
            caller,
            CallTarget::Unresolved(UnresolvedReason::DynamicDispatch),
            SourceSpan::default(),
            "dyn Processor::process",
        );

        let result = solve(&graph, &SolverConfig::default());
        assert!(result.summaries[&caller].effects.incomplete);
        let site = result.edge_sites.get(&edge).unwrap();
        assert_eq!(site.kind, AllocationKind::Unknown);
        assert_eq!(site.condition, AbstractPredicate::UnresolvedDynamicDispatch);
    }

    #[test]
    fn abstract_vec_and_solver_split_brain_invariants() {
        // 1. Bounded non-exact push_loop must not claim LenCapRelation::Equal.
        let mut v = AbstractVec::with_capacity(Interval::exact(10), AbstractSize::Exact(4));
        let outcome = v.push_loop(Interval::range(1, 10));
        assert!(matches!(
            outcome,
            CollectionEffectOutcome::AllocationFree { .. }
        ));
        assert_eq!(v.relation, LenCapRelation::LessOrEqual);

        // 2. ZST push_bulk still advances len, and unbounded push_bulk reports Conditional.
        let mut zst = AbstractVec::new(AbstractSize::Zero);
        assert!(matches!(
            zst.push_bulk(Interval::exact(3), None),
            CollectionEffectOutcome::AllocationFree { .. }
        ));
        assert_eq!(zst.len, Interval::exact(3));

        let mut v_top = AbstractVec::with_capacity(Interval::exact(4), AbstractSize::Exact(8));
        assert!(matches!(
            v_top.push_bulk(Interval::top(), None),
            CollectionEffectOutcome::Conditional { .. }
        ));

        // 3. Solver reclassifies Indirect Direct+Free join to Conditional and honors node.is_cold.
        let mut graph = CallGraph::new();
        let caller = add_node(&mut graph, "caller", true);
        let hot_caller = add_node(&mut graph, "hot_caller", true);
        let cold_callee = add_node(&mut graph, "cold_callee", true);
        let free_fn = add_node(&mut graph, "free_fn", true);
        let alloc_fn = add_node(&mut graph, "Box::<u64>::new", false);
        graph.node_mut(caller).has_body = true;
        graph.node_mut(hot_caller).has_body = true;
        graph.node_mut(cold_callee).has_body = true;
        graph.node_mut(cold_callee).is_cold = true;
        graph.node_mut(free_fn).has_body = true;
        let allocate = frame(&mut graph, "allocator::allocate");
        {
            let n = graph.node_mut(alloc_fn);
            n.is_model_derived = true;
            n.local_effects = EffectSummary::definite(HeapEffects::ALLOCATE);
            n.local_fact = Some(LocalEffectFact {
                kind: AllocationKind::Direct,
                size: AbstractSize::Exact(8),
                predicate: AbstractPredicate::Always,
                head_span: None,
                witness_tail: vec![allocate],
            });
        }
        let indirect_edge = add_edge(
            &mut graph,
            caller,
            CallTarget::Indirect(vec![free_fn, alloc_fn]),
            SourceSpan::default(),
            "fn_ptr",
        );
        add_edge(
            &mut graph,
            cold_callee,
            CallTarget::Direct(alloc_fn),
            SourceSpan::default(),
            "Box::<u64>::new",
        );
        let call_to_cold = add_edge(
            &mut graph,
            hot_caller,
            CallTarget::Direct(cold_callee),
            SourceSpan::default(),
            "cold_callee",
        );

        let result = solve(&graph, &SolverConfig::default());
        assert_eq!(
            result.edge_sites[&indirect_edge].kind,
            AllocationKind::Conditional,
            "Indirect join of Direct and allocation-free target must be Conditional"
        );
        assert!(
            result.summaries[&cold_callee]
                .hot_effects
                .is_allocation_free(),
            "A #[cold] function has no hot allocation effects"
        );
        assert!(
            result.edge_sites[&call_to_cold].cold,
            "A call to a #[cold] function is marked cold via callee hot_effects"
        );
        assert!(
            result.summaries[&hot_caller]
                .hot_effects
                .is_allocation_free(),
            "A caller whose only allocation is inside a #[cold] callee is hot-allocation-free"
        );

        // 4. A hot pure Deallocation must never beat a cold Unknown as a function's primary_site,
        //    and RecursionLimit maps to a descriptive predicate label.
        let mut g2 = CallGraph::new();
        let outer = add_node(&mut g2, "outer", true);
        let inner = add_node(&mut g2, "inner", true);
        let dealloc = add_node(&mut g2, "dealloc", false);
        g2.node_mut(outer).has_body = true;
        g2.node_mut(inner).has_body = true;
        let deallocate = frame(&mut g2, "allocator::deallocate");
        {
            let d = g2.node_mut(dealloc);
            d.is_model_derived = true;
            d.local_effects = EffectSummary::definite(HeapEffects::DEALLOCATE);
            d.local_fact = Some(LocalEffectFact {
                kind: AllocationKind::Deallocation,
                size: AbstractSize::Unknown,
                predicate: AbstractPredicate::Always,
                head_span: None,
                witness_tail: vec![deallocate],
            });
        }
        // Hot deallocation + cold unknown inside `inner`.
        add_edge(
            &mut g2,
            inner,
            CallTarget::Direct(dealloc),
            SourceSpan::default(),
            "dealloc",
        );
        let cold_unk = add_edge(
            &mut g2,
            inner,
            CallTarget::Unresolved(UnresolvedReason::RecursionLimit),
            SourceSpan::default(),
            "deep_call",
        );
        g2.edge_mut(cold_unk).is_cold = true;
        let outer_edge = add_edge(
            &mut g2,
            outer,
            CallTarget::Direct(inner),
            SourceSpan::default(),
            "inner",
        );
        let res2 = solve(&g2, &SolverConfig::default());
        let outer_site = &res2.edge_sites[&outer_edge];
        assert_eq!(outer_site.kind, AllocationKind::Unknown);
        assert_eq!(
            outer_site.condition,
            AbstractPredicate::RecursionLimit,
            "primary_site must carry the Unknown predicate, not the hot Deallocation's Always"
        );
        assert_eq!(
            outer_site.condition.short_label(),
            "polymorphic recursion limit reached"
        );
    }
}
