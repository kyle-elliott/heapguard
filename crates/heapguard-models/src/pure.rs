//! The functions of the standard library that never use the heap, by path: the paths of `alloc`
//! and `std` that the walk treats as allocation-free leaves, and what the path of a `core`
//! function says about its heap use. The compiler side adds the checks that need types or the
//! target.

use crate::terminals::{normalize_def_path_cow, normalize_impl_method};
use std::borrow::Cow;

/// The functions of `alloc` and `std` that never use the heap, by the path of
/// [`normalize_def_path`](crate::normalize_def_path); a trait method by the path of its self type
/// (`std::fs::File::read`, `&std::fs::File::read` for the implementation on `&File`). Sorted by
/// bytes for the binary search of [`is_pure_stdlib_path`]. A `fmt` is the formatting
/// implementations of a type that only write to the formatter, whose writer the owner of the
/// formatter pays for: the standard library ships no MIR for them.
const PURE_FUNCTIONS: &[&str] = &[
    "&alloc::string::String::into_searcher",
    "&std::fs::File::flush",
    "&std::fs::File::read",
    "&std::fs::File::read_buf",
    "&std::fs::File::read_exact",
    "&std::fs::File::read_vectored",
    "&std::fs::File::seek",
    "&std::fs::File::stream_position",
    "&std::fs::File::write",
    "&std::fs::File::write_all",
    "&std::fs::File::write_vectored",
    "&std::net::TcpStream::flush",
    "&std::net::TcpStream::read",
    "&std::net::TcpStream::read_buf",
    "&std::net::TcpStream::read_exact",
    "&std::net::TcpStream::read_vectored",
    "&std::net::TcpStream::write",
    "&std::net::TcpStream::write_all",
    "&std::net::TcpStream::write_vectored",
    "&std::os::unix::net::UnixStream::read",
    "&std::os::unix::net::UnixStream::read_buf",
    "&std::os::unix::net::UnixStream::read_vectored",
    "&std::os::unix::net::UnixStream::write",
    "&std::os::unix::net::UnixStream::write_vectored",
    "alloc::boxed::Box::deref",
    "alloc::boxed::Box::deref_mut",
    "alloc::ffi::c_str::CString::fmt",
    "alloc::ffi::c_str::CString::into_bytes",
    "alloc::ffi::c_str::CString::into_bytes_with_nul",
    "alloc::raw_vec::handle_error",
    "alloc::rc::Rc::deref",
    "alloc::rc::rc_inner_layout_for_value_layout",
    "alloc::rcs::arc::arcinner_layout_for_value_layout",
    "alloc::string::Drain::as_str",
    "alloc::string::FromUtf16Error::fmt",
    "alloc::string::FromUtf8Error::fmt",
    "alloc::string::String::as_bytes",
    "alloc::string::String::as_str",
    "alloc::string::String::capacity",
    "alloc::string::String::deref",
    "alloc::string::String::is_empty",
    "alloc::string::String::len",
    "alloc::sync::Arc::deref",
    "alloc::vec::Vec::as_mut_ptr",
    "alloc::vec::Vec::as_mut_slice",
    "alloc::vec::Vec::as_ptr",
    "alloc::vec::Vec::as_slice",
    "alloc::vec::Vec::capacity",
    "alloc::vec::Vec::deref",
    "alloc::vec::Vec::deref_mut",
    "alloc::vec::Vec::is_empty",
    "alloc::vec::Vec::len",
    "alloc::wtf8::Wtf8Buf::into_string",
    "std::env::JoinPathsError::fmt",
    "std::env::VarError::fmt",
    "std::ffi::OsStr::fmt",
    "std::ffi::OsStr::is_empty",
    "std::ffi::OsStr::len",
    "std::ffi::OsStr::to_str",
    "std::ffi::OsString::as_os_str",
    "std::ffi::OsString::deref",
    "std::ffi::OsString::fmt",
    "std::fs::File::flush",
    "std::fs::File::metadata",
    "std::fs::File::read",
    "std::fs::File::read_at",
    "std::fs::File::read_buf",
    "std::fs::File::read_exact",
    "std::fs::File::read_vectored",
    "std::fs::File::seek",
    "std::fs::File::set_len",
    "std::fs::File::set_permissions",
    "std::fs::File::set_times",
    "std::fs::File::stream_position",
    "std::fs::File::sync_all",
    "std::fs::File::sync_data",
    "std::fs::File::try_clone",
    "std::fs::File::try_lock",
    "std::fs::File::write",
    "std::fs::File::write_all",
    "std::fs::File::write_at",
    "std::fs::File::write_vectored",
    "std::fs::Metadata::accessed",
    "std::fs::Metadata::created",
    "std::fs::Metadata::modified",
    "std::hash::RandomState::fmt",
    "std::io::BufWriter::flush_buf::BufGuard::remaining",
    "std::io::Stderr::as_raw_fd",
    "std::io::Stderr::as_raw_handle",
    "std::io::Stderr::flush",
    "std::io::Stderr::fmt",
    "std::io::Stderr::lock",
    "std::io::StderrLock::flush",
    "std::io::StderrLock::fmt",
    "std::io::Stdin::as_raw_fd",
    "std::io::Stdin::as_raw_handle",
    "std::io::Stdin::fmt",
    "std::io::Stdin::lock",
    "std::io::Stdin::read",
    "std::io::StdinLock::fmt",
    "std::io::Stdout::as_raw_fd",
    "std::io::Stdout::as_raw_handle",
    "std::io::Stdout::flush",
    "std::io::Stdout::fmt",
    "std::io::Stdout::lock",
    "std::io::StdoutLock::flush",
    "std::io::StdoutLock::fmt",
    "std::io::stderr",
    "std::io::stdin",
    "std::io::stdout",
    "std::net::TcpListener::accept",
    "std::net::TcpListener::fmt",
    "std::net::TcpListener::local_addr",
    "std::net::TcpListener::set_nonblocking",
    "std::net::TcpListener::set_ttl",
    "std::net::TcpListener::take_error",
    "std::net::TcpListener::ttl",
    "std::net::TcpStream::connect_timeout",
    "std::net::TcpStream::flush",
    "std::net::TcpStream::fmt",
    "std::net::TcpStream::local_addr",
    "std::net::TcpStream::nodelay",
    "std::net::TcpStream::peek",
    "std::net::TcpStream::peer_addr",
    "std::net::TcpStream::read",
    "std::net::TcpStream::read_buf",
    "std::net::TcpStream::read_exact",
    "std::net::TcpStream::read_timeout",
    "std::net::TcpStream::read_vectored",
    "std::net::TcpStream::set_nodelay",
    "std::net::TcpStream::set_nonblocking",
    "std::net::TcpStream::set_read_timeout",
    "std::net::TcpStream::set_ttl",
    "std::net::TcpStream::set_write_timeout",
    "std::net::TcpStream::shutdown",
    "std::net::TcpStream::take_error",
    "std::net::TcpStream::try_clone",
    "std::net::TcpStream::ttl",
    "std::net::TcpStream::write",
    "std::net::TcpStream::write_all",
    "std::net::TcpStream::write_timeout",
    "std::net::TcpStream::write_vectored",
    "std::net::UdpSocket::broadcast",
    "std::net::UdpSocket::fmt",
    "std::net::UdpSocket::join_multicast_v4",
    "std::net::UdpSocket::join_multicast_v6",
    "std::net::UdpSocket::leave_multicast_v4",
    "std::net::UdpSocket::leave_multicast_v6",
    "std::net::UdpSocket::local_addr",
    "std::net::UdpSocket::multicast_loop_v4",
    "std::net::UdpSocket::multicast_loop_v6",
    "std::net::UdpSocket::multicast_ttl_v4",
    "std::net::UdpSocket::peek",
    "std::net::UdpSocket::peek_from",
    "std::net::UdpSocket::peer_addr",
    "std::net::UdpSocket::recv",
    "std::net::UdpSocket::recv_from",
    "std::net::UdpSocket::send",
    "std::net::UdpSocket::set_broadcast",
    "std::net::UdpSocket::set_multicast_loop_v4",
    "std::net::UdpSocket::set_multicast_loop_v6",
    "std::net::UdpSocket::set_multicast_ttl_v4",
    "std::net::UdpSocket::set_ttl",
    "std::net::UdpSocket::take_error",
    "std::net::UdpSocket::ttl",
    "std::os::fd::BorrowedFd::try_clone_to_owned",
    "std::os::fd::OwnedFd::fmt",
    "std::os::fd::OwnedFd::try_clone",
    "std::os::unix::net::SocketAddr::as_abstract_name",
    "std::os::unix::net::SocketAddr::as_pathname",
    "std::os::unix::net::SocketAddr::fmt",
    "std::os::unix::net::SocketAddr::from_parts",
    "std::os::unix::net::SocketAddr::is_unnamed",
    "std::os::unix::net::UnixDatagram::fmt",
    "std::os::unix::net::UnixDatagram::local_addr",
    "std::os::unix::net::UnixDatagram::peer_addr",
    "std::os::unix::net::UnixDatagram::recv",
    "std::os::unix::net::UnixDatagram::recv_from",
    "std::os::unix::net::UnixDatagram::send",
    "std::os::unix::net::UnixDatagram::shutdown",
    "std::os::unix::net::UnixDatagram::take_error",
    "std::os::unix::net::UnixListener::fmt",
    "std::os::unix::net::UnixListener::local_addr",
    "std::os::unix::net::UnixListener::take_error",
    "std::os::unix::net::UnixStream::flush",
    "std::os::unix::net::UnixStream::fmt",
    "std::os::unix::net::UnixStream::local_addr",
    "std::os::unix::net::UnixStream::pair",
    "std::os::unix::net::UnixStream::peer_addr",
    "std::os::unix::net::UnixStream::read",
    "std::os::unix::net::UnixStream::read_buf",
    "std::os::unix::net::UnixStream::read_vectored",
    "std::os::unix::net::UnixStream::shutdown",
    "std::os::unix::net::UnixStream::take_error",
    "std::os::unix::net::UnixStream::try_clone",
    "std::os::unix::net::UnixStream::write",
    "std::os::unix::net::UnixStream::write_vectored",
    "std::os::unix::net::addr::sockaddr_un",
    "std::os::windows::io::BorrowedHandle::try_clone_to_owned",
    "std::os::windows::io::OwnedHandle::try_clone",
    "std::panic::set_backtrace_style",
    "std::panic::take_hook",
    "std::path::Path::_ends_with",
    "std::path::Path::_starts_with",
    "std::path::Path::_strip_prefix",
    "std::path::Path::ancestors",
    "std::path::Path::as_os_str",
    "std::path::Path::components",
    "std::path::Path::display",
    "std::path::Path::extension",
    "std::path::Path::file_name",
    "std::path::Path::file_prefix",
    "std::path::Path::file_stem",
    "std::path::Path::fmt",
    "std::path::Path::has_root",
    "std::path::Path::is_absolute",
    "std::path::Path::is_relative",
    "std::path::Path::iter",
    "std::path::Path::new",
    "std::path::Path::parent",
    "std::path::PathBuf::as_path",
    "std::path::PathBuf::deref",
    "std::path::PathBuf::fmt",
    "std::path::PathBuf::pop",
    "std::path::StripPrefixError::fmt",
    "std::path::compare_components",
    "std::process::Child::fmt",
    "std::process::Child::kill",
    "std::process::Child::try_wait",
    "std::process::Child::wait",
    "std::process::ChildStderr::read",
    "std::process::ChildStderr::read_exact",
    "std::process::ChildStdin::flush",
    "std::process::ChildStdin::write",
    "std::process::ChildStdin::write_all",
    "std::process::ChildStdout::read",
    "std::process::ChildStdout::read_exact",
    "std::process::Command::env_clear",
    "std::process::Command::get_args",
    "std::process::Command::get_current_dir",
    "std::process::Command::get_envs",
    "std::process::Command::get_program",
    "std::process::CommandArgs::next",
    "std::process::CommandEnvs::next",
    "std::process::ExitStatus::fmt",
    "std::process::abort",
    "std::process::exit",
    "std::process::id",
    "std::sync::Barrier::wait",
    "std::sync::Condvar::notify_all",
    "std::sync::Condvar::notify_one",
    "std::sync::mpmc::RecvTimeoutError::fmt",
    "std::sync::mpsc::RecvTimeoutError::fmt",
    "std::sys::alloc::windows::get_process_heap",
    "std::sys::fd::unix::FileDesc::as_fd",
    "std::sys::fs::hard_link",
    "std::sys::fs::set_permissions",
    "std::sys::fs::unix::File::read_buf",
    "std::sys::fs::windows::File::read",
    "std::sys::fs::windows::File::read_vectored",
    "std::sys::io::is_terminal::windows::handle_is_console",
    "std::sys::net::connection::socket::UdpSocket::send_to",
    "std::sys::net::connection::socket::unix::Socket::as_fd",
    "std::sys::path::windows_prefix::parse_prefix",
    "std::sys::process::unix::common::Command::stderr",
    "std::sys::process::unix::common::Command::stdin",
    "std::sys::process::unix::common::Command::stdout",
    "std::sys::process::windows::Command::stderr",
    "std::sys::process::windows::Command::stdin",
    "std::sys::process::windows::Command::stdout",
    "std::sys::random::hashmap_random_keys",
    "std::sys::random::linux::hashmap_random_keys",
    "std::sys::stdio::unix::Stderr::write",
    "std::sys::stdio::unix::Stderr::write_vectored",
    "std::sys::stdio::unix::Stdout::write",
    "std::sys::stdio::unix::Stdout::write_vectored",
    "std::sys::thread::unix::Thread::join",
    "std::sys::thread::windows::Thread::join",
    "std::thread::Thread::name",
    "std::thread::Thread::unpark",
    "std::thread::ThreadId::new",
    "std::thread::available_parallelism",
    "std::thread::current",
    "std::thread::park",
    "std::thread::park_timeout",
    "std::thread::scoped::ScopeData::increment_num_running_threads",
    "std::thread::sleep",
    "std::thread::yield_now",
    "std::time::SystemTimeError::fmt",
];

