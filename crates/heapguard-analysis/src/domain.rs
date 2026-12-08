use crate::graph::{EdgeId, RefinedCallEffect};
use heapguard_models::{AbstractPredicate, AbstractSize, CollectionOp};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

/// Non-negative integer interval `[min, max]` (`max == None` represents `+∞`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Interval {
    pub min: u64,
    pub max: Option<u64>,
}

impl Interval {
    #[must_use]
    pub const fn exact(v: u64) -> Self {
        Self {
            min: v,
            max: Some(v),
        }
    }

    #[must_use]
    pub const fn range(min: u64, max: u64) -> Self {
        Self {
            min,
            max: Some(max),
        }
    }

    #[must_use]
    pub const fn at_least(min: u64) -> Self {
        Self { min, max: None }
    }

    #[must_use]
    pub const fn top() -> Self {
        Self { min: 0, max: None }
    }

    #[must_use]
    pub const fn as_exact(self) -> Option<u64> {
        match self.max {
            Some(max) if self.min == max => Some(self.min),
            _ => None,
        }
    }

    #[must_use]
    pub const fn definitely_zero(self) -> bool {
        matches!(self.max, Some(0)) && self.min == 0
    }

    #[must_use]
    pub const fn definitely_nonzero(self) -> bool {
        self.min > 0
    }

    #[must_use]
    pub const fn definitely_lt(self, other: Self) -> bool {
        match self.max {
            Some(self_max) => self_max < other.min,
            None => false,
        }
    }

    #[must_use]
    pub const fn definitely_le(self, other: Self) -> bool {
        match self.max {
            Some(self_max) => self_max <= other.min,
            None => false,
        }
    }

    #[must_use]
    pub const fn add(self, other: Self) -> Self {
        let min = self.min.saturating_add(other.min);
        let max = match (self.max, other.max) {
            (Some(a), Some(b)) => a.checked_add(b),
            _ => None,
        };
        Self { min, max }
    }

    #[must_use]
    pub const fn add_const(self, c: u64) -> Self {
        self.add(Self::exact(c))
    }

    #[must_use]
    pub const fn sub_const(self, c: u64) -> Self {
        let min = self.min.saturating_sub(c);
        let max = match self.max {
            Some(m) => Some(m.saturating_sub(c)),
            None => None,
        };
        Self { min, max }
    }

    #[must_use]
    pub const fn sub(self, other: Self) -> Self {
        let min = match other.max {
            Some(omax) => self.min.saturating_sub(omax),
            None => 0,
        };
        let max = match self.max {
            Some(smax) => Some(smax.saturating_sub(other.min)),
            None => None,
        };
        Self { min, max }
    }

    #[must_use]
    pub const fn mul(self, other: Self) -> Self {
        let min = self.min.saturating_mul(other.min);
        let max = match (self.max, other.max) {
            (Some(a), Some(b)) => a.checked_mul(b),
            (Some(0), None) | (None, Some(0)) => Some(0),
            _ => None,
        };
        Self { min, max }
    }

    #[must_use]
    pub const fn join(self, other: Self) -> Self {
        let min = if self.min < other.min {
            self.min
        } else {
            other.min
        };
        let max = match (self.max, other.max) {
            (Some(a), Some(b)) => Some(if a > b { a } else { b }),
            _ => None,
        };
        Self { min, max }
    }

    #[must_use]
    pub const fn widen(self, next: Self) -> Self {
        let min = if next.min < self.min { 0 } else { self.min };
        let max = match (self.max, next.max) {
            (Some(a), Some(b)) if b <= a => Some(a),
            _ => None,
        };
        Self { min, max }
    }
}

/// Lightweight relational domain tracking the invariant between `len` and `capacity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LenCapRelation {
    /// Provably `len < capacity` (at least one spare slot exists).
    StrictlyLess,
    /// Provably `len <= capacity`.
    LessOrEqual,
    /// Provably `len == capacity` (buffer is full; next push grows!).
    Equal,
    /// No relational invariant known.
    Unknown,
}

