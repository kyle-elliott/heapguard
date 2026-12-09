//! The models of the shared and borrowed owners: `Arc<T>`, `Rc<T>` and `Cow<B>`.

use super::{CollectionOp, Query, SemanticModelSummary};
use crate::effects::{EffectSummary, HeapEffects};
use crate::types::{AbstractCount, AbstractPredicate, AbstractSize, AllocationKind};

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
            return Some(self.model(
                op,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
            ));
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
                self.model(
                    op,
                    EffectSummary::definite(HeapEffects::ALLOCATE),
                    AllocationKind::Direct,
                    size,
                    AbstractPredicate::Always,
                    AbstractCount::One,
                )
                .via(&["alloc::boxed::Box::new", "allocator::allocate"]),
            );
        }

        if matches!(
            self.norm,
            "alloc::sync::Arc::make_mut" | "alloc::rc::Rc::make_mut"
        ) {
            return Some(
                self.model(
                    CollectionOp::ArcMakeMut,
                    EffectSummary::conditional(HeapEffects::ALLOCATE),
                    AllocationKind::Conditional,
                    self.elem_size(),
                    AbstractPredicate::InputDependent,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .via(&["alloc::boxed::Box::new", "allocator::allocate"]),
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
                    EffectSummary::conditional(HeapEffects::ALLOCATE),
                    AllocationKind::Conditional,
                    AbstractSize::Unknown,
                    AbstractPredicate::BorrowedVariant,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .via(&["ToOwned::to_owned", "allocator::allocate"]),
            );
        }

        None
    }
}
