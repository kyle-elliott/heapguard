// only-linux
// ignore-musl
//! napbat/heapguard#20: the Linux leaves of `std` without MIR (system calls, the registration of
//! a thread-local destructor, the `free` of the `libc` of `std`, `Command`) resolve to models,
//! not to unknown calls. `DirEntry` reads the open directory only with glibc.
#![crate_type = "lib"]

/// The Linux system calls of `std` without MIR (`fdatasync`, `pread`, `fstatat`, `getrandom`)
/// do not allocate. The runtime abort of the thread-local that keeps the keys of `RandomState`
/// formats its message through `fmt::write`, which stays unknown on that cold path.
pub fn linux_syscalls(f: &std::fs::File, e: &std::fs::DirEntry, buf: &mut [u8]) -> bool {
    let synced = f.sync_data().is_ok();
    let read = std::os::unix::fs::FileExt::read_at(f, buf, 0).is_ok();
    let typed = e.file_type().is_ok() && e.metadata().is_ok();
    let _ = std::collections::hash_map::RandomState::new();
    synced && read && typed
}

/// `pthread_join` does not allocate; the join frees the shared packet of the thread.
pub fn linux_join(h: std::thread::JoinHandle<()>) -> bool {
    h.join().is_ok()
}

/// `abort` diverges without allocating.
pub fn linux_abort() -> ! {
    std::process::abort()
}

pub struct Guard(pub u8);

impl Drop for Guard {
    fn drop(&mut self) {}
}

thread_local! {
    static GUARD: Guard = const { Guard(0) };
}

/// The first access of a thread-local with drop glue registers its destructor, which may
/// allocate.
pub fn linux_tls_destructor() -> u8 {
    GUARD.with(|g| g.0)
}

/// `System` frees through the `free` of the `libc` of the standard library.
pub unsafe fn linux_system_free(p: *mut u8) {
    unsafe {
        std::alloc::GlobalAlloc::dealloc(&std::alloc::System, p, std::alloc::Layout::new::<u64>())
    }
}

/// The program and the arguments of a `Command` are C strings; its standard streams are not.
pub fn linux_command() -> std::process::Command {
    let mut cmd = std::process::Command::new("true");
    cmd.arg("-x").stdin(std::process::Stdio::null());
    cmd
}
