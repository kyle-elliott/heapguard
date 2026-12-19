//! Layer 1: the allocator entry points (`__rust_alloc`, `GlobalAlloc`, `malloc`), and the
//! normalization of printed paths that the rules of the user (`--assume-alloc-free`,
//! `--allocator`) match until they match canonical paths; no model reads a printed path.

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllocatorTerminal {
    /// The kind of entry point.
    pub kind: AllocatorTerminalKind,
    /// The name that witnesses show for it: the name of a model, or the path of a function that
    /// the user named as an allocator.
    pub canonical_name: Cow<'static, str>,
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
    pub fn definite(
        kind: AllocatorTerminalKind,
        canonical_name: impl Into<Cow<'static, str>>,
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
/// Strips generic arguments (`<...>`), `impl` prefixes, and crate disambiguators. Only the rules
/// of the user in `heapguard-rustc` (`assume.rs` and the custom allocators) call it; no model
/// does.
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
/// Strips generic arguments (`<...>`), `impl` prefixes, and crate disambiguators. Only the rules
/// of the user in `heapguard-rustc` (`assume.rs` and the custom allocators) call it; no model
/// does.
#[must_use]
pub fn normalize_def_path(raw: &str) -> String {
    normalize_def_path_cow(raw).into_owned()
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

/// Returns true if `name` equals `suffix` or ends with `::suffix` on a path segment boundary: the
/// match of a rule of the user (`assume.rs` and the custom allocators of `heapguard-rustc`).
#[must_use]
pub fn path_ends_with(name: &str, suffix: &str) -> bool {
    name == suffix || name.strip_suffix(suffix).is_some_and(|p| p.ends_with("::"))
}

/// The allocator terminal of a function at `path` (normalized) that the user named as an
/// allocator (`--allocator`): its effect comes from the name, `dealloc` or `free` a deallocation,
/// `realloc`, `grow` or `shrink` a reallocation, else an allocation. Its witness frame is the path.
#[must_use]
pub fn custom_allocator_terminal(path: String) -> AllocatorTerminal {
    let effect = if path.contains("dealloc") || path.contains("free") {
        HeapEffects::DEALLOCATE
    } else if path.contains("realloc") || path.contains("grow") || path.contains("shrink") {
        HeapEffects::REALLOCATE
    } else {
        HeapEffects::ALLOCATE
    };
    AllocatorTerminal::definite(AllocatorTerminalKind::CustomAllocator, path, effect)
}
