//! Compiler-independent allocation effect domain, Layer 1 allocator terminals,
//! and Layer 2 standard library semantic models for HeapGuard, with the specs
//! ([`model_specs`]) that name the functions each model describes.

mod effects;
mod foreign;
mod spec;
mod stdlib;
mod terminals;
mod types;

#[doc(inline)]
pub use effects::{EffectSummary, ExtendedEffects, HeapEffects};
#[doc(inline)]
pub use foreign::{TargetLibc, is_pure_c_library_function};
#[doc(inline)]
pub use spec::{
    Model, ModelSpec, ModelTarget, NamePattern, Platform, PureCondition, TyPattern, model_specs,
};
#[doc(inline)]
pub use stdlib::{
    CallTypeContext, CollectTarget, CollectionModel, CollectionOp, CompanionKind, CompanionTiming,
    ContextNeeds, CountArg, CountRole, ElemCloneSource, ElementLayout, InPlaceCollect, ModelLookup,
    SemanticModel, SemanticModelSummary, SharedModel, SyncModel, TextModel, VecModel,
};
#[doc(inline)]
pub use terminals::{
    AllocatorTerminal, AllocatorTerminalKind, custom_allocator_terminal, normalize_def_path,
    normalize_def_path_cow, path_ends_with,
};
#[doc(inline)]
pub use types::{AbstractPredicate, AbstractSize, AllocationKind, UnresolvedReason};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effect_summary_lattice_laws() {
        let alloc = EffectSummary::definite(HeapEffects::ALLOCATE);
        let free = EffectSummary::bottom();
        let unknown = EffectSummary::unknown();

        // Join of definite allocation and allocation-free branch => may allocate, not must
        let merged = alloc.join(free);
        assert!(merged.may_allocate());
        assert!(!merged.must_allocate());
        assert!(!merged.incomplete);

        // Unknown + provable allocation are NOT mutually exclusive
        let combined = alloc.seq(unknown);
        assert!(combined.may_allocate());
        assert!(combined.must_allocate());
        assert!(combined.incomplete);

        let joined_unknown = alloc.join(unknown);
        assert!(joined_unknown.may_allocate());
        assert!(!joined_unknown.must_allocate());
        assert!(joined_unknown.incomplete);
    }

    #[test]
    fn normalize_def_paths() {
        assert_eq!(
            normalize_def_path("<alloc::vec::Vec<Operand, alloc::alloc::Global>>::push"),
            "alloc::vec::Vec::push"
        );
        assert_eq!(
            normalize_def_path("<alloc::sync::Arc<u64> as core::clone::Clone>::clone"),
            "alloc::sync::Arc::clone"
        );
        assert_eq!(
            normalize_def_path("alloc::boxed::Box::<u64>::new"),
            "alloc::boxed::Box::new"
        );
        assert_eq!(
            normalize_def_path(
                "schemars::_private::alloc::wtf8::<impl core::wtf8::Wtf8>::to_string_lossy"
            ),
            "alloc::wtf8::to_string_lossy"
        );
        assert_eq!(
            normalize_def_path("std::str::<impl str>::to_lowercase"),
            "alloc::str::to_lowercase"
        );
        // A `std` crate prints an item of `alloc` under the re-export of `std`, a `no_std` crate
        // under the re-export of `alloc`: both name the defining path.
        for (std_facade, alloc_facade, defining) in [
            (
                "std::ffi::CString::into_bytes",
                "alloc::ffi::CString::into_bytes",
                "alloc::ffi::c_str::CString::into_bytes",
            ),
            (
                "std::collections::VecDeque::<T>::new",
                "alloc::collections::VecDeque::<T>::new",
                "alloc::collections::vec_deque::VecDeque::new",
            ),
            // `std::rc` is the `rc` module of `alloc`, with its private functions.
            (
                "std::rc::rc_inner_layout_for_value_layout",
                "alloc::rc::rc_inner_layout_for_value_layout",
                "alloc::rc::rc_inner_layout_for_value_layout",
            ),
        ] {
            assert_eq!(normalize_def_path(std_facade), defining);
            assert_eq!(normalize_def_path(alloc_facade), defining);
        }
    }

    /// A function that the user names as an allocator takes its effect from its name.
    #[test]
    fn custom_allocators_take_their_effect_from_the_name() {
        for (path, effect) in [
            ("my_arena::arena_alloc", HeapEffects::ALLOCATE),
            ("my_arena::arena_dealloc", HeapEffects::DEALLOCATE),
            ("my_arena::free_block", HeapEffects::DEALLOCATE),
            ("my_arena::grow_block", HeapEffects::REALLOCATE),
            ("my_arena::realloc", HeapEffects::REALLOCATE),
        ] {
            let terminal = custom_allocator_terminal(path.to_owned());
            assert_eq!(
                (
                    terminal.kind,
                    terminal.effects,
                    terminal.canonical_name.as_ref()
                ),
                (
                    AllocatorTerminalKind::CustomAllocator,
                    EffectSummary::definite(effect),
                    path
                ),
                "{path}"
            );
        }
    }

    /// The semantic models read the facts of the call: a zero-sized element makes a buffer free,
    /// a known size is the size of the allocation, and a borrowed `Cow` or a `collect` without a
    /// model sends the call to the body.
    #[test]
    fn semantic_models_read_the_facts_of_the_call() {
        let sized = |bytes| CallTypeContext {
            elem_size: Some(bytes),
            ..CallTypeContext::default()
        };
        let box_new = SemanticModel::Vec(VecModel::BoxNew);
        let boxed = box_new.evaluate(&sized(8)).expect("a model of `Box::new`");
        assert!(boxed.effects.must_allocate());
        assert_eq!(boxed.size, AbstractSize::Exact(8));
        for (name, model, ctx) in [
            ("zero-sized box", box_new, sized(0)),
            (
                "zero-sized push",
                SemanticModel::Vec(VecModel::Push),
                sized(0),
            ),
            (
                "arc clone",
                SemanticModel::Shared(SharedModel::ArcClone),
                CallTypeContext::default(),
            ),
        ] {
            let summary = model.evaluate(&ctx).expect(name);
            assert!(summary.effects.is_allocation_free(), "{name}");
        }
        let shared = SemanticModel::Shared(SharedModel::ArcNew)
            .evaluate(&sized(8))
            .expect("a model of `Arc::new`");
        assert_eq!(
            shared.size,
            AbstractSize::Exact(24),
            "the counts and the payload"
        );
        for (name, model, ctx) in [
            (
                "borrowed cow",
                SemanticModel::Shared(SharedModel::CowToMut),
                CallTypeContext {
                    cow_borrowed_is_unmodeled: true,
                    ..CallTypeContext::default()
                },
            ),
            (
                "collect without a model",
                SemanticModel::Collection(CollectionModel::IterCollect),
                CallTypeContext {
                    collect_target: Some(CollectTarget::Unmodeled),
                    ..CallTypeContext::default()
                },
            ),
        ] {
            assert_eq!(model.evaluate(&ctx), None, "{name}");
        }
    }
}