impl LenCapRelation {
    #[must_use]
    pub const fn join(self, other: Self) -> Self {
        use LenCapRelation::{Equal, LessOrEqual, StrictlyLess, Unknown};
        match (self, other) {
            (a, b) if a as u8 == b as u8 => a,
            (StrictlyLess, Equal)
            | (Equal, StrictlyLess)
            | (StrictlyLess, LessOrEqual)
            | (LessOrEqual, StrictlyLess)
            | (Equal, LessOrEqual)
            | (LessOrEqual, Equal) => LessOrEqual,
            _ => Unknown,
        }
    }
}

/// Abstract state of a growable heap collection (`Vec<T>`, `String`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbstractVec {
    pub len: Interval,
    pub capacity: Interval,
    pub elem_size: AbstractSize,
    pub relation: LenCapRelation,
}

/// Outcome of executing an abstract `push` / `reserve` on `AbstractVec`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollectionEffectOutcome {
    /// Provably allocation-free (either ZST or `len < capacity` guaranteed).
    AllocationFree { reason: String },
    /// Provably triggers growth (`len == capacity` and non-ZST).
    CapacityExhausted { size: AbstractSize, detail: String },
    /// May trigger growth depending on runtime capacity.
    Conditional { size: AbstractSize },
}

impl AbstractVec {
    #[must_use]
    pub const fn new(elem_size: AbstractSize) -> Self {
        Self {
            len: Interval::exact(0),
            capacity: Interval::exact(0),
            elem_size,
            relation: LenCapRelation::Equal,
        }
    }

    #[must_use]
    pub fn with_capacity(cap: Interval, elem_size: AbstractSize) -> Self {
        // `Vec::with_capacity(n)` guarantees `capacity >= n` (typically exact `n` for std Global).
        let relation = if cap.definitely_nonzero() {
            LenCapRelation::StrictlyLess
        } else if cap.definitely_zero() {
            LenCapRelation::Equal
        } else {
            LenCapRelation::LessOrEqual
        };
        Self {
            len: Interval::exact(0),
            capacity: Interval::at_least(cap.min),
            elem_size,
            relation,
        }
    }

    #[must_use]
    pub fn with_exact_capacity_hint(cap: u64, elem_size: AbstractSize) -> Self {
        let relation = if cap > 0 {
            LenCapRelation::StrictlyLess
        } else {
            LenCapRelation::Equal
        };
        Self {
            len: Interval::exact(0),
            // Model capacity lower-bound as `cap` and exact hint as `cap` unless allocator over-allocates.
            // Specifically: `min = cap, max = Some(cap)` lets us prove both:
            //   - `0..cap` pushes are strictly `< cap` (allocation-free!)
            //   - push `cap + 1` reaches `len == cap`, flagging conditional capacity-exhausted!
            capacity: Interval::exact(cap),
            elem_size,
            relation,
        }
    }

    #[must_use]
    pub fn is_zst(&self) -> bool {
        self.elem_size == AbstractSize::Zero
    }

    /// Abstract transfer function for `Vec::push(value)`.
    pub fn push(&mut self) -> CollectionEffectOutcome {
        if self.is_zst() {
            self.len = self.len.add_const(1);
            return CollectionEffectOutcome::AllocationFree {
                reason: "zero-sized element type".into(),
            };
        }

        let outcome = if self.len.definitely_lt(self.capacity)
            || self.relation == LenCapRelation::StrictlyLess
        {
            let detail = match (self.len.max, self.capacity.min) {
                (Some(l), c) => format!("len ({l}) < capacity ({c})"),
                _ => "len < capacity".into(),
            };
            CollectionEffectOutcome::AllocationFree { reason: detail }
        } else if self.relation == LenCapRelation::Equal
            || (self.len.as_exact().is_some()
                && self.len.as_exact() == self.capacity.as_exact())
        {
            let detail = match (self.len.as_exact(), self.capacity.as_exact()) {
                (Some(l), Some(c)) => format!("capacity exhausted ({l}/{c})"),
                _ => "len == capacity".into(),
            };
            CollectionEffectOutcome::CapacityExhausted {
                size: self.elem_size.clone(),
                detail,
            }
        } else {
            CollectionEffectOutcome::Conditional {
                size: self.elem_size.clone(),
            }
        };

        // Post-state update: `len' = len + 1`
        self.len = self.len.add_const(1);
        match outcome {
            CollectionEffectOutcome::AllocationFree { .. } => {
                self.relation = if self.len.definitely_lt(self.capacity) {
                    LenCapRelation::StrictlyLess
                } else if self.len.as_exact().is_some()
                    && self.len.as_exact() == self.capacity.as_exact()
                {
                    LenCapRelation::Equal
                } else if self.len.definitely_le(self.capacity) {
                    LenCapRelation::LessOrEqual
                } else {
                    LenCapRelation::Unknown
                };
            }
            CollectionEffectOutcome::CapacityExhausted { .. }
            | CollectionEffectOutcome::Conditional { .. } => {
                // After a growth, capacity is at least `len'`, usually doubled.
                let new_min_cap = self.capacity.min.max(self.len.min);
                self.capacity = Interval::at_least(new_min_cap);
                self.relation = LenCapRelation::LessOrEqual;
            }
        }

        outcome
    }

