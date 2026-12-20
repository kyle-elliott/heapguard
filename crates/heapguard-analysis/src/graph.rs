//! The instance-sensitive call graph: one node per function instance, one edge per call site.

use crate::condition::{ConditionId, ConditionStore};
use crate::contract::{ContractEffect, ContractId, ContractTable};
use crate::identity::{InstanceId, ItemId};
use crate::names::{FrameName, NameId, NameStore};
use crate::witness::WitnessFrame;
use cfglib::DenseId;
use heapguard_models::{
    AbstractPredicate, AbstractSize, AllocationKind, EffectSummary, ExtendedEffects,
    UnresolvedReason,
};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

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
    /// The file, as the compiler names it in diagnostics.
    pub file: String,
    /// The line, from 1.
    pub line: u32,
    /// The column, from 1.
    pub col: u32,
    /// The byte offset of the start in the file.
    pub byte_start: u32,
    /// The byte offset of the end in the file, past the last byte of the span.
    pub byte_end: u32,
}

impl SourceSpan {
    /// The span names no location.
    #[must_use]
    pub fn is_dummy(&self) -> bool {
        self.file.is_empty() && self.line == 0 && self.byte_start == 0 && self.byte_end == 0
    }
}

/// Optional refinement attached to a call edge by the intraprocedural abstract interpreter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefinedCallEffect {
    /// Abstract interpretation proved this call cannot allocate (e.g. `Vec::push` within capacity).
    ProvenAllocationFree {
        /// Why the call cannot allocate.
        reason: Cow<'static, str>,
    },
    /// Abstract interpretation refined the allocation to a definite allocation with known size.
    DefiniteAllocation {
        /// The bytes of the allocation.
        size: AbstractSize,
        /// When the call allocates.
        predicate: AbstractPredicate,
    },
    /// Abstract interpretation refined a conditional allocation (e.g. capacity exhausted after loop).
    ConditionalAllocation {
        /// The bytes of the allocation.
        size: AbstractSize,
        /// When the call allocates.
        predicate: AbstractPredicate,
        /// The facts behind the condition, such as the capacity that the call exceeds.
        detail: Option<String>,
    },
}

/// Target of a call site in the instance-sensitive call graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CallTarget {
    /// One known callee.
    Direct(NodeId),
    /// One of several known callees, such as the entries of a function table.
    Indirect(Vec<NodeId>),
    /// No known callee.
    Unresolved(UnresolvedReason),
    /// A call through the type parameters of a generic function that only an instance resolves:
    /// a condition of the caller.
    Condition(ConditionId),
    /// A `dyn` call that nothing resolves, whose trait method has a contract: the call has the
    /// effect of the contract.
    Contract(ContractId, ContractEffect),
}

impl CallTarget {
    /// Slice of resolved callee [`NodeId`]s (empty for [`Self::Unresolved`],
    /// [`Self::Condition`] and [`Self::Contract`]).
    #[must_use]
    pub fn targets(&self) -> &[NodeId] {
        match self {
            Self::Direct(target) => std::slice::from_ref(target),
            Self::Indirect(targets) => targets.as_slice(),
            Self::Unresolved(_) | Self::Condition(_) | Self::Contract(..) => &[],
        }
    }

    /// The frame that witnesses show for a call of this target named `name`.
    #[must_use]
    pub const fn frame(&self, name: NameId) -> FrameName {
        match *self {
            Self::Unresolved(reason) => FrameName::Unresolved(name, reason),
            Self::Contract(_, effect) => FrameName::Contract(name, effect),
            Self::Direct(_) | Self::Indirect(_) | Self::Condition(_) => FrameName::Fn(name),
        }
    }
}

