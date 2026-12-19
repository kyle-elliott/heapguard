//! Compiler-independent allocation effect domain, Layer 1 allocator terminals,
//! and Layer 2 standard library semantic models for HeapGuard, with the specs
//! ([`model_specs`]) that name the functions each model describes.

mod effects;
mod foreign;
mod pure;
mod spec;
mod stdlib;
mod terminals;
mod types;

#[doc(inline)]
pub use effects::{
    EffectSummary, ExtendedEffects, HeapEffects, classify_extended_effects, is_stdlib_panic_path,
};
#[doc(inline)]
pub use foreign::{TargetLibc, is_pure_c_library_function, is_pure_foreign_function};
#[doc(inline)]
pub use pure::{CorePurity, core_purity, is_pure_stdlib_path};
#[doc(inline)]
pub use spec::{
    Model, ModelSpec, ModelTarget, NamePattern, Platform, PureCondition, TyPattern, model_specs,
};
#[doc(inline)]
pub use stdlib::{
    CallTypeContext, CollectTarget, CollectionModel, CollectionOp, CompanionKind, CompanionTiming,
    ContextNeeds, CountArg, CountRole, ElemCloneSource, ElementLayout, InPlaceCollect, ModelLookup,
    ModelRegistry, SemanticModel, SemanticModelSummary, SharedModel, SyncModel, TextModel,
    VecModel, has_dependency_models,
};
#[doc(inline)]
pub use terminals::{
    AllocatorTerminal, AllocatorTerminalKind, match_allocator_terminal, normalize_def_path,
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

    /// The Layer 2 model of `path` under `ctx`.
    fn semantic(path: &str, ctx: &CallTypeContext) -> Option<SemanticModelSummary> {
        match ModelRegistry::default().lookup(path, None, ctx)? {
            ModelLookup::Semantic(model) => Some(model),
            ModelLookup::Terminal(_) => None,
        }
    }

    #[test]
    fn layer2_extended_stdlib_models() {
        let ctx = CallTypeContext::default();
        for path in [
            "std::str::<impl str>::to_lowercase",
            "std::string::String::from_utf8_lossy",
            "schemars::_private::alloc::wtf8::<impl core::wtf8::Wtf8>::to_string_lossy",
            "alloc::ffi::c_str::<impl std::ffi::CStr>::to_string_lossy",
            "std::fs::DirEntry::path",
            "<std::fs::ReadDir as std::iter::Iterator>::next",
        ] {
            let model =
                semantic(path, &ctx).unwrap_or_else(|| panic!("expected stdlib model for {path}"));
            assert!(
                model.effects.may_allocate(),
                "expected {path} to may-allocate"
            );
        }
    }

    #[test]
    fn layer1_allocator_terminals() {
        let reg = ModelRegistry::default();
        let ctx = CallTypeContext::default();

        let alloc = reg.lookup("alloc::alloc::alloc", None, &ctx).unwrap();
        assert!(matches!(
            alloc,
            ModelLookup::Terminal(t) if t.effects.must_allocate()
        ));

        // A `std` crate prints the helpers of `Global` under the `std` facade; each `_impl` runs
        // its `_runtime` variant through `const_eval_select`.
        for (path, effect) in [
            (
                "std::alloc::Global::alloc_impl_runtime",
                HeapEffects::ALLOCATE,
            ),
            (
                "std::alloc::Global::grow_impl_runtime",
                HeapEffects::REALLOCATE,
            ),
            ("std::alloc::Global::shrink_impl", HeapEffects::REALLOCATE),
            (
                "std::alloc::Global::shrink_impl_runtime",
                HeapEffects::REALLOCATE,
            ),
            (
                "std::alloc::Global::deallocate_impl",
                HeapEffects::DEALLOCATE,
            ),
            (
                "std::alloc::Global::deallocate_impl_runtime",
                HeapEffects::DEALLOCATE,
            ),
        ] {
            assert!(
                matches!(
                    reg.lookup(path, None, &ctx),
                    Some(ModelLookup::Terminal(t)) if t.effects == EffectSummary::definite(effect)
                ),
                "`{path}` is not a terminal of {effect:?}"
            );
        }

        let shim = reg.lookup("some_fn", Some("__rust_realloc"), &ctx).unwrap();
        assert!(matches!(
            shim,
            ModelLookup::Terminal(t) if t.effects.may_reallocate()
        ));

        let custom_reg = ModelRegistry::new(vec!["my_arena::arena_alloc".into()]);
        let custom = custom_reg
            .lookup("my_arena::arena_alloc", None, &ctx)
            .unwrap();
        assert!(matches!(
            custom,
            ModelLookup::Terminal(t) if t.kind == AllocatorTerminalKind::CustomAllocator
        ));
    }

    #[test]
    fn layer2_stdlib_models_respect_zst_and_sizes() {
        // Box::new(42u64) => 8 bytes direct allocation
        let box_u64 = semantic(
            "alloc::boxed::Box::<u64>::new",
            &CallTypeContext {
                elem_size: Some(8),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(box_u64.effects.must_allocate());
        assert_eq!(box_u64.size, AbstractSize::Exact(8));

        // Box::new(()) => ZST => allocation-free!
        let box_zst = semantic(
            "alloc::boxed::Box::<()>::new",
            &CallTypeContext {
                elem_size: Some(0),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(box_zst.effects.is_allocation_free());

        // Arc::clone => allocation-free
        let arc_clone = semantic(
            "<alloc::sync::Arc<String> as core::clone::Clone>::clone",
            &CallTypeContext::default(),
        )
        .unwrap();
        assert!(arc_clone.effects.is_allocation_free());

        // Box<dyn Error> / Box<Path> / Box<str> / Vec / OsString / proc_macro models.
        for path in [
            "std::boxed::convert::<impl std::convert::From<&str> for std::boxed::Box<(dyn std::error::Error + 'static)>>::from",
            "std::path::<impl std::convert::From<&std::path::Path> for std::boxed::Box<std::path::Path>>::from",
            "std::string::<impl std::convert::From<std::string::String> for std::boxed::Box<str>>::from",
            "<std::vec::Vec<u8> as std::convert::From<&str>>::from",
            "<std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide",
            "<proc_macro::Ident as std::fmt::Display>::fmt",
        ] {
            let m = semantic(path, &CallTypeContext::default())
                .unwrap_or_else(|| panic!("expected model for {path}"));
            assert!(m.effects.may_allocate(), "{path} should may_allocate");
        }
        assert!(
            semantic("proc_macro::Punct::new", &CallTypeContext::default())
                .expect("proc_macro::Punct::new modeled")
                .effects
                .is_allocation_free()
        );
        assert_eq!(
            semantic(
                "<proc_macro::bridge::client::TokenStream as std::ops::Drop>::drop",
                &CallTypeContext::default()
            )
            .expect("proc_macro TokenStream::drop modeled")
            .allocation_kind(),
            AllocationKind::Deallocation
        );
    }
}
