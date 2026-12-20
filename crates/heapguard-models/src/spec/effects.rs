//! The specs of the extended effects of a call: atomics, locks, blocking calls, panics and I/O of
//! the standard library and of `parking_lot`. Every panic helper ([`Model::Panic`]) also has the
//! `PANIC` effect. A function of another crate gets the effects of the calls that it makes.

use super::TyPattern::Adt;
use super::{Model, ModelSpec, ModelTarget, NamePattern, Platform, TraitImpls, impl_of, item};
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
/// A call that panics: on the error value (`unwrap`), an index out of bounds, a failed growth.
const PANIC: Model = Model::Extended(ExtendedEffects::PANIC);
/// An atomic operation on a state that panics once poisoned (`Once::call_once`).
const ATOMIC_PANIC: Model = Model::Extended(ExtendedEffects::ATOMIC.union(ExtendedEffects::PANIC));
/// An I/O operation, which can block the thread.
const IO_BLOCKING: Model = Model::Extended(ExtendedEffects::IO.union(ExtendedEffects::BLOCKING));
/// An I/O operation that panics when a formatting trait fails without an I/O error
/// (`Write::write_fmt`).
const IO_BLOCKING_PANIC: Model = Model::Extended(
    ExtendedEffects::IO
        .union(ExtendedEffects::BLOCKING)
        .union(ExtendedEffects::PANIC),
);
/// A call that takes a lock and waits for it: the lock of the environment (`env::var`, the spawn
/// of a command), of the standard streams, of the backtraces.
const LOCK_WAIT: Model = Model::Extended(
    ExtendedEffects::LOCK
        .union(ExtendedEffects::BLOCKING)
        .union(ExtendedEffects::ATOMIC),
);
/// I/O under the lock of the environment: `env::home_dir` reads `HOME`, else the password
/// database.
const LOCK_WAIT_IO: Model = Model::Extended(
    ExtendedEffects::LOCK
        .union(ExtendedEffects::BLOCKING)
        .union(ExtendedEffects::ATOMIC)
        .union(ExtendedEffects::IO),
);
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
    // Allocation-free functions that read or write atomics: the parker of a thread, the
    // primitives of the platform layer under the locks and `Once`, and the cache of the CPU
    // features of `is_x86_feature_detected!`.
    item("std::thread::Thread::unpark", ATOMIC),
    ModelSpec::new(
        ModelTarget::Module {
            path: "std::sys::sync",
            except: &[],
            trait_impls: TraitImpls::All,
        },
        ATOMIC,
    ),
    ModelSpec::new(ModelTarget::Crate("std_detect"), ATOMIC),
    impl_of("std::clone::Clone", "clone", Adt("std::sync::Arc"), ATOMIC),
    item("std::sync::Arc::make_mut", ATOMIC),
    // A poisoned `Once` or `LazyLock` panics; `call_once_force` ignores the poison.
    item("std::sync::Once::call_once", ATOMIC_PANIC),
    item("std::sync::Once::call_once_force", ATOMIC),
    item("std::sync::LazyLock::force", ATOMIC_PANIC),
    impl_of(
        "std::ops::Deref",
        "deref",
        Adt("std::sync::LazyLock"),
        ATOMIC_PANIC,
    ),
    // The models of these functions stand for their checks too: the index of `Vec::insert`,
    // `remove` and `swap_remove`, the char boundary of `String::truncate`, and the failed growth
    // of hashbrown's table, which panics or calls `handle_alloc_error` unless it returns the
    // error.
    item("std::vec::Vec::insert", PANIC),
    item("std::vec::Vec::remove", PANIC),
    item("std::vec::Vec::swap_remove", PANIC),
    item("std::string::String::truncate", PANIC),
    item("hashbrown::raw::Fallibility::capacity_overflow", PANIC),
    item("hashbrown::raw::Fallibility::alloc_err", PANIC),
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
    item("std::thread::Thread::park", BLOCKING),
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
    item("std::io::Write::write_fmt", IO_BLOCKING_PANIC),
    // The metadata queries of a path, whose models stand for the call of `fs::metadata`.
    item("std::path::Path::exists", IO_BLOCKING),
    item("std::path::Path::try_exists", IO_BLOCKING),
    item("std::path::Path::metadata", IO_BLOCKING),
    item("std::path::Path::is_file", IO_BLOCKING),
    item("std::path::Path::is_dir", IO_BLOCKING),
    // The other calls whose models stand for I/O: the working directory (`getcwd`), the link of
    // the executable, the entries of a directory, the path of an open file, the quota files of
    // the control groups, the resolution of a host name.
    item("std::env::current_dir", IO_BLOCKING),
    item("std::env::current_exe", IO_BLOCKING),
    item("std::path::absolute", IO_BLOCKING),
    impl_of(
        "std::iter::Iterator",
        "next",
        Adt("std::fs::ReadDir"),
        IO_BLOCKING,
    ),
    impl_of("std::fmt::Debug", "fmt", Adt("std::fs::File"), IO_BLOCKING),
    item("std::thread::available_parallelism", IO_BLOCKING),
    impl_of(
        "std::net::ToSocketAddrs",
        "to_socket_addrs",
        super::TyPattern::Any,
        IO_BLOCKING,
    ),
    // The calls whose models take the lock of the environment, of a standard stream or of the
    // backtraces; `stdin` and `stdout` build their stream once.
    item("std::env::var", LOCK_WAIT),
    item("std::env::var_os", LOCK_WAIT),
    item("std::env::temp_dir", LOCK_WAIT),
    item("std::env::home_dir", LOCK_WAIT_IO),
    item("std::env::vars", LOCK_WAIT),
    item("std::env::vars_os", LOCK_WAIT),
    item("std::sys::env::unix::setenv", LOCK_WAIT).on(Platform::Unix),
    item("std::sys::env::unix::unsetenv", LOCK_WAIT).on(Platform::Unix),
    item("std::process::Command::spawn", LOCK_WAIT),
    item("std::process::Command::output", LOCK_WAIT),
    item("std::process::Command::status", LOCK_WAIT),
    item("std::backtrace::Backtrace::capture", LOCK_WAIT),
    item("std::backtrace::Backtrace::force_capture", LOCK_WAIT),
    item("std::io::Stdin::read_line", LOCK_WAIT),
    item("std::io::_print", LOCK_WAIT),
    item("std::io::_eprint", LOCK_WAIT),
    item("std::io::stdin", ATOMIC),
    item("std::io::stdout", ATOMIC),
    item("std::io::Read::read", IO_BLOCKING),
    item("std::io::Read::read_vectored", IO_BLOCKING),
    item("std::io::Read::read_to_end", IO_BLOCKING),
    item("std::io::Read::read_to_string", IO_BLOCKING),
    item("std::io::Read::read_exact", IO_BLOCKING),
    item("std::io::Read::read_buf", IO_BLOCKING),
    item("std::io::Read::read_buf_exact", IO_BLOCKING),
];
