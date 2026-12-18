// only-linux
//! kyle-elliott/heapguard#58: the functions of `std` without MIR that real code calls most resolve
//! to reviewed models, not to opaque calls: the system calls on descriptors and sockets and the
//! formatting implementations that only write to their `Formatter` are allocation-free;
//! `SplitPaths::next`, `set_var`, `Thread::new` and the `Debug` of a `File` allocate. Some were
//! wrongly listed as allocation-free and now allocate conditionally: the path functions that copy
//! a path into a C string, `available_parallelism`, and `stdout()` and `stdin()`.
#![crate_type = "lib"]

use std::fmt;
use std::io::{BufRead as _, IoSlice, Read as _, Write as _};
use std::os::fd::{AsFd as _, OwnedFd};
use std::os::unix::net::UnixStream;

/// `try_clone_to_owned` is an `fcntl(F_DUPFD_CLOEXEC)`.
pub fn clone_fd(file: &std::fs::File) -> std::io::Result<OwnedFd> {
    file.as_fd().try_clone_to_owned()
}

/// The reads and writes of a shared `UnixStream` are `recv`, `send` and `writev`.
pub fn unix_stream_io(mut stream: &UnixStream, buf: &mut [u8], parts: &[IoSlice<'_>]) -> bool {
    stream.read(buf).is_ok() && stream.write_vectored(parts).is_ok()
}

/// A `BufReader` fills its buffer through the `read_buf` of the `File`, a `read`.
pub fn fill_from_file(reader: &mut std::io::BufReader<std::fs::File>) -> usize {
    reader.fill_buf().map_or(0, <[u8]>::len)
}

/// The `Display` of `StripPrefixError` and the `Debug` of a `UnixStream` only write to the
/// formatter.
pub struct Report<'a>(pub &'a std::path::StripPrefixError, pub &'a UnixStream);

impl fmt::Display for Report<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.0, f)?;
        fmt::Debug::fmt(self.1, f)
    }
}

/// Each path that `SplitPaths::next` yields is a new `PathBuf`.
pub fn count_paths(value: &std::ffi::OsStr) -> usize {
    std::env::split_paths(value).count()
}

/// `setenv` copies the key and the value into C strings and the C library grows the environment.
pub fn set(key: &str, value: &str) {
    unsafe { std::env::set_var(key, value) }
}

/// `Thread::new` allocates the shared data of the thread handle.
pub fn spawn_and_join() {
    let _ = std::thread::spawn(|| ()).join();
}

/// The `Debug` of a `File` reads the path of its descriptor into a `PathBuf`.
pub fn debug_file(file: &std::fs::File, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Debug::fmt(file, f)
}

/// A hard link and a change of permissions copy each path into a C string, on the heap from 384
/// bytes on.
pub fn link_and_chmod(
    from: &std::path::Path,
    to: &std::path::Path,
    perm: std::fs::Permissions,
) -> bool {
    std::fs::hard_link(from, to).is_ok() && std::fs::set_permissions(to, perm).is_ok()
}

/// `available_parallelism` reads the cgroup files of the process into a `Vec` and a `PathBuf`.
pub fn parallelism() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from)
}

/// The first call of `stdout()` builds the buffer of the standard output.
pub fn flush_stdout() -> bool {
    std::io::stdout().flush().is_ok()
}
