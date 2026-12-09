//! Layer 1: the allocator entry points (`__rust_alloc`, `GlobalAlloc`, `malloc`) and the
//! normalization of the paths that name them.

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
    /// How the call allocates.
    pub allocation_kind: AllocationKind,
    /// When the call allocates.
    pub predicate: AbstractPredicate,
    /// The bytes that one allocation takes.
    pub size: AbstractSize,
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
    if path.starts_with("std::") {
        for (from, to) in [
            ("std::boxed::", "alloc::boxed::"),
            ("std::vec::", "alloc::vec::"),
            ("std::string::", "alloc::string::"),
            ("std::sync::Arc::", "alloc::sync::Arc::"),
            ("std::rc::Rc::", "alloc::rc::Rc::"),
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
        ] {
            if path.starts_with(from) {
                path.replace_range(..from.len(), to);
                return path;
            }
        }
    }
    path
}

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

fn path_matches_custom(norm: &str, custom_norm: &str) -> bool {
    if norm == custom_norm {
        return true;
    }
    if norm.len() > custom_norm.len() + 2 && norm.ends_with(custom_norm) {
        let prefix = &norm[..norm.len() - custom_norm.len()];
        return prefix.ends_with("::");
    }
    false
}

/// Match a canonical def-path or link symbol against Layer 1 allocator terminals.
#[must_use]
pub fn match_allocator_terminal(
    def_path: &str,
    link_symbol: Option<&str>,
    custom_allocators: &[String],
) -> Option<AllocatorTerminal> {
    // 1. Check link-level Rust allocator shims first (compiler-known ABI symbols)
    if let Some(term) = link_symbol.and_then(match_link_symbol) {
        return Some(term);
    }
    if let Some(term) = match_link_symbol(def_path) {
        return Some(term);
    }

    let norm = normalize_def_path_cow(def_path);

    // 2. User-configured custom allocator paths
    for custom in custom_allocators {
        let custom_norm = normalize_def_path_cow(custom);
        if path_matches_custom(&norm, &custom_norm) {
            return Some(build_custom_terminal(norm.into_owned()));
        }
    }

    match_allocator_terminal_normalized(&norm, &[])
}

fn build_custom_terminal(norm: String) -> AllocatorTerminal {
    let frees = norm.contains("dealloc") || norm.contains("free");
    let resizes = norm.contains("realloc") || norm.contains("grow") || norm.contains("shrink");
    let (effects, kind) = if frees {
        (
            EffectSummary::definite(HeapEffects::DEALLOCATE),
            AllocationKind::Deallocation,
        )
    } else if resizes {
        (
            EffectSummary::definite(HeapEffects::REALLOCATE),
            AllocationKind::Reallocation,
        )
    } else {
        (
            EffectSummary::definite(HeapEffects::ALLOCATE),
            AllocationKind::Direct,
        )
    };
    AllocatorTerminal {
        kind: AllocatorTerminalKind::CustomAllocator,
        canonical_name: norm,
        effects,
        allocation_kind: kind,
        predicate: AbstractPredicate::Always,
        size: AbstractSize::Unknown,
    }
}

