//! The models of `Vec<T>`, its `RawVec` and `Box<T>`, and the buffer operations that the other
//! collections share with `Vec`.

use super::{
    Call, CollectionOp, CompanionKind, CompanionTiming, ContextNeeds, ElemCloneSource,
    SemanticModelSummary,
};
use crate::effects::{EffectSummary, HeapEffects};
use crate::types::AbstractPredicate;

/// The models of `Vec<T>`, `RawVec` and `Box<T>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VecModel {
    /// `Vec::new`, `new_in` and `default`: never allocate.
    New,
    /// `Vec::with_capacity(n)`: allocates unless `n` or the element is zero.
    WithCapacity,
    /// `Vec::push_within_capacity`: never allocates.
    PushWithinCapacity,
    /// `Vec::push`, `push_mut` and `insert`: grow when the capacity is exhausted.
    Push,
    /// `Vec::reserve` and `reserve_exact`: grow when the spare capacity is short.
    Reserve,
    /// The `clear` of a `Vec`, `String`, `VecDeque` or `HashSet`: keeps the buffer and drops the
    /// elements.
    Clear,
    /// The `truncate` of a `Vec`, `String` or `VecDeque`: keeps the buffer and drops the elements
    /// past the new length.
    Truncate,
    /// `Vec::pop`, `swap_remove`, `remove` and the pops of a `VecDeque`: never allocate.
    Pop,
    /// `Vec::extend_from_slice`: grows by the slice and clones its elements.
    ExtendFromSlice,
    /// `Vec::extend`: grows by an iterator, whose `next` it calls, and drops the iterator.
    Extend,
    /// `Vec::append`: grows by the other vector.
    Append,
    /// `Vec::resize`: grows to the new length with clones of the value, or drops the elements
    /// past it and the value.
    Resize,
    /// `Vec::resize_with`: grows to the new length with the values of the closure, or drops the
    /// elements past it.
    ResizeWith,
    /// `shrink_to_fit` and `shrink_to` of a `Vec` or `VecDeque`: may reallocate to a smaller
    /// buffer.
    Shrink,
    /// `<Vec<T> as Clone>::clone`: allocates a buffer of the same length and clones the elements.
    Clone,
    /// `<[T]>::into_vec`: moves the buffer of the box into the vector.
    BoxedSliceIntoVec,
    /// `vec![elem; n]` (`alloc::vec::from_elem`): allocates `n` elements, and drops `elem` when
    /// `n` is zero.
    FromElem,
    /// The growth of a `RawVec<T>`, when the walk enters it.
    RawVecGrow,
    /// The growth of a `RawVecInner<A>`, which optimized MIR calls once it inlines `RawVec<T, A>`:
    /// its one type argument is the allocator, so the size of an element is unknown.
    RawVecInnerGrow,
    /// `Box::new` and the other constructors of a box: allocate unless the payload is zero-sized.
    BoxNew,
    /// `Box::try_new` and `try_new_uninit_in`: allocate like [`VecModel::BoxNew`], and return
    /// the failure of the allocation instead of aborting.
    BoxTryNew,
    /// `<Box<T> as Clone>::clone`: allocates and clones the payload.
    BoxClone,
}

