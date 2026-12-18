//! Layer 1: the allocator entry points (`__rust_alloc`, `GlobalAlloc`, `malloc`), the foreign
//! functions that never use the heap, and the normalization of the paths that name them.

use crate::effects::{EffectSummary, HeapEffects};
use crate::types::{AbstractPredicate, AbstractSize, AllocationKind};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

/// Layer 1: Low-level allocator primitive terminal classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AllocatorTerminalKind {
    /// `alloc::alloc::alloc` and `__rust_alloc`.
    Alloc,
    /// `alloc_zeroed` and `__rust_alloc_zeroed`.
    AllocZeroed,
    /// `realloc` and `__rust_realloc`.
    Realloc,
    /// `dealloc` and `__rust_dealloc`.
    Dealloc,
    /// `exchange_malloc`, the allocation of `Box::new`.
    ExchangeMalloc,
    /// A method of `GlobalAlloc`.
    GlobalAlloc,
    /// A method of the `Allocator` trait.
    AllocatorTrait,
    /// `malloc`, `calloc`, `realloc` or `free` of the C library.
    ForeignAlloc,
    /// A function that the user named as an allocator.
    CustomAllocator,
}

/// Result of matching a function path or symbol against Layer 1 allocator terminals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllocatorTerminal {
    /// The kind of entry point.
    pub kind: AllocatorTerminalKind,
    /// The name that witnesses show for it.
    pub canonical_name: String,
    /// The heap effects of the call.
    pub effects: EffectSummary,
    /// When the call allocates.
    pub predicate: AbstractPredicate,
    /// The bytes that one allocation takes.
    pub size: AbstractSize,
}

impl AllocatorTerminal {
    /// Construct an unconditional Layer 1 allocator terminal with unknown byte size.
    #[must_use]
    fn definite(
        kind: AllocatorTerminalKind,
        canonical_name: impl Into<String>,
        effect: HeapEffects,
    ) -> Self {
        Self {
            kind,
            canonical_name: canonical_name.into(),
            effects: EffectSummary::definite(effect),
            predicate: AbstractPredicate::Always,
            size: AbstractSize::Unknown,
        }
    }

    /// How the call allocates: the classification of its effects.
    #[must_use]
    pub const fn allocation_kind(&self) -> AllocationKind {
        self.effects.classify(false)
    }
}

/// Normalize a Rust def-path or pretty-printed symbol for reliable matching, borrowing `raw`
/// without allocating when it is already normalized.
///
/// Strips generic arguments (`<...>`), `impl` prefixes, and crate disambiguators.
#[must_use]
pub fn normalize_def_path_cow(raw: &str) -> Cow<'_, str> {
    let trimmed = raw.trim();
    if !trimmed.starts_with("::")
        && !trimmed.starts_with("std::")
        && !trimmed.contains(['<', '>', ' '])
        && !trimmed.contains("::_private::")
        && !trimmed.contains(":::")
        && !ALLOC_REEXPORTS
            .iter()
            .any(|(reexport, _)| trimmed.starts_with(reexport))
    {
        return Cow::Borrowed(trimmed);
    }
    Cow::Owned(normalize_def_path_owned(trimmed))
}

/// Normalize a Rust def-path or pretty-printed symbol for reliable matching.
///
/// Strips generic arguments (`<...>`), `impl` prefixes, and crate disambiguators.
#[must_use]
pub fn normalize_def_path(raw: &str) -> String {
    normalize_def_path_cow(raw).into_owned()
}

/// The path of the trait method `def_path`, `<Type as Trait>::method`, by its self type instead
/// of its trait, normalized like [`normalize_def_path`]: `std::fs::File::read` for
/// `<std::fs::File as std::io::Read>::read`, and `&std::fs::File::read` for the implementation on
/// a shared reference. `None` for another path or a `&mut` self type.
pub(crate) fn normalize_impl_method(def_path: &str) -> Option<String> {
    let trimmed = def_path.trim();
    if !trimmed.starts_with('<') {
        return None;
    }
    let (inside, rest) = split_leading_angle_group(trimmed)?;
    let (self_ty, _) = inside.split_once(" as ")?;
    let self_ty = self_ty.trim();
    let (by_ref, self_ty) = match self_ty.strip_prefix('&') {
        Some(referent) => {
            // `&'a T`: the lifetime of the reference.
            let referent = match referent.strip_prefix('\'') {
                Some(lifetime) => lifetime.split_once(' ')?.1,
                None => referent,
            };
            if referent.starts_with("mut ") {
                return None;
            }
            (true, referent)
        }
        None => (false, self_ty),
    };
    let mut path = String::with_capacity(usize::from(by_ref) + self_ty.len() + rest.len());
    write_stripped_no_spaces(self_ty, &mut path);
    write_stripped_no_spaces(rest, &mut path);
    let mut path = canonicalize_std_prefix_in_place(path);
    if by_ref {
        path.insert(0, '&');
    }
    Some(path)
}

