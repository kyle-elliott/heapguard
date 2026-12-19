// only-linux
//! kyle-elliott/heapguard#77: a foreign function of the C library matches the reviewed list by
//! the symbol that its declaration links to, whichever crate declares it: its `#[link_name]`, else
//! its name. A declaration that links a reviewed name to another symbol, or that has the Rust ABI,
//! stays unknown.
#![crate_type = "lib"]

unsafe extern "C" {
    #[link_name = "__errno_location"]
    fn errno_location() -> *mut i32;
    fn read(fd: i32, buf: *mut core::ffi::c_void, count: usize) -> isize;
}

mod renamed {
    unsafe extern "C" {
        #[link_name = "heapguard_fixture_read"]
        pub fn read(fd: i32, buf: *mut core::ffi::c_void, count: usize) -> isize;
    }
}

mod rust_abi {
    unsafe extern "Rust" {
        pub fn getpid() -> i32;
    }
}

/// `errno` declares `__errno_location` this way: the address of `errno` uses no heap.
pub fn last_error() -> i32 {
    unsafe { *errno_location() }
}

/// A local declaration of `read` links to the system call of the C library.
pub fn read_byte(fd: i32) -> u8 {
    let mut byte = 0;
    unsafe { read(fd, (&raw mut byte).cast(), 1) };
    byte
}

/// `heapguard_fixture_read` is no function of the C library: unknown.
pub fn read_renamed(fd: i32) -> u8 {
    let mut byte = 0;
    unsafe { renamed::read(fd, (&raw mut byte).cast(), 1) };
    byte
}

/// A Rust function that another crate exports as `getpid`: unknown.
pub fn process_id() -> i32 {
    unsafe { rust_abi::getpid() }
}