const _: () = assert!(
    is_sorted(PURE_FUNCTIONS),
    "PURE_FUNCTIONS must stay sorted by bytes"
);

/// The modules and types of `std` whose functions and methods never use the heap, by normalized
/// path prefix: the clocks, the iteration of path components and their display, the
/// synchronization primitives and the platform layer (`std::sys::pal`), the I/O errors of the
/// platform and the C math library.
const PURE_PREFIXES: [&str; 8] = [
    "std::path::Components::",
    "std::path::Display::",
    "std::sys::cmath::",
    "std::sys::io::error::",
    "std::sys::pal::",
    "std::sys::sync::",
    "std::time::Instant::",
    "std::time::SystemTime::",
];

/// Whether the function `def_path` of `alloc` or `std`, as the compiler prints it, never uses the
/// heap. The caller checks the crate and the type arguments.
#[must_use]
pub fn is_pure_stdlib_path(def_path: &str) -> bool {
    // A trait method by its self type: normalization would name its trait.
    let path = normalize_impl_method(def_path)
        .map_or_else(|| normalize_def_path_cow(def_path), Cow::Owned);
    PURE_FUNCTIONS.binary_search(&path.as_ref()).is_ok()
        || PURE_PREFIXES.iter().any(|prefix| path.starts_with(prefix))
}