/// A directed edge from a caller instance to a callee target at a specific MIR location / span.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts of one call site, each set by a different stage of the walk"
)]
pub struct CallEdge {
    /// The identity of the edge.
    pub id: EdgeId,
    /// The function that makes the call.
    pub caller: NodeId,
    /// The function or functions that the call reaches.
    pub callee: CallTarget,
    /// The location of the call.
    pub span: SourceSpan,
    /// The frame of the callee in witnesses: its name, and for a call without a known callee,
    /// why.
    pub callee_name: FrameName,
    /// The call is drop glue.
    pub is_drop: bool,
    /// The call runs only while unwinding.
    pub is_unwind_path: bool,
    /// True if this call site post-dominates function entry along all normal return paths
    /// (used for sound `must`-effect accumulation).
    pub always_executed: bool,
    /// Auxiliary non-heap effects directly triggered at this call site (atomics, locks, panic, FFI, I/O).
    pub extended_effects: ExtendedEffects,
    /// Optional local refinement from collection/value abstract interpretation.
    pub refined_effect: Option<RefinedCallEffect>,
    /// True if the call runs only on the way to a panic or an `Err` return, calls a cold
    /// function, or is in a closure that only such calls reach: its effects are cold
    /// (`hot_effects` leaves them out).
    #[serde(default)]
    pub is_cold: bool,
    /// True if only the unknowns of the call join its caller: it is a companion call (an element
    /// clone, a step of an iterator) of a modeled call at the same site whose allocation stands
    /// for the allocations of the companion, so the witness of the site stays the model's.
    #[serde(default)]
    pub unknowns_only: bool,
    /// True if a callee is a generic function that the call reaches without its type arguments
    /// (a function pointer or a `dyn` call to the function under its own declaration): the
    /// conditions of the callee are over its own type parameters, not the caller's, so they are
    /// unknowns of the call.
    #[serde(default)]
    pub generic_target: bool,
    /// True if the call is a `drop_in_place::<T>` of a type of the type parameters: an instance
    /// settles the condition that it reaches by the drop glue of its type in full, as the walk of
    /// an instance does, not by the destructors that the `Drop` of a value of that type runs.
    #[serde(default)]
    pub drop_glue: bool,
    /// The frames of a summary of another crate between the caller and the callee: the path in
    /// the caller, a function of that crate, to the call that settles one of its conditions.
    #[serde(default)]
    pub summary_frames: Option<Box<[WitnessFrame]>>,
}

/// Local effect fact directly associated with a node (e.g. allocator terminal or stdlib model).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalEffectFact {
    /// How the function allocates.
    pub kind: AllocationKind,
    /// The bytes of one allocation.
    pub size: AbstractSize,
    /// When the function allocates.
    pub predicate: AbstractPredicate,
    /// The location in the function where its witness continues, when it is not the definition
    /// of the function: the call that the summary of another crate recorded.
    pub head_span: Option<SourceSpan>,
    /// The internal frames below the function that witnesses show.
    pub witness_tail: Vec<WitnessFrame>,
}

/// The shortest path to a call whose effects are unknown, of a function whose summary of another
/// crate holds it apart from its allocation ([`FunctionNode::local_fact`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalUnknownFact {
    /// Why the effects of the call are unknown, such as unresolved dynamic dispatch.
    pub condition: AbstractPredicate,
    /// The location in the function where the path continues.
    pub head_span: Option<SourceSpan>,
    /// The frames of the path below the function.
    pub witness_tail: Vec<WitnessFrame>,
    /// The call edges between the function and the unknown call.
    pub call_edges: usize,
    /// True if the path runs only on the way to a panic or an `Err` return, or in a `#[cold]`
    /// function of the workspace.
    pub cold: bool,
}

/// The path of a function itself to a call that has an extended effect that a report witnesses
/// ([`WITNESSED_EFFECTS`](crate::WITNESSED_EFFECTS)): the allocator that a function of a C library
/// allocates from, or the path that a summary of another crate holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalExtendedFact {
    /// The effect, one flag.
    pub effect: ExtendedEffects,
    /// The location in the function where the path continues.
    pub head_span: Option<SourceSpan>,
    /// The frames of the path below the function.
    pub witness_tail: Vec<WitnessFrame>,
    /// The call edges between the function and the call.
    pub call_edges: usize,
    /// True if the path runs only on the way to a panic or an `Err` return, or in a `#[cold]`
    /// function.
    pub cold: bool,
}

