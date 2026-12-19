//! The trait contracts of the run in the analysis of a crate: the contract of a trait method by
//! its canonical path or that of its trait ([`crate::rules`]); the `dyn` calls that nothing
//! resolves, which take the effect of the contract of their method in place of an unknown; and
//! the impls of contracted methods that the analysis checks against their contract once the
//! graph is solved.

use super::resolve::Resolved;
use super::{CrateAnalysis, MirExtractor};
use crate::identity::CanonicalPrinter;
use crate::rules::{CalleeNames, RuleBuckets, RuleCallee, RulePath};
use heapguard_analysis::{CallTarget, ContractEffect, ContractId, NameId, NameRenderer, NodeId};
use heapguard_models::ExtendedEffects;
use heapguard_report::{Contract, ContractViolation, FunctionEffects, RuleFlag, RuleMatches};
use rustc_hash::FxHashMap;
use rustc_hir::def_id::{DefId, LocalDefId};
use rustc_middle::ty::{Instance, InstanceKind, TyCtxt};

/// The trait contracts of the run, matched against the trait methods that the walk meets.
#[derive(Debug, Default)]
pub(super) struct Contracts {
    /// Each contract with its path and its matches, in the order of the run: its index is its
    /// [`ContractId`].
    rules: Vec<ContractRule>,
    /// The contracts by the name of the method or the trait that each ends in.
    by_name: RuleBuckets,
    /// The contract of each trait method that the walk looked up, or none.
    of_method: FxHashMap<DefId, Option<ContractId>>,
}

/// One contract.
#[derive(Debug)]
struct ContractRule {
    /// The contract as the run states it.
    contract: Contract,
    /// The trait method or the trait that it names.
    path: RulePath,
    /// The `dyn` calls that took the contract and the impls that the analysis checked against it.
    matches: u32,
}

/// An impl of a trait method with a contract that the analysis checked and that breaks the
/// contract.
#[derive(Debug)]
pub struct ContractBreach {
    /// The node of the impl method.
    pub node: NodeId,
    /// The definition of the impl method, when the analyzed crate defines it.
    pub local: Option<LocalDefId>,
    /// The violation, as the report and the summaries record it.
    pub violation: ContractViolation,
}

impl Contracts {
    /// The contracts `contracts` of the run, without a match yet.
    pub(super) fn new(contracts: &[Contract]) -> Self {
        let mut out = Self::default();
        for (index, contract) in contracts.iter().enumerate() {
            let path = RulePath::parse(&contract.method);
            out.by_name.insert(path.name(), index);
            out.rules.push(ContractRule {
                contract: contract.clone(),
                path,
                matches: 0,
            });
        }
        out
    }

    /// The contract of the trait method `method`, which `printer` names: the first contract of
    /// the run whose path names the method, else the first whose path names its trait.
    fn of_trait_method<'tcx>(
        &mut self,
        tcx: TyCtxt<'tcx>,
        printer: &CanonicalPrinter<'tcx>,
        method: DefId,
    ) -> Option<ContractId> {
        if let Some(&known) = self.of_method.get(&method) {
            return known;
        }
        let found = self.first_naming(tcx, printer, method).or_else(|| {
            let trait_def = tcx.trait_of_assoc(method)?;
            self.first_naming(tcx, printer, trait_def)
        });
        let contract = found.map(|index| {
            ContractId(u32::try_from(index).expect("a run states fewer than 2^32 contracts"))
        });
        self.of_method.insert(method, contract);
        contract
    }

    /// The index of the first contract whose path names the item `def_id`.
    fn first_naming<'tcx>(
        &self,
        tcx: TyCtxt<'tcx>,
        printer: &CanonicalPrinter<'tcx>,
        def_id: DefId,
    ) -> Option<usize> {
        let mut names = None;
        self.by_name.of(tcx, def_id, None).find(|&index| {
            let names = names.get_or_insert_with(|| {
                CalleeNames::new(
                    tcx,
                    printer,
                    RuleCallee {
                        def_id,
                        instance: None,
                        link_symbol: None,
                    },
                )
            });
            self.rules[index].path.matches(names)
        })
    }

    /// Counts a match of `contract`; its effect.
    fn count(&mut self, contract: ContractId) -> ContractEffect {
        let rule = &mut self.rules[contract.index()];
        rule.matches = rule.matches.saturating_add(1);
        rule.contract.effect
    }

    /// How often each contract matched, in the order of the run.
    pub(super) fn match_counts(&self) -> impl Iterator<Item = RuleMatches> {
        self.rules.iter().map(|rule| RuleMatches {
            flag: RuleFlag::Contract,
            rule: rule.contract.method.clone(),
            matches: rule.matches,
        })
    }

    /// The contracts of the run, by their [`ContractId`].
    pub(super) fn into_contracts(self) -> Vec<Contract> {
        self.rules.into_iter().map(|rule| rule.contract).collect()
    }
}

impl<'tcx> MirExtractor<'_, 'tcx> {
    /// The `dyn` call of the trait method `method`, named `name`, with the auxiliary effects
    /// `extended`, when a contract names the method: it has the effect of the contract. Called
    /// only for a call that neither the receiver nor class hierarchy analysis resolves.
    pub(super) fn contract_call(
        &mut self,
        method: DefId,
        name: NameId,
        extended: ExtendedEffects,
    ) -> Option<Resolved<'tcx>> {
        if self.contracts.rules.is_empty() {
            return None;
        }
        let contract = self
            .contracts
            .of_trait_method(self.tcx, &self.printer, method)?;
        let effect = self.contracts.count(contract);
        Some(Resolved::new(
            CallTarget::Contract(contract, effect),
            Some(name),
            extended,
        ))
    }

    /// Notes the node `node_id` of `instance` for the check of its contract when it is a method
    /// of a trait impl, or a provided method of a trait, whose trait method has one.
    pub(super) fn note_contract_impl(&mut self, node_id: NodeId, instance: Instance<'tcx>) {
        if self.contracts.rules.is_empty() {
            return;
        }
        let InstanceKind::Item(def_id) = instance.def else {
            return;
        };
        let method = match self.tcx.trait_item_of(def_id) {
            Some(method) => method,
            None if self.tcx.trait_of_assoc(def_id).is_some() => def_id,
            None => return,
        };
        if let Some(contract) = self
            .contracts
            .of_trait_method(self.tcx, &self.printer, method)
        {
            self.contracts.count(contract);
            self.contract_impls.push((node_id, contract, def_id));
        }
    }
}

impl CrateAnalysis<'_> {
    /// The impls of trait methods with a contract that the analysis checked and that break it:
    /// the methods of the crate and the instances of other crates' methods that it walked, not
    /// those that the summaries of another crate describe, which the analysis of that crate
    /// checked. `names` renders their names and witnesses as every crate names them.
    #[must_use]
    pub fn contract_violations(&self, names: &NameRenderer<'_>) -> Vec<ContractBreach> {
        self.contract_impls
            .iter()
            .filter_map(|&(node_id, contract, def_id)| {
                let node = self.graph.node(node_id);
                if node.cached_call_edges.is_some() {
                    return None;
                }
                let function = FunctionEffects::of(&self.result, node_id, &self.async_bodies)?;
                let violation = ContractViolation::of(
                    &self.contracts[contract.index()],
                    node,
                    &function,
                    &self.result.witnesses,
                    names,
                    self.tcx.crate_name(def_id.krate).as_str(),
                )?;
                Some(ContractBreach {
                    node: node_id,
                    local: def_id.as_local(),
                    violation,
                })
            })
            .collect()
    }
}
