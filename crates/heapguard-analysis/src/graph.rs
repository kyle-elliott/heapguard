use heapguard_models::{
    AbstractPredicate, AbstractSize, AllocationKind, EffectSummary, ExtendedEffects,
    UnresolvedReason,
};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

/// Unique identifier for a monomorphized function instance node in the call graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NodeId(pub u32);

impl cfglib::DenseId for NodeId {
    fn from_index(index: usize) -> Self {
        Self(u32::try_from(index).expect("CallGraph node index exceeds u32::MAX"))
    }

    fn index(self) -> usize {
        self.0 as usize
    }
}

/// Unique identifier for a call edge in the call graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EdgeId(pub u32);

/// Unique identifier for a witness call-chain stored in `WitnessStore`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct WitnessId(pub u32);

/// Compiler-independent source span anchor.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct SourceSpan {
    pub file: String,
    pub line: u32,
    pub col: u32,
    pub byte_start: u32,
    pub byte_end: u32,
}

impl SourceSpan {
    #[must_use]
    pub fn is_dummy(&self) -> bool {
        self.file.is_empty() && self.line == 0 && self.byte_start == 0 && self.byte_end == 0
    }
}

/// Optional refinement attached to a call edge by the intraprocedural abstract interpreter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefinedCallEffect {
    /// Abstract interpretation proved this call cannot allocate (e.g. `Vec::push` within capacity).
    ProvenAllocationFree { reason: String },
    /// Abstract interpretation refined the allocation to a definite allocation with known size.
    DefiniteAllocation {
        size: AbstractSize,
        predicate: AbstractPredicate,
    },
    /// Abstract interpretation refined a conditional allocation (e.g. capacity exhausted after loop).
    ConditionalAllocation {
        size: AbstractSize,
        predicate: AbstractPredicate,
        detail: Option<String>,
    },
}

/// Target of a call site in the instance-sensitive call graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CallTarget {
    Direct(NodeId),
    Indirect(Vec<NodeId>),
    Unresolved(UnresolvedReason),
}

/// A directed edge from a caller instance to a callee target at a specific MIR location / span.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallEdge {
    pub id: EdgeId,
    pub caller: NodeId,
    pub callee: CallTarget,
    pub span: SourceSpan,
    pub callee_display: String,
    pub is_drop: bool,
    pub is_unwind_path: bool,
    /// True if this call site post-dominates function entry along all normal return paths
    /// (used for sound `must`-effect accumulation).
    pub always_executed: bool,
    /// Auxiliary non-heap effects directly triggered at this call site (atomics, locks, panic, FFI, I/O).
    pub extended_effects: ExtendedEffects,
    /// Optional local refinement from collection/value abstract interpretation.
    pub refined_effect: Option<RefinedCallEffect>,
    /// True if the call runs only on the way to a panic or an `Err` return, or calls a cold
    /// function: its effects are cold (`hot_effects` leaves them out).
    #[serde(default)]
    pub is_cold: bool,
}

/// Local effect fact directly associated with a node (e.g. allocator terminal or stdlib model).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalEffectFact {
    pub kind: AllocationKind,
    pub size: AbstractSize,
    pub predicate: AbstractPredicate,
    pub witness_tail: Vec<String>,
}

/// A node in the instance-sensitive call graph representing one concrete `Instance<'tcx>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionNode {
    pub id: NodeId,
    /// Unique monomorphized instance key (e.g. `my_crate::duplicate::<alloc::string::String>`).
    pub key: String,
    /// Human-readable display name for diagnostics and witnesses.
    pub display_name: String,
    /// Uninstantiated def-path for model matching and grouping.
    pub def_path: String,
    /// Compiler-canonical crate-qualified DefPath (invariant across `pub use` re-exports) for caching.
    pub cache_key: String,
    pub is_local: bool,
    pub has_body: bool,
    pub is_model_derived: bool,
    /// True if calls into this function are cold: a `#[cold]` function, or a cached summary whose
    /// allocations are all cold.
    #[serde(default)]
    pub is_cold: bool,
    pub local_effects: EffectSummary,
    pub local_extended: ExtendedEffects,
    pub local_fact: Option<LocalEffectFact>,
    pub span: SourceSpan,
}

/// Demand-driven, instance-sensitive call graph.
#[derive(Debug, Clone, Default)]
pub struct CallGraph {
    key_to_node: FxHashMap<String, NodeId>,
    nodes: Vec<FunctionNode>,
    edges: Vec<CallEdge>,
    outgoing: Vec<Vec<EdgeId>>,
    incoming: Vec<Vec<NodeId>>,
}

