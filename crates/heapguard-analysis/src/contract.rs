//! Trait contracts: the effect that the user states for every impl of a trait method (or of each
//! method of a trait), which a `dyn` call of the method that the analysis cannot resolve takes in
//! place of an unknown, and the identity of a contract in the graph of one crate analysis.

use heapguard_models::{EffectSummary, HeapEffects};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// The identity of a trait contract in one crate analysis: its index in the [`ContractTable`] of
/// the graph. Summaries name a contract by its [`Contract`], never by this index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ContractId(pub u32);

impl ContractId {
    /// The index of the contract in its [`ContractTable`].
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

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
    /// trait method or a trait by its path.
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

/// The trait contracts that the calls and the summaries of one graph rest on, by their
/// [`ContractId`]: the contracts of the run in its order, then those that summaries of other
/// crates name and the run does not state (a summary written under other contracts).
#[derive(Debug, Clone, Default)]
pub struct ContractTable {
    /// Each contract, at the index of its id.
    contracts: Vec<Contract>,
}

impl ContractTable {
    /// The table of the contracts of the run, each with its index in `contracts` as its id.
    #[must_use]
    pub const fn new(contracts: Vec<Contract>) -> Self {
        Self { contracts }
    }

    /// The contract `id`.
    ///
    /// # Panics
    ///
    /// When `id` is not of this table.
    #[must_use]
    pub fn get(&self, id: ContractId) -> &Contract {
        &self.contracts[id.index()]
    }

    /// The id of `contract`, which this call adds when the table does not hold it.
    ///
    /// # Panics
    ///
    /// When the table holds `u32::MAX` contracts.
    pub fn intern(&mut self, contract: &Contract) -> ContractId {
        let index = if let Some(index) = self.contracts.iter().position(|known| known == contract) {
            index
        } else {
            self.contracts.push(contract.clone());
            self.contracts.len() - 1
        };
        ContractId(u32::try_from(index).expect("a graph holds fewer than 2^32 contracts"))
    }

    /// The table holds no contract.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.contracts.is_empty()
    }
}

/// The effect that a trait contract states for every impl of its trait method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ContractEffect {
    /// Every impl is allocation-free: it neither allocates nor reallocates and has no unknown
    /// effect. It may deallocate, as an allocation-free function may.
    AllocFree,
    /// An impl may allocate, reallocate and deallocate: a `dyn` call of the method is a known
    /// allocation rather than an unknown, and no impl breaks the contract.
    MayAllocate,
}

impl ContractEffect {
    /// The name of the effect in `heapguard.toml` and on the command line.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::AllocFree => "alloc-free",
            Self::MayAllocate => "may-allocate",
        }
    }

    /// The heap effects of a `dyn` call that takes the contract: every effect that an impl that
    /// keeps the contract may have.
    #[must_use]
    pub const fn effects(self) -> EffectSummary {
        EffectSummary::conditional(match self {
            Self::AllocFree => HeapEffects::DEALLOCATE,
            Self::MayAllocate => HeapEffects::all(),
        })
    }

    /// Whether a method with the heap effects `effects` (under its conditions, for a generic
    /// one) keeps the contract.
    #[must_use]
    pub const fn holds_for(self, effects: EffectSummary) -> bool {
        match self {
            Self::AllocFree => effects.is_alloc_and_realloc_free(),
            Self::MayAllocate => true,
        }
    }
}

impl fmt::Display for ContractEffect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

impl FromStr for ContractEffect {
    type Err = UnknownContractEffect;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        [Self::AllocFree, Self::MayAllocate]
            .into_iter()
            .find(|effect| effect.label() == text.trim())
            .ok_or_else(|| UnknownContractEffect(text.trim().to_owned()))
    }
}

/// A text that names no [`ContractEffect`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownContractEffect(pub String);

impl fmt::Display for UnknownContractEffect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unknown contract effect `{}`: expected `alloc-free` or `may-allocate`",
            self.0
        )
    }
}

impl std::error::Error for UnknownContractEffect {}

#[cfg(test)]
mod tests {
    use super::{Contract, ContractEffect, ContractError, UnknownContractEffect};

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
