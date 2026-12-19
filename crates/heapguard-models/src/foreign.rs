//! The foreign functions that use no heap: the marker of the allocator shim of `alloc`, the SIMD
//! kernels of `blake3`, the stack pointer reads of `psm`, and a reviewed list of the functions of
//! the C library, which match by the symbol that a declaration of any crate links to. Any other
//! foreign function is an unknown effect (`FFI boundary`).
//!
//! A call of such a function keeps the `FFI` extended effect: it still crosses the foreign
//! function interface, and the list only resolves its heap effects.
//!
//! The list is chosen by what each function does in glibc and musl, not analyzed: a
//! direct system call, a conversion of its arguments on the stack, or an access to the caller's
//! memory or to static or thread-local state of the C library, with no allocation of the C
//! library known in either. A function that allocates, frees, runs a callback, or whose behavior
//! differs between versions of glibc in a way that may allocate, stays unknown.

use crate::pure::is_sorted;

/// The C library of the target, as far as [`is_pure_c_library_function`] reads it: the list of
/// its functions holds only on the C libraries it was chosen for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetLibc {
    /// glibc or musl on Linux, which the list of functions of the C library was chosen for.
    GlibcOrMusl,
    /// Any other C library, whose functions stay unknown: the C runtime of Windows, for one, may
    /// allocate a buffer in `read` to translate a text-mode file.
    Other,
}

