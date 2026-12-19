//! The trait contracts of a run (`[contracts]` of `heapguard.toml`, `--contract`): the trait
//! method that each names and the effect that it states, and the impls that break one.

use crate::diagnostic::write_witness_tree_lines;
use crate::report::{FunctionEffects, WorkspaceReport, witness_entries};
use heapguard_analysis::{
    ContractEffect, FunctionNode, NameRenderer, UnknownContractEffect, WitnessStore,
};
use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};
use std::fmt::{self, Write as _};

/// A trait contract: every impl of the trait method `method` (of each method of the trait
/// `method`) has the effect `effect`, and a `dyn` call of the method that the analysis cannot
/// resolve otherwise takes that effect.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Contract {
    /// The trait method or the trait as the user names it: its canonical path or the end of one
    /// after `::` (`log::Log::log`, `Log::log`, `tracing_core::Subscriber`), without generic
    /// arguments.
    pub method: String,
    /// The effect of every impl of the method.
    pub effect: ContractEffect,
}

impl Contract {
    /// The contract that every impl of `method` has `effect`.
    ///
    /// # Errors
    ///
    /// When `method` is empty or holds generic arguments or a call site: a contract names a
    /// trait method by its path.
    pub fn new(method: &str, effect: ContractEffect) -> Result<Self, ContractError> {
        let method = method.trim();
        if method.is_empty() || method.contains(['<', '>', '@']) {
            return Err(ContractError::InvalidMethod(method.to_owned()));
        }
        Ok(Self {
            method: method.to_owned(),
            effect,
        })
    }

    /// The contract of `text`, `METHOD=EFFECT` (`log::Log::log=alloc-free`).
    ///
    /// # Errors
    ///
    /// When `text` holds no `=`, or names no trait method or no effect.
    pub fn parse(text: &str) -> Result<Self, ContractError> {
        let (method, effect) = text
            .rsplit_once('=')
            .ok_or_else(|| ContractError::MissingEffect(text.trim().to_owned()))?;
        Self::new(
            method,
            effect.parse().map_err(ContractError::UnknownEffect)?,
        )
    }
}

impl fmt::Display for Contract {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "`{}` ({})", self.method, self.effect)
    }
}

/// Why a text names no [`Contract`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContractError {
    /// The text has no `=` between the trait method and the effect.
    MissingEffect(String),
    /// The trait method is empty, or holds generic arguments or a call site.
    InvalidMethod(String),
    /// The effect is neither `alloc-free` nor `may-allocate`.
    UnknownEffect(UnknownContractEffect),
}

impl fmt::Display for ContractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingEffect(text) => write!(
                f,
                "contract `{text}` names no effect: write `TRAIT_METHOD=alloc-free` or \
                 `TRAIT_METHOD=may-allocate`"
            ),
            Self::InvalidMethod(method) => write!(
                f,
                "contract `{method}` names no trait method: write its path without generic \
                 arguments (`log::Log::log`)"
            ),
            Self::UnknownEffect(_) => f.write_str("invalid contract effect"),
        }
    }
}

impl std::error::Error for ContractError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::UnknownEffect(err) => Some(err),
            Self::MissingEffect(_) | Self::InvalidMethod(_) => None,
        }
    }
}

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

#[cfg(test)]
mod tests {
    use super::{Contract, ContractError};
    use heapguard_analysis::{ContractEffect, UnknownContractEffect};

    #[test]
    fn a_contract_names_a_trait_method_and_an_effect() {
        for (name, text, parsed) in [
            (
                "method",
                "log::Log::log=alloc-free",
                Ok(("log::Log::log", ContractEffect::AllocFree)),
            ),
            (
                "trait with spaces",
                " Subscriber = may-allocate ",
                Ok(("Subscriber", ContractEffect::MayAllocate)),
            ),
            (
                "no effect",
                "log::Log::log",
                Err(ContractError::MissingEffect("log::Log::log".into())),
            ),
            (
                "generic arguments",
                "<T as log::Log>::log=alloc-free",
                Err(ContractError::InvalidMethod("<T as log::Log>::log".into())),
            ),
            (
                "unknown effect",
                "log::Log::log=free",
                Err(ContractError::UnknownEffect(UnknownContractEffect(
                    "free".into(),
                ))),
            ),
        ] {
            let expected = parsed.map(|(method, effect)| Contract {
                method: method.into(),
                effect,
            });
            assert_eq!(Contract::parse(text), expected, "{name}");
        }
    }
}
