//! kyle-elliott/heapguard#92: the functions of C libraries are data, matched by the symbol that a
//! declaration links to on any target of the library. A function of zstd that only computes is
//! complete and allocation-free; one that creates a context may allocate from the heap through
//! `malloc`; a function of Python's C API that allocates from Python's allocator is complete and
//! allocates nothing from the heap where its crate declares `PyErr_GetRaisedException` (Python
//! 3.12 and later). A declaration that links a reviewed name to another symbol stays unknown.
#![crate_type = "lib"]

unsafe extern "C" {
    fn ZSTD_compressBound(src_size: usize) -> usize;
    fn ZSTD_createCCtx() -> *mut u8;
    fn PyTuple_New(size: isize) -> *mut u8;
    fn PyErr_GetRaisedException() -> *mut u8;
}

mod renamed {
    unsafe extern "C" {
        #[link_name = "heapguard_fixture_compress_bound"]
        pub fn ZSTD_compressBound(src_size: usize) -> usize;
    }
}

/// `ZSTD_COMPRESSBOUND` of the size: allocation-free.
pub fn bound(n: usize) -> usize {
    unsafe { ZSTD_compressBound(n) }
}

/// A context of zstd, through `malloc`: a conditional allocation.
pub fn context() -> *mut u8 {
    unsafe { ZSTD_createCCtx() }
}

/// A tuple of Python's allocator: no allocation of the heap.
pub fn tuple() -> *mut u8 {
    unsafe { PyTuple_New(2) }
}

/// `heapguard_fixture_compress_bound` is no function of zstd: unknown.
pub fn bound_renamed(n: usize) -> usize {
    unsafe { renamed::ZSTD_compressBound(n) }
}
