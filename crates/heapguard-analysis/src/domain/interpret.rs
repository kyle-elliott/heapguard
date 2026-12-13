//! The interpreter: a forward dataflow over the control-flow graph that refines the
//! allocation of each collection call.

use super::{
    AbstractEnv, AbstractValue, AbstractVec, BinArithOp, CfgInterpretOutput,
    CollectionEffectOutcome, CowState, Interval, LocalId, MiniBlockId, MiniCfg, MiniOp,
};
use crate::graph::{EdgeId, RefinedCallEffect};
use heapguard_models::{AbstractPredicate, AbstractSize, CollectionOp};
use rustc_hash::{FxBuildHasher, FxHashMap};

struct MiniCfgView<'a> {
    cfg: &'a MiniCfg,
    entry_idx: usize,
    succs: Vec<Vec<usize>>,
    preds: Vec<Vec<usize>>,
}

impl<'a> MiniCfgView<'a> {
    fn new(cfg: &'a MiniCfg) -> Option<Self> {
        let mut block_index: FxHashMap<MiniBlockId, usize> =
            FxHashMap::with_capacity_and_hasher(cfg.blocks.len(), FxBuildHasher);
        for (idx, b) in cfg.blocks.iter().enumerate() {
            block_index.insert(b.id, idx);
        }
        let entry_idx = *block_index.get(&cfg.entry)?;
        let n = cfg.blocks.len();
        let mut succs = vec![Vec::new(); n];
        let mut preds = vec![Vec::new(); n];
        for (idx, b) in cfg.blocks.iter().enumerate() {
            for &succ_id in &b.successors {
                if let Some(&succ_idx) = block_index.get(&succ_id) {
                    succs[idx].push(succ_idx);
                    preds[succ_idx].push(idx);
                }
            }
        }
        Some(Self {
            cfg,
            entry_idx,
            succs,
            preds,
        })
    }
}

impl cfglib::GraphView for MiniCfgView<'_> {
    type NodeId = usize;

    fn node_bound(&self) -> usize {
        self.cfg.blocks.len()
    }

    fn node_ids(&self) -> impl Iterator<Item = usize> + '_ {
        0..self.cfg.blocks.len()
    }

    fn successors(&self, node: usize) -> impl Iterator<Item = usize> + '_ {
        self.succs[node].iter().copied()
    }

    fn predecessors(&self, node: usize) -> impl Iterator<Item = usize> + '_ {
        self.preds[node].iter().copied()
    }
}

impl cfglib::RootedView for MiniCfgView<'_> {
    fn root(&self) -> usize {
        self.entry_idx
    }
}

struct VecAbstractProblem;

impl cfglib::NodeProblem<MiniCfgView<'_>> for VecAbstractProblem {
    /// `None` = unreachable (`Bottom`), `Some(env)` = reachable abstract environment.
    type Fact = Option<AbstractEnv>;

    fn direction(&self) -> cfglib::Direction {
        cfglib::Direction::Forward
    }

    fn bottom(&self, _graph: &MiniCfgView<'_>) -> Self::Fact {
        None
    }

    fn boundary(&self, _graph: &MiniCfgView<'_>) -> Self::Fact {
        Some(AbstractEnv::default())
    }

    fn meet(&self, a: &Self::Fact, b: &Self::Fact) -> Self::Fact {
        match (a, b) {
            (None, other) | (other, None) => other.clone(),
            (Some(x), Some(y)) => Some(x.join(y)),
        }
    }

    fn transfer(&self, graph: &MiniCfgView<'_>, node: usize, input: &Self::Fact) -> Self::Fact {
        let block = &graph.cfg.blocks[node];
        if block.ops.is_empty() {
            return input.clone();
        }
        let mut env = input.clone()?;
        exec_ops(&block.ops, &mut env, block.loop_trip_count, None);
        Some(env)
    }

    fn widen(&self, previous: &Self::Fact, next: &Self::Fact) -> Self::Fact {
        match (previous, next) {
            (Some(p), Some(n)) => Some(p.widen(n)),
            _ => next.clone(),
        }
    }
}