/// The C library functions that wrap system calls, or the vDSO's versions of them, without the
/// heap: each passes its arguments, or a copy that it converts on the stack (`ioctl`,
/// `getsockopt` and `fcntl` of 32-bit targets with a 64-bit `time_t`, `tcsetattr`, `stat`), to
/// one call or a fixed sequence of calls of the kernel (`nice`: `getpriority` and
/// `setpriority`; `alarm` and `sleep`: `setitimer` and `nanosleep`; `isatty`: an `ioctl`;
/// `gethostname`: `uname`; `if_nametoindex` and `if_indextoname`: `socket`, `ioctl`, `close`;
/// `openlog` and `closelog`: `socket`, `connect`, `close`; `signal`: `sigaction`; `ptsname`:
/// an `ioctl` into a static buffer; `clock_gettime` and `sched_getcpu`: the vDSO or the `rseq`
/// area), and touches only the caller's memory, the stack, `errno` and the static state of the
/// C library. `readdir` and `readdir64` fill the buffer that `opendir` allocated in the `DIR`
/// with `getdents64`. `syscall` passes any system call through. `_exit`, `execv` and `execve`
/// end the process or replace its image. `abort`, `raise`, `kill` and `pthread_kill` send a
/// signal: the handler that it runs is outside the analysis, as a signal at any other point of
/// the program is. Sorted by bytes for the binary search.
///
/// Not on the list, and so unknown: `sysconf` (`_SC_TZNAME_MAX` reads the time zone file into
/// the heap, `_SC_NPROCESSORS_CONF` may open a directory), `dlsym` (an error or a lookup that
/// adds a dependency allocates), `localtime_r` (the time zone), `strerror_r` (the translation of
/// the message), `getcwd` (a null buffer allocates the result), the `statvfs` family and
/// `pathconf` (may read `/proc/mounts` through a `FILE`), `shm_open` (an older glibc finds the
/// mount of `/dev/shm` that way), `readv` and `writev` (an older glibc copies a long vector into
/// the heap), `faccessat` (the emulation of `AT_EACCESS` on an older kernel reads the groups of
/// the process), the asynchronous I/O that queues a request (`aio_read`, `aio_cancel`: requests in
/// the heap, helper threads), `fork`, `clone`, `posix_spawn` and `dl_iterate_phdr` (run
/// callbacks or code of a child), the name service (`getpwnam_r`, `getgrouplist`), the functions
/// that allocate or free (`opendir`, `closedir`, `getifaddrs`, `timer_create`, `timer_delete`,
/// `posix_spawn_file_actions_addopen`), and any function that was not reviewed.
const SYSTEM_CALLS: &[&str] = &[
    "_exit",
    "abort",
    "accept",
    "accept4",
    "access",
    "acct",
    "alarm",
    "bind",
    "chdir",
    "chmod",
    "chown",
    "chroot",
    "clock_getcpuclockid",
    "clock_getres",
    "clock_gettime",
    "clock_nanosleep",
    "clock_settime",
    "close",
    "closelog",
    "connect",
    "dup",
    "dup2",
    "dup3",
    "epoll_create",
    "epoll_create1",
    "epoll_ctl",
    "epoll_wait",
    "eventfd",
    "execv",
    "execve",
    "fallocate",
    "fallocate64",
    "fanotify_init",
    "fchdir",
    "fchmodat",
    "fchown",
    "fchownat",
    "fcntl",
    "fdatasync",
    "fgetxattr",
    "flistxattr",
    "flock",
    "fremovexattr",
    "fsetxattr",
    "fstat",
    "fstat64",
    "fstatat",
    "fstatat64",
    "fstatfs",
    "fstatfs64",
    "fsync",
    "ftruncate",
    "ftruncate64",
    "futimens",
    "getegid",
    "geteuid",
    "getgid",
    "getgroups",
    "gethostname",
    "getpeername",
    "getpgid",
    "getpgrp",
    "getpid",
    "getppid",
    "getpriority",
    "getresgid",
    "getresuid",
    "getrlimit",
    "getrlimit64",
    "getrusage",
    "getsid",
    "getsockname",
    "getsockopt",
    "getuid",
    "getxattr",
    "if_indextoname",
    "if_nametoindex",
    "inotify_add_watch",
    "inotify_init1",
    "inotify_rm_watch",
    "ioctl",
    "isatty",
    "kill",
    "lgetxattr",
    "link",
    "linkat",
    "listen",
    "listxattr",
    "llistxattr",
    "lremovexattr",
    "lseek",
    "lseek64",
    "lsetxattr",
    "lstat",
    "lstat64",
    "lutimes",
    "memfd_create",
    "mkdir",
    "mkdirat",
    "mkfifo",
    "mknod",
    "mknodat",
    "mount",
    "mq_close",
    "mq_getattr",
    "mq_open",
    "mq_receive",
    "mq_send",
    "mq_setattr",
    "mq_timedreceive",
    "mq_unlink",
    "nanosleep",
    "nice",
    "open",
    "open64",
    "openat",
    "openat64",
    "openlog",
    "pause",
    "personality",
    "pipe",
    "pipe2",
    "poll",
    "posix_fadvise",
    "posix_fadvise64",
    "posix_openpt",
    "ppoll",
    "prctl",
    "pread",
    "pread64",
    "process_vm_readv",
    "process_vm_writev",
    "pthread_kill",
    "pthread_sigmask",
    "ptrace",
    "ptsname",
    "ptsname_r",
    "pwrite",
    "pwrite64",
    "quotactl",
    "raise",
    "read",
    "readdir",
    "readdir64",
    "readlink",
    "readlinkat",
    "reboot",
    "recv",
    "recvfrom",
    "recvmmsg",
    "recvmsg",
    "removexattr",
    "rename",
    "renameat",
    "rmdir",
    "sched_getaffinity",
    "sched_getcpu",
    "sched_setaffinity",
    "sched_yield",
    "select",
    "send",
    "sendfile",
    "sendfile64",
    "sendmmsg",
    "sendmsg",
    "sendto",
    "setdomainname",
    "setegid",
    "seteuid",
    "setfsgid",
    "setfsuid",
    "setgid",
    "setgroups",
    "sethostname",
    "setpgid",
    "setpriority",
    "setresgid",
    "setresuid",
    "setrlimit",
    "setrlimit64",
    "setsid",
    "setsockopt",
    "setuid",
    "setxattr",
    "shutdown",
    "sigaction",
    "signal",
    "signalfd",
    "sigprocmask",
    "sigsuspend",
    "sigwait",
    "sleep",
    "socket",
    "socketpair",
    "splice",
    "stat",
    "stat64",
    "statfs",
    "statfs64",
    "symlink",
    "symlinkat",
    "sync",
    "syscall",
    "sysinfo",
    "tcdrain",
    "tcflow",
    "tcflush",
    "tcgetattr",
    "tcgetpgrp",
    "tcgetsid",
    "tcsendbreak",
    "tcsetattr",
    "tcsetpgrp",
    "tee",
    "timer_getoverrun",
    "timer_gettime",
    "timer_settime",
    "timerfd_create",
    "timerfd_gettime",
    "timerfd_settime",
    "truncate",
    "truncate64",
    "umask",
    "umount",
    "umount2",
    "uname",
    "unlink",
    "unlinkat",
    "unlockpt",
    "unshare",
    "utimensat",
    "utimes",
    "vmsplice",
    "waitid",
    "waitpid",
    "write",
];