    /// Abstract transfer function for a loop executing `push` `trip_count` times
    /// (e.g., `for i in 0..128 { v.push(i); }`).
    pub fn push_loop(&mut self, trip_count: Interval) -> CollectionEffectOutcome {
        if self.is_zst() {
            self.len = self.len.add(trip_count);
            return CollectionEffectOutcome::AllocationFree {
                reason: "zero-sized element type".into(),
            };
        }

        if trip_count.definitely_zero() {
            return CollectionEffectOutcome::AllocationFree {
                reason: "0 loop iterations".into(),
            };
        }

        // All iterations stay within capacity iff `len_max + trip_max <= cap_min`!
        let end_len = self.len.add(trip_count);
        if let Some(end_max) = end_len.max {
            if end_max <= self.capacity.min {
                let start_min = self.len.min;
                let cap_min = self.capacity.min;
                self.len = end_len;
                self.relation = if end_max < cap_min {
                    LenCapRelation::StrictlyLess
                } else if self.len.as_exact() == self.capacity.as_exact() {
                    LenCapRelation::Equal
                } else {
                    LenCapRelation::LessOrEqual
                };
                return CollectionEffectOutcome::AllocationFree {
                    reason: format!(
                        "loop pushes ({start_min}..{end_max}) stay within capacity ({cap_min})"
                    ),
                };
            }
        }

        // Otherwise capacity may be exhausted during the loop
        self.len = end_len;
        self.capacity = Interval::at_least(self.capacity.min.max(self.len.min));
        self.relation = LenCapRelation::LessOrEqual;
        CollectionEffectOutcome::Conditional {
            size: self.elem_size.clone(),
        }
    }

    /// Abstract transfer function for `Vec::reserve(additional)`.
    pub fn reserve(&mut self, additional: Interval) -> CollectionEffectOutcome {
        if self.is_zst() || additional.definitely_zero() {
            return CollectionEffectOutcome::AllocationFree {
                reason: "zero additional capacity or ZST".into(),
            };
        }

        let needed = self.len.add(additional);
        if needed.definitely_le(self.capacity) {
            return CollectionEffectOutcome::AllocationFree {
                reason: "len + additional <= capacity".into(),
            };
        }

        let new_min_cap = self.capacity.min.max(needed.min);
        self.capacity = Interval::at_least(new_min_cap);
        self.relation = if additional.definitely_nonzero() {
            LenCapRelation::StrictlyLess
        } else {
            LenCapRelation::LessOrEqual
        };
        CollectionEffectOutcome::Conditional {
            size: self.elem_size.clone(),
        }
    }

    pub fn clear(&mut self) {
        self.len = Interval::exact(0);
        self.relation = if self.capacity.definitely_nonzero() {
            LenCapRelation::StrictlyLess
        } else if self.capacity.definitely_zero() {
            LenCapRelation::Equal
        } else {
            LenCapRelation::LessOrEqual
        };
    }

    pub fn pop(&mut self) {
        self.len = self.len.sub_const(1);
        self.relation = if self.len.definitely_lt(self.capacity) {
            LenCapRelation::StrictlyLess
        } else if self.len.definitely_le(self.capacity) {
            LenCapRelation::LessOrEqual
        } else {
            LenCapRelation::Unknown
        };
    }

    pub fn truncate(&mut self, new_len: Interval) {
        let min = self.len.min.min(new_len.min);
        let max = match (self.len.max, new_len.max) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        self.len = Interval { min, max };
        self.relation = if self.len.definitely_lt(self.capacity) {
            LenCapRelation::StrictlyLess
        } else if self.len.definitely_le(self.capacity) {
            LenCapRelation::LessOrEqual
        } else {
            LenCapRelation::Unknown
        };
    }

