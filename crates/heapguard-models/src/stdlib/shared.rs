//! The models of the shared and borrowed owners: `Arc<T>`, `Rc<T>` and `Cow<B>`.

use super::{
    Call, CollectionOp, CompanionKind, CompanionTiming, ContextNeeds, ElemCloneSource,
    SemanticModelSummary,
};
use crate::types::{AbstractPredicate, AbstractSize};

/// The models of `Arc<T>`, `Rc<T>` and `Cow<B>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SharedModel {
    /// `<Arc<T> as Clone>::clone`: bumps the count.
    ArcClone,
    /// `<Rc<T> as Clone>::clone`: bumps the count.
    RcClone,
    /// `Arc::new`: allocates the shared block.
    ArcNew,
    /// `Rc::new`: allocates the shared block.
    RcNew,
    /// `Arc::make_mut`: a shared payload is cloned into a new block, and one with weak
    /// references moved into one. The clone of `T` runs when the block is allocated, so its
    /// effects join the call. The old `Arc` that it releases may be the last one by then (the
    /// other owners drop theirs meanwhile), which drops `T` and frees the block, and so may the
    /// weak reference of a moved payload.
    ArcMakeMut,
    /// `Rc::make_mut`: a shared payload is cloned into a new block, and one with weak references
    /// moved into one. The old `Rc` that it releases has another owner, and the weak references
    /// keep a moved block.
    RcMakeMut,
    /// `Cow::to_mut`: allocates when the value is borrowed.
    CowToMut,
    /// `Cow::into_owned`: allocates when the value is borrowed.
    CowIntoOwned,
}

impl SharedModel {
    /// The summary of the call of [`Call`]; `None` for a `Cow` of a borrowed type without a
    /// model, whose `<B as ToOwned>::to_owned` the walk reads.
    pub(super) fn evaluate(self, call: &Call<'_>) -> Option<SemanticModelSummary> {
        Some(match self {
            Self::ArcClone => SemanticModelSummary::free(CollectionOp::ArcClone),
            Self::RcClone => SemanticModelSummary::free(CollectionOp::RcClone),
            Self::ArcNew => shared_block(call, CollectionOp::ArcNew),
            Self::RcNew => shared_block(call, CollectionOp::RcNew),
            Self::ArcMakeMut => make_mut(call)
                .frees_buffer()
                .with_companion(CompanionKind::ElemDrop { type_args: 1 }),
            Self::RcMakeMut => make_mut(call),
            Self::CowToMut => return cow(call, CollectionOp::CowToMut),
            Self::CowIntoOwned => return cow(call, CollectionOp::CowIntoOwned),
        })
    }

    /// The facts of the call that [`SharedModel::evaluate`] and the walk read.
    pub(super) const fn context_needs(self) -> ContextNeeds {
        match self {
            // A string or a path owns bytes, whose count the call does not know: its unsized
            // type is no element, so only a borrowed slice gives a layout.
            Self::CowToMut | Self::CowIntoOwned => ContextNeeds::COW_BORROWED,
            Self::ArcClone
            | Self::RcClone
            | Self::ArcNew
            | Self::RcNew
            | Self::ArcMakeMut
            | Self::RcMakeMut => ContextNeeds::ELEM_LAYOUT,
        }
    }
}

/// The clone of a shared payload into a new block by `make_mut`, with the clone of `T`.
fn make_mut(call: &Call<'_>) -> SemanticModelSummary {
    SemanticModelSummary::conditional_alloc(
        CollectionOp::ArcMakeMut,
        call.ctx.elem_type_size(),
        AbstractPredicate::InputDependent,
    )
    .via(&["alloc::boxed::Box::new", "allocator::allocate"])
    .with_companion(CompanionKind::ElemClone {
        source: ElemCloneSource::FirstTypeArg,
        timing: CompanionTiming::Always,
    })
}

/// The allocation of the shared block of `op`: the strong and weak counts (2 * `usize`, 16 bytes
/// on 64-bit targets) and the payload.
fn shared_block(call: &Call<'_>, op: CollectionOp) -> SemanticModelSummary {
    let size = match call.ctx.elem_size {
        Some(bytes) => AbstractSize::Exact(bytes.saturating_add(16)),
        None => AbstractSize::Symbolic(std::borrow::Cow::Borrowed("2 * sizeof(usize) + sizeof(T)")),
    };
    SemanticModelSummary::definite_alloc(op, size)
        .via(&["alloc::boxed::Box::new", "allocator::allocate"])
}

/// The conversion of a `Cow` to its owned form, `op`.
fn cow(call: &Call<'_>, op: CollectionOp) -> Option<SemanticModelSummary> {
    if call.ctx.cow_borrowed_is_unmodeled {
        return None;
    }
    if call.zst {
        return Some(SemanticModelSummary::free(op));
    }
    Some(
        SemanticModelSummary::conditional_alloc(
            op,
            AbstractSize::Unknown,
            AbstractPredicate::BorrowedVariant,
        )
        .via(&["ToOwned::to_owned", "allocator::allocate"]),
    )
}
