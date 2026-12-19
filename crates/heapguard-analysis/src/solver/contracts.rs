//! The trait contracts that the effects of each function rest on in the fixed point: those of the
//! `dyn` calls that a contract describes ([`CallTarget::Contract`]) on the paths of the function.

use super::FunctionSummary;
use crate::contract::ContractId;
use crate::graph::{CallEdge, CallGraph, CallTarget, FunctionNode, NodeId};
use rustc_hash::FxHashMap;

/// The contracts of one function in one round of the fixed point.
pub(super) struct RoundContracts {
    /// Some call or some summary of the graph rests on a contract: else no function does, and
    /// the fixed point leaves the contracts out.
    enabled: bool,
    /// The contracts of the function so far, with repeats.
    contracts: Vec<ContractId>,
}

impl RoundContracts {
    /// The contracts of the rounds over `graph`.
    pub(super) fn new(graph: &CallGraph) -> Self {
        let enabled = graph
            .edges()
            .iter()
            .any(|edge| matches!(edge.callee, CallTarget::Contract(..)))
            || graph.nodes().iter().any(|node| !node.contracts.is_empty());
        Self {
            enabled,
            contracts: Vec::new(),
        }
    }

    /// Starts the round of `node` with the contracts of its own effects.
    pub(super) fn start(&mut self, node: &FunctionNode) {
        if self.enabled {
            self.contracts.clear();
            self.contracts.extend_from_slice(&node.contracts);
        }
    }

    /// Adds the contracts that the call `edge` rests on: the contract of the call, or those of
    /// its callees.
    pub(super) fn offer(
        &mut self,
        edge: &CallEdge,
        summaries: &FxHashMap<NodeId, FunctionSummary>,
    ) {
        if !self.enabled {
            return;
        }
        if let CallTarget::Contract(contract, _) = edge.callee {
            self.contracts.push(contract);
        }
        for target in edge.callee.targets() {
            if let Some(callee) = summaries.get(target) {
                self.contracts.extend_from_slice(&callee.contracts);
            }
        }
    }

    /// Gives `summary` the contracts of the round, sorted and each once; true if they changed.
    pub(super) fn finish(&mut self, summary: &mut FunctionSummary) -> bool {
        if !self.enabled {
            return false;
        }
        self.contracts.sort_unstable();
        self.contracts.dedup();
        if *summary.contracts == *self.contracts {
            return false;
        }
        summary.contracts = self.contracts.as_slice().into();
        true
    }
}