fn normalize_def_path_owned(trimmed: &str) -> String {
    let mut buf = String::with_capacity(trimmed.len());
    write_stripped_no_spaces(trimmed, &mut buf);

    // Strip any leading `::`
    let start = buf
        .as_bytes()
        .iter()
        .position(|&b| b != b':')
        .unwrap_or(buf.len());
    if start > 0 && buf[..start].len() >= 2 {
        let trim_len = (start / 2) * 2;
        buf.drain(..trim_len);
    }

    canonicalize_std_prefix_in_place(buf)
}

fn canonicalize_std_prefix_in_place(mut path: String) -> String {
    // Strip private re-exports of `alloc`/`core`/`std` (e.g. `schemars::_private::alloc::...`)
    if let Some(pos) = path.find("::_private::alloc::") {
        path.drain(..pos + "::_private::".len());
    } else if let Some(pos) = path.find("::_private::core::") {
        path.drain(..pos + "::_private::".len());
    } else if let Some(pos) = path.find("::_private::std::") {
        path.drain(..pos + "::_private::".len());
    }

    // Rustc's `def_path_str` prints `std::` re-exports when compiling against `std`,
    // whereas `no_std` / `alloc` crates print `alloc::` / `core::`. Canonicalize both.
    let reexports: &[(&str, &str)] = if path.starts_with("std::") {
        &STD_REEXPORTS
    } else {
        &ALLOC_REEXPORTS
    };
    if let Some(&(reexport, defining)) = reexports
        .iter()
        .find(|(reexport, _)| path.starts_with(reexport))
    {
        path.replace_range(..reexport.len(), defining);
    }
    path
}

/// The re-exports of the `std` facade that a `std` crate prints for items of `alloc`, `core` and
/// private modules of `std`, each with the defining path that the models name.
const STD_REEXPORTS: [(&str, &str); 21] = [
    ("std::boxed::", "alloc::boxed::"),
    ("std::vec::", "alloc::vec::"),
    ("std::string::", "alloc::string::"),
    ("std::sync::Arc::", "alloc::sync::Arc::"),
    ("std::rc::", "alloc::rc::"),
    ("std::borrow::Cow::", "alloc::borrow::Cow::"),
    (
        "std::collections::VecDeque::",
        "alloc::collections::vec_deque::VecDeque::",
    ),
    (
        "std::collections::BTreeMap::",
        "alloc::collections::btree::map::BTreeMap::",
    ),
    (
        "std::collections::BTreeSet::",
        "alloc::collections::btree::set::BTreeSet::",
    ),
    (
        "std::collections::BinaryHeap::",
        "alloc::collections::binary_heap::BinaryHeap::",
    ),
    (
        "std::collections::HashMap::",
        "std::collections::hash::map::HashMap::",
    ),
    (
        "std::collections::HashSet::",
        "std::collections::hash::set::HashSet::",
    ),
    ("std::ffi::c_str::", "alloc::ffi::c_str::"),
    ("std::ffi::CString::", "alloc::ffi::c_str::CString::"),
    ("std::str::", "alloc::str::"),
    ("std::slice::", "alloc::slice::"),
    ("std::alloc::Global::", "alloc::alloc::Global::"),
    ("std::alloc::Allocator::", "core::alloc::Allocator::"),
    ("std::alloc::GlobalAlloc::", "core::alloc::GlobalAlloc::"),
    (
        "std::iter::Iterator::",
        "core::iter::traits::iterator::Iterator::",
    ),
    ("std::fmt::format", "alloc::fmt::format"),
];

/// The re-exports of the `alloc` facade that a `no_std` crate prints for the items of
/// [`STD_REEXPORTS`] whose defining path differs, each with that defining path.
const ALLOC_REEXPORTS: [(&str, &str); 5] = [
    (
        "alloc::collections::VecDeque::",
        "alloc::collections::vec_deque::VecDeque::",
    ),
    (
        "alloc::collections::BTreeMap::",
        "alloc::collections::btree::map::BTreeMap::",
    ),
    (
        "alloc::collections::BTreeSet::",
        "alloc::collections::btree::set::BTreeSet::",
    ),
    (
        "alloc::collections::BinaryHeap::",
        "alloc::collections::binary_heap::BinaryHeap::",
    ),
    ("alloc::ffi::CString::", "alloc::ffi::c_str::CString::"),
];

