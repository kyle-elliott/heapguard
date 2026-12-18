//! The foreign functions that use no heap: the marker of the allocator shim of `alloc`, the SIMD
//! kernels of `blake3`, the stack pointer reads of `psm`, and a reviewed list of the functions of
//! the `libc` crate. Any other foreign function is an unknown effect (`FFI boundary`).
//!
//! A call of such a function keeps the `FFI` extended effect: it still crosses the foreign
//! function interface, and the list only resolves its heap effects.
//!
//! The `libc` list is chosen by what each function does in glibc and musl, not analyzed: a
//! direct system call, a conversion of its arguments on the stack, or an access to the caller's
//! memory or to static or thread-local state of the C library, with no allocation of the C
//! library known in either. A function that allocates, frees, runs a callback, or whose behavior
//! differs between versions of glibc in a way that may allocate, stays unknown.

use crate::pure::is_sorted;

/// The C library of the target, as far as [`is_pure_foreign_function`] reads it: the list of
/// `libc` functions holds only on the C libraries it was chosen for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetLibc {
    /// glibc or musl on Linux, which the list of `libc` functions was chosen for.
    GlibcOrMusl,
    /// Any other C library, whose functions stay unknown: the C runtime of Windows, for one, may
    /// allocate a buffer in `read` to translate a text-mode file.
    Other,
}

/// The functions of `libc` that wrap system calls, or the vDSO's versions of them, without the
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

/// The functions of `libc` that map, unmap or change pages of the address space with a system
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

/// The functions of `libc` that compute on the caller's memory, or read the state of the thread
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
    "aio_return",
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
    "the lists of libc functions must stay sorted by bytes"
);

/// Whether the foreign function `item` of `krate` uses no heap of the process: the marker that
/// `alloc` calls before each allocation to keep the allocator shim required, the SIMD kernels of
/// `blake3`, which hash caller buffers, the reads of the stack pointer and of the stack direction
/// of `psm` (a register move or a constant, in the assembly of each architecture), and, when
/// `libc` is [`TargetLibc::GlibcOrMusl`], the system calls, the operations on the address space
/// and the computations on memory of `libc` in the lists above.
///
/// `libc` matches by the crate and the item name, whatever module declares the item
/// (`libc::unix::isatty`, `libc::unix::linux_like::linux::syscall`), the `libc` of the standard
/// library included.
#[must_use]
pub fn is_pure_foreign_function(krate: &str, item: &str, libc: TargetLibc) -> bool {
    match krate {
        "alloc" => item == "__rust_no_alloc_shim_is_unstable_v2",
        "blake3" => matches!(
            item,
            "blake3_compress_in_place_avx512"
                | "blake3_compress_in_place_sse41"
                | "blake3_compress_in_place_sse2"
                | "blake3_compress_xof_avx512"
                | "blake3_compress_xof_sse41"
                | "blake3_compress_xof_sse2"
                | "blake3_hash_many_avx512"
                | "blake3_hash_many_avx2"
                | "blake3_hash_many_sse41"
                | "blake3_hash_many_sse2"
                | "blake3_hash_many_neon"
                | "blake3_xof_many_avx512"
        ),
        "libc" => {
            libc == TargetLibc::GlibcOrMusl
                && [SYSTEM_CALLS, ADDRESS_SPACE_CALLS, MEMORY_ONLY]
                    .iter()
                    .any(|list| list.binary_search(&item).is_ok())
        }
        "psm" => matches!(item, "rust_psm_stack_pointer" | "rust_psm_stack_direction"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{TargetLibc, is_pure_foreign_function};

    /// The functions that allocate, free, run a callback or may allocate in glibc stay unknown,
    /// every `libc` function does on a C library that the list was not chosen for, and the
    /// functions of the other crates do on any target.
    #[test]
    fn foreign_functions_are_pure_only_on_the_list_and_its_c_libraries() {
        let linux = TargetLibc::GlibcOrMusl;
        let other = TargetLibc::Other;
        for (name, krate, item, libc, pure) in [
            ("system call", "libc", "getsockopt", linux, true),
            ("variadic system call", "libc", "syscall", linux, true),
            ("address space", "libc", "mmap", linux, true),
            ("thread state", "libc", "pthread_self", linux, true),
            ("system call elsewhere", "libc", "read", other, false),
            (
                "thread state elsewhere",
                "libc",
                "pthread_self",
                other,
                false,
            ),
            ("allocator", "libc", "malloc", linux, false),
            ("deallocator", "libc", "free", linux, false),
            ("duplicate string", "libc", "strdup", linux, false),
            ("time zone", "libc", "localtime_r", linux, false),
            ("time zone limit", "libc", "sysconf", linux, false),
            ("dynamic symbol", "libc", "dlsym", linux, false),
            ("name lookup", "libc", "getaddrinfo", linux, false),
            ("frees the stream", "libc", "closedir", linux, false),
            ("allocates the stream", "libc", "opendir", linux, false),
            ("callback", "libc", "dl_iterate_phdr", linux, false),
            ("fork handlers", "libc", "fork", linux, false),
            ("thread", "libc", "pthread_create", linux, false),
            (
                "allocator shim marker",
                "alloc",
                "__rust_no_alloc_shim_is_unstable_v2",
                other,
                true,
            ),
            (
                "simd kernel",
                "blake3",
                "blake3_hash_many_avx2",
                other,
                true,
            ),
            (
                "stack pointer",
                "psm",
                "rust_psm_stack_pointer",
                other,
                true,
            ),
            ("stack switch", "psm", "rust_psm_on_stack", other, false),
            (
                "same name in another crate",
                "nix",
                "getsockopt",
                linux,
                false,
            ),
        ] {
            assert_eq!(
                is_pure_foreign_function(krate, item, libc),
                pure,
                "{name}: `{krate}::{item}` on {libc:?}"
            );
        }
    }
}