    /// Abstract transfer function for pushing `count` items/bytes at once
    /// (e.g., `String::push_str("abc")` with known byte length `count = [3, 3]`).
    pub fn push_bulk(&mut self, count: Interval) -> CollectionEffectOutcome {
        if self.is_zst() || count.definitely_zero() {
            return CollectionEffectOutcome::AllocationFree {
                reason: "zero-length push or ZST".into(),
            };
        }
        let end_len = self.len.add(count);
        if end_len.definitely_le(self.capacity) {
            let cap_min = self.capacity.min;
            let end_max = end_len.max.unwrap_or(end_len.min);
            self.len = end_len;
            self.relation = if self.len.definitely_lt(self.capacity) {
                LenCapRelation::StrictlyLess
            } else if self.len.as_exact().is_some()
                && self.len.as_exact() == self.capacity.as_exact()
            {
                LenCapRelation::Equal
            } else {
                LenCapRelation::LessOrEqual
            };
            return CollectionEffectOutcome::AllocationFree {
                reason: format!("bulk push ({end_max}) stays within capacity ({cap_min})"),
            };
        }

        let detail = match (self.len.as_exact(), count.as_exact(), self.capacity.as_exact()) {
            (Some(l), Some(n), Some(c)) if l + n > c => {
                format!("capacity exhausted ({} > {c})", l + n)
            }
            _ => "capacity exhausted".into(),
        };
        self.len = end_len;
        self.capacity = Interval::at_least(self.capacity.min.max(self.len.min));
        self.relation = LenCapRelation::LessOrEqual;
        CollectionEffectOutcome::CapacityExhausted {
            size: self.elem_size.clone(),
            detail,
        }
    }

    #[must_use]
    pub fn join(&self, other: &Self) -> Self {
        Self {
            len: self.len.join(other.len),
            capacity: self.capacity.join(other.capacity),
            elem_size: self.elem_size.join(&other.elem_size),
            relation: self.relation.join(other.relation),
        }
    }
}

/// Enum discriminant domain for `Cow<'_, B>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CowState {
    Borrowed,
    Owned,
    Unknown,
}

impl CowState {
    #[must_use]
    pub const fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Borrowed, Self::Borrowed) => Self::Borrowed,
            (Self::Owned, Self::Owned) => Self::Owned,
            _ => Self::Unknown,
        }
    }
}

/// Abstract value tracked per MIR local.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AbstractValue {
    Int(Interval),
    Vec(AbstractVec),
    Cow(CowState),
    /// Tracks `&mut local` or `&local` back to the target local so `(&mut v).push(x)` updates `v`!
    RefTo(LocalId),
    #[default]
    Unknown,
}

impl AbstractValue {
    #[must_use]
    pub fn join(&self, other: &Self) -> Self {
        match (self, other) {
            (Self::Int(a), Self::Int(b)) => Self::Int(a.join(*b)),
            (Self::Vec(a), Self::Vec(b)) => Self::Vec(a.join(b)),
            (Self::Cow(a), Self::Cow(b)) => Self::Cow(a.join(*b)),
            (Self::RefTo(a), Self::RefTo(b)) if a == b => Self::RefTo(*a),
            _ => Self::Unknown,
        }
    }
}

/// Compiler-independent local variable ID (maps 1:1 to `rustc_middle::mir::Local`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LocalId(pub u32);

/// Arithmetic binary operation supported by the interval domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BinArithOp {
    Add,
    Sub,
    Mul,
}

/// Operand for arithmetic abstract operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LocalOrConst {
    Local(LocalId),
    Const(u64),
}

/// Basic block identifier in `MiniCfg`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
pub struct MiniBlockId(pub u32);

/// One basic block in a lowered compiler-independent CFG.
#[derive(Debug, Clone, Default)]
pub struct MiniBlock {
    pub id: MiniBlockId,
    pub ops: Vec<MiniOp>,
    pub successors: Vec<MiniBlockId>,
    /// If this block represents a collapsed counted loop body, its exact/bounded trip count.
    pub loop_trip_count: Option<Interval>,
    pub is_return: bool,
}