/// Run true CFG-based forward dataflow abstract interpretation over `MiniCfg` using
/// `cfglib`'s Bourdoncle Weak Topological Order (WTO) solver, widening exclusively at
/// true loop heads so nested branch diamonds stay exact.
#[must_use]
pub fn interpret_cfg(cfg: &MiniCfg) -> CfgInterpretOutput {
    let Some(view) = MiniCfgView::new(cfg) else {
        return CfgInterpretOutput::default();
    };

    let solve = cfglib::Solve {
        seeds: cfglib::Seeds::Reachable(view.entry_idx),
        config: cfglib::SolveConfig {
            max_steps: Some(4096),
            order: cfglib::IterationOrder::WeakTopological,
            narrowing_passes: 0,
        },
    };

    let Ok(facts) = cfglib::solve_node_problem(&view, &VecAbstractProblem, solve) else {
        return CfgInterpretOutput::default();
    };

    let mut refinements: FxHashMap<EdgeId, RefinedCallEffect> = FxHashMap::default();
    let mut block_refs: FxHashMap<EdgeId, RefinedCallEffect> = FxHashMap::default();
    let mut return_vec: Option<AbstractVec> = None;

    for (idx, block) in cfg.blocks.iter().enumerate() {
        let Some(mut env) = facts.fact_in(idx).clone() else {
            continue;
        };
        if !block.ops.is_empty() {
            block_refs.clear();
            exec_ops(
                &block.ops,
                &mut env,
                block.loop_trip_count,
                Some(&mut block_refs),
            );

            for (edge_id, new_ref) in block_refs.drain() {
                refinements
                    .entry(edge_id)
                    .and_modify(|existing| {
                        if existing != &new_ref {
                            *existing = join_refinements(existing, &new_ref);
                        }
                    })
                    .or_insert(new_ref);
            }
        }

        if block.is_return {
            let root = env.resolve_target(cfg.return_local);
            if let Some(AbstractValue::Vec(av)) = env.values.get(&root) {
                return_vec = Some(match &return_vec {
                    Some(prev) => prev.join(av),
                    None => av.clone(),
                });
            }
        }
    }

    CfgInterpretOutput {
        refinements,
        return_vec,
    }
}

fn join_refinements(a: &RefinedCallEffect, b: &RefinedCallEffect) -> RefinedCallEffect {
    if a == b {
        return a.clone();
    }
    match (a, b) {
        (
            RefinedCallEffect::ProvenAllocationFree { .. },
            RefinedCallEffect::ProvenAllocationFree { reason },
        ) => RefinedCallEffect::ProvenAllocationFree {
            reason: reason.clone(),
        },
        (
            RefinedCallEffect::DefiniteAllocation {
                size: s1,
                predicate: p1,
            },
            RefinedCallEffect::DefiniteAllocation { size: s2, .. },
        ) => RefinedCallEffect::DefiniteAllocation {
            size: s1.join(s2),
            predicate: p1.clone(),
        },
        (
            RefinedCallEffect::ProvenAllocationFree { .. },
            RefinedCallEffect::DefiniteAllocation { size, predicate },
        )
        | (
            RefinedCallEffect::DefiniteAllocation { size, predicate },
            RefinedCallEffect::ProvenAllocationFree { .. },
        ) => RefinedCallEffect::ConditionalAllocation {
            size: size.clone(),
            predicate: predicate.clone(),
            detail: None,
        },
        (
            RefinedCallEffect::ConditionalAllocation {
                size: s1,
                predicate: p1,
                detail: d1,
            },
            RefinedCallEffect::ConditionalAllocation {
                size: s2,
                detail: d2,
                ..
            },
        ) => RefinedCallEffect::ConditionalAllocation {
            size: s1.join(s2),
            predicate: p1.clone(),
            detail: (d1 == d2).then(|| d1.clone()).flatten(),
        },
        (
            RefinedCallEffect::ConditionalAllocation {
                size,
                predicate,
                detail,
            },
            _,
        )
        | (
            _,
            RefinedCallEffect::ConditionalAllocation {
                size,
                predicate,
                detail,
            },
        ) => RefinedCallEffect::ConditionalAllocation {
            size: size.clone(),
            predicate: predicate.clone(),
            detail: detail.clone(),
        },
    }
}