impl CallGraph {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get_node_by_key(&self, key: &str) -> Option<NodeId> {
        self.key_to_node.get(key).copied()
    }

    #[must_use]
    pub fn node(&self, id: NodeId) -> &FunctionNode {
        &self.nodes[id.0 as usize]
    }

    pub fn node_mut(&mut self, id: NodeId) -> &mut FunctionNode {
        &mut self.nodes[id.0 as usize]
    }

    #[must_use]
    pub fn nodes(&self) -> &[FunctionNode] {
        &self.nodes
    }

    #[must_use]
    pub fn edge(&self, id: EdgeId) -> &CallEdge {
        &self.edges[id.0 as usize]
    }

    pub fn edge_mut(&mut self, id: EdgeId) -> &mut CallEdge {
        &mut self.edges[id.0 as usize]
    }

    #[must_use]
    pub fn edges(&self) -> &[CallEdge] {
        &self.edges
    }

    #[must_use]
    pub fn outgoing_edges(&self, id: NodeId) -> &[EdgeId] {
        &self.outgoing[id.0 as usize]
    }

    pub fn get_or_insert_node(
        &mut self,
        key: impl Into<String>,
        display_name: impl Into<String>,
        def_path: impl Into<String>,
        is_local: bool,
    ) -> NodeId {
        let key = key.into();
        if let Some(&id) = self.key_to_node.get(&key) {
            return id;
        }
        let id = NodeId(self.nodes.len() as u32);
        self.key_to_node.insert(key.clone(), id);
        self.nodes.push(FunctionNode {
            id,
            key,
            display_name: display_name.into(),
            def_path: def_path.into(),
            cache_key: String::new(),
            is_local,
            has_body: false,
            is_model_derived: false,
            is_cold: false,
            local_effects: EffectSummary::bottom(),
            local_extended: ExtendedEffects::empty(),
            local_fact: None,
            span: SourceSpan::default(),
        });
        self.outgoing.push(Vec::new());
        self.incoming.push(Vec::new());
        id
    }

    pub fn add_edge(
        &mut self,
        caller: NodeId,
        callee: CallTarget,
        span: SourceSpan,
        callee_display: impl Into<String>,
        is_drop: bool,
        is_unwind_path: bool,
    ) -> EdgeId {
        let id = EdgeId(self.edges.len() as u32);
        match &callee {
            CallTarget::Direct(target) => {
                self.incoming[target.0 as usize].push(caller);
            }
            CallTarget::Indirect(targets) => {
                for &target in targets {
                    self.incoming[target.0 as usize].push(caller);
                }
            }
            CallTarget::Unresolved(_) => {}
        }
        self.edges.push(CallEdge {
            id,
            caller,
            callee,
            span,
            callee_display: callee_display.into(),
            is_drop,
            is_unwind_path,
            always_executed: false,
            extended_effects: ExtendedEffects::empty(),
            refined_effect: None,
            is_cold: false,
        });
        self.outgoing[caller.0 as usize].push(id);
        id
    }

    /// Computes Strongly Connected Components in **reverse topological order** (callees before
    /// callers) as a zero-copy `cfglib::SccDecomposition`.
    #[must_use]
    pub fn scc_decomposition(&self) -> cfglib::SccDecomposition<NodeId> {
        cfglib::SccDecomposition::compute(self, cfglib::SccNumbering::LeavesFirst)
    }

    /// Computes Strongly Connected Components in **reverse topological order** (callees before
    /// callers) using `cfglib`'s iterative Pearce/Tarjan SCC decomposition.
    #[must_use]
    pub fn compute_sccs_reverse_topo(&self) -> Vec<Vec<NodeId>> {
        self.scc_decomposition()
            .components()
            .map(|c| c.to_vec())
            .collect()
    }
}

impl cfglib::GraphView for CallGraph {
    type NodeId = NodeId;

    fn node_bound(&self) -> usize {
        self.nodes.len()
    }

    fn node_ids(&self) -> impl Iterator<Item = Self::NodeId> + '_ {
        (0..self.nodes.len()).map(|i| NodeId(i as u32))
    }

    fn successors(&self, node: Self::NodeId) -> impl Iterator<Item = Self::NodeId> + '_ {
        self.outgoing_edges(node)
            .iter()
            .flat_map(move |&edge_id| match &self.edge(edge_id).callee {
                CallTarget::Direct(target) => std::slice::from_ref(target).iter().copied(),
                CallTarget::Indirect(targets) => targets.iter().copied(),
                CallTarget::Unresolved(_) => [].iter().copied(),
            })
    }

    fn predecessors(&self, node: Self::NodeId) -> impl Iterator<Item = Self::NodeId> + '_ {
        self.incoming[node.0 as usize].iter().copied()
    }
}