/// What the path of a function of `core` says about its heap use ([`core_purity`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorePurity {
    /// It may reach allocating code that its type arguments do not show (an allocator trait, a
    /// clone, a collect, a drop, formatting, the poll of a future): its body decides.
    BodyDecides,
    /// A function of a leaf module of `core`, which calls no trait method of a generic type.
    Pure,
    /// Pure when its type arguments are primitive and pure `core` types: `core` cannot depend on
    /// `alloc` or `std`, so only a type argument can bring an allocating implementation.
    PureForCoreTypes,
}

/// The suffixes of the functions of `core` that may run allocating code of their type arguments
/// or of the user: a `collect` or `from_iter` builds a collection, a `clone` and the formatting
/// traits run implementations of any type, `drop_in_place` runs destructors.
const CORE_BODY_DECIDES_SUFFIXES: [&str; 6] = [
    "::collect",
    "::from_iter",
    "::clone",
    "::drop_in_place",
    "::fmt::Display::fmt",
    "::fmt::Debug::fmt",
];

/// The leaf modules of `core`, by path below `core`, whose functions call no trait method of a
/// generic type, except those of [`runs_type_argument_code`]. Not `pin`: the methods of `Pin`
/// deref the pointer of their type argument.
const CORE_LEAF_MODULES: [&str; 8] = [
    "any::",
    "arch::",
    "hint::",
    "marker::",
    "mem::",
    "ptr::",
    "simd::",
    "sync::atomic::",
];

