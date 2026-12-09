//! The heap effect lattice: the effects of one call or function, and the auxiliary effects.

use crate::types::AllocationKind;
use bitflags::bitflags;
use serde::{Deserialize, Serialize};
use std::fmt;

bitflags! {
    /// Core heap-allocation effects tracked by HeapGuard.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct HeapEffects: u8 {
        /// A new heap block.
        const ALLOCATE   = 1 << 0;
        /// The growth or shrinking of a heap block.
        const REALLOCATE = 1 << 1;
        /// The release of a heap block.
        const DEALLOCATE = 1 << 2;
    }
}

impl HeapEffects {
    /// Returns true if this effect set includes any heap allocation or growth.
    #[must_use]
    pub const fn allocates_or_reallocates(self) -> bool {
        self.intersects(Self::ALLOCATE.union(Self::REALLOCATE))
    }
}

impl fmt::Display for HeapEffects {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_empty() {
            return f.write_str("none");
        }
        let mut first = true;
        for (flag, name) in [
            (Self::ALLOCATE, "allocate"),
            (Self::REALLOCATE, "reallocate"),
            (Self::DEALLOCATE, "deallocate"),
        ] {
            if self.contains(flag) {
                if !first {
                    f.write_str(" | ")?;
                }
                f.write_str(name)?;
                first = false;
            }
        }
        Ok(())
    }
}

/// Abstract effect summary separating `may`, `must`, and completeness (`incomplete`).
///
/// At a control-flow merge:
/// - `may_join = A.may ∪ B.may`
/// - `must_join = A.must ∩ B.must`
/// - `incomplete_join = A.incomplete ∨ B.incomplete`
///
/// An unknown effect and a known possible allocation are not mutually exclusive:
/// a function can have both a provable allocation and an unresolved indirect call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct EffectSummary {
    /// The effects that some path may have.
    pub may: HeapEffects,
    /// The effects that every path has.
    pub must: HeapEffects,
    /// Some callee is unresolved, so `may` can miss effects.
    pub incomplete: bool,
}

impl EffectSummary {
    /// Bottom element of the effect lattice: provably allocation-free and complete.
    #[must_use]
    pub const fn bottom() -> Self {
        Self {
            may: HeapEffects::empty(),
            must: HeapEffects::empty(),
            incomplete: false,
        }
    }

    /// Summary representing an unknown / unresolved effect with no known concrete effects.
    #[must_use]
    pub const fn unknown() -> Self {
        Self {
            may: HeapEffects::empty(),
            must: HeapEffects::empty(),
            incomplete: true,
        }
    }

    /// Summary with a definite (both `may` and `must`) effect.
    #[must_use]
    pub const fn definite(effects: HeapEffects) -> Self {
        Self {
            may: effects,
            must: effects,
            incomplete: false,
        }
    }

    /// Summary with a conditional (`may`-only) effect.
    #[must_use]
    pub const fn conditional(effects: HeapEffects) -> Self {
        Self {
            may: effects,
            must: HeapEffects::empty(),
            incomplete: false,
        }
    }

    /// Control-flow join (branch merge): `may` unions, `must` intersects, `incomplete` ors.
    #[must_use]
    pub const fn join(self, other: Self) -> Self {
        Self {
            may: self.may.union(other.may),
            must: self.must.intersection(other.must),
            incomplete: self.incomplete || other.incomplete,
        }
    }

    /// Sequential composition (`A; B`): effects accumulate along a straight-line path.
    #[must_use]
    pub const fn seq(self, other: Self) -> Self {
        Self {
            may: self.may.union(other.may),
            must: self.must.union(other.must),
            incomplete: self.incomplete || other.incomplete,
        }
    }

    /// Sequential composition with a conditional branch (`A; maybe B`): `may` unions and
    /// `incomplete` ors, while `self.must` is preserved.
    #[must_use]
    pub const fn seq_conditional(self, other: Self) -> Self {
        Self {
            may: self.may.union(other.may),
            must: self.must,
            incomplete: self.incomplete || other.incomplete,
        }
    }

    /// Canonical [`AllocationKind`] classification of a non-allocation-free summary.
    ///
    /// - When neither allocation nor reallocation may occur, `incomplete` classifies as
    ///   [`AllocationKind::Unknown`] (so unknown effects are never hidden behind
    ///   [`AllocationKind::Deallocation`]); otherwise pure deallocation classifies as
    ///   [`AllocationKind::Deallocation`].
    /// - When allocation or reallocation may occur, `is_transitive` selects
    ///   [`AllocationKind::Transitive`], definite allocation selects [`AllocationKind::Direct`],
    ///   reallocation-without-allocation selects [`AllocationKind::Reallocation`], and
    ///   conditional allocation selects [`AllocationKind::Conditional`].
    #[must_use]
    pub const fn classify(self, is_transitive: bool) -> AllocationKind {
        if !self.may.allocates_or_reallocates() {
            if self.incomplete {
                AllocationKind::Unknown
            } else if self.may_deallocate() {
                AllocationKind::Deallocation
            } else {
                AllocationKind::Direct
            }
        } else if is_transitive {
            AllocationKind::Transitive
        } else if self.must_allocate() {
            AllocationKind::Direct
        } else if self.may_reallocate() && !self.may_allocate() {
            AllocationKind::Reallocation
        } else {
            AllocationKind::Conditional
        }
    }