/// A node in the instance-sensitive call graph representing one concrete `Instance<'tcx>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts of one function, each set by a different stage of the walk"
)]
pub struct FunctionNode {
    /// The identity of the node.
    pub id: NodeId,
    /// The identity of the instance during the run, which the graph holds once.
    pub instance: InstanceId,
    /// The name of the function in witnesses and diagnostics.
    pub name: NameId,
    /// The function that the node is an instance of, when it is one: its polymorphic body and its
    /// instances share it.
    pub item: Option<ItemId>,
    /// The function belongs to the analyzed crate.
    pub is_local: bool,
    /// The walk read the MIR of the function.
    pub has_body: bool,
    /// A model, a cached summary or an assumption gives the effects; the walk does not enter the
    /// body.
    pub is_model_derived: bool,
    /// True if calls into this function and the calls of its body are cold: a `#[cold]`
    /// function of the workspace, or a cached summary whose allocations are all cold.
    #[serde(default)]
    pub is_cold: bool,
    /// The instance has type or const arguments: an instance of a generic function, or its
    /// polymorphic body.
    #[serde(default)]
    pub is_generic: bool,
    /// Some argument of the instance is a generic parameter: a polymorphic body, whose calls
    /// through the parameters are its conditions, which each instance resolves. Also a node
    /// whose function pointer arguments are its conditions ([`FunctionNode::argument_node`]).
    #[serde(default)]
    pub is_polymorphic: bool,
    /// The node of the function whose calls through the function pointers of its arguments are
    /// conditions ([`ConditionKind::Argument`](crate::ConditionKind::Argument)), which each
    /// caller settles with the functions that it passes: the summary that other crates read.
    /// The node itself, which the report shows, has them as unknowns.
    #[serde(default)]
    pub argument_node: Option<NodeId>,
    /// The effects of the function itself, without its calls.
    pub local_effects: EffectSummary,
    /// Explicit hot-path subset of `local_effects` for cached cross-crate summaries (preserves
    /// mixed hot + cold effects without flattening into `is_cold`).
    #[serde(default)]
    pub local_hot_effects: Option<EffectSummary>,
    /// Call-edge depth recorded in a hydrated cross-crate summary (`Some` iff hydrated from cache,
    /// so downstream callers still increment `call_edges` and classify as transitive).
    #[serde(default)]
    pub cached_call_edges: Option<usize>,
    /// The auxiliary effects of the function itself.
    pub local_extended: ExtendedEffects,
    /// The allocation of the function itself, when it has one.
    pub local_fact: Option<LocalEffectFact>,
    /// The unknown of the function itself when `local_fact` is a known allocation: a summary of
    /// another crate that allocates and is incomplete.
    #[serde(default)]
    pub local_unknown: Option<LocalUnknownFact>,
    /// The trait contracts that the effects of the function itself rest on: those of the summary
    /// of another crate that gives them.
    #[serde(default)]
    pub contracts: Box<[ContractId]>,
    /// The paths of the function itself to the calls of its witnessed extended effects, one per
    /// effect of `local_extended` that has one.
    #[serde(default)]
    pub local_extended_facts: Vec<LocalExtendedFact>,
    /// The location of the definition.
    pub span: SourceSpan,
}

impl FunctionNode {
    /// Auxiliary effects of this node itself combined with its local heap effects.
    #[must_use]
    pub fn base_extended_effects(&self) -> ExtendedEffects {
        self.local_extended | ExtendedEffects::from(self.local_effects.may)
    }

    /// Hot-path local heap effects of this node (none when `is_cold`, else `local_hot_effects`
    /// when hydrated from a summary cache, else `local_effects`).
    #[must_use]
    pub fn local_hot_effects(&self) -> EffectSummary {
        if self.is_cold {
            EffectSummary::bottom()
        } else {
            self.local_hot_effects.unwrap_or(self.local_effects)
        }
    }
}

/// Demand-driven, instance-sensitive call graph.
#[derive(Debug, Clone, Default)]
pub struct CallGraph {
    /// The names of the nodes and of the frames of their witnesses.
    pub names: NameStore,
    /// The conditions that the calls of the graph through type parameters are.
    pub conditions: ConditionStore,
    /// The trait contracts that the calls and the summaries of the graph rest on.
    pub contracts: ContractTable,
    key_to_node: FxHashMap<InstanceId, NodeId>,
    nodes: Vec<FunctionNode>,
    edges: Vec<CallEdge>,
    outgoing: Vec<Vec<EdgeId>>,
    incoming: Vec<Vec<NodeId>>,
}

impl CallGraph {
    /// An empty graph.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty graph whose calls and summaries rest on the contracts of `contracts` first.
    #[must_use]
    pub fn with_contracts(contracts: ContractTable) -> Self {
        Self {
            contracts,
            ..Self::default()
        }
    }

    /// The node of an instance.
    #[must_use]
    pub fn node_of(&self, instance: InstanceId) -> Option<NodeId> {
        self.key_to_node.get(&instance).copied()
    }

    /// One node.
    #[must_use]
    pub fn node(&self, id: NodeId) -> &FunctionNode {
        &self.nodes[id.0 as usize]
    }

