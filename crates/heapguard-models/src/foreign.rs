//! The functions of C libraries that HeapGuard knows: the data files of this crate
//! (`data/c-libraries/<library>.toml`), reviewed against the source of each library, which its
//! build script turns into the tables of this module. A function matches by the symbol that a
//! foreign declaration of any crate links to ([`c_library_function`]); any other foreign function
//! is an unknown effect (`FFI boundary`). The pure foreign function of `alloc` is a spec
//! ([`model_specs`](crate::model_specs)).
//!
//! An entry whose effect holds only from some version of its library on requires that the crate
//! that declares the function also declare a symbol of that version
//! ([`CFunction::requires_declared`]): the binding crate tells the version it targets, which the
//! analyzed crate does not.
//!
//! A call of such a function keeps the `FFI` extended effect: it still crosses the foreign
//! function interface, and the data only resolves its heap effects. The heap of a C library is
//! the heap that HeapGuard reports on: `malloc` of the C library is the allocator of Rust's
//! `System`, and the allocator terminals of `libc::malloc` count the same. A foreign allocator,
//! which manages memory of its own (Python's), is not: a call that allocates from it has no heap
//! effect and the `FOREIGN_ALLOC` extended effect.

use crate::effects::{EffectSummary, HeapEffects};
use crate::terminals::{AllocatorTerminal, AllocatorTerminalKind};
use crate::types::{AbstractPredicate, AbstractSize};
use std::borrow::Cow;

/// The C library of the target, as far as the data reads it: the functions of a library of
/// [`CLibraryTargets::GlibcOrMusl`] hold only on the C libraries they were reviewed for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetLibc {
    /// glibc or musl on Linux, which the data of the C library of Linux was reviewed for.
    GlibcOrMusl,
    /// Any other C library, whose functions stay unknown: the C runtime of Windows, for one, may
    /// allocate a buffer in `read` to translate a text-mode file.
    Other,
}

/// The targets where the symbols of a C library name its functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CLibraryTargets {
    /// Every target: a library that a crate builds or links on any target (zstd, Python).
    Any,
    /// Linux with glibc or musl ([`TargetLibc::GlibcOrMusl`]).
    GlibcOrMusl,
}

/// A C library of the data.
#[derive(Debug, PartialEq, Eq)]
pub struct CLibrary {
    /// Its name (`libc`, `zstd`, `Python`).
    pub name: &'static str,
    /// The crates that bind it (`zstd_sys`), which `cargo heapguard doctor` checks the data
    /// against when the toolchain loads one.
    pub crates: &'static [&'static str],
    /// The targets where its symbols name its functions.
    pub targets: CLibraryTargets,
    /// The prefix of its symbol versions (`GLIBC_`): a symbol at such a version
    /// (`cfgetispeed@GLIBC_2.2.5`) names the function, a symbol at a version of another library
    /// (`read@MYLIB_1`) another function.
    pub symbol_versions: Option<&'static str>,
    /// The prefix that its symbols carry before the names of its functions, with the version of
    /// the library in it (`aws_lc_0_48_0_` of `aws_lc_0_48_0_AES_ecb_encrypt`).
    pub symbol_prefix: Option<CSymbolPrefix>,
}

/// The prefix of the symbols of a library with its version in it ([`CLibrary::symbol_prefix`]):
/// `head`, the version (groups of digits that `_` joins, `0_48_0`), then `tail`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CSymbolPrefix {
    /// The text before the version (`aws_lc_`).
    pub head: &'static str,
    /// The text after the version (`_`).
    pub tail: &'static str,
}

impl CSymbolPrefix {
    /// The name of the function that `symbol` links to without the prefix, when it has one.
    fn strip(self, symbol: &str) -> Option<&str> {
        let rest = symbol.strip_prefix(self.head)?;
        // Each group of digits of the version and the `_` after it.
        let mut end = 0;
        for group in rest.split('_') {
            if group.is_empty() || !group.bytes().all(|byte| byte.is_ascii_digit()) {
                break;
            }
            end += group.len() + 1;
        }
        let name = rest[end.checked_sub(1)?..].strip_prefix(self.tail)?;
        (!name.is_empty()).then_some(name)
    }
}