/// What the path of the function `def_path` of `core` says about its heap use. A `std` crate prints
/// a `core` item through the `std` facade (`std::fmt::write`) and the methods of the impl blocks
/// of `core` under `core`; a `no_std` crate prints every item under `core`. `std` re-exports each
/// leaf module whole, so a leaf module holds under either spelling.
#[must_use]
pub fn core_purity(def_path: &str) -> CorePurity {
    let module_path = def_path
        .strip_prefix("core::")
        .or_else(|| def_path.strip_prefix("std::"));
    if def_path.contains("::alloc::")
        || CORE_BODY_DECIDES_SUFFIXES
            .iter()
            .any(|suffix| def_path.ends_with(suffix))
        || def_path.contains("::future::Future::poll")
        || formats_io_error(def_path)
        // `fmt::write` calls the writer and the `Display` of each argument; a formatter writes
        // into the writer that it is built over.
        || module_path.is_some_and(|path| {
            path == "fmt::write" || path.starts_with("fmt::Write::") || builds_formatter(path)
        })
    {
        return CorePurity::BodyDecides;
    }
    let is_leaf = module_path.is_some_and(|path| {
        CORE_LEAF_MODULES
            .iter()
            .any(|module| path.starts_with(module))
            && !runs_type_argument_code(path)
    });
    if is_leaf {
        CorePurity::Pure
    } else {
        CorePurity::PureForCoreTypes
    }
}