/// Compiler-independent CFG for forward dataflow abstract interpretation.
#[derive(Debug, Clone)]
pub struct MiniCfg {
    pub entry: MiniBlockId,
    pub blocks: Vec<MiniBlock>,
    pub return_local: LocalId,
}

/// Result of running CFG-level abstract interpretation on a function body.
#[derive(Debug, Clone, Default)]
pub struct CfgInterpretOutput {
    pub refinements: FxHashMap<EdgeId, RefinedCallEffect>,
    pub return_vec: Option<AbstractVec>,
}

/// Lightweight compiler-independent MIR representation for intraprocedural
/// conditional-allocation abstract interpretation.
#[derive(Debug, Clone, Default)]
pub struct MiniMirBody {
    pub ops: Vec<MiniOp>,
}

/// Structured abstract operations lowered from a MIR function body.
#[derive(Debug, Clone)]
pub enum MiniOp {
    AssignConstInt {
        dest: LocalId,
        value: u64,
    },
    AssignBinOp {
        dest: LocalId,
        op: BinArithOp,
        lhs: LocalOrConst,
        rhs: LocalOrConst,
    },
    AssignCopy {
        dest: LocalId,
        src: LocalId,
    },
    AssignRef {
        dest: LocalId,
        target: LocalId,
    },
    AssignCowVariant {
        dest: LocalId,
        state: CowState,
    },
    AssignVecState {
        dest: LocalId,
        state: AbstractVec,
    },
    CollectionCall {
        edge_id: EdgeId,
        op: CollectionOp,
        receiver: Option<LocalId>,
        dest: Option<LocalId>,
        arg_int: Option<LocalId>,
        const_arg: Option<u64>,
        elem_size: AbstractSize,
    },
    /// Counted loop region (`for _ in start..end { body }`) recognized from MIR CFG.
    CountedLoop {
        trip_count: Interval,
        body: Vec<MiniOp>,
    },
    /// Branch join (`if cond { then_ops } else { else_ops }`).
    Branch {
        then_ops: Vec<MiniOp>,
        else_ops: Vec<MiniOp>,
    },
    /// Unknown mutation/escape of a local: conservatively invalidates its abstract state.
    InvalidateLocal {
        local: LocalId,
    },
}

/// Abstract environment mapping locals to abstract values.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AbstractEnv {
    values: FxHashMap<LocalId, AbstractValue>,
}