/// Match a pre-normalized def-path against Layer 1 allocator terminals and pre-normalized
/// custom allocator paths without re-normalizing.
#[must_use]
pub fn match_allocator_terminal_normalized(
    norm: &str,
    normalized_custom_allocators: &[String],
) -> Option<AllocatorTerminal> {
    for custom_norm in normalized_custom_allocators {
        if path_matches_custom(norm, custom_norm) {
            return Some(build_custom_terminal(norm.to_owned()));
        }
    }

    // 3. Standard `alloc::alloc` & `core::alloc` primitives
    match norm {
        "alloc::alloc::alloc"
        | "std::alloc::alloc"
        | "std::sys::alloc::windows::alloc"
        | "std::sys::alloc::unix::alloc" => Some(AllocatorTerminal {
            kind: AllocatorTerminalKind::Alloc,
            canonical_name: "alloc::alloc::alloc".into(),
            effects: EffectSummary::definite(HeapEffects::ALLOCATE),
            allocation_kind: AllocationKind::Direct,
            predicate: AbstractPredicate::Always,
            size: AbstractSize::Unknown,
        }),
        "alloc::alloc::alloc_zeroed"
        | "std::alloc::alloc_zeroed"
        | "std::sys::alloc::windows::alloc_zeroed"
        | "std::sys::alloc::unix::alloc_zeroed" => Some(AllocatorTerminal {
            kind: AllocatorTerminalKind::AllocZeroed,
            canonical_name: "alloc::alloc::alloc_zeroed".into(),
            effects: EffectSummary::definite(HeapEffects::ALLOCATE),
            allocation_kind: AllocationKind::Direct,
            predicate: AbstractPredicate::Always,
            size: AbstractSize::Unknown,
        }),
        "alloc::alloc::exchange_malloc" | "alloc::alloc::box_free" => {
            if norm.ends_with("box_free") {
                Some(AllocatorTerminal {
                    kind: AllocatorTerminalKind::Dealloc,
                    canonical_name: "alloc::alloc::box_free".into(),
                    effects: EffectSummary::definite(HeapEffects::DEALLOCATE),
                    allocation_kind: AllocationKind::Deallocation,
                    predicate: AbstractPredicate::Always,
                    size: AbstractSize::Unknown,
                })
            } else {
                Some(AllocatorTerminal {
                    kind: AllocatorTerminalKind::ExchangeMalloc,
                    canonical_name: "alloc::alloc::exchange_malloc".into(),
                    effects: EffectSummary::definite(HeapEffects::ALLOCATE),
                    allocation_kind: AllocationKind::Direct,
                    predicate: AbstractPredicate::Always,
                    size: AbstractSize::Unknown,
                })
            }
        }
        "alloc::alloc::realloc"
        | "std::alloc::realloc"
        | "std::sys::alloc::windows::realloc"
        | "std::sys::alloc::unix::realloc" => Some(AllocatorTerminal {
            kind: AllocatorTerminalKind::Realloc,
            canonical_name: "alloc::alloc::realloc".into(),
            effects: EffectSummary::definite(HeapEffects::REALLOCATE),
            allocation_kind: AllocationKind::Reallocation,
            predicate: AbstractPredicate::Always,
            size: AbstractSize::Unknown,
        }),
        "alloc::alloc::dealloc"
        | "std::alloc::dealloc"
        | "std::sys::alloc::windows::dealloc"
        | "std::sys::alloc::unix::dealloc" => Some(AllocatorTerminal {
            kind: AllocatorTerminalKind::Dealloc,
            canonical_name: "alloc::alloc::dealloc".into(),
            effects: EffectSummary::definite(HeapEffects::DEALLOCATE),
            allocation_kind: AllocationKind::Deallocation,
            predicate: AbstractPredicate::Always,
            size: AbstractSize::Unknown,
        }),
        // Allocator / GlobalAlloc trait & Global impl methods (core, alloc, std, and allocator_api2)
        "core::alloc::Allocator::allocate"
        | "core::alloc::Allocator::allocate_zeroed"
        | "alloc::alloc::Global::allocate"
        | "alloc::alloc::Global::allocate_zeroed"
        | "alloc::alloc::Global::alloc_impl"
        | "allocator_api2::alloc::Allocator::allocate"
        | "allocator_api2::alloc::Allocator::allocate_zeroed"
        | "allocator_api2::alloc::Global::allocate"
        | "allocator_api2::alloc::Global::allocate_zeroed"
        | "core::alloc::GlobalAlloc::alloc"
        | "core::alloc::GlobalAlloc::alloc_zeroed"
        | "std::alloc::System::alloc"
        | "std::alloc::System::alloc_zeroed" => Some(AllocatorTerminal {
            kind: if norm.contains("GlobalAlloc") || norm.contains("System") {
                AllocatorTerminalKind::GlobalAlloc
            } else {
                AllocatorTerminalKind::AllocatorTrait
            },
            canonical_name: "allocator::allocate".into(),
            effects: EffectSummary::definite(HeapEffects::ALLOCATE),
            allocation_kind: AllocationKind::Direct,
            predicate: AbstractPredicate::Always,
            size: AbstractSize::Unknown,
        }),
        "core::alloc::Allocator::grow"
        | "core::alloc::Allocator::grow_zeroed"
        | "core::alloc::Allocator::shrink"
        | "alloc::alloc::Global::grow"
        | "alloc::alloc::Global::grow_zeroed"
        | "alloc::alloc::Global::grow_impl"
        | "alloc::alloc::Global::shrink"
        | "allocator_api2::alloc::Allocator::grow"
        | "allocator_api2::alloc::Allocator::grow_zeroed"
        | "allocator_api2::alloc::Allocator::shrink"
        | "allocator_api2::alloc::Global::grow"
        | "allocator_api2::alloc::Global::grow_zeroed"
        | "allocator_api2::alloc::Global::shrink"
        | "core::alloc::GlobalAlloc::realloc"
        | "std::alloc::System::realloc" => Some(AllocatorTerminal {
            kind: if norm.contains("GlobalAlloc") || norm.contains("System") {
                AllocatorTerminalKind::GlobalAlloc
            } else {
                AllocatorTerminalKind::AllocatorTrait
            },
            canonical_name: "allocator::reallocate".into(),
            effects: EffectSummary::definite(HeapEffects::REALLOCATE),
            allocation_kind: AllocationKind::Reallocation,
            predicate: AbstractPredicate::Always,
            size: AbstractSize::Unknown,
        }),
        "core::alloc::Allocator::deallocate"
        | "alloc::alloc::Global::deallocate"
        | "allocator_api2::alloc::Allocator::deallocate"
        | "allocator_api2::alloc::Global::deallocate"
        | "core::alloc::GlobalAlloc::dealloc"
        | "std::alloc::System::dealloc" => Some(AllocatorTerminal {
            kind: if norm.contains("GlobalAlloc") || norm.contains("System") {
                AllocatorTerminalKind::GlobalAlloc
            } else {
                AllocatorTerminalKind::AllocatorTrait
            },
            canonical_name: "allocator::deallocate".into(),
            effects: EffectSummary::definite(HeapEffects::DEALLOCATE),
            allocation_kind: AllocationKind::Deallocation,
            predicate: AbstractPredicate::Always,
            size: AbstractSize::Unknown,
        }),
        // Foreign C allocator APIs
        "libc::malloc" | "libc::calloc" | "libc::aligned_alloc" | "libc::posix_memalign" => {
            Some(AllocatorTerminal {
                kind: AllocatorTerminalKind::ForeignAlloc,
                canonical_name: norm.to_owned(),
                effects: EffectSummary::definite(HeapEffects::ALLOCATE),
                allocation_kind: AllocationKind::Direct,
                predicate: AbstractPredicate::Always,
                size: AbstractSize::Unknown,
            })
        }
        "libc::realloc" => Some(AllocatorTerminal {
            kind: AllocatorTerminalKind::ForeignAlloc,
            canonical_name: "libc::realloc".into(),
            effects: EffectSummary::definite(HeapEffects::REALLOCATE),
            allocation_kind: AllocationKind::Reallocation,
            predicate: AbstractPredicate::Always,
            size: AbstractSize::Unknown,
        }),
        "libc::free" => Some(AllocatorTerminal {
            kind: AllocatorTerminalKind::ForeignAlloc,
            canonical_name: "libc::free".into(),
            effects: EffectSummary::definite(HeapEffects::DEALLOCATE),
            allocation_kind: AllocationKind::Deallocation,
            predicate: AbstractPredicate::Always,
            size: AbstractSize::Unknown,
        }),
        _ => None,
    }
}

