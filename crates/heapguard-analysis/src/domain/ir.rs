//! The compiler-independent body that the interpreter runs: the lowered operations, the
//! blocks of a control-flow graph, and the environment of abstract values.

use super::{AbstractValue, AbstractVec, CowState, Interval};
use crate::graph::{EdgeId, RefinedCallEffect};
use heapguard_models::{AbstractSize, CollectionOp};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

/// Compiler-independent local variable ID (maps 1:1 to `rustc_middle::mir::Local`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LocalId(pub u32);

/// Arithmetic binary operation supported by the interval domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BinArithOp {
    /// Addition.
    Add,
    /// Subtraction.
    Sub,
    /// Multiplication.
    Mul,
}

/// Operand for arithmetic abstract operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LocalOrConst {
    /// The value of a local.
    Local(LocalId),
    /// A constant.
    Const(u64),
}

/// Basic block identifier in `MiniCfg`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
pub struct MiniBlockId(pub u32);

/// One basic block in a lowered compiler-independent CFG.
#[derive(Debug, Clone, Default)]
pub struct MiniBlock {
    /// The identity of the block.
    pub id: MiniBlockId,
    /// The operations of the block, in order.
    pub ops: Vec<MiniOp>,
    /// The blocks that may run next.
    pub successors: Vec<MiniBlockId>,
    /// If this block represents a collapsed counted loop body, its exact/bounded trip count.
    pub loop_trip_count: Option<Interval>,
    /// The block returns from the function.
    pub is_return: bool,
}

/// Compiler-independent CFG for forward dataflow abstract interpretation.
#[derive(Debug, Clone)]
pub struct MiniCfg {
    /// The first block.
    pub entry: MiniBlockId,
    /// Every block, in the order of their identities.
    pub blocks: Vec<MiniBlock>,
    /// The local that holds the return value.
    pub return_local: LocalId,
}

/// Result of running CFG-level abstract interpretation on a function body.
#[derive(Debug, Clone, Default)]
pub struct CfgInterpretOutput {
    /// The refinement of each collection call.
    pub refinements: FxHashMap<EdgeId, RefinedCallEffect>,
    /// The state of the returned buffer, when the function returns one.
    pub return_vec: Option<AbstractVec>,
}

/// Lightweight compiler-independent MIR representation for intraprocedural
/// conditional-allocation abstract interpretation.
#[derive(Debug, Clone, Default)]
pub struct MiniMirBody {
    /// The operations, in order.
    pub ops: Vec<MiniOp>,
}

/// Structured abstract operations lowered from a MIR function body.
#[derive(Debug, Clone)]
pub enum MiniOp {
    /// `dest = value`.
    AssignConstInt {
        /// The assigned local.
        dest: LocalId,
        /// The constant.
        value: u64,
    },
    /// `dest = lhs op rhs`.
    AssignBinOp {
        /// The assigned local.
        dest: LocalId,
        /// The operation.
        op: BinArithOp,
        /// The left operand.
        lhs: LocalOrConst,
        /// The right operand.
        rhs: LocalOrConst,
    },
    /// `dest = src`.
    AssignCopy {
        /// The assigned local.
        dest: LocalId,
        /// The copied local.
        src: LocalId,
    },
    /// `dest = &target` or `dest = &mut target`.
    AssignRef {
        /// The assigned local.
        dest: LocalId,
        /// The referenced local.
        target: LocalId,
    },
    /// `dest = Cow::Borrowed(..)` or `Cow::Owned(..)`.
    AssignCowVariant {
        /// The assigned local.
        dest: LocalId,
        /// The variant.
        state: CowState,
    },
    /// `dest` holds a buffer of a known state, such as the return value of a callee.
    AssignVecState {
        /// The assigned local.
        dest: LocalId,
        /// The state of the buffer.
        state: AbstractVec,
    },
    /// A call of a modeled collection operation.
    CollectionCall {
        /// The call edge.
        edge_id: EdgeId,
        /// The operation.
        op: CollectionOp,
        /// The collection that the call changes.
        receiver: Option<LocalId>,
        /// The local that receives the result.
        dest: Option<LocalId>,
        /// The local of the length or capacity argument.
        arg_int: Option<LocalId>,
        /// The constant length or capacity argument.
        const_arg: Option<u64>,
        /// The size of one element.
        elem_size: AbstractSize,
    },
    /// Counted loop region (`for _ in start..end { body }`) recognized from MIR CFG.
    CountedLoop {
        /// The iterations of the loop.
        trip_count: Interval,
        /// The operations of one iteration.
        body: Vec<MiniOp>,
    },
    /// Branch join (`if cond { then_ops } else { else_ops }`).
    Branch {
        /// The operations of the taken branch.
        then_ops: Vec<MiniOp>,
        /// The operations of the other branch.
        else_ops: Vec<MiniOp>,
    },
    /// Unknown mutation/escape of a local: conservatively invalidates its abstract state.
    InvalidateLocal {
        /// The local whose value is lost.
        local: LocalId,
    },
}

/// Abstract environment mapping locals to abstract values.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AbstractEnv {
    pub(super) values: FxHashMap<LocalId, AbstractValue>,
}

impl AbstractEnv {
    pub(super) fn resolve_target(&self, mut local: LocalId) -> LocalId {
        let mut hops = 0;
        while let Some(AbstractValue::RefTo(inner)) = self.values.get(&local) {
            local = *inner;
            hops += 1;
            if hops > 8 {
                break;
            }
        }
        local
    }

    pub(super) fn resolve_int(
        &self,
        local: Option<LocalId>,
        const_arg: Option<u64>,
    ) -> Option<Interval> {
        if let Some(c) = const_arg {
            return Some(Interval::exact(c));
        }
        let loc = self.resolve_target(local?);
        match self.values.get(&loc) {
            Some(AbstractValue::Int(i)) => Some(*i),
            _ => None,
        }
    }

    pub(super) fn join(&self, other: &Self) -> Self {
        let mut merged = FxHashMap::default();
        for (&k, v1) in &self.values {
            if let Some(v2) = other.values.get(&k) {
                merged.insert(k, v1.join(v2));
            }
        }
        Self { values: merged }
    }

    pub(super) fn widen(&self, next: &Self) -> Self {
        let mut merged = FxHashMap::default();
        for (&k, v1) in &self.values {
            if let Some(v2) = next.values.get(&k) {
                let w = match (v1, v2) {
                    (AbstractValue::Int(a), AbstractValue::Int(b)) => {
                        AbstractValue::Int(a.widen(*b))
                    }
                    (AbstractValue::Vec(a), AbstractValue::Vec(b)) => {
                        AbstractValue::Vec(AbstractVec {
                            len: a.len.widen(b.len),
                            capacity: a.capacity.widen(b.capacity),
                            elem_size: a.elem_size.join(&b.elem_size),
                            relation: a.relation.join(b.relation),
                        })
                    }
                    _ => v1.join(v2),
                };
                merged.insert(k, w);
            }
        }
        Self { values: merged }
    }

    pub(super) fn resolve_loc_or_const(&self, v: LocalOrConst) -> Option<Interval> {
        match v {
            LocalOrConst::Const(c) => Some(Interval::exact(c)),
            LocalOrConst::Local(l) => self.resolve_int(Some(l), None),
        }
    }
}
