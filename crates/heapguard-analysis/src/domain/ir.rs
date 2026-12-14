//! The compiler-independent body that the interpreter runs: the lowered operations, the
//! blocks of a control-flow graph, and the environment of abstract values.

use super::{AbstractValue, AbstractVec, CowState, Interval, SymFact, SymKind};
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
        /// The local of the count argument ([`CollectionOp::count_arg`]).
        arg_int: Option<LocalId>,
        /// The constant of the count argument: the byte length of a string literal for a bulk
        /// push.
        const_arg: Option<u64>,
        /// The size of one element: the one that the operation fixes
        /// ([`CollectionOp::fixed_elem_size`]), else the one of the element type.
        elem_size: AbstractSize,
    },
    /// Unknown mutation/escape of a local: conservatively invalidates its abstract state.
    InvalidateLocal {
        /// The local whose value is lost.
        local: LocalId,
    },
    /// `local` gets a value that no other operation models: its previous value is gone.
    Forget {
        /// The assigned local.
        local: LocalId,
    },
    /// A definition of `local` that derives from no other count. Every fact that names the
    /// previous count of `local` is lost; with `fresh`, `local` names its new count (its value,
    /// or the length of its collection).
    SymDef {
        /// The assigned local.
        local: LocalId,
        /// The value or length of `local` cannot change until its next definition.
        fresh: bool,
    },
    /// A definition of `dest` that counts what `src` counts (see [`SymKind`]). Every fact that
    /// names the previous count of `dest` is lost.
    SymDerive {
        /// The assigned local.
        dest: LocalId,
        /// The local it derives from.
        src: LocalId,
        /// How `dest` counts relative to `src`.
        kind: SymKind,
    },
    /// The entry into a loop that draws from the iterator `iter`: a buffer whose spare
    /// capacity is at least the count that bounds `iter` covers every item of the loop.
    LoopEntry {
        /// The iterator local.
        iter: LocalId,
    },
    /// The iterator `iter` has just yielded an item (the `Some` arm of its `next`).
    IterYielded {
        /// The iterator local.
        iter: LocalId,
    },
    /// The drop of `local` through the drop edge `edge_id`.
    Drop {
        /// The drop edge.
        edge_id: EdgeId,
        /// The dropped local.
        local: LocalId,
    },
}

/// Abstract environment mapping locals to abstract values.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AbstractEnv {
    pub(super) values: FxHashMap<LocalId, AbstractValue>,
    /// The symbolic count of each local that has one.
    pub(super) syms: FxHashMap<LocalId, SymFact>,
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

    pub(super) fn vec_mut(&mut self, recv: Option<LocalId>) -> Option<&mut AbstractVec> {
        let root = self.resolve_target(recv?);
        match self.values.get_mut(&root) {
            Some(AbstractValue::Vec(vec_state)) => Some(vec_state),
            _ => None,
        }
    }

    fn combine(
        &self,
        other: &Self,
        f: impl Fn(&AbstractValue, &AbstractValue) -> AbstractValue,
    ) -> Self {
        let mut merged = FxHashMap::default();
        for (&k, v1) in &self.values {
            if let Some(v2) = other.values.get(&k) {
                merged.insert(k, f(v1, v2));
            }
        }
        let syms = self
            .syms
            .iter()
            .filter(|&(k, fact)| other.syms.get(k) == Some(fact))
            .map(|(&k, &fact)| (k, fact))
            .collect();
        Self {
            values: merged,
            syms,
        }
    }

    /// The count of `local` when its value or length equals a symbolic count.
    pub(super) fn sym_count(&self, local: Option<LocalId>) -> Option<LocalId> {
        match self.syms.get(&local?) {
            Some(SymFact::Equal(count)) => Some(*count),
            _ => None,
        }
    }

    /// The count that bounds the items of the iterator `local`.
    pub(super) fn iter_bound(&self, local: LocalId) -> Option<LocalId> {
        match self.syms.get(&local) {
            Some(SymFact::AtMost(count)) => Some(*count),
            _ => None,
        }
    }

    /// Forgets every fact that names the count of `local`: `local` is defined again.
    pub(super) fn kill_symbol(&mut self, local: LocalId) {
        self.syms.retain(|_, fact| fact.count() != local);
        for value in self.values.values_mut() {
            if let AbstractValue::Vec(vec_state) = value {
                vec_state.kill_symbol(local);
            }
        }
    }

    /// A definition of `dest` that derives from `src` (or from nothing).
    pub(super) fn define_symbol(&mut self, dest: LocalId, fact: Option<SymFact>) {
        self.kill_symbol(dest);
        match fact {
            Some(fact) => {
                self.syms.insert(dest, fact);
            }
            None => {
                self.syms.remove(&dest);
            }
        }
    }

    /// The fact of a local that derives from `src` by `kind`, when it does not name `dest`.
    pub(super) fn derived_fact(
        &self,
        dest: LocalId,
        src: LocalId,
        kind: SymKind,
    ) -> Option<SymFact> {
        self.syms
            .get(&src)
            .map(|fact| fact.derive(kind))
            .filter(|fact| fact.count() != dest)
    }

    pub(super) fn join(&self, other: &Self) -> Self {
        self.combine(other, AbstractValue::join)
    }

    pub(super) fn widen(&self, next: &Self) -> Self {
        self.combine(next, AbstractValue::widen)
    }

    pub(super) fn resolve_loc_or_const(&self, v: LocalOrConst) -> Option<Interval> {
        match v {
            LocalOrConst::Const(c) => Some(Interval::exact(c)),
            LocalOrConst::Local(l) => self.resolve_int(Some(l), None),
        }
    }
}