fn push_char_collapsed(out: &mut String, ch: char) {
    if ch == ' ' {
        return;
    }
    // Collapse `::::` into `::` on the fly without extra passes or allocations.
    if ch == ':' && out.ends_with("::") {
        let trailing_colons = out.bytes().rev().take_while(|&b| b == b':').count();
        if trailing_colons >= 2 {
            // Keep at most 2 consecutive colons for `::::` runs (4 -> 2, 3 -> 3 handled cleanly
            // by collapsing any 4th colon into 2).
            if trailing_colons == 3 {
                out.truncate(out.len() - 1);
                return;
            }
        }
    }
    out.push(ch);
}

fn write_stripped_no_spaces(s: &str, out: &mut String) {
    // Special case: leading `<alloc::vec::Vec<T, A> as core::clone::Clone>::clone`
    // or `<alloc::vec::Vec<T, A>>::push`
    if s.starts_with('<')
        && let Some((inside, rest)) = split_leading_angle_group(s)
    {
        if let Some((ty_part, trait_part)) = inside.split_once(" as ") {
            let trait_trimmed = trait_part.trim();
            let use_ty = trait_ends_with_std_impl_trait(trait_trimmed);
            if use_ty {
                write_stripped_no_spaces(ty_part.trim(), out);
            } else {
                write_stripped_no_spaces(trait_trimmed, out);
            }
            write_stripped_no_spaces(rest, out);
            return;
        }
        write_stripped_no_spaces(inside.trim(), out);
        write_stripped_no_spaces(rest, out);
        return;
    }

    let mut depth = 0usize;
    for ch in s.chars() {
        match ch {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 => push_char_collapsed(out, ch),
            _ => {}
        }
    }
}

/// Checks if the outer trait path (ignoring trailing `<...>` generic args and spaces) ends with
/// one of the known std traits where we normalize `<Type as Trait>::method` to `Type::method`.
fn trait_ends_with_std_impl_trait(trait_part: &str) -> bool {
    // Strip any trailing `<...>` generic argument list from the trait name without allocating.
    let base = match trait_part.find('<') {
        Some(idx) => trait_part[..idx].trim_end(),
        None => trait_part.trim_end(),
    };
    base.ends_with("::Clone")
        || base.ends_with("::Default")
        || base.ends_with("::ToString")
        || base.ends_with("::ToOwned")
        || base.ends_with("::FromIterator")
        || base.ends_with("::Extend")
        || base.ends_with("::From")
        || base.ends_with("::Drop")
        || base.ends_with("::Allocator")
        || base.ends_with("::GlobalAlloc")
}

