//! The models of `Vec<T>`, its `RawVec` and `Box<T>`.

use super::{
    CollectionOp, CompanionKind, CompanionTiming, ElemCloneSource, Query, SemanticModelSummary,
};
use crate::effects::{EffectSummary, HeapEffects};
use crate::types::{AbstractCount, AbstractPredicate, AllocationKind};

impl Query<'_> {
    /// `Vec<T>` constructors, `push`, `reserve` and the operations that keep the buffer.
    pub(super) fn vec(&self) -> Option<SemanticModelSummary> {
        if matches!(
            self.norm,
            "alloc::vec::Vec::new" | "alloc::vec::Vec::new_in" | "alloc::vec::Vec::default"
        ) {
            return Some(self.free(CollectionOp::VecNew));
        }

        if matches!(
            self.norm,
            "alloc::vec::Vec::with_capacity" | "alloc::vec::Vec::with_capacity_in"
        ) {
            return Some(self.with_capacity(
                CollectionOp::VecWithCapacity,
                true,
                None,
                &["RawVec::with_capacity_in", "allocator::allocate"],
            ));
        }

        if self.norm == "alloc::vec::Vec::push_within_capacity" {
            return Some(self.free(CollectionOp::VecPushWithinCapacity));
        }

        if matches!(
            self.norm,
            "alloc::vec::Vec::push" | "alloc::vec::Vec::push_mut" | "alloc::vec::Vec::insert"
        ) {
            if self.zst {
                return Some(self.free(CollectionOp::VecPush));
            }
            return Some(
                self.conditional_grow(
                    CollectionOp::VecPush,
                    self.elem_size(),
                    AbstractPredicate::CapacityExhausted,
                )
                .via(&["RawVec::grow_one", "allocator::allocate"]),
            );
        }

        if matches!(
            self.norm,
            "alloc::vec::Vec::reserve" | "alloc::vec::Vec::reserve_exact"
        ) {
            return Some(self.reserve(
                CollectionOp::VecReserve,
                true,
                None,
                &["RawVec::reserve", "allocator::allocate"],
            ));
        }

        if self.norm == "alloc::vec::Vec::clear" || self.norm == "alloc::vec::Vec::truncate" {
            let op = if self.norm.ends_with("truncate") {
                CollectionOp::VecTruncate
            } else {
                CollectionOp::VecClear
            };
            return Some(self.free(op));
        }

        if matches!(
            self.norm,
            "alloc::vec::Vec::pop" | "alloc::vec::Vec::swap_remove" | "alloc::vec::Vec::remove"
        ) {
            return Some(self.free(CollectionOp::VecPop));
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
            let (op, companion) = match self.norm {
                "alloc::vec::Vec::extend_from_slice" => (
                    CollectionOp::VecExtendFromSlice,
                    CompanionKind::ElemClone {
                        source: ElemCloneSource::InputSliceElem(1),
                        timing: CompanionTiming::IfProvenFree,
                    },
                ),
                "alloc::vec::Vec::extend" => (
                    CollectionOp::VecExtend,
                    CompanionKind::IntoIterNext { arg_idx: 1 },
                ),
                _ => (CollectionOp::VecExtend, CompanionKind::None),
            };
            if self.zst {
                return Some(self.free(op).with_companion(companion));
            }
            return Some(
                self.conditional_grow(op, self.elem_size(), AbstractPredicate::CapacityExhausted)
                    .via(&["RawVec::reserve", "allocator::allocate"])
                    .with_companion(companion),
            );
        }

        if matches!(
            self.norm,
            "alloc::vec::Vec::resize" | "alloc::vec::Vec::resize_with"
        ) {
            let companion = if self.norm == "alloc::vec::Vec::resize" {
                CompanionKind::ElemClone {
                    source: ElemCloneSource::InputParam(2),
                    timing: CompanionTiming::IfProvenFree,
                }
            } else {
                CompanionKind::FnMutArg {
                    arg_idx: 2,
                    timing: CompanionTiming::IfProvenFree,
                }
            };
            if self.zst {
                return Some(self.free(CollectionOp::VecResize).with_companion(companion));
            }
            return Some(
                self.conditional_grow(
                    CollectionOp::VecResize,
                    self.elem_size(),
                    AbstractPredicate::CapacityExhausted,
                )
                .via(&["RawVec::reserve", "allocator::allocate"])
                .with_companion(companion),
            );
        }

        if matches!(
            self.norm,
            "alloc::vec::Vec::shrink_to_fit" | "alloc::vec::Vec::shrink_to"
        ) {
            return Some(self.shrink(CollectionOp::VecShrink));
        }

        if self.norm == "alloc::vec::Vec::clone" {
            let companion = CompanionKind::ElemClone {
                source: ElemCloneSource::FirstTypeArg,
                timing: CompanionTiming::IfModelFree,
            };
            if self.zst {
                return Some(self.free(CollectionOp::VecClone).with_companion(companion));
            }
            return Some(
                self.conditional_alloc(
                    CollectionOp::VecClone,
                    self.elem_size(),
                    AbstractPredicate::NonEmptyInput,
                )
                .via(&["RawVec::with_capacity_in", "allocator::allocate"])
                .with_companion(companion),
            );
        }

        if matches!(
            self.norm,
            "alloc::slice::into_vec" | "alloc::slice::hack::into_vec"
        ) {
            // `Box<[T]>::into_vec` transfers ownership of the existing heap buffer without
            // allocating.
            return Some(self.free(CollectionOp::ZeroAllocMove));
        }

        if self.norm == "alloc::vec::from_elem" {
            let companion = CompanionKind::ElemClone {
                source: ElemCloneSource::InputParam(0),
                timing: CompanionTiming::IfModelFree,
            };
            if self.zst || self.ctx.const_capacity_arg == Some(0) {
                return Some(
                    self.free(CollectionOp::VecFromElem)
                        .with_companion(companion),
                );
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
                .via(&["allocator::allocate"])
                .with_companion(companion),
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
                    self.free(CollectionOp::RawVecGrow)
                        .implementation_specific(),
                );
            }
            return Some(
                self.conditional_grow(
                    CollectionOp::RawVecGrow,
                    self.elem_size(),
                    AbstractPredicate::CapacityExhausted,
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
                return Some(self.free(CollectionOp::BoxNew));
            }
            return Some(
                self.definite_alloc(CollectionOp::BoxNew, self.elem_size())
                    .via(&["alloc::alloc::exchange_malloc", "allocator::allocate"]),
            );
        }

        if self.norm == "alloc::boxed::Box::clone" {
            let companion = CompanionKind::ElemClone {
                source: ElemCloneSource::FirstTypeArg,
                timing: CompanionTiming::IfModelFree,
            };
            if self.zst {
                return Some(self.free(CollectionOp::BoxNew).with_companion(companion));
            }
            return Some(
                self.definite_alloc(CollectionOp::BoxNew, self.elem_size())
                    .via(&["alloc::boxed::Box::new", "allocator::allocate"])
                    .with_companion(companion),
            );
        }

        None
    }
}
