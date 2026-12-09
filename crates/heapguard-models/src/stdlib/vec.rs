//! The models of `Vec<T>`, its `RawVec` and `Box<T>`.

use super::{CollectionOp, Query, SemanticModelSummary};
use crate::effects::{EffectSummary, HeapEffects};
use crate::types::{AbstractCount, AbstractPredicate, AbstractSize, AllocationKind};

impl Query<'_> {
    /// `Vec<T>` constructors, `push`, `reserve` and the operations that keep the buffer.
    pub(super) fn vec(&self) -> Option<SemanticModelSummary> {
        if matches!(
            self.norm,
            "alloc::vec::Vec::new" | "alloc::vec::Vec::new_in" | "alloc::vec::Vec::default"
        ) {
            return Some(self.model(
                CollectionOp::VecNew,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
            ));
        }

        if matches!(
            self.norm,
            "alloc::vec::Vec::with_capacity" | "alloc::vec::Vec::with_capacity_in"
        ) {
            if self.zst || self.ctx.const_capacity_arg == Some(0) {
                return Some(self.model(
                    CollectionOp::VecWithCapacity,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                ));
            }
            if let Some(cap) = self.ctx.const_capacity_arg {
                return Some(
                    self.model(
                        CollectionOp::VecWithCapacity,
                        EffectSummary::definite(HeapEffects::ALLOCATE),
                        AllocationKind::Direct,
                        self.elem_size().mul_const(cap),
                        AbstractPredicate::Always,
                        AbstractCount::One,
                    )
                    .via(&["RawVec::with_capacity_in", "allocator::allocate"]),
                );
            }
            return Some(
                self.model(
                    CollectionOp::VecWithCapacity,
                    EffectSummary::conditional(HeapEffects::ALLOCATE),
                    AllocationKind::Conditional,
                    self.elem_size(),
                    AbstractPredicate::NonZeroCapacity,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .via(&["RawVec::with_capacity_in", "allocator::allocate"]),
            );
        }

        if matches!(
            self.norm,
            "alloc::vec::Vec::push"
                | "alloc::vec::Vec::push_mut"
                | "alloc::vec::Vec::push_within_capacity"
                | "alloc::vec::Vec::insert"
        ) {
            if self.zst || self.norm.ends_with("push_within_capacity") {
                return Some(self.model(
                    CollectionOp::VecPush,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                ));
            }
            return Some(
                self.model(
                    CollectionOp::VecPush,
                    EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                    AllocationKind::Conditional,
                    self.elem_size(),
                    AbstractPredicate::CapacityExhausted,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .via(&["RawVec::grow_one", "allocator::allocate"]),
            );
        }

        if matches!(
            self.norm,
            "alloc::vec::Vec::reserve" | "alloc::vec::Vec::reserve_exact"
        ) {
            if self.zst || self.ctx.const_capacity_arg == Some(0) {
                return Some(self.model(
                    CollectionOp::VecReserve,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                ));
            }
            return Some(
                self.model(
                    CollectionOp::VecReserve,
                    EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                    AllocationKind::Conditional,
                    self.elem_size(),
                    AbstractPredicate::CapacityExhausted,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .via(&["RawVec::reserve", "allocator::allocate"]),
            );
        }

        if self.norm == "alloc::vec::Vec::clear" || self.norm == "alloc::vec::Vec::truncate" {
            let op = if self.norm.ends_with("truncate") {
                CollectionOp::VecTruncate
            } else {
                CollectionOp::VecClear
            };
            return Some(self.model(
                op,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
            ));
        }

        if matches!(
            self.norm,
            "alloc::vec::Vec::pop" | "alloc::vec::Vec::swap_remove" | "alloc::vec::Vec::remove"
        ) {
            return Some(self.model(
                CollectionOp::VecPop,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
            ));
        }

        None
    }

    /// `Vec<T>` operations that grow by their input: `extend`, `resize`, `clone`, `vec![x; n]`,
    /// and shrinking.
    pub(super) fn vec_from_input(&self) -> Option<SemanticModelSummary> {
        if matches!(
            self.norm,
            "alloc::vec::Vec::extend_from_slice"
                | "alloc::vec::Vec::extend"
                | "alloc::vec::Vec::append"
        ) {
            let op = if self.norm == "alloc::vec::Vec::extend_from_slice" {
                CollectionOp::VecExtendFromSlice
            } else {
                CollectionOp::VecExtend
            };
            if self.zst {
                return Some(self.model(
                    op,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                ));
            }
            return Some(
                self.model(
                    op,
                    EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                    AllocationKind::Conditional,
                    self.elem_size(),
                    AbstractPredicate::CapacityExhausted,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .via(&["RawVec::reserve", "allocator::allocate"]),
            );
        }

        if matches!(
            self.norm,
            "alloc::vec::Vec::resize" | "alloc::vec::Vec::resize_with"
        ) {
            if self.zst {
                return Some(self.model(
                    CollectionOp::VecResize,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                ));
            }
            return Some(
                self.model(
                    CollectionOp::VecResize,
                    EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                    AllocationKind::Conditional,
                    self.elem_size(),
                    AbstractPredicate::CapacityExhausted,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .via(&["RawVec::reserve", "allocator::allocate"]),
            );
        }

        if matches!(
            self.norm,
            "alloc::vec::Vec::shrink_to_fit" | "alloc::vec::Vec::shrink_to"
        ) {
            if self.zst {
                return Some(self.model(
                    CollectionOp::VecShrink,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                ));
            }
            return Some(
                self.model(
                    CollectionOp::VecShrink,
                    EffectSummary::conditional(HeapEffects::REALLOCATE | HeapEffects::DEALLOCATE),
                    AllocationKind::Reallocation,
                    AbstractSize::Unknown,
                    AbstractPredicate::CapacityExhausted,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .implementation_specific()
                .via(&["RawVec::shrink", "allocator::reallocate"]),
            );
        }

        if self.norm == "alloc::vec::Vec::clone" {
            if self.zst {
                return Some(self.model(
                    CollectionOp::VecClone,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                ));
            }
            return Some(
                self.model(
                    CollectionOp::VecClone,
                    EffectSummary::conditional(HeapEffects::ALLOCATE),
                    AllocationKind::Conditional,
                    self.elem_size(),
                    AbstractPredicate::NonEmptyInput,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .via(&["RawVec::with_capacity_in", "allocator::allocate"]),
            );
        }

        if matches!(
            self.norm,
            "alloc::slice::into_vec" | "alloc::slice::hack::into_vec"
        ) {
            // `Box<[T]>::into_vec` transfers ownership of the existing heap buffer without
            // allocating.
            return Some(self.model(
                CollectionOp::VecFromElem,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
            ));
        }

        if self.norm == "alloc::vec::from_elem" {
            if self.zst || self.ctx.const_capacity_arg == Some(0) {
                return Some(self.model(
                    CollectionOp::VecFromElem,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                ));
            }
            let size = self
                .ctx
                .const_capacity_arg
                .map_or_else(|| self.elem_size(), |n| self.elem_size().mul_const(n));
            let (effects, kind, predicate) = if self.ctx.const_capacity_arg.is_some() {
                (
                    EffectSummary::definite(HeapEffects::ALLOCATE),
                    AllocationKind::Direct,
                    AbstractPredicate::Always,
                )
            } else {
                (
                    EffectSummary::conditional(HeapEffects::ALLOCATE),
                    AllocationKind::Conditional,
                    AbstractPredicate::InputDependent,
                )
            };
            return Some(
                self.model(
                    CollectionOp::VecFromElem,
                    effects,
                    kind,
                    size,
                    predicate,
                    AbstractCount::One,
                )
                .via(&["allocator::allocate"]),
            );
        }

        None
    }

    /// `RawVec` internals, when the walk enters them.
    pub(super) fn raw_vec(&self) -> Option<SemanticModelSummary> {
        if self.norm.starts_with("alloc::raw_vec::RawVec")
            && (self.norm.ends_with("::grow_one")
                || self.norm.ends_with("::grow_amortized")
                || self.norm.ends_with("::grow_exact")
                || self.norm.ends_with("::reserve")
                || self.norm.ends_with("::reserve_exact")
                || self.norm.ends_with("::reserve_for_push")
                || self.norm.ends_with("::with_capacity_in")
                || self.norm.ends_with("::allocate_in"))
        {
            if self.zst {
                return Some(
                    self.model(
                        CollectionOp::RawVecGrow,
                        EffectSummary::bottom(),
                        AllocationKind::Direct,
                        AbstractSize::Zero,
                        AbstractPredicate::Never,
                        AbstractCount::Zero,
                    )
                    .implementation_specific(),
                );
            }
            return Some(
                self.model(
                    CollectionOp::RawVecGrow,
                    EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                    AllocationKind::Conditional,
                    self.elem_size(),
                    AbstractPredicate::CapacityExhausted,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .implementation_specific()
                .via(&["allocator::allocate"]),
            );
        }

        None
    }

    /// `Box<T>` construction and cloning.
    pub(super) fn boxed(&self) -> Option<SemanticModelSummary> {
        if matches!(
            self.norm,
            "alloc::boxed::Box::new"
                | "alloc::boxed::Box::new_in"
                | "alloc::boxed::Box::new_uninit"
                | "alloc::boxed::Box::new_uninit_in"
                | "alloc::boxed::Box::new_zeroed"
                | "alloc::boxed::Box::new_zeroed_in"
                | "alloc::boxed::Box::try_new"
                | "alloc::boxed::Box::try_new_uninit_in"
        ) {
            if self.zst {
                return Some(self.model(
                    CollectionOp::BoxNew,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                ));
            }
            return Some(
                self.model(
                    CollectionOp::BoxNew,
                    EffectSummary::definite(HeapEffects::ALLOCATE),
                    AllocationKind::Direct,
                    self.elem_size(),
                    AbstractPredicate::Always,
                    AbstractCount::One,
                )
                .via(&["alloc::alloc::exchange_malloc", "allocator::allocate"]),
            );
        }

        if self.norm == "alloc::boxed::Box::clone"
            || (self.norm.ends_with("::clone") && self.norm.contains("Box"))
        {
            if self.zst {
                return Some(self.model(
                    CollectionOp::BoxNew,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                ));
            }
            return Some(
                self.model(
                    CollectionOp::BoxNew,
                    EffectSummary::definite(HeapEffects::ALLOCATE),
                    AllocationKind::Direct,
                    self.elem_size(),
                    AbstractPredicate::Always,
                    AbstractCount::One,
                )
                .via(&["alloc::boxed::Box::new", "allocator::allocate"]),
            );
        }

        None
    }
}