fn exec_ops(
    ops: &[MiniOp],
    env: &mut AbstractEnv,
    enclosing_loop_trips: Option<Interval>,
    mut refinements: Option<&mut FxHashMap<EdgeId, RefinedCallEffect>>,
) {
    for op in ops {
        match op {
            MiniOp::AssignConstInt { dest, value } => {
                env.values
                    .insert(*dest, AbstractValue::Int(Interval::exact(*value)));
            }
            MiniOp::AssignBinOp { dest, op, lhs, rhs } => {
                if let (Some(l), Some(r)) = (
                    env.resolve_loc_or_const(*lhs),
                    env.resolve_loc_or_const(*rhs),
                ) {
                    let res = match op {
                        BinArithOp::Add => l.add(r),
                        BinArithOp::Sub => l.sub(r),
                        BinArithOp::Mul => l.mul(r),
                    };
                    env.values.insert(*dest, AbstractValue::Int(res));
                } else {
                    env.values.remove(dest);
                }
            }
            MiniOp::AssignVecState { dest, state } => {
                env.values.insert(*dest, AbstractValue::Vec(state.clone()));
            }
            MiniOp::AssignCopy { dest, src } => {
                if let Some(val) = env.values.get(src).cloned() {
                    env.values.insert(*dest, val);
                } else {
                    env.values.remove(dest);
                }
            }
            MiniOp::AssignRef { dest, target } => {
                let root = env.resolve_target(*target);
                env.values.insert(*dest, AbstractValue::RefTo(root));
            }
            MiniOp::AssignCowVariant { dest, state } => {
                env.values.insert(*dest, AbstractValue::Cow(*state));
            }
            MiniOp::InvalidateLocal { local } => {
                let root = env.resolve_target(*local);
                env.values.insert(root, AbstractValue::Unknown);
            }
            MiniOp::CollectionCall {
                edge_id,
                op: col_op,
                receiver,
                dest,
                arg_int,
                const_arg,
                elem_size,
            } => {
                handle_collection_call(
                    &CollectionCall {
                        edge_id: *edge_id,
                        op: *col_op,
                        receiver: *receiver,
                        dest: *dest,
                        arg_int: *arg_int,
                        const_arg: *const_arg,
                        elem_size,
                    },
                    enclosing_loop_trips,
                    env,
                    refinements.as_deref_mut(),
                );
            }
        }
    }
}

fn record_outcome(
    refinements: Option<&mut FxHashMap<EdgeId, RefinedCallEffect>>,
    edge_id: EdgeId,
    outcome: CollectionEffectOutcome,
) {
    let Some(map) = refinements else {
        return;
    };
    let effect = match outcome {
        CollectionEffectOutcome::AllocationFree { reason } => {
            RefinedCallEffect::ProvenAllocationFree { reason }
        }
        CollectionEffectOutcome::CapacityExhausted { size, detail } => {
            RefinedCallEffect::ConditionalAllocation {
                size,
                predicate: AbstractPredicate::CapacityExhausted,
                detail: Some(detail),
            }
        }
        CollectionEffectOutcome::Conditional { size } => RefinedCallEffect::ConditionalAllocation {
            size,
            predicate: AbstractPredicate::CapacityExhausted,
            detail: None,
        },
    };
    map.insert(edge_id, effect);
}

/// The facts of one collection call of a lowered body.
struct CollectionCall<'a> {
    edge_id: EdgeId,
    op: CollectionOp,
    receiver: Option<LocalId>,
    dest: Option<LocalId>,
    arg_int: Option<LocalId>,
    const_arg: Option<u64>,
    elem_size: &'a AbstractSize,
}

/// Records that the call of `edge_id` cannot allocate.
fn prove_free(
    refinements: Option<&mut FxHashMap<EdgeId, RefinedCallEffect>>,
    edge_id: EdgeId,
    reason: &str,
) {
    if let Some(map) = refinements {
        map.insert(
            edge_id,
            RefinedCallEffect::ProvenAllocationFree {
                reason: reason.to_owned(),
            },
        );
    }
}

fn collection_elem_size(op: CollectionOp, elem_size: &AbstractSize) -> AbstractSize {
    if op.is_byte_buffer() {
        AbstractSize::Exact(1)
    } else if op.is_hash_table() {
        AbstractSize::Unknown
    } else {
        elem_size.clone()
    }
}

