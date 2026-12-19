//! The impls of trait methods with a contract (`[contracts]` of `heapguard.toml`, `--contract`)
//! that break it, as the reports and the summaries record them.

use crate::diagnostic::write_witness_tree_lines;
use crate::report::{FunctionEffects, WorkspaceReport, witness_entries};
use heapguard_analysis::{Contract, FunctionNode, NameRenderer, WitnessStore};
use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

/// An impl method of a trait method with a contract that breaks the contract: under
/// `alloc-free`, it may allocate or reallocate, or has an unknown effect (under its conditions,
/// for a generic one).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractViolation {
    /// The contract.
    pub contract: Contract,
    /// The impl method as the analysis that checked it names it: by its key for a method of the
    /// analyzed crate (`<Loud as log::Log>::log`), else by its path
    /// (`<noisy::Noisy as log::Log>::log`).
    pub function: String,
    /// The crate of the impl method.
    pub crate_name: String,
    /// The location of the definition of the method (`file:line:col`).
    pub location: Option<String>,
    /// The method breaks the contract through an unknown effect, not through a known allocation.
    pub unknown: bool,
    /// The frames from the method to the allocation or the unknown call.
    pub witness: Vec<String>,
    /// The source location of each frame of `witness` (see
    /// `ExprReportEntry::witness_locations`).
    pub witness_locations: Vec<Option<String>>,
    /// Only cold paths break the contract: `--ignore-cold` leaves the violation out.
    pub cold: bool,
}

impl ContractViolation {
    /// The violation of `contract` by the method of `node` of the crate `crate_name`, whose
    /// effects are `function`, when they break the contract; `names` renders the name of the
    /// method and its witness.
    #[must_use]
    pub fn of(
        contract: &Contract,
        node: &FunctionNode,
        function: &FunctionEffects<'_>,
        witnesses: &WitnessStore,
        names: &NameRenderer<'_>,
        crate_name: &str,
    ) -> Option<Self> {
        if contract.effect.holds_for(function.effects) {
            return None;
        }
        // The known allocation first, else the unknown.
        let allocates = function.effects.may.allocates_or_reallocates();
        let witness = if allocates {
            function.primary_site.map(|site| site.witness)
        } else {
            function.unknown_site.map(|unknown| unknown.witness)
        };
        let (witness, witness_locations) = witness.map_or_else(Default::default, |witness| {
            witness_entries(witnesses.get(witness), names)
        });
        Some(Self {
            contract: contract.clone(),
            function: names.name(node.name).as_ref().to_owned(),
            crate_name: crate_name.to_owned(),
            location: (!node.span.is_dummy())
                .then(|| format!("{}:{}:{}", node.span.file, node.span.line, node.span.col)),
            unknown: !allocates,
            witness,
            witness_locations,
            cold: contract.effect.holds_for(function.hot_effects),
        })
    }

    /// The line of the violation in the terminal: the method, the contract, and how the method
    /// breaks it.
    #[must_use]
    pub fn headline(&self) -> String {
        let mut out = format!("`{}`", self.function);
        if let Some(location) = &self.location {
            let _ = write!(out, " ({location})");
        }
        let reason = if self.unknown {
            "has an unknown effect"
        } else {
            "may allocate"
        };
        let _ = write!(out, " breaks the contract {}: it {reason}", self.contract);
        out
    }

    /// The terminal text of the violation: its [`Self::headline`], then the witness.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = self.headline();
        out.push('\n');
        write_witness_tree_lines(
            &mut out,
            4,
            true,
            self.witness.iter().enumerate().map(|(idx, frame)| {
                let location = self.witness_locations.get(idx).and_then(Option::as_deref);
                (frame.as_str(), None, location)
            }),
        );
        out
    }
}

impl WorkspaceReport {
    /// The violations of contracts across the run, each once, in the order of the reports: those
    /// of the crates of the report (the workspace), and those of the dependencies whose summaries
    /// a crate read, each with whether a crate of the report defines its method.
    #[must_use]
    pub fn contract_violations(&self) -> Vec<(&ContractViolation, bool)> {
        let workspace: FxHashSet<&str> =
            self.crates.iter().map(|c| c.crate_name.as_str()).collect();
        let mut seen: FxHashSet<(&str, &str, &Contract)> = FxHashSet::default();
        self.crates
            .iter()
            .flat_map(|c| &c.contract_violations)
            .filter(|v| seen.insert((&v.crate_name, &v.function, &v.contract)))
            .map(|v| (v, workspace.contains(v.crate_name.as_str())))
            .collect()
    }
}