pub(crate) fn match_link_symbol(sym: &str) -> Option<AllocatorTerminal> {
    let base = sym.rsplit("::").next().unwrap_or(sym);
    match base {
        "__rust_alloc" | "__rdl_alloc" => Some(AllocatorTerminal {
            kind: AllocatorTerminalKind::Alloc,
            canonical_name: "__rust_alloc".into(),
            effects: EffectSummary::definite(HeapEffects::ALLOCATE),
            allocation_kind: AllocationKind::Direct,
            predicate: AbstractPredicate::Always,
            size: AbstractSize::Unknown,
        }),
        "__rust_alloc_zeroed" | "__rdl_alloc_zeroed" => Some(AllocatorTerminal {
            kind: AllocatorTerminalKind::AllocZeroed,
            canonical_name: "__rust_alloc_zeroed".into(),
            effects: EffectSummary::definite(HeapEffects::ALLOCATE),
            allocation_kind: AllocationKind::Direct,
            predicate: AbstractPredicate::Always,
            size: AbstractSize::Unknown,
        }),
        "__rust_realloc" | "__rdl_realloc" => Some(AllocatorTerminal {
            kind: AllocatorTerminalKind::Realloc,
            canonical_name: "__rust_realloc".into(),
            effects: EffectSummary::definite(HeapEffects::REALLOCATE),
            allocation_kind: AllocationKind::Reallocation,
            predicate: AbstractPredicate::Always,
            size: AbstractSize::Unknown,
        }),
        "__rust_dealloc" | "__rdl_dealloc" => Some(AllocatorTerminal {
            kind: AllocatorTerminalKind::Dealloc,
            canonical_name: "__rust_dealloc".into(),
            effects: EffectSummary::definite(HeapEffects::DEALLOCATE),
            allocation_kind: AllocationKind::Deallocation,
            predicate: AbstractPredicate::Always,
            size: AbstractSize::Unknown,
        }),
        _ => None,
    }
}