/// The C library functions that map, unmap or change pages of the address space with a system
/// call (`posix_madvise` ignores `POSIX_MADV_DONTNEED` and passes any other advice to `madvise`).
/// They do not go through the allocator (`malloc`) and are no heap effect: the memory that a
/// crate maps itself is the operating system's, not the heap's. Sorted by bytes.
const ADDRESS_SPACE_CALLS: &[&str] = &[
    "madvise",
    "mlock",
    "mlockall",
    "mmap",
    "mmap64",
    "mprotect",
    "mremap",
    "msync",
    "munlock",
    "munlockall",
    "munmap",
    "posix_madvise",
];

/// The C library functions that compute on the caller's memory, or read the state of the thread
/// or of the C library, without a system call: the signal sets, the speeds of a `termios`, the
/// attributes of `posix_spawn` (`posix_spawnattr_destroy` frees nothing), the fields of a `DIR`
/// (`dirfd`) and of an `aiocb` (`aio_error`, `aio_return`), the thread descriptor
/// (`pthread_self`), the address of `errno`, the range of the real-time signals, the log mask of
/// `syslog`, `memchr` and `strlen`. Sorted by bytes.
const MEMORY_ONLY: &[&str] = &[
    "__errno_location",
    "__libc_current_sigrtmax",
    "__libc_current_sigrtmin",
    "aio_error",
    "aio_error64",
    "aio_return",
    "aio_return64",
    "cfgetispeed",
    "cfgetospeed",
    "cfmakeraw",
    "cfsetispeed",
    "cfsetospeed",
    "cfsetspeed",
    "dirfd",
    "memchr",
    "posix_spawn_file_actions_init",
    "posix_spawnattr_destroy",
    "posix_spawnattr_getflags",
    "posix_spawnattr_getpgroup",
    "posix_spawnattr_getsigdefault",
    "posix_spawnattr_getsigmask",
    "posix_spawnattr_init",
    "posix_spawnattr_setflags",
    "posix_spawnattr_setpgroup",
    "posix_spawnattr_setsigdefault",
    "posix_spawnattr_setsigmask",
    "pthread_self",
    "setlogmask",
    "sigaddset",
    "sigdelset",
    "sigemptyset",
    "sigfillset",
    "sigismember",
    "strlen",
];

const _: () = assert!(
    is_sorted(SYSTEM_CALLS) && is_sorted(ADDRESS_SPACE_CALLS) && is_sorted(MEMORY_ONLY),
    "the lists of C library functions must stay sorted by bytes"
);

/// Whether the foreign function `item` of `krate` uses no heap of the process: the marker that
/// `alloc` calls before each allocation to keep the allocator shim required, the SIMD kernels of
/// `blake3`, which hash caller buffers, and the reads of the stack pointer and of the stack
/// direction of `psm` (a register move or a constant, in the assembly of each architecture).
///
/// They match by the crate and the item name, whatever ABI declares the item: `psm` declares its
/// functions `extern "sysv64"` on x86-64. The functions of the C library match by their symbol
/// instead ([`is_pure_c_library_function`]).
#[must_use]
pub fn is_pure_foreign_function(krate: &str, item: &str) -> bool {
    PURE_FOREIGN_FUNCTIONS.contains(&(krate, item))
}

/// The foreign functions of [`is_pure_foreign_function`], by their crate and name.
pub(crate) const PURE_FOREIGN_FUNCTIONS: &[(&str, &str)] = &[
    ("alloc", "__rust_no_alloc_shim_is_unstable_v2"),
    ("blake3", "blake3_compress_in_place_avx512"),
    ("blake3", "blake3_compress_in_place_sse41"),
    ("blake3", "blake3_compress_in_place_sse2"),
    ("blake3", "blake3_compress_xof_avx512"),
    ("blake3", "blake3_compress_xof_sse41"),
    ("blake3", "blake3_compress_xof_sse2"),
    ("blake3", "blake3_hash_many_avx512"),
    ("blake3", "blake3_hash_many_avx2"),
    ("blake3", "blake3_hash_many_sse41"),
    ("blake3", "blake3_hash_many_sse2"),
    ("blake3", "blake3_hash_many_neon"),
    ("blake3", "blake3_xof_many_avx512"),
    ("psm", "rust_psm_stack_pointer"),
    ("psm", "rust_psm_stack_direction"),
];