    /// One node, to change.
    pub fn node_mut(&mut self, id: NodeId) -> &mut FunctionNode {
        &mut self.nodes[id.0 as usize]
    }

    /// Every node, in the order of their identities.
    #[must_use]
    pub fn nodes(&self) -> &[FunctionNode] {
        &self.nodes
    }

    /// One edge.
    #[must_use]
    pub fn edge(&self, id: EdgeId) -> &CallEdge {
        &self.edges[id.0 as usize]
    }

    /// One edge, to change.
    pub fn edge_mut(&mut self, id: EdgeId) -> &mut CallEdge {
        &mut self.edges[id.0 as usize]
    }

    /// Every edge, in the order of their identities.
    #[must_use]
    pub fn edges(&self) -> &[CallEdge] {
        &self.edges
    }

    /// The calls that one function makes.
    #[must_use]
    pub fn outgoing_edges(&self, id: NodeId) -> &[EdgeId] {
        &self.outgoing[id.0 as usize]
    }

    /// The node of `instance`, which this call adds with `name` and `item` when the graph does
    /// not hold it.
    ///
    /// # Panics
    ///
    /// When the graph holds `u32::MAX` nodes.
    pub fn get_or_insert_node(
        &mut self,
        instance: InstanceId,
        name: NameId,
        item: Option<ItemId>,
        is_local: bool,
    ) -> NodeId {
        if let Some(&id) = self.key_to_node.get(&instance) {
            return id;
        }
        let id = NodeId::from_index(self.nodes.len());
        self.key_to_node.insert(instance, id);
        self.nodes.push(FunctionNode {
            id,
            instance,
            name,
            item,
            is_local,
            has_body: false,
            is_model_derived: false,
            is_cold: false,
            is_generic: false,
            is_polymorphic: false,
            argument_node: None,
            local_effects: EffectSummary::bottom(),
            local_hot_effects: None,
            cached_call_edges: None,
            local_extended: ExtendedEffects::empty(),
            local_fact: None,
            local_unknown: None,
            contracts: Box::default(),
            local_extended_facts: Vec::new(),
            span: SourceSpan::default(),
        });
        self.outgoing.push(Vec::new());
        self.incoming.push(Vec::new());
        id
    }

    /// Adds a call from `from` to `callee` at `span`.
    ///
    /// # Panics
    ///
    /// When the graph holds `u32::MAX` edges.
    pub fn add_edge(
        &mut self,
        from: NodeId,
        callee: CallTarget,
        span: SourceSpan,
        callee_name: FrameName,
        is_drop: bool,
        is_unwind_path: bool,
    ) -> EdgeId {
        let id =
            EdgeId(u32::try_from(self.edges.len()).expect("CallGraph edge index exceeds u32::MAX"));
        for &target in callee.targets() {
            self.incoming[target.0 as usize].push(from);
        }
        self.edges.push(CallEdge {
            id,
            caller: from,
            callee,
            span,
            callee_name,
            is_drop,
            is_unwind_path,
            always_executed: false,
            extended_effects: ExtendedEffects::empty(),
            refined_effect: None,
            is_cold: false,
            unknowns_only: false,
            generic_target: false,
            drop_glue: false,
            summary_frames: None,
        });
        self.outgoing[from.0 as usize].push(id);
        id
    }

    /// Computes Strongly Connected Components in **reverse topological order** (callees before
    /// callers) as a zero-copy `cfglib::SccDecomposition`.
    #[must_use]
    pub fn scc_decomposition(&self) -> cfglib::SccDecomposition<NodeId> {
        cfglib::SccDecomposition::compute(self, cfglib::SccNumbering::LeavesFirst)
    }
}

impl cfglib::GraphView for CallGraph {
    type NodeId = NodeId;

    fn node_bound(&self) -> usize {
        self.nodes.len()
    }

    fn node_ids(&self) -> impl Iterator<Item = Self::NodeId> + '_ {
        (0..self.nodes.len()).map(NodeId::from_index)
    }

    fn successors(&self, node: Self::NodeId) -> impl Iterator<Item = Self::NodeId> + '_ {
        self.outgoing_edges(node)
            .iter()
            .flat_map(move |&edge_id| self.edge(edge_id).callee.targets().iter().copied())
    }

    fn predecessors(&self, node: Self::NodeId) -> impl Iterator<Item = Self::NodeId> + '_ {
        self.incoming[node.0 as usize].iter().copied()
    }
}