    /// Returns true if the analysis proves no heap effects occur and nothing is unresolved.
    #[must_use]
    pub const fn is_allocation_free(self) -> bool {
        self.may.is_empty() && !self.incomplete
    }

    /// Returns true if no allocation or reallocation occurs (ignoring pure deallocation) and complete.
    #[must_use]
    pub const fn is_alloc_and_realloc_free(self) -> bool {
        !self.may.allocates_or_reallocates() && !self.incomplete
    }

    /// Returns true if an allocation definitely occurs along all normal paths.
    #[must_use]
    pub const fn must_allocate(self) -> bool {
        self.must.contains(HeapEffects::ALLOCATE)
    }

    /// Returns true if an allocation may occur on at least one path.
    #[must_use]
    pub const fn may_allocate(self) -> bool {
        self.may.contains(HeapEffects::ALLOCATE)
    }

    /// Returns true if a reallocation may occur.
    #[must_use]
    pub const fn may_reallocate(self) -> bool {
        self.may.contains(HeapEffects::REALLOCATE)
    }

    /// Returns true if a deallocation may occur.
    #[must_use]
    pub const fn may_deallocate(self) -> bool {
        self.may.contains(HeapEffects::DEALLOCATE)
    }
}

bitflags! {
    /// Extensible effect lattice propagated alongside heap allocations so `heapguard inspect`
    /// and structured reports expose atomics, locks, blocking, panics, I/O, and FFI.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct ExtendedEffects: u16 {
        /// A new heap block.
        const HEAP_ALLOCATE   = 1 << 0;
        /// The growth or shrinking of a heap block.
        const HEAP_REALLOCATE = 1 << 1;
        /// The release of a heap block.
        const HEAP_DEALLOCATE = 1 << 2;
        /// An atomic memory operation.
        const ATOMIC          = 1 << 3;
        /// The acquisition of a lock.
        const LOCK            = 1 << 4;
        /// A call that can block the thread.
        const BLOCKING        = 1 << 5;
        /// A panic.
        const PANIC           = 1 << 6;
        /// An I/O operation.
        const IO              = 1 << 7;
        /// A call through a foreign function interface.
        const FFI             = 1 << 8;
    }
}

impl From<HeapEffects> for ExtendedEffects {
    fn from(value: HeapEffects) -> Self {
        let mut out = Self::empty();
        if value.contains(HeapEffects::ALLOCATE) {
            out |= Self::HEAP_ALLOCATE;
        }
        if value.contains(HeapEffects::REALLOCATE) {
            out |= Self::HEAP_REALLOCATE;
        }
        if value.contains(HeapEffects::DEALLOCATE) {
            out |= Self::HEAP_DEALLOCATE;
        }
        out
    }
}

/// Returns true if `def_path` is a standard-library panic, assertion, or OOM abort entry point.
#[must_use]
pub fn is_stdlib_panic_path(def_path: &str) -> bool {
    def_path.contains("::panicking::")
        || def_path.starts_with("std::rt::panic")
        || def_path.ends_with("::panic_fmt")
        || def_path.ends_with("::handle_alloc_error")
        || def_path.contains("::panic_")
        || def_path.contains("::assert_failed")
        || def_path.contains("::unwrap_failed")
        || def_path.contains("::expect_failed")
        || def_path == "std::panic::resume_unwind"
}

/// Classify auxiliary non-heap effects (atomics, locks, blocking, panics, I/O, FFI) from a def-path.
#[must_use]
pub fn classify_extended_effects(def_path: &str, is_foreign_ffi: bool) -> ExtendedEffects {
    let mut fx = ExtendedEffects::empty();
    if is_foreign_ffi {
        fx |= ExtendedEffects::FFI;
    }
    if def_path.contains("::sync::atomic::") || def_path.contains("::intrinsics::atomic_") {
        fx |= ExtendedEffects::ATOMIC;
    }
    if def_path.contains("::sync::Mutex::lock")
        || def_path.contains("::sync::Mutex::try_lock")
        || def_path.contains("::sync::RwLock::read")
        || def_path.contains("::sync::RwLock::write")
        || def_path.contains("::sync::RwLock::try_read")
        || def_path.contains("::sync::RwLock::try_write")
        || def_path.contains("parking_lot::")
    {
        fx |= ExtendedEffects::LOCK;
        if !def_path.contains("try_") {
            fx |= ExtendedEffects::BLOCKING;
        }
    }
    if def_path.contains("::thread::sleep")
        || def_path.contains("::thread::park")
        || def_path.contains("::sync::Condvar::wait")
        || def_path.contains("::sync::mpsc::Receiver::recv")
    {
        fx |= ExtendedEffects::BLOCKING;
    }
    if is_stdlib_panic_path(def_path)
        || def_path.ends_with("::unwrap")
        || def_path.ends_with("::expect")
    {
        fx |= ExtendedEffects::PANIC;
    }
    if def_path.starts_with("std::fs::")
        || def_path.starts_with("std::net::")
        || def_path.starts_with("std::process::Command::")
        || def_path.contains("::io::stdio::")
        || def_path.contains("::io::Write::write")
        || def_path.contains("::io::Read::read")
    {
        fx |= ExtendedEffects::IO | ExtendedEffects::BLOCKING;
    }
    fx
}
