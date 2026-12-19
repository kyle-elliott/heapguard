//! The specs of the extended effects of a call: atomics, locks, blocking calls, panics and I/O of
//! the standard library and of `parking_lot`. Every panic helper ([`Model::Panic`]) also has the
//! `PANIC` effect. A function of another crate gets the effects of the calls that it makes.

use super::TyPattern::Adt;
use super::{Model, ModelSpec, ModelTarget, NamePattern, TraitImpls, impl_of, item};
use crate::effects::ExtendedEffects;

/// An atomic memory operation.
const ATOMIC: Model = Model::Extended(ExtendedEffects::ATOMIC);
/// The acquisition of a lock that does not wait (`try_lock`).
const LOCK: Model = Model::Extended(ExtendedEffects::LOCK);
/// The acquisition of a lock that waits for it.
const LOCK_BLOCKING: Model =
    Model::Extended(ExtendedEffects::LOCK.union(ExtendedEffects::BLOCKING));
/// A call that can block the thread.
const BLOCKING: Model = Model::Extended(ExtendedEffects::BLOCKING);
/// A call that panics on the error value.
const PANIC: Model = Model::Extended(ExtendedEffects::PANIC);
/// An I/O operation, which can block the thread.
const IO_BLOCKING: Model = Model::Extended(ExtendedEffects::IO.union(ExtendedEffects::BLOCKING));
/// The trait impls of the I/O modules and types that do I/O: those of the I/O traits (`File` and
/// `&File`), not `Clone`, `Debug` or `PartialEq`.
const IO_TRAITS: TraitImpls = TraitImpls::Only(&[
    "std::io::Read",
    "std::io::Write",
    "std::io::Seek",
    "std::io::BufRead",
]);

/// The specs of the extended effects.
pub(super) const EXTENDED_SPECS: &[ModelSpec] = &[
    ModelSpec::new(
        ModelTarget::Module {
            path: "core::sync::atomic",
            except: &[],
            trait_impls: TraitImpls::All,
        },
        ATOMIC,
    ),
    ModelSpec::new(
        ModelTarget::Named {
            scope: "core::intrinsics",
            name: NamePattern::Prefix("atomic_"),
        },
        ATOMIC,
    ),
    // The models of these functions stand for their atomic operations: the counts of an `Arc`,
    // the state of a `Once`.
    impl_of("std::clone::Clone", "clone", Adt("std::sync::Arc"), ATOMIC),
    item("std::sync::Arc::make_mut", ATOMIC),
    item("std::sync::Once::call_once", ATOMIC),
    item("std::sync::Once::call_once_force", ATOMIC),
    item("std::sync::LazyLock::force", ATOMIC),
    impl_of(
        "std::ops::Deref",
        "deref",
        Adt("std::sync::LazyLock"),
        ATOMIC,
    ),
    item("std::sync::Mutex::lock", LOCK_BLOCKING),
    item("std::sync::Mutex::try_lock", LOCK),
    item("std::sync::RwLock::read", LOCK_BLOCKING),
    item("std::sync::RwLock::write", LOCK_BLOCKING),
    item("std::sync::RwLock::try_read", LOCK),
    item("std::sync::RwLock::try_write", LOCK),
    ModelSpec::new(ModelTarget::Crate("parking_lot"), LOCK),
    ModelSpec::new(
        ModelTarget::Named {
            scope: "parking_lot",
            name: NamePattern::NotPrefix("try_"),
        },
        BLOCKING,
    ),
    item("std::thread::sleep", BLOCKING),
    item("std::thread::sleep_ms", BLOCKING),
    item("std::thread::sleep_until", BLOCKING),
    item("std::thread::park", BLOCKING),
    item("std::thread::park_timeout", BLOCKING),
    item("std::thread::park_timeout_ms", BLOCKING),
    item("std::sync::Condvar::wait", BLOCKING),
    item("std::sync::Condvar::wait_while", BLOCKING),
    item("std::sync::Condvar::wait_timeout", BLOCKING),
    item("std::sync::Condvar::wait_timeout_ms", BLOCKING),
    item("std::sync::Condvar::wait_timeout_while", BLOCKING),
    item("std::sync::mpsc::Receiver::recv", BLOCKING),
    item("std::sync::mpsc::Receiver::recv_timeout", BLOCKING),
    item("std::sync::mpsc::Receiver::recv_deadline", BLOCKING),
    item("std::option::Option::unwrap", PANIC),
    item("std::option::Option::expect", PANIC),
    item("std::result::Result::unwrap", PANIC),
    item("std::result::Result::expect", PANIC),
    item("std::result::Result::unwrap_err", PANIC),
    item("std::result::Result::expect_err", PANIC),
    ModelSpec::new(
        ModelTarget::Module {
            path: "std::fs",
            except: &[],
            trait_impls: IO_TRAITS,
        },
        IO_BLOCKING,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "std::net",
            except: &[],
            trait_impls: IO_TRAITS,
        },
        IO_BLOCKING,
    ),
    ModelSpec::new(
        ModelTarget::TypeMethods {
            self_ty: Adt("std::process::Command"),
            trait_impls: IO_TRAITS,
        },
        IO_BLOCKING,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "std::io::stdio",
            except: &[],
            trait_impls: IO_TRAITS,
        },
        IO_BLOCKING,
    ),
    item("std::io::Write::write", IO_BLOCKING),
    item("std::io::Write::write_vectored", IO_BLOCKING),
    item("std::io::Write::write_all", IO_BLOCKING),
    item("std::io::Write::write_all_vectored", IO_BLOCKING),
    item("std::io::Write::write_fmt", IO_BLOCKING),
    item("std::io::Read::read", IO_BLOCKING),
    item("std::io::Read::read_vectored", IO_BLOCKING),
    item("std::io::Read::read_to_end", IO_BLOCKING),
    item("std::io::Read::read_to_string", IO_BLOCKING),
    item("std::io::Read::read_exact", IO_BLOCKING),
    item("std::io::Read::read_buf", IO_BLOCKING),
    item("std::io::Read::read_buf_exact", IO_BLOCKING),
];