impl VecModel {
    /// The summary of the call of [`Call`].
    pub(super) fn evaluate(self, call: &Call<'_>) -> SemanticModelSummary {
        match self {
            Self::New => SemanticModelSummary::free(CollectionOp::VecNew),
            Self::WithCapacity => call.with_capacity(
                CollectionOp::VecWithCapacity,
                &["RawVec::with_capacity_in", "allocator::allocate"],
            ),
            Self::PushWithinCapacity => {
                SemanticModelSummary::free(CollectionOp::VecPushWithinCapacity)
            }
            Self::Push => call.grow(
                CollectionOp::VecPush,
                &["RawVec::grow_one", "allocator::allocate"],
            ),
            Self::Reserve => call.reserve(
                CollectionOp::VecReserve,
                &["RawVec::reserve", "allocator::allocate"],
            ),
            Self::Clear => SemanticModelSummary::free(CollectionOp::VecClear)
                .with_companion(CompanionKind::ElemDrop { type_args: 1 }),
            Self::Truncate => SemanticModelSummary::free(CollectionOp::VecTruncate)
                .with_companion(CompanionKind::ElemDrop { type_args: 1 }),
            Self::Pop => SemanticModelSummary::free(CollectionOp::VecPop),
            Self::ExtendFromSlice => call
                .grow(
                    CollectionOp::VecExtendFromSlice,
                    &["RawVec::reserve", "allocator::allocate"],
                )
                .with_companion(CompanionKind::ElemClone {
                    source: ElemCloneSource::InputSliceElem(1),
                    timing: CompanionTiming::IfProvenFree,
                }),
            Self::Extend => call
                .grow(
                    CollectionOp::VecExtend,
                    &["RawVec::reserve", "allocator::allocate"],
                )
                .with_companion(CompanionKind::IntoIterNext { arg_idx: 1 })
                .with_companion(CompanionKind::IterDrop {
                    arg_idx: 1,
                    items: false,
                }),
            Self::Append => call.grow(
                CollectionOp::VecExtend,
                &["RawVec::reserve", "allocator::allocate"],
            ),
            Self::Resize => call
                .grow(
                    CollectionOp::VecResize,
                    &["RawVec::reserve", "allocator::allocate"],
                )
                .with_companion(CompanionKind::ElemClone {
                    source: ElemCloneSource::InputParam(2),
                    timing: CompanionTiming::IfProvenFree,
                })
                .with_companion(CompanionKind::ElemDrop { type_args: 1 }),
            Self::ResizeWith => call
                .grow(
                    CollectionOp::VecResize,
                    &["RawVec::reserve", "allocator::allocate"],
                )
                .with_companion(CompanionKind::FnMutArg {
                    arg_idx: 2,
                    timing: CompanionTiming::IfProvenFree,
                })
                .with_companion(CompanionKind::ElemDrop { type_args: 1 }),
            Self::Shrink => call.shrink(CollectionOp::VecShrink),
            Self::Clone => clone_of_first_type_arg(
                call,
                SemanticModelSummary::conditional_alloc(
                    CollectionOp::VecClone,
                    call.ctx.elem_type_size(),
                    AbstractPredicate::NonEmptyInput,
                )
                .via(&["RawVec::with_capacity_in", "allocator::allocate"]),
            ),
            // `Box<[T]>::into_vec` transfers ownership of the existing heap buffer without
            // allocating.
            Self::BoxedSliceIntoVec => SemanticModelSummary::free(CollectionOp::ZeroAllocMove),
            Self::FromElem => {
                let companion = CompanionKind::ElemClone {
                    source: ElemCloneSource::InputParam(0),
                    timing: CompanionTiming::IfModelFree,
                };
                let drop = CompanionKind::ElemDrop { type_args: 1 };
                if call.zst {
                    return SemanticModelSummary::free(CollectionOp::VecFromElem)
                        .with_companion(companion)
                        .with_companion(drop);
                }
                // The walk refines a constant count at the call.
                SemanticModelSummary::new(
                    CollectionOp::VecFromElem,
                    EffectSummary::conditional(HeapEffects::ALLOCATE),
                    call.ctx.elem_type_size(),
                    AbstractPredicate::InputDependent,
                )
                .via(&["allocator::allocate"])
                .with_companion(companion)
                .with_companion(drop)
            }
            Self::RawVecGrow | Self::RawVecInnerGrow => {
                call.grow(CollectionOp::RawVecGrow, &["allocator::allocate"])
            }
            Self::BoxNew => box_new(call),
            Self::BoxTryNew => box_new(call).fallible(),
            Self::BoxClone => clone_of_first_type_arg(
                call,
                SemanticModelSummary::definite_alloc(
                    CollectionOp::BoxNew,
                    call.ctx.elem_type_size(),
                )
                .via(&["alloc::boxed::Box::new", "allocator::allocate"]),
            ),
        }
    }

    /// The facts of the call that [`VecModel::evaluate`] and the walk read.
    pub(super) const fn context_needs(self) -> ContextNeeds {
        match self {
            // The argument of `RawVecInner<A>` is the allocator, not the element.
            Self::RawVecInnerGrow => ContextNeeds::empty(),
            _ => ContextNeeds::ELEM_LAYOUT,
        }
    }
}

/// The allocation of a box: free for a zero-sized payload.
fn box_new(call: &Call<'_>) -> SemanticModelSummary {
    if call.zst {
        return SemanticModelSummary::free(CollectionOp::BoxNew);
    }
    SemanticModelSummary::definite_alloc(CollectionOp::BoxNew, call.ctx.elem_type_size())
        .via(&["alloc::alloc::exchange_malloc", "allocator::allocate"])
}

/// `model`, the clone of a buffer of the first type argument, with the clone of each element as
/// its companion: free for zero-sized elements.
fn clone_of_first_type_arg(call: &Call<'_>, model: SemanticModelSummary) -> SemanticModelSummary {
    let companion = CompanionKind::ElemClone {
        source: ElemCloneSource::FirstTypeArg,
        timing: CompanionTiming::IfModelFree,
    };
    if call.zst {
        return SemanticModelSummary::free(model.op).with_companion(companion);
    }
    model.with_companion(companion)
}