impl CLibrary {
    /// Whether the symbols of the library name its functions on a target whose C library is
    /// `libc`.
    #[must_use]
    pub fn holds_on(&self, libc: TargetLibc) -> bool {
        match self.targets {
            CLibraryTargets::Any => true,
            CLibraryTargets::GlibcOrMusl => libc == TargetLibc::GlibcOrMusl,
        }
    }
}

/// What a function of a C library does with the heap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CEffect {
    /// Uses no heap of the process.
    HeapFree,
    /// May allocate from the heap, through `malloc` of the C library or an allocator that the
    /// caller gave the library, and may free what it allocated before.
    Allocates,
    /// May free to the heap, and allocates nothing.
    Frees,
    /// Allocates from the foreign allocator of this name (`Python`), which is not the heap.
    ForeignAllocator(&'static str),
}

/// A function of a C library of the data.
#[derive(Debug, PartialEq, Eq)]
pub struct CFunction {
    /// The symbol that a declaration of the function links to.
    pub symbol: &'static str,
    /// Its library.
    pub library: &'static CLibrary,
    /// What it does with the heap.
    pub effect: CEffect,
    /// A symbol that the crate that declares the function must also declare for the entry to
    /// apply: one that the library added in the version from which the effect holds, which a
    /// binding crate declares only when it targets that version (`PyErr_GetRaisedException`,
    /// which `pyo3-ffi` declares under `cfg(Py_3_12)`). A declaration in a crate without it
    /// stays unknown.
    pub requires_declared: Option<&'static str>,
}

impl CFunction {
    /// The allocator terminal of a function that uses the heap ([`CEffect::Allocates`],
    /// [`CEffect::Frees`]), whose witness frame is the allocator of the C library (`malloc`,
    /// `free`); none for one that does not.
    #[must_use]
    pub fn terminal(&self) -> Option<AllocatorTerminal> {
        let (frame, effects) = match self.effect {
            CEffect::Allocates => (
                "malloc",
                HeapEffects::ALLOCATE.union(HeapEffects::DEALLOCATE),
            ),
            CEffect::Frees => ("free", HeapEffects::DEALLOCATE),
            CEffect::HeapFree | CEffect::ForeignAllocator(_) => return None,
        };
        Some(AllocatorTerminal {
            kind: AllocatorTerminalKind::ForeignAlloc,
            canonical_name: Cow::Borrowed(frame),
            effects: EffectSummary::conditional(effects),
            predicate: AbstractPredicate::Unknown,
            size: AbstractSize::Unknown,
        })
    }
}

include!(concat!(env!("OUT_DIR"), "/c_libraries.rs"));

/// The function of a C library of the data that a foreign declaration links to by `symbol`, on a
/// target whose C library is `libc`.
///
/// A symbol names one function whichever crate declares it, and whatever the item is named:
/// `read` of `libc` and of any other crate, `__errno_location` that `errno` declares as
/// `errno_location`. A symbol at a version of the library (`cfgetispeed@GLIBC_2.2.5`, which `libc`
/// links on Linux with glibc) names the function at that version, which the data holds for as for
/// any other; a version of another library (`read@MYLIB_1`) names another function. A symbol with
/// the versioned prefix of a library ([`CLibrary::symbol_prefix`]) names the function of that
/// library, at any version; the same name without it a function of another library.
#[must_use]
pub fn c_library_function(symbol: &str, libc: TargetLibc) -> Option<&'static CFunction> {
    let (name, version) = match symbol.split_once('@') {
        Some((name, version)) => (name, Some(version.trim_start_matches('@'))),
        None => (symbol, None),
    };
    let (prefix, name) = LIBRARIES
        .iter()
        .filter_map(|library| library.symbol_prefix)
        .find_map(|prefix| Some((Some(prefix), prefix.strip(name)?)))
        .unwrap_or((None, name));
    let start = FUNCTIONS.partition_point(|function| function.symbol < name);
    FUNCTIONS[start..]
        .iter()
        .take_while(|function| function.symbol == name)
        .find(|function| {
            function.library.symbol_prefix == prefix
                && function.library.holds_on(libc)
                && version.is_none_or(|version| {
                    function
                        .library
                        .symbol_versions
                        .is_some_and(|prefix| version.starts_with(prefix))
                })
        })
}

