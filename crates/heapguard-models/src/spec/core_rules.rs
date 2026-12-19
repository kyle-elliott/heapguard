//! The specs of `core` and of the panic helpers of the standard library. A function of `core`
//! is pure when its type arguments are primitive and pure `core` types (`core` cannot depend on
//! `alloc` or `std`, so only a type argument can bring an allocating implementation), and pure
//! whatever its arguments in a leaf module whose functions call no trait method of a generic type,
//! except those that default, drop or hash a value of their type argument (not `pin`: the methods
//! of `Pin` deref the pointer of their type argument). Its body decides where it may reach
//! allocating code that its type arguments do not show: an allocator trait, a clone, a collect, a
//! drop, formatting (`fmt::write` calls the writer and the `Display` of each argument; a formatter
//! writes into the writer that it is built over; the formatting of `io::Error` formats a custom
//! error through its `dyn Error` and an OS error through a function that `std` installs), or the
//! poll of a future.

use super::TyPattern::Adt;
use super::{Model, ModelSpec, ModelTarget, NamePattern, PureCondition, TraitImpls, impl_of, item};

/// Never uses the heap.
const PURE: Model = Model::Pure(PureCondition::Always);

/// The specs of the functions of `core`.
pub(super) const CORE_SPECS: &[ModelSpec] = &[
    ModelSpec::new(
        ModelTarget::Crate("core"),
        Model::Pure(PureCondition::CoreTypeArgs),
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "core::any",
            except: &[],
            trait_impls: TraitImpls::Excluded,
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "core::arch",
            except: &[],
            trait_impls: TraitImpls::Excluded,
        },
        PURE,
    ),
    // The intrinsics of the architectures, which `core::arch` re-exports.
    ModelSpec::new(
        ModelTarget::Module {
            path: "core::core_arch",
            except: &[],
            trait_impls: TraitImpls::Excluded,
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "core::hint",
            except: &[],
            trait_impls: TraitImpls::Excluded,
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "core::marker",
            except: &[],
            trait_impls: TraitImpls::Excluded,
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "core::mem",
            except: &[
                "core::mem::take",
                "core::mem::drop",
                "core::mem::ManuallyDrop::drop",
                "core::mem::MaybeUninit::assume_init_drop",
            ],
            trait_impls: TraitImpls::Excluded,
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "core::ptr",
            except: &["core::ptr::drop_glue", "core::ptr::hash"],
            trait_impls: TraitImpls::Excluded,
        },
        PURE,
    ),
    // The portable SIMD types, which `core::simd` re-exports.
    ModelSpec::new(
        ModelTarget::Module {
            path: "core::core_simd",
            except: &[],
            trait_impls: TraitImpls::Excluded,
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "core::sync::atomic",
            except: &[],
            trait_impls: TraitImpls::Excluded,
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Named {
            scope: "core",
            name: NamePattern::Exact("collect"),
        },
        Model::BodyDecides,
    ),
    ModelSpec::new(
        ModelTarget::Named {
            scope: "core",
            name: NamePattern::Exact("from_iter"),
        },
        Model::BodyDecides,
    ),
    ModelSpec::new(
        ModelTarget::Named {
            scope: "core",
            name: NamePattern::Exact("clone"),
        },
        Model::BodyDecides,
    ),
    ModelSpec::new(
        ModelTarget::Named {
            scope: "core",
            name: NamePattern::Exact("drop_in_place"),
        },
        Model::BodyDecides,
    ),
    item("std::fmt::Display::fmt", Model::BodyDecides),
    item("std::fmt::Debug::fmt", Model::BodyDecides),
    ModelSpec::new(
        ModelTarget::Module {
            path: "core::alloc",
            except: &[],
            trait_impls: TraitImpls::All,
        },
        Model::BodyDecides,
    ),
    item("std::future::Future::poll", Model::BodyDecides),
    impl_of(
        "std::fmt::Display",
        "fmt",
        Adt("std::io::Error"),
        Model::BodyDecides,
    ),
    impl_of(
        "std::fmt::Debug",
        "fmt",
        Adt("std::io::Error"),
        Model::BodyDecides,
    ),
    item("std::fmt::write", Model::BodyDecides),
    item("std::fmt::Write::write_str", Model::BodyDecides),
    item("std::fmt::Write::write_char", Model::BodyDecides),
    item("std::fmt::Write::write_fmt", Model::BodyDecides),
    item("std::fmt::Formatter::new", Model::BodyDecides),
    item(
        "std::fmt::FormattingOptions::create_formatter",
        Model::BodyDecides,
    ),
];

