//! The models of `std::sync` and `std::thread`: the one-time initialization of `Once` and
//! `LazyLock`, and the creation of a thread, its handle and the waiter of a channel.

use super::{CollectionOp, CompanionKind, SemanticModelSummary};
use crate::effects::{EffectSummary, HeapEffects};
use crate::types::{AbstractPredicate, AbstractSize};

/// The models of `Once`, `LazyLock` and the creation of threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncModel {
    /// `Once::call_once` and `Once::call_once_force` run their closure at most once and allocate
    /// nothing themselves. Their companion is the closure: the walk would otherwise stop at the
    /// `&mut dyn FnMut` callback of `std::sys::sync::once::Once::call`, which has no MIR.
    OnceCall,
    /// `LazyLock::force` and `<LazyLock as Deref>::deref` run the initializer at most once, their
    /// companion.
    LazyForce,
    /// `Thread::new` allocates the `Arc` of the data of a thread handle (in the `System`
    /// allocator) and may grow the name into a C string; the waiter context of a channel
    /// (`mpmc::context::Context::new`) allocates its `Arc` with the handle of the current thread.
    /// `std` ships them without MIR.
    ThreadHandle,
    /// `std::thread::spawnhook::run_spawn_hooks` collects the closures that the spawn hooks of the
    /// thread return into a `Vec`, which allocates when a hook exists. Only the unstable
    /// `add_spawn_hook` registers hooks (libtest does), and the model does not see what they run.
    SpawnHooks,
    /// `pthread_create` (`std::sys::thread::unix::Thread::new`) allocates the thread-local storage
    /// of a new thread with the C allocator when it maps a new stack; a failure drops the boxed
    /// start of the thread.
    PthreadCreate,
}

impl SyncModel {
    /// The summary of a call: these models read no fact of it.
    pub(super) fn evaluate(self) -> SemanticModelSummary {
        match self {
            Self::OnceCall => SemanticModelSummary::free(CollectionOp::OnceInit)
                .with_companion(CompanionKind::FnOnceArg { arg_idx: 1 }),
            Self::LazyForce => SemanticModelSummary::free(CollectionOp::OnceInit)
                .with_companion(CompanionKind::LazyInit),
            Self::ThreadHandle => SemanticModelSummary::new(
                CollectionOp::ArcNew,
                EffectSummary::definite(HeapEffects::ALLOCATE)
                    .seq_conditional(EffectSummary::conditional(HeapEffects::REALLOCATE)),
                AbstractSize::Unknown,
                AbstractPredicate::Always,
            )
            .via(&["alloc::sync::Arc::new", "allocator::allocate"]),
            Self::SpawnHooks => SemanticModelSummary::conditional_alloc(
                CollectionOp::IoAlloc,
                AbstractSize::Unknown,
                AbstractPredicate::InputDependent,
            )
            .via(&["alloc::vec::Vec::from_iter", "allocator::allocate"]),
            Self::PthreadCreate => SemanticModelSummary::new(
                CollectionOp::IoAlloc,
                EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::DEALLOCATE),
                AbstractSize::Unknown,
                AbstractPredicate::InputDependent,
            )
            .via(&["libc::pthread_create", "allocator::allocate"]),
        }
    }
}