/// The C libraries of the data.
#[must_use]
pub fn c_libraries() -> &'static [&'static CLibrary] {
    LIBRARIES
}

/// The functions of the C libraries of the data, ascending by symbol.
#[must_use]
pub fn c_library_functions() -> &'static [CFunction] {
    FUNCTIONS
}

#[cfg(test)]
mod tests {
    use super::{CEffect, TargetLibc, c_library_function};

    /// The data gives the reviewed functions their effect on the targets of their library, at any
    /// version of glibc; a function that allocates, frees, runs a callback or may allocate in
    /// glibc and was not reviewed stays unknown, a symbol that only ends like a listed name or is
    /// of another library's version does, and every function of the C library of Linux does on
    /// another C library.
    #[test]
    fn c_library_functions_match_by_symbol_on_the_targets_of_their_library() {
        let linux = TargetLibc::GlibcOrMusl;
        let other = TargetLibc::Other;
        let free = Some(CEffect::HeapFree);
        let python = Some(CEffect::ForeignAllocator("Python"));
        for (name, symbol, libc, effect) in [
            ("system call", "getsockopt", linux, free),
            ("variadic system call", "syscall", linux, free),
            ("address space", "mmap", linux, free),
            ("thread state", "pthread_self", linux, free),
            ("errno location", "__errno_location", linux, free),
            ("glibc version", "cfgetispeed@GLIBC_2.2.5", linux, free),
            (
                "default glibc version",
                "cfgetispeed@@GLIBC_2.2.5",
                linux,
                free,
            ),
            ("versioned allocator", "malloc@GLIBC_2.2.5", linux, None),
            ("version of another library", "read@MYLIB_1", linux, None),
            (
                "version of a library without versions",
                "ZSTD_isError@V1",
                linux,
                None,
            ),
            ("renamed symbol", "my_read", linux, None),
            ("system call elsewhere", "read", other, None),
            ("thread state elsewhere", "pthread_self", other, None),
            ("allocator", "malloc", linux, None),
            ("deallocator", "free", linux, None),
            ("duplicate string", "strdup", linux, None),
            ("time zone", "localtime_r", linux, None),
            ("time zone limit", "sysconf", linux, None),
            ("dynamic symbol", "dlsym", linux, None),
            ("name lookup", "getaddrinfo", linux, None),
            ("frees the stream", "closedir", linux, None),
            ("allocates the stream", "opendir", linux, None),
            ("callback", "dl_iterate_phdr", linux, None),
            ("fork handlers", "fork", linux, None),
            ("thread", "pthread_create", linux, None),
            ("zstd computation", "ZSTD_compressBound", other, free),
            (
                "zstd context",
                "ZSTD_createCCtx",
                other,
                Some(CEffect::Allocates),
            ),
            ("zstd release", "ZSTD_freeCCtx", linux, Some(CEffect::Frees)),
            (
                "zstd sequence producer",
                "ZSTD_compressStream2",
                linux,
                None,
            ),
            ("python object", "PyTuple_New", other, python),
            ("python reference", "Py_IncRef", linux, free),
            ("python deallocator", "Py_DecRef", linux, None),
            ("stack pointer", "rust_psm_stack_pointer", other, free),
            (
                "aws-lc at a version",
                "aws_lc_0_48_0_AES_ecb_encrypt",
                other,
                free,
            ),
            (
                "aws-lc at another version",
                "aws_lc_1_2_AES_ecb_encrypt",
                linux,
                free,
            ),
            (
                "aws-lc name without its prefix",
                "AES_ecb_encrypt",
                linux,
                None,
            ),
            (
                "aws-lc prefix without a version",
                "aws_lc_AES_ecb_encrypt",
                linux,
                None,
            ),
            (
                "aws-lc release",
                "aws_lc_0_48_0_OPENSSL_free",
                linux,
                Some(CEffect::Frees),
            ),
        ] {
            assert_eq!(
                c_library_function(symbol, libc).map(|function| function.effect),
                effect,
                "{name}: `{symbol}` on {libc:?}"
            );
        }
    }
}