/// Whether the function of the C library that a foreign declaration links to by `symbol` uses
/// no heap of the process, when `libc` is [`TargetLibc::GlibcOrMusl`]: the system calls, the
/// operations on the address space and the computations on memory in the lists above.
///
/// A symbol names one function whichever crate declares it, and whatever the item is named:
/// `read` of `libc` and of any other crate, `__errno_location` that `errno` declares as
/// `errno_location`. A symbol of a version of glibc (`cfgetispeed@GLIBC_2.2.5`, which `libc`
/// links on Linux with glibc) names the function at that version, which the lists hold for as
/// for any other; a version of another library (`read@MYLIB_1`) names another function. The
/// symbols that `libc` links some functions to on 32-bit targets with a 64-bit `time_t`
/// (`__fstat64_time64` of glibc, `__fstat_time64` of musl) were not reviewed and stay unknown.
#[must_use]
pub fn is_pure_c_library_function(symbol: &str, libc: TargetLibc) -> bool {
    libc == TargetLibc::GlibcOrMusl && {
        let name = match symbol.split_once('@') {
            Some((name, version)) if version.trim_start_matches('@').starts_with("GLIBC_") => name,
            _ => symbol,
        };
        [SYSTEM_CALLS, ADDRESS_SPACE_CALLS, MEMORY_ONLY]
            .iter()
            .any(|list| list.binary_search(&name).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::{TargetLibc, is_pure_c_library_function, is_pure_foreign_function};

    /// The listed functions of `alloc`, `blake3` and `psm` use no heap, the other functions of
    /// those crates stay unknown, and a function of the C library does not match by its crate.
    #[test]
    fn foreign_functions_of_crates_are_pure_only_on_their_lists() {
        for (name, krate, item, pure) in [
            (
                "allocator shim marker",
                "alloc",
                "__rust_no_alloc_shim_is_unstable_v2",
                true,
            ),
            ("simd kernel", "blake3", "blake3_hash_many_avx2", true),
            ("stack pointer", "psm", "rust_psm_stack_pointer", true),
            ("stack switch", "psm", "rust_psm_on_stack", false),
            ("C library by its crate", "libc", "getsockopt", false),
        ] {
            assert_eq!(
                is_pure_foreign_function(krate, item),
                pure,
                "{name}: `{krate}::{item}`"
            );
        }
    }

    /// The listed symbols use no heap on glibc and musl, at any version of glibc; the functions
    /// that allocate, free, run a callback or may allocate in glibc stay unknown, a symbol that
    /// only ends like a listed name or is of another library's version does, and every symbol
    /// does on a C library that the list was not chosen for.
    #[test]
    fn c_library_functions_are_pure_only_on_the_list_and_its_c_libraries() {
        let linux = TargetLibc::GlibcOrMusl;
        let other = TargetLibc::Other;
        for (name, symbol, libc, pure) in [
            ("system call", "getsockopt", linux, true),
            ("variadic system call", "syscall", linux, true),
            ("address space", "mmap", linux, true),
            ("thread state", "pthread_self", linux, true),
            ("errno location", "__errno_location", linux, true),
            ("glibc version", "cfgetispeed@GLIBC_2.2.5", linux, true),
            ("versioned allocator", "malloc@GLIBC_2.2.5", linux, false),
            ("version of another library", "read@MYLIB_1", linux, false),
            ("renamed symbol", "my_read", linux, false),
            ("system call elsewhere", "read", other, false),
            ("thread state elsewhere", "pthread_self", other, false),
            ("allocator", "malloc", linux, false),
            ("deallocator", "free", linux, false),
            ("duplicate string", "strdup", linux, false),
            ("time zone", "localtime_r", linux, false),
            ("time zone limit", "sysconf", linux, false),
            ("dynamic symbol", "dlsym", linux, false),
            ("name lookup", "getaddrinfo", linux, false),
            ("frees the stream", "closedir", linux, false),
            ("allocates the stream", "opendir", linux, false),
            ("callback", "dl_iterate_phdr", linux, false),
            ("fork handlers", "fork", linux, false),
            ("thread", "pthread_create", linux, false),
        ] {
            assert_eq!(
                is_pure_c_library_function(symbol, libc),
                pure,
                "{name}: `{symbol}` on {libc:?}"
            );
        }
    }
}