/// Whether the function `path` below `core` of a leaf module defaults, drops or hashes a value of
/// its type argument, whatever generic arguments the path prints (`mem::ManuallyDrop::<T>::drop`).
fn runs_type_argument_code(path: &str) -> bool {
    let (item, method) = split_generic_args(path);
    matches!(
        (item, method),
        (
            "mem::take" | "mem::drop" | "ptr::drop_glue" | "ptr::hash",
            ""
        ) | ("mem::ManuallyDrop", "::drop")
            | ("mem::MaybeUninit", "::assume_init_drop")
    )
}

/// Whether `def_path` is a formatting implementation of `io::Error`, which lives in `core` and has
/// no type arguments, but formats a custom error through its `dyn Error` and an OS error through a
/// function that `std` installs.
fn formats_io_error(def_path: &str) -> bool {
    def_path.strip_prefix('<').is_some_and(|impl_path| {
        (impl_path.starts_with("core::io::Error as ")
            || impl_path.starts_with("std::io::Error as "))
            && impl_path.ends_with(">::fmt")
    })
}

/// Whether the function `path` below `core` builds a `Formatter` over the writer that it takes
/// (`fmt::Formatter::<'a>::new`, `fmt::FormattingOptions::create_formatter`). The functions of the
/// formatter write into the writer without type arguments, so the walk adds those writes where a
/// body builds the formatter: in the body of these functions unless they are inlined.
fn builds_formatter(path: &str) -> bool {
    matches!(
        split_generic_args(path),
        ("fmt::Formatter", "::new") | ("fmt::FormattingOptions::create_formatter", "")
    )
}