/// The cold panic, assertion and allocation-failure entry points of the standard library, and the
/// abort messages on their way.
pub(super) const PANIC_SPECS: &[ModelSpec] = &[
    ModelSpec::new(
        ModelTarget::Module {
            path: "core::panicking",
            except: &[],
            trait_impls: TraitImpls::All,
        },
        Model::Panic,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "alloc::panicking",
            except: &[],
            trait_impls: TraitImpls::All,
        },
        Model::Panic,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "std::panicking",
            except: &[],
            trait_impls: TraitImpls::All,
        },
        Model::Panic,
    ),
    ModelSpec::new(
        ModelTarget::Named {
            scope: "core",
            name: NamePattern::Prefix("panic_"),
        },
        Model::Panic,
    ),
    ModelSpec::new(
        ModelTarget::Named {
            scope: "alloc",
            name: NamePattern::Prefix("panic_"),
        },
        Model::Panic,
    ),
    ModelSpec::new(
        ModelTarget::Named {
            scope: "std",
            name: NamePattern::Prefix("panic_"),
        },
        Model::Panic,
    ),
    ModelSpec::new(
        ModelTarget::Named {
            scope: "core",
            name: NamePattern::Exact("unwrap_failed"),
        },
        Model::Panic,
    ),
    ModelSpec::new(
        ModelTarget::Named {
            scope: "core",
            name: NamePattern::Exact("expect_failed"),
        },
        Model::Panic,
    ),
    ModelSpec::new(
        ModelTarget::Named {
            scope: "core",
            name: NamePattern::Exact("assert_failed"),
        },
        Model::Panic,
    ),
    // The checks of the indices of `Vec` (`split_off`, `insert`, `remove`), each a function
    // `assert_failed` in the body of its method.
    ModelSpec::new(
        ModelTarget::Named {
            scope: "alloc",
            name: NamePattern::Exact("assert_failed"),
        },
        Model::Panic,
    ),
    // The failures of the checks of `core` that ship without MIR: an index range of a slice or
    // a string out of bounds or off a char boundary, two slices of different lengths in
    // `copy_from_slice`, the overflow of the `strict_` arithmetic.
    ModelSpec::new(
        ModelTarget::Named {
            scope: "core",
            name: NamePattern::Exact("slice_index_fail"),
        },
        Model::Panic,
    ),
    ModelSpec::new(
        ModelTarget::Named {
            scope: "core::slice::index",
            name: NamePattern::Exact("report"),
        },
        Model::Panic,
    ),
    ModelSpec::new(
        ModelTarget::Named {
            scope: "core",
            name: NamePattern::Exact("slice_error_fail"),
        },
        Model::Panic,
    ),
    ModelSpec::new(
        ModelTarget::Named {
            scope: "core",
            name: NamePattern::Exact("len_mismatch_fail"),
        },
        Model::Panic,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "core::num::imp::overflow_panic",
            except: &[],
            trait_impls: TraitImpls::All,
        },
        Model::Panic,
    ),
    item("std::alloc::handle_alloc_error", Model::Panic),
    item("std::panic::resume_unwind", Model::Panic),
];

/// The calls that return a compile-time `TypeId`: `Any::type_id` and `Error::type_id` of a trait
/// object.
pub(super) const CONSTANT_SPECS: &[ModelSpec] = &[
    item("std::any::Any::type_id", Model::Omitted),
    item("std::error::Error::type_id", Model::Omitted),
];
