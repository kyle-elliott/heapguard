//! Interprocedural heap-allocation effect analysis engine for HeapGuard.
//!
//! This crate is completely compiler-independent (no `rustc_private`) and contains:
//! - Instance-sensitive call graph & Tarjan SCC decomposition (`graph`)
//! - Shortest-path witness arena (`witness`)
//! - Abstract interpretation domain for conditional allocations (`domain`)
//! - Interprocedural fixed-point solver (`solver`)

mod domain;
mod graph;
mod solver;
mod witness;

#[doc(inline)]
pub use domain::{
    AbstractEnv, AbstractValue, AbstractVec, BinArithOp, CfgInterpretOutput,
    CollectionEffectOutcome, CowState, Interval, LenCapRelation, LocalId, LocalOrConst, MiniBlock,
    MiniBlockId, MiniCfg, MiniMirBody, MiniOp, interpret_body, interpret_cfg,
};
#[doc(inline)]
pub use graph::{
    CallEdge, CallGraph, CallTarget, EdgeId, FunctionNode, LocalEffectFact, NodeId,
    RefinedCallEffect, SourceSpan, WitnessId,
};
#[doc(inline)]
pub use solver::{AllocationSite, AnalysisResult, FunctionSummary, SolverConfig, solve};
#[doc(inline)]
pub use witness::{Witness, WitnessFrame, WitnessStore};

#[cfg(test)]
mod tests {
    use super::*;
    use heapguard_models::{
        AbstractPredicate, AbstractSize, AllocationKind, CollectionOp, EffectSummary, HeapEffects,
        UnresolvedReason,
    };

    #[test]
    fn interprocedural_transitive_witness_and_depth() {
        let mut graph = CallGraph::new();

        // decode_instruction -> decode_operands -> Vec<Operand>::push (model)
        let decode_instr = graph.get_or_insert_node(
            "crate::decode_instruction",
            "decode_instruction",
            "decode_instruction",
            true,
        );
        let decode_ops = graph.get_or_insert_node(
            "crate::decode_operands",
            "decode_operands",
            "decode_operands",
            true,
        );
        let vec_push = graph.get_or_insert_node(
            "alloc::vec::Vec::<Operand>::push",
            "Vec<Operand>::push",
            "alloc::vec::Vec::push",
            false,
        );

        graph.node_mut(decode_instr).has_body = true;
        graph.node_mut(decode_ops).has_body = true;
        {
            let push_node = graph.node_mut(vec_push);
            push_node.is_model_derived = true;
            push_node.local_effects =
                EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE);
            push_node.local_fact = Some(LocalEffectFact {
                kind: AllocationKind::Conditional,
                size: AbstractSize::Symbolic("sizeof(Operand)".into()),
                predicate: AbstractPredicate::CapacityExhausted,
                witness_tail: vec!["RawVec::grow_one".into(), "allocator::allocate".into()],
            });
        }

        let e_top = graph.add_edge(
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
            false,
            false,
        );
        graph.add_edge(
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
            false,
            false,
        );

        let result = solve(&graph, &SolverConfig::default());
        let site = result
            .edge_sites
            .get(&e_top)
            .expect("should detect transitive allocation");
        assert_eq!(site.kind, AllocationKind::Transitive);
        assert!(site.effects.may_allocate());

        let witness = result.witnesses.get(site.witness);
        let names: Vec<&str> = witness
            .frames
            .iter()
            .map(|f| f.function_name.as_str())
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
        let a = graph.get_or_insert_node("crate::a", "a", "a", true);
        let b = graph.get_or_insert_node("crate::b", "b", "b", true);
        let alloc = graph.get_or_insert_node(
            "alloc::boxed::Box::<u64>::new",
            "Box::<u64>::new",
            "alloc::boxed::Box::new",
            false,
        );

        graph.node_mut(a).has_body = true;
        graph.node_mut(b).has_body = true;
        {
            let n = graph.node_mut(alloc);
            n.is_model_derived = true;
            n.local_effects = EffectSummary::definite(HeapEffects::ALLOCATE);
            n.local_fact = Some(LocalEffectFact {
                kind: AllocationKind::Direct,
                size: AbstractSize::Exact(8),
                predicate: AbstractPredicate::Always,
                witness_tail: vec!["allocator::allocate".into()],
            });
        }

        // Cycle: a -> b -> a, and b -> Box::new
        graph.add_edge(
            a,
            CallTarget::Direct(b),
            SourceSpan::default(),
            "b",
            false,
            false,
        );
        graph.add_edge(
            b,
            CallTarget::Direct(a),
            SourceSpan::default(),
            "a",
            false,
            false,
        );
        graph.add_edge(
            b,
            CallTarget::Direct(alloc),
            SourceSpan::default(),
            "Box::<u64>::new",
            false,
            false,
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

        let body = MiniMirBody {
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
                MiniOp::CountedLoop {
                    trip_count: Interval::exact(128),
                    body: vec![MiniOp::CollectionCall {
                        edge_id: e_loop_push,
                        op: CollectionOp::VecPush,
                        receiver: Some(LocalId(2)),
                        dest: None,
                        arg_int: None,
                        const_arg: None,
                        elem_size: AbstractSize::Exact(8),
                    }],
                },
                MiniOp::CollectionCall {
                    edge_id: e_overflow_push,
                    op: CollectionOp::VecPush,
                    receiver: Some(LocalId(2)),
                    dest: None,
                    arg_int: None,
                    const_arg: None,
                    elem_size: AbstractSize::Exact(8),
                },
            ],
        };

        let refinements = interpret_body(&body);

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
        let caller = graph.get_or_insert_node("crate::run", "run", "run", true);
        graph.node_mut(caller).has_body = true;

        let edge = graph.add_edge(
            caller,
            CallTarget::Unresolved(UnresolvedReason::DynamicDispatch),
            SourceSpan::default(),
            "dyn Processor::process",
            false,
            false,
        );

        let result = solve(&graph, &SolverConfig::default());
        assert!(result.summaries[&caller].effects.incomplete);
        let site = result.edge_sites.get(&edge).unwrap();
        assert_eq!(site.kind, AllocationKind::Unknown);
        assert_eq!(site.condition, AbstractPredicate::UnresolvedDynamicDispatch);
    }
}
