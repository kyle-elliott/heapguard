// only-linux
//! kyle-elliott/heapguard#77: a foreign function of the C library matches the reviewed list by
//! the symbol that its declaration links to, whichever crate declares it: its `#[link_name]`, else
//! its name. A declaration that links a reviewed name to another symbol, or that has the Rust ABI,
//! stays unknown. kyle-elliott/heapguard#92: a raw symbol of the linker (`\u{1}`) with the
//! versioned prefix of AWS-LC names its function; the same name without the prefix does not.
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

mod aws_lc {
    unsafe extern "C" {
        #[link_name = "\u{1}aws_lc_0_48_0_AES_ecb_encrypt"]
        pub fn AES_ecb_encrypt(input: *const u8, out: *mut u8, key: *const u8, enc: i32);
        pub fn CRYPTO_memcmp(a: *const u8, b: *const u8, len: usize) -> i32;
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

/// AES of AWS-LC by its versioned symbol: allocation-free.
pub fn encrypt_block(input: &[u8; 16], out: &mut [u8; 16], key: *const u8) {
    unsafe { aws_lc::AES_ecb_encrypt(input.as_ptr(), out.as_mut_ptr(), key, 1) }
}

/// `CRYPTO_memcmp` without the prefix of AWS-LC is no function of the data: unknown.
pub fn compare(a: &[u8], b: &[u8]) -> i32 {
    unsafe { aws_lc::CRYPTO_memcmp(a.as_ptr(), b.as_ptr(), a.len().min(b.len())) }
}
