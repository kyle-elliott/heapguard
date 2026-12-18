//! The models of `std::sync` and `std::thread`: the one-time initialization of `Once` and
//! `LazyLock`, and the creation of a thread, its handle and the waiter of a channel.

use super::{CollectionOp, CompanionKind, Query, SemanticModelSummary};
use crate::effects::{EffectSummary, HeapEffects};
use crate::types::{AbstractPredicate, AbstractSize};

impl Query<'_> {
    /// `Once::call_once`, `Once::call_once_force`, `LazyLock::force` and `LazyLock::deref` run
    /// their initializer at most once and allocate nothing themselves. Their companion is the
    /// initializer: the walk would otherwise stop at the `&mut dyn FnMut` callback of
    /// `std::sys::sync::once::Once::call`, which has no MIR.
    pub(super) fn once(&self) -> Option<SemanticModelSummary> {
        if matches!(
            self.norm,
            "std::sync::Once::call_once"
                | "std::sync::Once::call_once_force"
                | "std::sync::once::Once::call_once"
                | "std::sync::once::Once::call_once_force"
        ) {
            return Some(
                Self::free(CollectionOp::OnceInit)
                    .with_companion(CompanionKind::FnOnceArg { arg_idx: 1 }),
            );
        }

        let lazy_deref = (self.def_path.starts_with("<std::sync::LazyLock<")
            || self
                .def_path
                .starts_with("<std::sync::lazy_lock::LazyLock<"))
            && self.def_path.ends_with(" as std::ops::Deref>::deref");
        if lazy_deref
            || matches!(
                self.norm,
                "std::sync::LazyLock::force" | "std::sync::lazy_lock::LazyLock::force"
            )
        {
            return Some(
                Self::free(CollectionOp::OnceInit).with_companion(CompanionKind::LazyInit),
            );
        }

        None
    }

    /// The functions of the creation of a thread that `std` ships without MIR.
    pub(super) fn threads(&self) -> Option<SemanticModelSummary> {
        match self.norm {
            // `Thread::new` allocates the `Arc` of the data of a thread handle (in the `System`
            // allocator) and may grow the name into a C string; the waiter context of a channel
            // allocates its `Arc` with the handle of the current thread.
            "std::thread::Thread::new" | "std::sync::mpmc::context::Context::new" => Some(
                Self::model(
                    CollectionOp::ArcNew,
                    EffectSummary::definite(HeapEffects::ALLOCATE)
                        .seq_conditional(EffectSummary::conditional(HeapEffects::REALLOCATE)),
                    AbstractSize::Unknown,
                    AbstractPredicate::Always,
                )
                .via(&["alloc::sync::Arc::new", "allocator::allocate"]),
            ),
            // Collects the closures that the spawn hooks of the thread return into a `Vec`, which
            // allocates when a hook exists. Only the unstable `add_spawn_hook` registers hooks
            // (libtest does), and the model does not see what they run.
            "std::thread::spawnhook::run_spawn_hooks" => Some(
                Self::conditional_alloc(
                    CollectionOp::IoAlloc,
                    AbstractSize::Unknown,
                    AbstractPredicate::InputDependent,
                )
                .via(&["alloc::vec::Vec::from_iter", "allocator::allocate"]),
            ),
            // `pthread_create` allocates the thread-local storage of a new thread with the C
            // allocator when it maps a new stack; a failure drops the boxed start of the thread.
            "std::sys::thread::unix::Thread::new" => Some(
                Self::model(
                    CollectionOp::IoAlloc,
                    EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::DEALLOCATE),
                    AbstractSize::Unknown,
                    AbstractPredicate::InputDependent,
                )
                .via(&["libc::pthread_create", "allocator::allocate"]),
            ),
            _ => None,
        }
    }
}
