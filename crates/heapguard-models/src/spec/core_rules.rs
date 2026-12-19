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
use super::{Model, ModelSpec, ModelTarget, NamePattern, PureCondition, impl_of, item};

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
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "core::arch",
            except: &[],
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "core::hint",
            except: &[],
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "core::marker",
            except: &[],
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "core::mem",
            except: &[
                "take",
                "drop",
                "ManuallyDrop::drop",
                "MaybeUninit::assume_init_drop",
            ],
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "core::ptr",
            except: &["drop_glue", "hash"],
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "core::simd",
            except: &[],
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "core::sync::atomic",
            except: &[],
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
        },
        Model::Panic,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "alloc::panicking",
            except: &[],
        },
        Model::Panic,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "std::panicking",
            except: &[],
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
    item("std::alloc::handle_alloc_error", Model::Panic),
    item("std::panic::resume_unwind", Model::Panic),
];

/// The calls that return a compile-time `TypeId`: `Any::type_id` and `Error::type_id` of a trait
/// object.
pub(super) const CONSTANT_SPECS: &[ModelSpec] = &[
    item("std::any::Any::type_id", Model::Omitted),
    item("std::error::Error::type_id", Model::Omitted),
];
