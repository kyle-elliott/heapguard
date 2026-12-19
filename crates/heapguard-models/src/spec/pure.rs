//! The specs of the functions of `alloc` and `std` that never use the heap: the reviewed functions
//! and trait methods (a `fmt` is the formatting implementation of a type that only writes to the
//! formatter, whose writer the owner of the formatter pays for), the clocks, the iteration of path
//! components and their display, the synchronization primitives and the platform layer
//! (`std::sys::pal`), the I/O errors of the platform and the C math library, the conditional rules
//! of `std`, and the pure foreign functions of crates (the functions of the C library match by
//! their symbol instead, [`is_pure_c_library_function`](crate::is_pure_c_library_function)).

use super::TyPattern::{Adt, Ref};
use super::{
    Model, ModelSpec, ModelTarget, NamePattern, Platform, PureCondition, TraitImpls, impl_of, item,
};

/// Never uses the heap.
const PURE: Model = Model::Pure(PureCondition::Always);

/// The specs of the pure functions of `alloc` and `std`.
pub(super) const PURE_SPECS: &[ModelSpec] = &[
    impl_of(
        "std::str::pattern::Pattern",
        "into_searcher",
        Ref(&Adt("std::string::String")),
        PURE,
    ),
    impl_of("std::io::Write", "flush", Ref(&Adt("std::fs::File")), PURE),
    impl_of("std::io::Read", "read", Ref(&Adt("std::fs::File")), PURE),
    impl_of(
        "std::io::Read",
        "read_buf",
        Ref(&Adt("std::fs::File")),
        PURE,
    ),
    impl_of(
        "std::io::Read",
        "read_vectored",
        Ref(&Adt("std::fs::File")),
        PURE,
    ),
    impl_of("std::io::Seek", "seek", Ref(&Adt("std::fs::File")), PURE),
    impl_of(
        "std::io::Seek",
        "stream_position",
        Ref(&Adt("std::fs::File")),
        PURE,
    ),
    impl_of("std::io::Write", "write", Ref(&Adt("std::fs::File")), PURE),
    impl_of(
        "std::io::Write",
        "write_vectored",
        Ref(&Adt("std::fs::File")),
        PURE,
    ),
    impl_of(
        "std::io::Write",
        "flush",
        Ref(&Adt("std::net::TcpStream")),
        PURE,
    ),
    impl_of(
        "std::io::Read",
        "read",
        Ref(&Adt("std::net::TcpStream")),
        PURE,
    ),
    impl_of(
        "std::io::Read",
        "read_buf",
        Ref(&Adt("std::net::TcpStream")),
        PURE,
    ),
    impl_of(
        "std::io::Read",
        "read_vectored",
        Ref(&Adt("std::net::TcpStream")),
        PURE,
    ),
    impl_of(
        "std::io::Write",
        "write",
        Ref(&Adt("std::net::TcpStream")),
        PURE,
    ),
    impl_of(
        "std::io::Write",
        "write_vectored",
        Ref(&Adt("std::net::TcpStream")),
        PURE,
    ),
    impl_of(
        "std::io::Read",
        "read",
        Ref(&Adt("std::os::unix::net::UnixStream")),
        PURE,
    )
    .on(Platform::Unix),
    impl_of(
        "std::io::Read",
        "read_buf",
        Ref(&Adt("std::os::unix::net::UnixStream")),
        PURE,
    )
    .on(Platform::Unix),
    impl_of(
        "std::io::Read",
        "read_vectored",
        Ref(&Adt("std::os::unix::net::UnixStream")),
        PURE,
    )
    .on(Platform::Unix),
    impl_of(
        "std::io::Write",
        "write",
        Ref(&Adt("std::os::unix::net::UnixStream")),
        PURE,
    )
    .on(Platform::Unix),
    impl_of(
        "std::io::Write",
        "write_vectored",
        Ref(&Adt("std::os::unix::net::UnixStream")),
        PURE,
    )
    .on(Platform::Unix),
    impl_of("std::ops::Deref", "deref", Adt("std::boxed::Box"), PURE),
    impl_of(
        "std::ops::DerefMut",
        "deref_mut",
        Adt("std::boxed::Box"),
        PURE,
    ),
    impl_of("std::fmt::Debug", "fmt", Adt("std::ffi::CString"), PURE),
    item("std::ffi::CString::into_bytes", PURE),
    item("std::ffi::CString::into_bytes_with_nul", PURE),
    item("alloc::raw_vec::handle_error", PURE),
    item("alloc::rc::rc_inner_layout_for_value_layout", PURE),
    item("alloc::rcs::arc::arcinner_layout_for_value_layout", PURE),
    item("std::string::Drain::as_str", PURE),
    impl_of(
        "std::fmt::Debug",
        "fmt",
        Adt("std::string::FromUtf16Error"),
        PURE,
    ),
    impl_of(
        "std::fmt::Display",
        "fmt",
        Adt("std::string::FromUtf16Error"),
        PURE,
    ),
    impl_of(
        "std::fmt::Debug",
        "fmt",
        Adt("std::string::FromUtf8Error"),
        PURE,
    ),
    impl_of(
        "std::fmt::Display",
        "fmt",
        Adt("std::string::FromUtf8Error"),
        PURE,
    ),
    item("std::string::String::as_bytes", PURE),
    item("std::string::String::as_str", PURE),
    item("std::string::String::capacity", PURE),
    impl_of("std::ops::Deref", "deref", Adt("std::string::String"), PURE),
    item("std::string::String::is_empty", PURE),
    item("std::string::String::len", PURE),
    item("std::vec::Vec::as_mut_ptr", PURE),
    item("std::vec::Vec::as_mut_slice", PURE),
    item("std::vec::Vec::as_ptr", PURE),
    item("std::vec::Vec::as_slice", PURE),
    item("std::vec::Vec::capacity", PURE),
    impl_of("std::ops::Deref", "deref", Adt("std::vec::Vec"), PURE),
    impl_of(
        "std::ops::DerefMut",
        "deref_mut",
        Adt("std::vec::Vec"),
        PURE,
    ),
    item("std::vec::Vec::is_empty", PURE),
    item("std::vec::Vec::len", PURE),
    item("alloc::wtf8::Wtf8Buf::into_string", PURE),
    impl_of(
        "std::fmt::Debug",
        "fmt",
        Adt("std::env::JoinPathsError"),
        PURE,
    ),
    impl_of(
        "std::fmt::Display",
        "fmt",
        Adt("std::env::JoinPathsError"),
        PURE,
    ),
    impl_of("std::fmt::Debug", "fmt", Adt("std::env::VarError"), PURE),
    impl_of("std::fmt::Display", "fmt", Adt("std::env::VarError"), PURE),
    impl_of("std::fmt::Debug", "fmt", Adt("std::ffi::OsStr"), PURE),
    item("std::ffi::OsStr::is_empty", PURE),
    item("std::ffi::OsStr::len", PURE),
    item("std::ffi::OsStr::to_str", PURE),
    item("std::ffi::OsString::as_os_str", PURE),
    impl_of("std::ops::Deref", "deref", Adt("std::ffi::OsString"), PURE),
    impl_of("std::fmt::Debug", "fmt", Adt("std::ffi::OsString"), PURE),
    impl_of("std::io::Write", "flush", Adt("std::fs::File"), PURE),
    item("std::fs::File::metadata", PURE),
    impl_of("std::io::Read", "read", Adt("std::fs::File"), PURE),
    impl_of("std::io::Read", "read_buf", Adt("std::fs::File"), PURE),
    impl_of("std::io::Read", "read_vectored", Adt("std::fs::File"), PURE),
    impl_of("std::io::Seek", "seek", Adt("std::fs::File"), PURE),
    item("std::fs::File::set_len", PURE),
    item("std::fs::File::set_permissions", PURE),
    item("std::fs::File::set_times", PURE),
    impl_of(
        "std::io::Seek",
        "stream_position",
        Adt("std::fs::File"),
        PURE,
    ),
    item("std::fs::File::sync_all", PURE),
    item("std::fs::File::sync_data", PURE),
    item("std::fs::File::try_clone", PURE),
    item("std::fs::File::try_lock", PURE),
    impl_of("std::io::Write", "write", Adt("std::fs::File"), PURE),
    impl_of(
        "std::io::Write",
        "write_vectored",
        Adt("std::fs::File"),
        PURE,
    ),
    item("std::fs::Metadata::accessed", PURE),
    item("std::fs::Metadata::created", PURE),
    item("std::fs::Metadata::modified", PURE),
    impl_of(
        "std::fmt::Debug",
        "fmt",
        Adt("std::hash::RandomState"),
        PURE,
    ),
    impl_of("std::io::Write", "flush", Adt("std::io::Stderr"), PURE),
    impl_of("std::fmt::Debug", "fmt", Adt("std::io::Stderr"), PURE),
    item("std::io::Stderr::lock", PURE),
    impl_of("std::io::Write", "flush", Adt("std::io::StderrLock"), PURE),
    impl_of("std::fmt::Debug", "fmt", Adt("std::io::StderrLock"), PURE),
    impl_of("std::fmt::Debug", "fmt", Adt("std::io::Stdin"), PURE),
    item("std::io::Stdin::lock", PURE),
    impl_of("std::io::Read", "read", Adt("std::io::Stdin"), PURE),
    impl_of("std::fmt::Debug", "fmt", Adt("std::io::StdinLock"), PURE),
    impl_of("std::io::Write", "flush", Adt("std::io::Stdout"), PURE),
    impl_of("std::fmt::Debug", "fmt", Adt("std::io::Stdout"), PURE),
    item("std::io::Stdout::lock", PURE),
    impl_of("std::io::Write", "flush", Adt("std::io::StdoutLock"), PURE),
    impl_of("std::fmt::Debug", "fmt", Adt("std::io::StdoutLock"), PURE),
    item("std::io::stderr", PURE),
    item("std::net::TcpListener::accept", PURE),
    impl_of("std::fmt::Debug", "fmt", Adt("std::net::TcpListener"), PURE),
    item("std::net::TcpListener::local_addr", PURE),
    item("std::net::TcpListener::set_nonblocking", PURE),
    item("std::net::TcpListener::set_ttl", PURE),
    item("std::net::TcpListener::take_error", PURE),
    item("std::net::TcpListener::ttl", PURE),
    item("std::net::TcpStream::connect_timeout", PURE),
    impl_of("std::io::Write", "flush", Adt("std::net::TcpStream"), PURE),
    impl_of("std::fmt::Debug", "fmt", Adt("std::net::TcpStream"), PURE),
    item("std::net::TcpStream::local_addr", PURE),
    item("std::net::TcpStream::nodelay", PURE),
    item("std::net::TcpStream::peek", PURE),
    item("std::net::TcpStream::peer_addr", PURE),
    impl_of("std::io::Read", "read", Adt("std::net::TcpStream"), PURE),
    impl_of(
        "std::io::Read",
        "read_buf",
        Adt("std::net::TcpStream"),
        PURE,
    ),
    item("std::net::TcpStream::read_timeout", PURE),
    impl_of(
        "std::io::Read",
        "read_vectored",
        Adt("std::net::TcpStream"),
        PURE,
    ),
    item("std::net::TcpStream::set_nodelay", PURE),
    item("std::net::TcpStream::set_nonblocking", PURE),
    item("std::net::TcpStream::set_read_timeout", PURE),
    item("std::net::TcpStream::set_ttl", PURE),
    item("std::net::TcpStream::set_write_timeout", PURE),
    item("std::net::TcpStream::shutdown", PURE),
    item("std::net::TcpStream::take_error", PURE),
    item("std::net::TcpStream::try_clone", PURE),
    item("std::net::TcpStream::ttl", PURE),
    impl_of("std::io::Write", "write", Adt("std::net::TcpStream"), PURE),
    item("std::net::TcpStream::write_timeout", PURE),
    impl_of(
        "std::io::Write",
        "write_vectored",
        Adt("std::net::TcpStream"),
        PURE,
    ),
    item("std::net::UdpSocket::broadcast", PURE),
    impl_of("std::fmt::Debug", "fmt", Adt("std::net::UdpSocket"), PURE),
    item("std::net::UdpSocket::join_multicast_v4", PURE),
    item("std::net::UdpSocket::join_multicast_v6", PURE),
    item("std::net::UdpSocket::leave_multicast_v4", PURE),
    item("std::net::UdpSocket::leave_multicast_v6", PURE),
    item("std::net::UdpSocket::local_addr", PURE),
    item("std::net::UdpSocket::multicast_loop_v4", PURE),
    item("std::net::UdpSocket::multicast_loop_v6", PURE),
    item("std::net::UdpSocket::multicast_ttl_v4", PURE),
    item("std::net::UdpSocket::peek", PURE),
    item("std::net::UdpSocket::peek_from", PURE),
    item("std::net::UdpSocket::peer_addr", PURE),
    item("std::net::UdpSocket::recv", PURE),
    item("std::net::UdpSocket::recv_from", PURE),
    item("std::net::UdpSocket::send", PURE),
    item("std::net::UdpSocket::set_broadcast", PURE),
    item("std::net::UdpSocket::set_multicast_loop_v4", PURE),
    item("std::net::UdpSocket::set_multicast_loop_v6", PURE),
    item("std::net::UdpSocket::set_multicast_ttl_v4", PURE),
    item("std::net::UdpSocket::set_ttl", PURE),
    item("std::net::UdpSocket::take_error", PURE),
    item("std::net::UdpSocket::ttl", PURE),
    item("std::os::fd::BorrowedFd::try_clone_to_owned", PURE).on(Platform::Unix),
    impl_of("std::fmt::Debug", "fmt", Adt("std::os::fd::OwnedFd"), PURE).on(Platform::Unix),
    item("std::os::fd::OwnedFd::try_clone", PURE).on(Platform::Unix),
    impl_of(
        "std::os::linux::net::SocketAddrExt",
        "as_abstract_name",
        Adt("std::os::unix::net::SocketAddr"),
        PURE,
    )
    .on(Platform::Linux),
    item("std::os::unix::net::SocketAddr::as_pathname", PURE).on(Platform::Unix),
    impl_of(
        "std::fmt::Debug",
        "fmt",
        Adt("std::os::unix::net::SocketAddr"),
        PURE,
    )
    .on(Platform::Unix),
    item("std::os::unix::net::SocketAddr::from_parts", PURE).on(Platform::Unix),
    item("std::os::unix::net::SocketAddr::is_unnamed", PURE).on(Platform::Unix),
    impl_of(
        "std::fmt::Debug",
        "fmt",
        Adt("std::os::unix::net::UnixDatagram"),
        PURE,
    )
    .on(Platform::Unix),
    item("std::os::unix::net::UnixDatagram::local_addr", PURE).on(Platform::Unix),
    item("std::os::unix::net::UnixDatagram::peer_addr", PURE).on(Platform::Unix),
    item("std::os::unix::net::UnixDatagram::recv", PURE).on(Platform::Unix),
    item("std::os::unix::net::UnixDatagram::recv_from", PURE).on(Platform::Unix),
    item("std::os::unix::net::UnixDatagram::send", PURE).on(Platform::Unix),
    item("std::os::unix::net::UnixDatagram::shutdown", PURE).on(Platform::Unix),
    item("std::os::unix::net::UnixDatagram::take_error", PURE).on(Platform::Unix),
    impl_of(
        "std::fmt::Debug",
        "fmt",
        Adt("std::os::unix::net::UnixListener"),
        PURE,
    )
    .on(Platform::Unix),
    item("std::os::unix::net::UnixListener::local_addr", PURE).on(Platform::Unix),
    item("std::os::unix::net::UnixListener::take_error", PURE).on(Platform::Unix),
    impl_of(
        "std::io::Write",
        "flush",
        Adt("std::os::unix::net::UnixStream"),
        PURE,
    )
    .on(Platform::Unix),
    impl_of(
        "std::fmt::Debug",
        "fmt",
        Adt("std::os::unix::net::UnixStream"),
        PURE,
    )
    .on(Platform::Unix),
    item("std::os::unix::net::UnixStream::local_addr", PURE).on(Platform::Unix),
    item("std::os::unix::net::UnixStream::pair", PURE).on(Platform::Unix),
    item("std::os::unix::net::UnixStream::peer_addr", PURE).on(Platform::Unix),
    impl_of(
        "std::io::Read",
        "read",
        Adt("std::os::unix::net::UnixStream"),
        PURE,
    )
    .on(Platform::Unix),
    impl_of(
        "std::io::Read",
        "read_buf",
        Adt("std::os::unix::net::UnixStream"),
        PURE,
    )
    .on(Platform::Unix),
    impl_of(
        "std::io::Read",
        "read_vectored",
        Adt("std::os::unix::net::UnixStream"),
        PURE,
    )
    .on(Platform::Unix),
    item("std::os::unix::net::UnixStream::shutdown", PURE).on(Platform::Unix),
    item("std::os::unix::net::UnixStream::take_error", PURE).on(Platform::Unix),
    item("std::os::unix::net::UnixStream::try_clone", PURE).on(Platform::Unix),
    impl_of(
        "std::io::Write",
        "write",
        Adt("std::os::unix::net::UnixStream"),
        PURE,
    )
    .on(Platform::Unix),
    impl_of(
        "std::io::Write",
        "write_vectored",
        Adt("std::os::unix::net::UnixStream"),
        PURE,
    )
    .on(Platform::Unix),
    item("std::os::unix::net::addr::sockaddr_un", PURE).on(Platform::Unix),
    item(
        "std::os::windows::io::BorrowedHandle::try_clone_to_owned",
        PURE,
    )
    .on(Platform::Windows),
    item("std::os::windows::io::OwnedHandle::try_clone", PURE).on(Platform::Windows),
    item("std::panic::set_backtrace_style", PURE),
    item("std::panic::take_hook", PURE),
    item("std::path::Path::_ends_with", PURE),
    item("std::path::Path::_starts_with", PURE),
    item("std::path::Path::_strip_prefix", PURE),
    item("std::path::Path::ancestors", PURE),
    item("std::path::Path::as_os_str", PURE),
    item("std::path::Path::components", PURE),
    item("std::path::Path::display", PURE),
    item("std::path::Path::extension", PURE),
    item("std::path::Path::file_name", PURE),
    item("std::path::Path::file_prefix", PURE),
    item("std::path::Path::file_stem", PURE),
    impl_of("std::fmt::Debug", "fmt", Adt("std::path::Path"), PURE),
    item("std::path::Path::has_root", PURE),
    item("std::path::Path::is_absolute", PURE),
    item("std::path::Path::is_relative", PURE),
    item("std::path::Path::iter", PURE),
    item("std::path::Path::new", PURE),
    item("std::path::Path::parent", PURE),
    item("std::path::PathBuf::as_path", PURE),
    impl_of("std::ops::Deref", "deref", Adt("std::path::PathBuf"), PURE),
    impl_of("std::fmt::Debug", "fmt", Adt("std::path::PathBuf"), PURE),
    item("std::path::PathBuf::pop", PURE),
    impl_of(
        "std::fmt::Debug",
        "fmt",
        Adt("std::path::StripPrefixError"),
        PURE,
    ),
    impl_of(
        "std::fmt::Display",
        "fmt",
        Adt("std::path::StripPrefixError"),
        PURE,
    ),
    item("std::path::compare_components", PURE),
    impl_of("std::fmt::Debug", "fmt", Adt("std::process::Child"), PURE),
    item("std::process::Child::kill", PURE),
    item("std::process::Child::try_wait", PURE),
    item("std::process::Child::wait", PURE),
    impl_of(
        "std::io::Read",
        "read",
        Adt("std::process::ChildStderr"),
        PURE,
    ),
    impl_of(
        "std::io::Write",
        "flush",
        Adt("std::process::ChildStdin"),
        PURE,
    ),
    impl_of(
        "std::io::Write",
        "write",
        Adt("std::process::ChildStdin"),
        PURE,
    ),
    impl_of(
        "std::io::Read",
        "read",
        Adt("std::process::ChildStdout"),
        PURE,
    ),
    item("std::process::Command::env_clear", PURE),
    item("std::process::Command::get_args", PURE),
    item("std::process::Command::get_current_dir", PURE),
    item("std::process::Command::get_envs", PURE),
    item("std::process::Command::get_program", PURE),
    impl_of(
        "std::iter::Iterator",
        "next",
        Adt("std::process::CommandArgs"),
        PURE,
    ),
    impl_of(
        "std::iter::Iterator",
        "next",
        Adt("std::process::CommandEnvs"),
        PURE,
    ),
    impl_of(
        "std::fmt::Debug",
        "fmt",
        Adt("std::process::ExitStatus"),
        PURE,
    ),
    impl_of(
        "std::fmt::Display",
        "fmt",
        Adt("std::process::ExitStatus"),
        PURE,
    ),
    item("std::process::abort", PURE),
    item("std::process::exit", PURE),
    item("std::process::id", PURE),
    item("std::sync::Barrier::wait", PURE),
    item("std::sync::Condvar::notify_all", PURE),
    item("std::sync::Condvar::notify_one", PURE),
    impl_of(
        "std::fmt::Debug",
        "fmt",
        Adt("std::sync::mpsc::RecvTimeoutError"),
        PURE,
    ),
    impl_of(
        "std::fmt::Display",
        "fmt",
        Adt("std::sync::mpsc::RecvTimeoutError"),
        PURE,
    ),
    item("std::sys::alloc::windows::get_process_heap", PURE).on(Platform::Windows),
    impl_of(
        "std::os::fd::AsFd",
        "as_fd",
        Adt("std::sys::fd::unix::FileDesc"),
        PURE,
    )
    .on(Platform::Unix),
    item("std::sys::fs::unix::File::read_buf", PURE).on(Platform::Unix),
    item("std::sys::fs::windows::File::read", PURE).on(Platform::Windows),
    item("std::sys::fs::windows::File::read_vectored", PURE).on(Platform::Windows),
    item(
        "std::sys::io::is_terminal::windows::handle_is_console",
        PURE,
    )
    .on(Platform::Windows),
    item(
        "std::sys::net::connection::socket::UdpSocket::send_to",
        PURE,
    )
    .on(Platform::NotWasm),
    impl_of(
        "std::os::fd::AsFd",
        "as_fd",
        Adt("std::sys::net::connection::socket::unix::Socket"),
        PURE,
    )
    .on(Platform::Unix),
    item("std::sys::path::windows_prefix::parse_prefix", PURE).on(Platform::Windows),
    item("std::sys::process::unix::common::Command::stderr", PURE).on(Platform::Unix),
    item("std::sys::process::unix::common::Command::stdin", PURE).on(Platform::Unix),
    item("std::sys::process::unix::common::Command::stdout", PURE).on(Platform::Unix),
    item("std::sys::process::windows::Command::stderr", PURE).on(Platform::Windows),
    item("std::sys::process::windows::Command::stdin", PURE).on(Platform::Windows),
    item("std::sys::process::windows::Command::stdout", PURE).on(Platform::Windows),
    item("std::sys::random::hashmap_random_keys", PURE),
    impl_of(
        "std::io::Write",
        "write",
        Adt("std::sys::stdio::unix::Stderr"),
        PURE,
    )
    .on(Platform::Unix),
    impl_of(
        "std::io::Write",
        "write_vectored",
        Adt("std::sys::stdio::unix::Stderr"),
        PURE,
    )
    .on(Platform::Unix),
    impl_of(
        "std::io::Write",
        "write",
        Adt("std::sys::stdio::unix::Stdout"),
        PURE,
    )
    .on(Platform::Unix),
    impl_of(
        "std::io::Write",
        "write_vectored",
        Adt("std::sys::stdio::unix::Stdout"),
        PURE,
    )
    .on(Platform::Unix),
    item("std::sys::thread::unix::Thread::join", PURE).on(Platform::Unix),
    item("std::sys::thread::windows::Thread::join", PURE).on(Platform::Windows),
    item("std::thread::Thread::name", PURE),
    item("std::thread::Thread::unpark", PURE),
    item("std::thread::ThreadId::new", PURE),
    item("std::thread::current", PURE),
    item("std::thread::park", PURE),
    item("std::thread::park_timeout", PURE),
    item(
        "std::thread::scoped::ScopeData::increment_num_running_threads",
        PURE,
    ),
    item("std::thread::sleep", PURE),
    item("std::thread::yield_now", PURE),
    impl_of(
        "std::fmt::Debug",
        "fmt",
        Adt("std::time::SystemTimeError"),
        PURE,
    ),
    impl_of(
        "std::fmt::Display",
        "fmt",
        Adt("std::time::SystemTimeError"),
        PURE,
    ),
    impl_of(
        "std::io::Read",
        "read_exact",
        Ref(&Adt("std::fs::File")),
        PURE,
    ),
    impl_of(
        "std::io::Write",
        "write_all",
        Ref(&Adt("std::fs::File")),
        PURE,
    ),
    impl_of(
        "std::io::Read",
        "read_exact",
        Ref(&Adt("std::net::TcpStream")),
        PURE,
    ),
    impl_of(
        "std::io::Write",
        "write_all",
        Ref(&Adt("std::net::TcpStream")),
        PURE,
    ),
    impl_of("std::ops::Deref", "deref", Adt("std::rc::Rc"), PURE),
    impl_of("std::ops::Deref", "deref", Adt("std::sync::Arc"), PURE),
    impl_of(
        "std::os::unix::fs::FileExt",
        "read_at",
        Adt("std::fs::File"),
        PURE,
    )
    .on(Platform::Unix),
    impl_of(
        "std::os::unix::fs::FileExt",
        "write_at",
        Adt("std::fs::File"),
        PURE,
    )
    .on(Platform::Unix),
    impl_of("std::io::Read", "read_exact", Adt("std::fs::File"), PURE),
    impl_of("std::io::Write", "write_all", Adt("std::fs::File"), PURE),
    // The guard of the buffer that `BufWriter::flush_buf` defines in its body.
    ModelSpec::new(
        ModelTarget::Named {
            scope: "std::io::BufWriter::flush_buf",
            name: NamePattern::Exact("remaining"),
        },
        PURE,
    ),
    impl_of(
        "std::os::fd::AsRawFd",
        "as_raw_fd",
        Adt("std::io::Stderr"),
        PURE,
    )
    .on(Platform::Unix),
    impl_of(
        "std::os::fd::AsRawFd",
        "as_raw_fd",
        Adt("std::io::Stdin"),
        PURE,
    )
    .on(Platform::Unix),
    impl_of(
        "std::os::fd::AsRawFd",
        "as_raw_fd",
        Adt("std::io::Stdout"),
        PURE,
    )
    .on(Platform::Unix),
    impl_of(
        "std::os::windows::io::AsRawHandle",
        "as_raw_handle",
        Adt("std::io::Stderr"),
        PURE,
    )
    .on(Platform::Windows),
    impl_of(
        "std::os::windows::io::AsRawHandle",
        "as_raw_handle",
        Adt("std::io::Stdin"),
        PURE,
    )
    .on(Platform::Windows),
    impl_of(
        "std::os::windows::io::AsRawHandle",
        "as_raw_handle",
        Adt("std::io::Stdout"),
        PURE,
    )
    .on(Platform::Windows),
    impl_of(
        "std::io::Read",
        "read_exact",
        Adt("std::net::TcpStream"),
        PURE,
    ),
    impl_of(
        "std::io::Write",
        "write_all",
        Adt("std::net::TcpStream"),
        PURE,
    ),
    impl_of(
        "std::io::Read",
        "read_exact",
        Adt("std::process::ChildStderr"),
        PURE,
    ),
    impl_of(
        "std::io::Write",
        "write_all",
        Adt("std::process::ChildStdin"),
        PURE,
    ),
    impl_of(
        "std::io::Read",
        "read_exact",
        Adt("std::process::ChildStdout"),
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::TypeMethods {
            self_ty: Adt("std::path::Components"),
            trait_impls: TraitImpls::All,
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::TypeMethods {
            self_ty: Adt("std::path::Display"),
            trait_impls: TraitImpls::All,
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "std::sys::cmath",
            except: &[],
            trait_impls: TraitImpls::All,
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "std::sys::io::error",
            except: &[],
            trait_impls: TraitImpls::All,
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "std::sys::pal",
            except: &[],
            trait_impls: TraitImpls::All,
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Module {
            path: "std::sys::sync",
            except: &[],
            trait_impls: TraitImpls::All,
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::TypeMethods {
            self_ty: Adt("std::time::Instant"),
            trait_impls: TraitImpls::All,
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::TypeMethods {
            self_ty: Adt("std::time::SystemTime"),
            trait_impls: TraitImpls::All,
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::TypeMethods {
            self_ty: Adt("std::thread::local_impl::EagerStorage"),
            trait_impls: TraitImpls::All,
        },
        Model::Pure(PureCondition::FirstArgNoDrop),
    )
    .on(Platform::NotWasm),
    item(
        "std::fs::DirEntry::metadata",
        Model::Pure(PureCondition::LinuxGnu),
    ),
    item(
        "std::fs::DirEntry::file_type",
        Model::Pure(PureCondition::LinuxGnu),
    ),
    item(
        "std::io::Write::write_fmt",
        Model::Pure(PureCondition::FirstArgAdt("std::sys::stdio::unix::Stderr")),
    )
    .on(Platform::Unix),
    ModelSpec::new(ModelTarget::Crate("std_detect"), PURE),
];

/// The foreign functions that use no heap, by their crate and name, whatever ABI declares them:
/// the marker that `alloc` calls before each allocation to keep the allocator shim required, the
/// SIMD kernels of `blake3`, which hash caller buffers, and the reads of the stack pointer and of
/// the stack direction of `psm` (a register move or a constant, in the assembly of each
/// architecture; `psm` declares them `extern "sysv64"` on x86-64).
pub(super) const FOREIGN_SPECS: &[ModelSpec] = &[
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "alloc",
            name: "__rust_no_alloc_shim_is_unstable_v2",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_compress_in_place_avx512",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_compress_in_place_sse41",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_compress_in_place_sse2",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_compress_xof_avx512",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_compress_xof_sse41",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_compress_xof_sse2",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_hash_many_avx512",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_hash_many_avx2",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_hash_many_sse41",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_hash_many_sse2",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_hash_many_neon",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_xof_many_avx512",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "psm",
            name: "rust_psm_stack_pointer",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "psm",
            name: "rust_psm_stack_direction",
        },
        PURE,
    ),
];
