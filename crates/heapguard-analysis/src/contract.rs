//! Trait contracts: the effect that the user states for every impl of a trait method, which a
//! `dyn` call of the method that the analysis cannot resolve takes in place of an unknown, and
//! the identity of a contract in a run.

use heapguard_models::{EffectSummary, HeapEffects};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// The index of a trait contract in the contracts of the run, which every analysis and every
/// summary of the run share: the options that the summaries depend on hold the contracts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ContractId(pub u32);

impl ContractId {
    /// The index of the contract in the contracts of the run.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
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