fn split_leading_angle_group(s: &str) -> Option<(&str, &str)> {
    let mut depth = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some((&s[1..idx], &s[idx + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

/// Returns true if `name` equals `suffix` or ends with `::suffix` on a path segment boundary.
#[must_use]
pub fn path_ends_with(name: &str, suffix: &str) -> bool {
    name == suffix || name.strip_suffix(suffix).is_some_and(|p| p.ends_with("::"))
}

/// Match a canonical def-path or link symbol against Layer 1 allocator terminals.
#[must_use]
pub fn match_allocator_terminal(
    def_path: &str,
    link_symbol: Option<&str>,
    custom_allocators: &[String],
) -> Option<AllocatorTerminal> {
    match_terminal_or_normalize(def_path, link_symbol, custom_allocators, false).ok()
}

/// Match Layer 1 terminals, returning either the matched terminal (`Ok`) or the normalized path
/// (`Err`) so Layer 2 lookup can reuse it without re-normalizing.
pub(crate) fn match_terminal_or_normalize<'a>(
    def_path: &'a str,
    link_symbol: Option<&str>,
    custom_allocators: &[String],
    custom_is_normalized: bool,
) -> Result<AllocatorTerminal, Cow<'a, str>> {
    // 1. Check link-level Rust allocator shims first (compiler-known ABI symbols)
    if let Some(term) = link_symbol.and_then(match_link_symbol) {
        return Ok(term);
    }
    if let Some(term) = match_link_symbol(def_path) {
        return Ok(term);
    }

    let norm = normalize_def_path_cow(def_path);

    // 2. User-configured custom allocator paths
    for custom in custom_allocators {
        let matched = if custom_is_normalized {
            path_ends_with(&norm, custom)
        } else {
            let custom_norm = normalize_def_path_cow(custom);
            path_ends_with(&norm, &custom_norm)
        };
        if matched {
            return Ok(build_custom_terminal(norm.into_owned()));
        }
    }

    match match_allocator_terminal_normalized(&norm) {
        Some(term) => Ok(term),
        None => Err(norm),
    }
}

fn build_custom_terminal(norm: String) -> AllocatorTerminal {
    let effect = if norm.contains("dealloc") || norm.contains("free") {
        HeapEffects::DEALLOCATE
    } else if norm.contains("realloc") || norm.contains("grow") || norm.contains("shrink") {
        HeapEffects::REALLOCATE
    } else {
        HeapEffects::ALLOCATE
    };
    AllocatorTerminal::definite(AllocatorTerminalKind::CustomAllocator, norm, effect)
}

fn allocator_trait_kind(norm: &str) -> AllocatorTerminalKind {
    if norm.contains("GlobalAlloc") || norm.contains("System") {
        AllocatorTerminalKind::GlobalAlloc
    } else {
        AllocatorTerminalKind::AllocatorTrait
    }
}

/// Match a pre-normalized def-path against built-in Layer 1 allocator terminals without
/// re-normalizing.
fn match_allocator_terminal_normalized(norm: &str) -> Option<AllocatorTerminal> {
    // 3. Standard `alloc::alloc` & `core::alloc` primitives
    match norm {
        "alloc::alloc::alloc"
        | "std::alloc::alloc"
        | "std::sys::alloc::windows::alloc"
        | "std::sys::alloc::unix::alloc" => Some(AllocatorTerminal::definite(
            AllocatorTerminalKind::Alloc,
            "alloc::alloc::alloc",
            HeapEffects::ALLOCATE,
        )),
        "alloc::alloc::alloc_zeroed"
        | "std::alloc::alloc_zeroed"
        | "std::sys::alloc::windows::alloc_zeroed"
        | "std::sys::alloc::unix::alloc_zeroed" => Some(AllocatorTerminal::definite(
            AllocatorTerminalKind::AllocZeroed,
            "alloc::alloc::alloc_zeroed",
            HeapEffects::ALLOCATE,
        )),
        "alloc::alloc::box_free" => Some(AllocatorTerminal::definite(
            AllocatorTerminalKind::Dealloc,
            "alloc::alloc::box_free",
            HeapEffects::DEALLOCATE,
        )),
        "alloc::alloc::exchange_malloc" => Some(AllocatorTerminal::definite(
            AllocatorTerminalKind::ExchangeMalloc,
            "alloc::alloc::exchange_malloc",
            HeapEffects::ALLOCATE,
        )),
        "alloc::alloc::realloc"
        | "std::alloc::realloc"
        | "std::sys::alloc::windows::realloc"
        | "std::sys::alloc::unix::realloc" => Some(AllocatorTerminal::definite(
            AllocatorTerminalKind::Realloc,
            "alloc::alloc::realloc",
            HeapEffects::REALLOCATE,
        )),
        "alloc::alloc::dealloc"
        | "std::alloc::dealloc"
        | "std::sys::alloc::windows::dealloc"
        | "std::sys::alloc::unix::dealloc" => Some(AllocatorTerminal::definite(
            AllocatorTerminalKind::Dealloc,
            "alloc::alloc::dealloc",
            HeapEffects::DEALLOCATE,
        )),
        // Allocator / GlobalAlloc trait & Global impl methods (core, alloc, std, and allocator_api2).
        // A crate outside the sysroot needs its entry in `MODELED_DEPENDENCIES`. The `_impl`
        // helpers of `Global` run their `_runtime` variant through `const_eval_select`.
        "core::alloc::Allocator::allocate"
        | "core::alloc::Allocator::allocate_zeroed"
        | "alloc::alloc::Global::allocate"
        | "alloc::alloc::Global::allocate_zeroed"
        | "alloc::alloc::Global::alloc_impl"
        | "alloc::alloc::Global::alloc_impl_runtime"
        | "allocator_api2::alloc::Allocator::allocate"
        | "allocator_api2::alloc::Allocator::allocate_zeroed"
        | "allocator_api2::alloc::Global::allocate"
        | "allocator_api2::alloc::Global::allocate_zeroed"
        | "core::alloc::GlobalAlloc::alloc"
        | "core::alloc::GlobalAlloc::alloc_zeroed"
        | "std::alloc::System::alloc"
        | "std::alloc::System::alloc_zeroed" => Some(AllocatorTerminal::definite(
            allocator_trait_kind(norm),
            "allocator::allocate",
            HeapEffects::ALLOCATE,
        )),
        "core::alloc::Allocator::grow"
        | "core::alloc::Allocator::grow_zeroed"
        | "core::alloc::Allocator::shrink"
        | "alloc::alloc::Global::grow"
        | "alloc::alloc::Global::grow_zeroed"
        | "alloc::alloc::Global::grow_impl"
        | "alloc::alloc::Global::grow_impl_runtime"
        | "alloc::alloc::Global::shrink"
        | "alloc::alloc::Global::shrink_impl"
        | "alloc::alloc::Global::shrink_impl_runtime"
        | "allocator_api2::alloc::Allocator::grow"
        | "allocator_api2::alloc::Allocator::grow_zeroed"
        | "allocator_api2::alloc::Allocator::shrink"
        | "allocator_api2::alloc::Global::grow"
        | "allocator_api2::alloc::Global::grow_zeroed"
        | "allocator_api2::alloc::Global::shrink"
        | "core::alloc::GlobalAlloc::realloc"
        | "std::alloc::System::realloc" => Some(AllocatorTerminal::definite(
            allocator_trait_kind(norm),
            "allocator::reallocate",
            HeapEffects::REALLOCATE,
        )),
        "core::alloc::Allocator::deallocate"
        | "alloc::alloc::Global::deallocate"
        | "alloc::alloc::Global::deallocate_impl"
        | "alloc::alloc::Global::deallocate_impl_runtime"
        | "allocator_api2::alloc::Allocator::deallocate"
        | "allocator_api2::alloc::Global::deallocate"
        | "core::alloc::GlobalAlloc::dealloc"
        | "std::alloc::System::dealloc" => Some(AllocatorTerminal::definite(
            allocator_trait_kind(norm),
            "allocator::deallocate",
            HeapEffects::DEALLOCATE,
        )),
        // Foreign C allocator APIs
        // The `libc` of the standard library prints its `unix` module.
        "libc::malloc"
        | "libc::calloc"
        | "libc::aligned_alloc"
        | "libc::posix_memalign"
        | "libc::unix::malloc"
        | "libc::unix::calloc"
        | "libc::unix::aligned_alloc"
        | "libc::unix::posix_memalign" => Some(AllocatorTerminal::definite(
            AllocatorTerminalKind::ForeignAlloc,
            norm,
            HeapEffects::ALLOCATE,
        )),
        "libc::realloc" | "libc::unix::realloc" => Some(AllocatorTerminal::definite(
            AllocatorTerminalKind::ForeignAlloc,
            "libc::realloc",
            HeapEffects::REALLOCATE,
        )),
        "libc::free" | "libc::unix::free" => Some(AllocatorTerminal::definite(
            AllocatorTerminalKind::ForeignAlloc,
            "libc::free",
            HeapEffects::DEALLOCATE,
        )),
        _ => None,
    }
}

/// Whether the foreign function `item` of `krate` computes on its arguments without the heap:
/// the marker that `alloc` calls before each allocation to keep the allocator shim required, and
/// the SIMD kernels of `blake3`, which hash caller buffers.
#[must_use]
pub fn is_pure_foreign_function(krate: &str, item: &str) -> bool {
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
        _ => false,
    }
}

pub(crate) fn match_link_symbol(sym: &str) -> Option<AllocatorTerminal> {
    let base = sym.rsplit("::").next().unwrap_or(sym);
    match base {
        "__rust_alloc" | "__rdl_alloc" => Some(AllocatorTerminal::definite(
            AllocatorTerminalKind::Alloc,
            "__rust_alloc",
            HeapEffects::ALLOCATE,
        )),
        "__rust_alloc_zeroed" | "__rdl_alloc_zeroed" => Some(AllocatorTerminal::definite(
            AllocatorTerminalKind::AllocZeroed,
            "__rust_alloc_zeroed",
            HeapEffects::ALLOCATE,
        )),
        "__rust_realloc" | "__rdl_realloc" => Some(AllocatorTerminal::definite(
            AllocatorTerminalKind::Realloc,
            "__rust_realloc",
            HeapEffects::REALLOCATE,
        )),
        "__rust_dealloc" | "__rdl_dealloc" => Some(AllocatorTerminal::definite(
            AllocatorTerminalKind::Dealloc,
            "__rust_dealloc",
            HeapEffects::DEALLOCATE,
        )),
        _ => None,
    }
}
