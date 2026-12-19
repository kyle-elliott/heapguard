//! Layer 1: the allocator entry points (`__rust_alloc`, `GlobalAlloc`, `malloc`), and the
//! terminal of a function that the user names as an allocator (`--custom-allocator`).

use crate::effects::{EffectSummary, HeapEffects};
use crate::types::{AbstractPredicate, AbstractSize, AllocationKind};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

/// Layer 1: Low-level allocator primitive terminal classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AllocatorTerminalKind {
    /// `alloc::alloc::alloc` and `__rust_alloc`.
    Alloc,
    /// `alloc_zeroed` and `__rust_alloc_zeroed`.
    AllocZeroed,
    /// `realloc` and `__rust_realloc`.
    Realloc,
    /// `dealloc` and `__rust_dealloc`.
    Dealloc,
    /// `exchange_malloc`, the allocation of `Box::new`.
    ExchangeMalloc,
    /// A method of `GlobalAlloc`.
    GlobalAlloc,
    /// A method of the `Allocator` trait.
    AllocatorTrait,
    /// `malloc`, `calloc`, `realloc` or `free` of the C library, or a function of a C library
    /// that allocates or frees through them ([`CEffect`](crate::CEffect)).
    ForeignAlloc,
    /// A function that the user named as an allocator.
    CustomAllocator,
}

/// Result of matching a function path or symbol against Layer 1 allocator terminals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllocatorTerminal {
    /// The kind of entry point.
    pub kind: AllocatorTerminalKind,
    /// The name that witnesses show for it: the name of a model, or the path of a function that
    /// the user named as an allocator.
    pub canonical_name: Cow<'static, str>,
    /// The heap effects of the call.
    pub effects: EffectSummary,
    /// When the call allocates.
    pub predicate: AbstractPredicate,
    /// The bytes that one allocation takes.
    pub size: AbstractSize,
}

impl AllocatorTerminal {
    /// Construct an unconditional Layer 1 allocator terminal with unknown byte size.
    #[must_use]
    pub fn definite(
        kind: AllocatorTerminalKind,
        canonical_name: impl Into<Cow<'static, str>>,
        effect: HeapEffects,
    ) -> Self {
        Self {
            kind,
            canonical_name: canonical_name.into(),
            effects: EffectSummary::definite(effect),
            predicate: AbstractPredicate::Always,
            size: AbstractSize::Unknown,
        }
    }

    /// How the call allocates: the classification of its effects.
    #[must_use]
    pub const fn allocation_kind(&self) -> AllocationKind {
        self.effects.classify(false)
    }
}

/// The allocator terminal of the function at `path`, named `item_name`, that the user names as an
/// allocator (`--custom-allocator`): its effect comes from the name, `dealloc` or `free` a deallocation,
/// `realloc`, `grow` or `shrink` a reallocation, else an allocation. Its witness frame is `path`.
#[must_use]
pub fn custom_allocator_terminal(path: String, item_name: &str) -> AllocatorTerminal {
    let effect = if item_name.contains("dealloc") || item_name.contains("free") {
        HeapEffects::DEALLOCATE
    } else if ["realloc", "grow", "shrink"]
        .iter()
        .any(|part| item_name.contains(part))
    {
        HeapEffects::REALLOCATE
    } else {
        HeapEffects::ALLOCATE
    };
    AllocatorTerminal::definite(AllocatorTerminalKind::CustomAllocator, path, effect)
}