fn handle_collection_call(
    call: &CollectionCall<'_>,
    loop_trips: Option<Interval>,
    env: &mut AbstractEnv,
    refinements: Option<&mut FxHashMap<EdgeId, RefinedCallEffect>>,
) {
    let &CollectionCall {
        edge_id,
        op,
        receiver,
        dest,
        arg_int,
        const_arg,
        elem_size,
    } = call;
    match op {
        CollectionOp::VecNew
        | CollectionOp::StringNew
        | CollectionOp::VecDequeNew
        | CollectionOp::HashMapNew => {
            if let Some(d) = dest {
                let es = collection_elem_size(op, elem_size);
                env.values
                    .insert(d, AbstractValue::Vec(AbstractVec::new(es)));
            }
            prove_free(refinements, edge_id, "empty collection construction");
        }
        CollectionOp::VecWithCapacity
        | CollectionOp::StringWithCapacity
        | CollectionOp::VecDequeWithCapacity
        | CollectionOp::HashMapWithCapacity => {
            handle_with_capacity(call, env, refinements);
        }
        CollectionOp::VecPushWithinCapacity => {
            if let Some(vec_state) = env.vec_mut(receiver) {
                vec_state.push_within_capacity();
            }
            prove_free(refinements, edge_id, "push_within_capacity does not grow");
        }
        CollectionOp::VecPush
        | CollectionOp::StringPush
        | CollectionOp::VecDequePush
        | CollectionOp::HashMapInsert => {
            if let Some(vec_state) = env.vec_mut(receiver) {
                if refinements.is_some() {
                    let outcome = match loop_trips {
                        Some(trips) => vec_state.push_loop(trips),
                        None => vec_state.push(),
                    };
                    record_outcome(refinements, edge_id, outcome);
                } else {
                    match loop_trips {
                        Some(trips) => vec_state.step_push_loop(trips),
                        None => vec_state.step_push(),
                    }
                }
            }
        }
        CollectionOp::StringPushStr | CollectionOp::VecExtendFromSlice => {
            let byte_len = env
                .resolve_int(arg_int, const_arg)
                .unwrap_or(Interval::top());
            let total_len = match loop_trips {
                Some(trips) => byte_len.mul(trips),
                None => byte_len,
            };
            if let Some(vec_state) = env.vec_mut(receiver) {
                if refinements.is_some() {
                    let outcome = vec_state.push_bulk(total_len);
                    record_outcome(refinements, edge_id, outcome);
                } else {
                    vec_state.step_push_bulk(total_len);
                }
            }
        }
        CollectionOp::VecExtend => {
            if let Some(vec_state) = env.vec_mut(receiver) {
                if refinements.is_some() {
                    let outcome = vec_state.push_bulk(Interval::top());
                    record_outcome(refinements, edge_id, outcome);
                } else {
                    vec_state.step_push_bulk(Interval::top());
                }
            }
        }
        CollectionOp::VecShrink => {
            if let Some(vec_state) = env.vec_mut(receiver) {
                if refinements.is_some() {
                    if let CollectionEffectOutcome::AllocationFree { reason } =
                        vec_state.shrink_to_fit()
                    {
                        prove_free(refinements, edge_id, &reason);
                    }
                } else {
                    vec_state.step_shrink_to_fit();
                }
            }
        }
        CollectionOp::VecPop => {
            if let Some(vec_state) = env.vec_mut(receiver) {
                vec_state.pop();
            }
            prove_free(refinements, edge_id, "pop does not allocate");
        }
        CollectionOp::VecTruncate => {
            let new_len = env
                .resolve_int(arg_int, const_arg)
                .unwrap_or(Interval::top());
            if let Some(vec_state) = env.vec_mut(receiver) {
                vec_state.truncate(new_len);
            }
            prove_free(refinements, edge_id, "truncate does not allocate");
        }
        CollectionOp::VecResize => {
            let new_len = env
                .resolve_int(arg_int, const_arg)
                .unwrap_or(Interval::top());
            if let Some(vec_state) = env.vec_mut(receiver) {
                if refinements.is_some() {
                    let outcome = vec_state.resize(new_len);
                    record_outcome(refinements, edge_id, outcome);
                } else {
                    vec_state.step_resize(new_len);
                }
            }
        }
        CollectionOp::VecReserve | CollectionOp::StringReserve | CollectionOp::HashMapReserve => {
            let add_iv = env
                .resolve_int(arg_int, const_arg)
                .unwrap_or(Interval::top());
            if let Some(vec_state) = env.vec_mut(receiver) {
                if refinements.is_some() {
                    let outcome = vec_state.reserve(add_iv);
                    record_outcome(refinements, edge_id, outcome);
                } else {
                    vec_state.step_reserve(add_iv);
                }
            }
        }
        CollectionOp::VecClear | CollectionOp::StringClear => {
            if let Some(vec_state) = env.vec_mut(receiver) {
                vec_state.clear();
            }
            prove_free(refinements, edge_id, "buffer clear does not allocate");
        }
        CollectionOp::CowToMut | CollectionOp::CowIntoOwned => {
            handle_cow_call(call, env, refinements);
        }
        CollectionOp::VecClone
        | CollectionOp::VecFromElem
        | CollectionOp::ZeroAllocMove
        | CollectionOp::StringClone
        | CollectionOp::StringRepeat
        | CollectionOp::BoxNew
        | CollectionOp::ArcNew
        | CollectionOp::ArcClone
        | CollectionOp::ArcMakeMut
        | CollectionOp::RcNew
        | CollectionOp::RcClone
        | CollectionOp::BTreeNew
        | CollectionOp::BTreeInsert
        | CollectionOp::IoAlloc
        | CollectionOp::IterCollect
        | CollectionOp::Format
        | CollectionOp::ToString
        | CollectionOp::SliceToVec
        | CollectionOp::RawVecGrow
        | CollectionOp::HashTableProbe
        | CollectionOp::OnceInit => {}
    }
}

