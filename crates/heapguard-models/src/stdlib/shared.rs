//! The models of the shared and borrowed owners: `Arc<T>`, `Rc<T>` and `Cow<B>`.

use super::{
    CollectionOp, CompanionKind, CompanionTiming, ElemCloneSource, Query, SemanticModelSummary,
};
use crate::types::{AbstractPredicate, AbstractSize};

impl Query<'_> {
    /// `Arc<T>` and `Rc<T>` construction and cloning.
    pub(super) fn shared(&self) -> Option<SemanticModelSummary> {
        if matches!(
            self.norm,
            "alloc::sync::Arc::clone" | "alloc::rc::Rc::clone"
        ) {
            let op = if self.norm.contains("Arc") {
                CollectionOp::ArcClone
            } else {
                CollectionOp::RcClone
            };
            return Some(Self::free(op));
        }

        if matches!(self.norm, "alloc::sync::Arc::new" | "alloc::rc::Rc::new") {
            let op = if self.norm.contains("Arc") {
                CollectionOp::ArcNew
            } else {
                CollectionOp::RcNew
            };
            // ArcInner/RcBox always has strong+weak refcounts (2 * usize = 16 bytes on 64-bit) + T
            let size = match self.ctx.elem_size {
                Some(bytes) => AbstractSize::Exact(bytes.saturating_add(16)),
                None => AbstractSize::Symbolic("2 * sizeof(usize) + sizeof(T)".into()),
            };
            return Some(
                Self::definite_alloc(op, size)
                    .via(&["alloc::boxed::Box::new", "allocator::allocate"]),
            );
        }

        // A shared payload is cloned into a new block: the clone of `T` runs when the block is
        // allocated, so its effects join the call.
        if matches!(
            self.norm,
            "alloc::sync::Arc::make_mut" | "alloc::rc::Rc::make_mut"
        ) {
            return Some(
                Self::conditional_alloc(
                    CollectionOp::ArcMakeMut,
                    self.elem_size(),
                    AbstractPredicate::InputDependent,
                )
                .via(&["alloc::boxed::Box::new", "allocator::allocate"])
                .with_companion(CompanionKind::ElemClone {
                    source: ElemCloneSource::FirstTypeArg,
                    timing: CompanionTiming::Always,
                }),
            );
        }

        None
    }

    /// `Cow<B>` conversions to the owned form.
    pub(super) fn cow(&self) -> Option<SemanticModelSummary> {
        if matches!(
            self.norm,
            "alloc::borrow::Cow::to_mut" | "alloc::borrow::Cow::into_owned"
        ) {
            if self.ctx.cow_borrowed_is_unmodeled {
                return None;
            }
            let op = if self.norm.ends_with("to_mut") {
                CollectionOp::CowToMut
            } else {
                CollectionOp::CowIntoOwned
            };
            if self.zst {
                return Some(Self::free(op));
            }
            return Some(
                Self::conditional_alloc(
                    op,
                    AbstractSize::Unknown,
                    AbstractPredicate::BorrowedVariant,
                )
                .via(&["ToOwned::to_owned", "allocator::allocate"]),
            );
        }

        None
    }
}