/// `path` around its generic arguments: `("mem::ManuallyDrop", "::drop")` for
/// `mem::ManuallyDrop::<T>::drop`, `(path, "")` for a path without them.
fn split_generic_args(path: &str) -> (&str, &str) {
    let Some(start) = path.find("::<") else {
        return (path, "");
    };
    let mut depth = 0usize;
    for (offset, byte) in path.bytes().enumerate().skip(start + 2) {
        match byte {
            b'<' => depth += 1,
            b'>' => {
                depth -= 1;
                if depth == 0 {
                    return (&path[..start], &path[offset + 1..]);
                }
            }
            _ => {}
        }
    }
    (path, "")
}

/// Whether `items` ascend strictly by bytes.
pub(crate) const fn is_sorted(items: &[&str]) -> bool {
    let mut idx = 1;
    while idx < items.len() {
        if !precedes(items[idx - 1].as_bytes(), items[idx].as_bytes()) {
            return false;
        }
        idx += 1;
    }
    true
}

/// Whether `a` precedes `b` by bytes.
const fn precedes(a: &[u8], b: &[u8]) -> bool {
    let mut idx = 0;
    while idx < a.len() && idx < b.len() {
        if a[idx] != b[idx] {
            return a[idx] < b[idx];
        }
        idx += 1;
    }
    a.len() < b.len()
}

#[cfg(test)]
mod tests {
    use super::{CorePurity, PURE_FUNCTIONS, core_purity, is_pure_stdlib_path};
    use crate::{CallTypeContext, ModelLookup, ModelRegistry};

    /// A function of a leaf module of `core` is pure by its path, under `core` or through the
    /// `std` facade, unless it drops, defaults or hashes a value of its type argument, or derefs
    /// it, whatever generic arguments it prints.
    #[test]
    fn core_leaf_functions_are_pure_unless_they_run_type_argument_code() {
        for (path, pure) in [
            ("core::mem::replace", true),
            ("std::mem::replace", true),
            ("std::sync::atomic::fence", true),
            ("core::mem::take", false),
            ("std::mem::take", false),
            ("core::mem::ManuallyDrop::<T>::drop", false),
            ("core::mem::MaybeUninit::<T>::assume_init_drop", false),
            ("core::ptr::drop_glue", false),
            ("core::ptr::hash", false),
            ("std::ptr::drop_in_place", false),
            ("core::pin::Pin::<Ptr>::set", false),
        ] {
            assert_eq!(
                core_purity(path) == CorePurity::Pure,
                pure,
                "`{path}`: {:?}",
                core_purity(path)
            );
        }
    }

    /// Each pure path is in the normalized form that a lookup compares, and no model allocates
    /// for it, under its path or as the trait method of its self type.
    #[test]
    fn pure_paths_are_normalized_and_never_modeled_as_allocating() {
        let registry = ModelRegistry::default();
        let ctx = CallTypeContext::default();
        for &path in PURE_FUNCTIONS {
            assert!(is_pure_stdlib_path(path), "`{path}` is not normalized");
            let (self_ty, method) = path.rsplit_once("::").expect("a function path");
            let trait_method = format!("<{self_ty} as Trait>::{method}");
            for printed in [path, trait_method.as_str()] {
                let effects = match registry.lookup(printed, None, &ctx) {
                    Some(ModelLookup::Terminal(terminal)) => terminal.effects,
                    Some(ModelLookup::Semantic(model)) => model.effects,
                    None => continue,
                };
                assert!(
                    effects.is_allocation_free(),
                    "`{printed}` is pure but modeled with {effects:?}"
                );
            }
        }
    }
}