fn handle_cow_call(
    call: &CollectionCall<'_>,
    env: &mut AbstractEnv,
    refinements: Option<&mut FxHashMap<EdgeId, RefinedCallEffect>>,
) {
    let Some(recv) = call.receiver else {
        return;
    };
    let root = env.resolve_target(recv);
    let Some(AbstractValue::Cow(state)) = env.values.get_mut(&root) else {
        return;
    };
    match *state {
        CowState::Owned => {
            prove_free(refinements, call.edge_id, "Cow is provably Owned");
        }
        CowState::Borrowed => {
            *state = CowState::Owned;
            if *call.elem_size == AbstractSize::Zero {
                prove_free(refinements, call.edge_id, "zero-sized element type");
            } else if let Some(map) = refinements {
                map.insert(
                    call.edge_id,
                    RefinedCallEffect::DefiniteAllocation {
                        size: call.elem_size.clone(),
                        predicate: AbstractPredicate::BorrowedVariant,
                    },
                );
            }
        }
        CowState::Unknown => {
            *state = CowState::Owned;
        }
    }
}

fn handle_with_capacity(
    call: &CollectionCall<'_>,
    env: &mut AbstractEnv,
    refinements: Option<&mut FxHashMap<EdgeId, RefinedCallEffect>>,
) {
    let Some(cap_iv) = env.resolve_int(call.arg_int, call.const_arg) else {
        return;
    };
    let is_hash = call.op.is_hash_table();
    let es = collection_elem_size(call.op, call.elem_size);
    if let Some(d) = call.dest {
        let av = if let Some(exact) = cap_iv.as_exact() {
            AbstractVec::with_exact_capacity_hint(exact, es.clone())
        } else {
            AbstractVec::with_capacity(cap_iv, es.clone())
        };
        env.values.insert(d, AbstractValue::Vec(av));
    }
    if cap_iv.definitely_zero() || (!is_hash && es == AbstractSize::Zero) {
        prove_free(refinements, call.edge_id, "zero capacity or ZST");
    } else if let Some(exact) = cap_iv.as_exact()
        && let Some(map) = refinements
    {
        map.insert(
            call.edge_id,
            RefinedCallEffect::DefiniteAllocation {
                size: if is_hash {
                    AbstractSize::Unknown
                } else {
                    es.mul_const(exact)
                },
                predicate: AbstractPredicate::Always,
            },
        );
    }
}