impl AbstractEnv {
    fn resolve_target(&self, mut local: LocalId) -> LocalId {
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

    fn resolve_int(&self, local: Option<LocalId>, const_arg: Option<u64>) -> Option<Interval> {
        if let Some(c) = const_arg {
            return Some(Interval::exact(c));
        }
        let loc = self.resolve_target(local?);
        match self.values.get(&loc) {
            Some(AbstractValue::Int(i)) => Some(*i),
            _ => None,
        }
    }

    fn join(&self, other: &Self) -> Self {
        let mut merged = FxHashMap::default();
        for (&k, v1) in &self.values {
            if let Some(v2) = other.values.get(&k) {
                merged.insert(k, v1.join(v2));
            }
        }
        Self { values: merged }
    }

    fn widen(&self, next: &Self) -> Self {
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

    fn resolve_loc_or_const(&self, v: LocalOrConst) -> Option<Interval> {
        match v {
            LocalOrConst::Const(c) => Some(Interval::exact(c)),
            LocalOrConst::Local(l) => self.resolve_int(Some(l), None),
        }
    }
}

struct MiniCfgView<'a> {
    cfg: &'a MiniCfg,
    entry_idx: usize,
    succs: Vec<Vec<usize>>,
    preds: Vec<Vec<usize>>,
}

impl<'a> MiniCfgView<'a> {
    fn new(cfg: &'a MiniCfg) -> Option<Self> {
        let mut block_index: FxHashMap<MiniBlockId, usize> = FxHashMap::default();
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
            RefinedCallEffect::DefiniteAllocation { size: s1, predicate: p1 },
            RefinedCallEffect::DefiniteAllocation { size: s2, .. },
        ) => RefinedCallEffect::DefiniteAllocation {
            size: s1.join(s2),
            predicate: p1.clone(),
        },
        // Joining a free path with an allocating path yields ConditionalAllocation!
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

/// Run lightweight intraprocedural abstract interpretation over a lowered `MiniMirBody`,
/// returning per-call-edge allocation refinements.
#[must_use]
pub fn interpret_body(body: &MiniMirBody) -> FxHashMap<EdgeId, RefinedCallEffect> {
    let mut env = AbstractEnv::default();
    let mut refinements = FxHashMap::default();
    exec_ops(&body.ops, &mut env, None, Some(&mut refinements));
    refinements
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
            MiniOp::AssignBinOp {
                dest,
                op,
                lhs,
                rhs,
            } => {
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
            MiniOp::CountedLoop { trip_count, body } => {
                let combined_trips = match enclosing_loop_trips {
                    Some(outer) => {
                        let min = outer.min.saturating_mul(trip_count.min);
                        let max = match (outer.max, trip_count.max) {
                            (Some(a), Some(b)) => a.checked_mul(b),
                            _ => None,
                        };
                        Interval { min, max }
                    }
                    None => *trip_count,
                };
                exec_ops(body, env, Some(combined_trips), refinements.as_deref_mut());
            }
            MiniOp::Branch { then_ops, else_ops } => {
                let mut else_env = env.clone();
                exec_ops(then_ops, env, enclosing_loop_trips, refinements.as_deref_mut());
                exec_ops(else_ops, &mut else_env, enclosing_loop_trips, refinements.as_deref_mut());
                *env = env.join(&else_env);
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
                    *edge_id,
                    *col_op,
                    *receiver,
                    *dest,
                    *arg_int,
                    *const_arg,
                    elem_size,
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

#[allow(clippy::too_many_arguments)]
fn handle_collection_call(
    edge_id: EdgeId,
    op: CollectionOp,
    receiver: Option<LocalId>,
    dest: Option<LocalId>,
    arg_int: Option<LocalId>,
    const_arg: Option<u64>,
    elem_size: &AbstractSize,
    loop_trips: Option<Interval>,
    env: &mut AbstractEnv,
    refinements: Option<&mut FxHashMap<EdgeId, RefinedCallEffect>>,
) {
    match op {
        CollectionOp::VecNew
        | CollectionOp::StringNew
        | CollectionOp::VecDequeNew
        | CollectionOp::HashMapNew => {
            if let Some(d) = dest {
                let es = if op == CollectionOp::StringNew {
                    AbstractSize::Exact(1)
                } else if op == CollectionOp::HashMapNew {
                    AbstractSize::Unknown
                } else {
                    elem_size.clone()
                };
                env.values.insert(d, AbstractValue::Vec(AbstractVec::new(es)));
            }
            if let Some(map) = refinements {
                map.insert(
                    edge_id,
                    RefinedCallEffect::ProvenAllocationFree {
                        reason: "empty collection construction".into(),
                    },
                );
            }
        }
        CollectionOp::VecWithCapacity
        | CollectionOp::StringWithCapacity
        | CollectionOp::VecDequeWithCapacity
        | CollectionOp::HashMapWithCapacity => {
            let cap = env.resolve_int(arg_int, const_arg);
            if let Some(cap_iv) = cap {
                let is_hash = op == CollectionOp::HashMapWithCapacity;
                let es_ref = if op == CollectionOp::StringWithCapacity {
                    &AbstractSize::Exact(1)
                } else if is_hash {
                    &AbstractSize::Unknown
                } else {
                    elem_size
                };
                if let Some(d) = dest {
                    let av = if let Some(exact) = cap_iv.as_exact() {
                        AbstractVec::with_exact_capacity_hint(exact, es_ref.clone())
                    } else {
                        AbstractVec::with_capacity(cap_iv, es_ref.clone())
                    };
                    env.values.insert(d, AbstractValue::Vec(av));
                }
                if let Some(map) = refinements {
                    if cap_iv.definitely_zero() || (!is_hash && *es_ref == AbstractSize::Zero) {
                        map.insert(
                            edge_id,
                            RefinedCallEffect::ProvenAllocationFree {
                                reason: "zero capacity or ZST".into(),
                            },
                        );
                    } else if let Some(exact) = cap_iv.as_exact() {
                        map.insert(
                            edge_id,
                            RefinedCallEffect::DefiniteAllocation {
                                size: if is_hash {
                                    AbstractSize::Unknown
                                } else {
                                    es_ref.mul_const(exact)
                                },
                                predicate: AbstractPredicate::Always,
                            },
                        );
                    }
                }
            }
        }
        CollectionOp::VecPush
        | CollectionOp::StringPush
        | CollectionOp::VecDequePush
        | CollectionOp::HashMapInsert => {
            if let Some(recv) = receiver {
                let root = env.resolve_target(recv);
                if let Some(AbstractValue::Vec(vec_state)) = env.values.get_mut(&root) {
                    let outcome = match loop_trips {
                        Some(trips) => vec_state.push_loop(trips),
                        None => vec_state.push(),
                    };
                    record_outcome(refinements, edge_id, outcome);
                }
            }
        }
        CollectionOp::StringPushStr | CollectionOp::VecExtendFromSlice => {
            if let Some(recv) = receiver {
                let root = env.resolve_target(recv);
                if let Some(byte_len) = env.resolve_int(arg_int, const_arg) {
                    let total_len = match loop_trips {
                        Some(trips) => Interval {
                            min: byte_len.min.saturating_mul(trips.min),
                            max: match (byte_len.max, trips.max) {
                                (Some(a), Some(b)) => a.checked_mul(b),
                                _ => None,
                            },
                        },
                        None => byte_len,
                    };
                    if let Some(AbstractValue::Vec(vec_state)) = env.values.get_mut(&root) {
                        let outcome = vec_state.push_bulk(total_len);
                        record_outcome(refinements, edge_id, outcome);
                    }
                }
            }
        }
        CollectionOp::VecPop => {
            if let Some(recv) = receiver {
                let root = env.resolve_target(recv);
                if let Some(AbstractValue::Vec(vec_state)) = env.values.get_mut(&root) {
                    vec_state.pop();
                }
            }
            if let Some(map) = refinements {
                map.insert(
                    edge_id,
                    RefinedCallEffect::ProvenAllocationFree {
                        reason: "pop does not allocate".into(),
                    },
                );
            }
        }
        CollectionOp::VecTruncate => {
            if let Some(recv) = receiver {
                let root = env.resolve_target(recv);
                let new_len = env.resolve_int(arg_int, const_arg).unwrap_or(Interval::top());
                if let Some(AbstractValue::Vec(vec_state)) = env.values.get_mut(&root) {
                    vec_state.truncate(new_len);
                }
            }
            if let Some(map) = refinements {
                map.insert(
                    edge_id,
                    RefinedCallEffect::ProvenAllocationFree {
                        reason: "truncate does not allocate".into(),
                    },
                );
            }
        }
        CollectionOp::VecReserve | CollectionOp::StringReserve | CollectionOp::HashMapReserve => {
            if let Some(recv) = receiver {
                let root = env.resolve_target(recv);
                let add_iv = env.resolve_int(arg_int, const_arg).unwrap_or(Interval::top());
                if let Some(AbstractValue::Vec(vec_state)) = env.values.get_mut(&root) {
                    let outcome = vec_state.reserve(add_iv);
                    record_outcome(refinements, edge_id, outcome);
                }
            }
        }
        CollectionOp::VecClear | CollectionOp::StringClear => {
            if let Some(recv) = receiver {
                let root = env.resolve_target(recv);
                if let Some(AbstractValue::Vec(vec_state)) = env.values.get_mut(&root) {
                    vec_state.clear();
                }
            }
            if let Some(map) = refinements {
                map.insert(
                    edge_id,
                    RefinedCallEffect::ProvenAllocationFree {
                        reason: "buffer clear does not allocate".into(),
                    },
                );
            }
        }
        CollectionOp::CowToMut | CollectionOp::CowIntoOwned => {
            if let Some(recv) = receiver {
                let root = env.resolve_target(recv);
                if let Some(AbstractValue::Cow(state)) = env.values.get_mut(&root) {
                    match *state {
                        CowState::Owned => {
                            if let Some(map) = refinements {
                                map.insert(
                                    edge_id,
                                    RefinedCallEffect::ProvenAllocationFree {
                                        reason: "Cow is provably Owned".into(),
                                    },
                                );
                            }
                        }
                        CowState::Borrowed => {
                            *state = CowState::Owned;
                            if let Some(map) = refinements {
                                map.insert(
                                    edge_id,
                                    RefinedCallEffect::DefiniteAllocation {
                                        size: elem_size.clone(),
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
            }
        }
        _ => {}
    }
}
