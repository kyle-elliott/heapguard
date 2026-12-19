//! The spelling under which `diff` pairs the keys of a report of schema 1 (HeapGuard 0.1) with
//! those of another report: the parts that the keys of schema 2 print otherwise or not at all
//! removed or rewritten, so a function pairs with itself where nothing else spells alike.

use std::borrow::Cow;
use std::fmt::Write as _;

/// The first segments of the paths of the standard-library crates whose items a key of schema 2,
/// and one of schema 1 written by HeapGuard 0.1.3 or later in a crate that loads `std`, prints by
/// their path in `std` (`core::fmt::Debug` as `std::fmt::Debug`).
const STD_FACADE_PREFIXES: [&str; 2] = ["core::", "alloc::"];

/// The number of hex digits of the hash that a key of schema 1 ends a path with (`#` and 16).
const IDENTITY_HASH_DIGITS: usize = 16;

/// `key` of a report of `schema_version` as [`crate::diff_reports`] pairs it across schemas: a
/// key of schema 1 without its crate hashes (`#0123456789abcdef`), lifetimes and the default
/// allocator argument, with its impl paths (`m::<impl Trait for Ty>::f`) as schema 2 prints them
/// (`<Ty as Trait>::f`); a key of schema 2 without the distinguishers of its crate labels
/// (`foo@foo1::x` as `foo::x`) and their leading `::`; either with [`std_spelling`].
pub(crate) fn pairing_spelling(key: &str, schema_version: u32) -> String {
    let key = if schema_version >= 2 {
        without_crate_distinguishers(key)
    } else {
        let key = without_identity_hashes(key);
        let key = without_lifetimes(&key).into_owned();
        let key = key
            .replace(", std::alloc::Global", "")
            .replace(", alloc::alloc::Global", "");
        Cow::Owned(with_impls_by_self_type(&key).into_owned())
    };
    std_spelling(&key).into_owned()
}

/// `key` with each path that starts in `core` or `alloc` starting in `std` instead
/// (`<T as core::fmt::Debug>::fmt` as `<T as std::fmt::Debug>::fmt`): HeapGuard 0.1.3 and later
/// print the items of `core` and `alloc` by their path in `std` in a crate that loads `std`, earlier
/// versions by their own. A path starts at the start of `key` or after a character that is neither
/// part of an identifier nor `:`, so a `core` that follows another segment (`x::core::y`, a module
/// of the crate) and an identifier that ends in `core` (`my_core::x`) stay.
pub(crate) fn std_spelling(key: &str) -> Cow<'_, str> {
    let mut spelled = String::new();
    // The length of the start of `key` that `spelled` holds, respelled.
    let mut copied = 0;
    let mut at_path_start = true;
    for (i, c) in key.char_indices() {
        if at_path_start
            && let Some(prefix) = STD_FACADE_PREFIXES
                .iter()
                .find(|prefix| key[i..].starts_with(*prefix))
        {
            if copied == 0 {
                spelled.reserve(key.len());
            }
            spelled.push_str(&key[copied..i]);
            spelled.push_str("std::");
            copied = i + prefix.len();
        }
        at_path_start = !(c.is_alphanumeric() || c == '_' || c == ':');
    }
    if copied == 0 {
        Cow::Borrowed(key)
    } else {
        spelled.push_str(&key[copied..]);
        Cow::Owned(spelled)
    }
}

/// `text` without its lifetimes (`'a`, `'_`, `'static`), the separators next to them, and the
/// brackets that they leave empty (`Parser::<'a>::next` as `Parser::next`, `Iter<'_, u8>` as
/// `Iter<u8>`, `&'a str` as `&str`, `dyn Any + 'static` as `dyn Any`, `for<'a> fn(&'a u8)` as
/// `fn(&u8)`).
pub(crate) fn without_lifetimes(text: &str) -> Cow<'_, str> {
    if !text.contains('\'') {
        return Cow::Borrowed(text);
    }
    let is_ident = |c: char| c.is_alphanumeric() || c == '_';
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\'') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let len = after.len() - after.trim_start_matches(is_ident).len();
        if len == 0 {
            out.push('\'');
            rest = after;
            continue;
        }
        let mut next = &after[len..];
        if let Some(stripped) = next.strip_prefix(", ").or_else(|| next.strip_prefix(',')) {
            next = stripped;
        } else if let Some(stripped) = next.strip_prefix(' ') {
            next = stripped;
        } else {
            for separator in [", ", ",", " + ", "+"] {
                if out.ends_with(separator) {
                    out.truncate(out.len() - separator.len());
                    break;
                }
            }
        }
        rest = next;
    }
    out.push_str(rest);
    for (empty, by) in [("for<> ", ""), ("::<>", ""), ("<>", "")] {
        if out.contains(empty) {
            out = out.replace(empty, by);
        }
    }
    Cow::Owned(out)
}

/// `key` without the `#` and 16 hex digits that a key of schema 1 adds where its path names two
/// crates alike.
fn without_identity_hashes(key: &str) -> Cow<'_, str> {
    if !key.contains('#') {
        return Cow::Borrowed(key);
    }
    let mut out = String::with_capacity(key.len());
    let mut rest = key;
    while let Some(at) = rest.find('#') {
        let after = &rest[at + 1..];
        let digits = after.len()
            - after
                .trim_start_matches(|c: char| c.is_ascii_hexdigit())
                .len();
        if digits == IDENTITY_HASH_DIGITS {
            out.push_str(&rest[..at]);
        } else {
            out.push_str(&rest[..=at]);
        }
        rest = &after[if digits == IDENTITY_HASH_DIGITS {
            digits
        } else {
            0
        }..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// `key` with each impl path of schema 1 as schema 2 prints the method: `m::<impl Trait for Ty>`
/// as `<Ty as Trait>`, `m::<impl Ty<A>>` as `Ty::<A>`, `m::<impl [T]>` as `<[T]>`.
fn with_impls_by_self_type(key: &str) -> Cow<'_, str> {
    const IMPL: &str = "<impl ";
    if !key.contains(IMPL) {
        return Cow::Borrowed(key);
    }
    let mut out = String::with_capacity(key.len());
    let mut rest = key;
    while let Some(at) = rest.find(IMPL) {
        let head = &rest[..at];
        let path_start = head
            .trim_end_matches(|c: char| c.is_alphanumeric() || c == '_' || c == ':')
            .len();
        out.push_str(&head[..path_start]);
        let Some(close) = closing_bracket(rest, at) else {
            out.push_str(&rest[path_start..]);
            return Cow::Owned(out);
        };
        let inner = &rest[at + IMPL.len()..close];
        if let Some(split) = top_level_find(inner, " for ") {
            let _ = write!(
                out,
                "<{} as {}>",
                &inner[split + " for ".len()..],
                &inner[..split]
            );
        } else if inner.starts_with(|c: char| c.is_alphabetic() || c == '_') {
            match inner.find('<') {
                Some(args) => {
                    let _ = write!(out, "{}::{}", &inner[..args], &inner[args..]);
                }
                None => out.push_str(inner),
            }
        } else {
            let _ = write!(out, "<{inner}>");
        }
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// The index of the `>` that closes the `<` at `open` of `text`, past nested brackets and the `>`
/// of `->`.
fn closing_bracket(text: &str, open: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    for (index, &byte) in bytes.iter().enumerate().skip(open) {
        match byte {
            b'<' => depth += 1,
            b'>' if index == 0 || bytes[index - 1] != b'-' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

/// The index of `needle` in `text` outside of any angle brackets.
fn top_level_find(text: &str, needle: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    for (index, &byte) in bytes.iter().enumerate() {
        match byte {
            b'<' => depth += 1,
            b'>' if index == 0 || bytes[index - 1] != b'-' => depth = depth.saturating_sub(1),
            _ if depth == 0 && text[index..].starts_with(needle) => return Some(index),
            _ => {}
        }
    }
    None
}

/// `key` of schema 2 without the distinguisher of each crate label that has one
/// (`foo@foo1::Thing` as `foo::Thing`) and without the `::` that starts a label beside a root item
/// of its name (`::dep::make` as `dep::make`); a closure-like type (`{closure@f::{closure#0}}`)
/// keeps its `@`.
fn without_crate_distinguishers(key: &str) -> Cow<'_, str> {
    if !key.contains('@') && !key.contains("::") {
        return Cow::Borrowed(key);
    }
    let bytes = key.as_bytes();
    let mut out = String::with_capacity(key.len());
    let mut at = 0;
    while at < bytes.len() {
        // A `::` after the end of a segment, a bracket or a closing brace continues a path.
        let starts_path = at == 0
            || !(bytes[at - 1].is_ascii_alphanumeric()
                || matches!(bytes[at - 1], b'_' | b':' | b'>' | b')' | b']' | b'}')
                || !bytes[at - 1].is_ascii());
        if starts_path && key[at..].starts_with("::") {
            at += 2;
            continue;
        }
        if bytes[at] == b'@' {
            let name_start = key[..at].trim_end_matches(is_ident_char).len();
            let after_brace = name_start > 0 && bytes[name_start - 1] == b'{';
            if !after_brace && let Some(end) = key[at..].find("::") {
                at += end;
                continue;
            }
        }
        let c = key[at..].chars().next().unwrap_or_default();
        out.push(c);
        at += c.len_utf8();
    }
    Cow::Owned(out)
}

/// Whether `c` belongs to an identifier.
fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn std_spelling_reads_core_and_alloc_paths_as_std() {
        let rows = [
            ("path of core", "core::x", "std::x"),
            (
                "trait of core in a qualified path",
                "<T as core::fmt::Debug>::fmt",
                "<T as std::fmt::Debug>::fmt",
            ),
            (
                "paths of alloc and core in generic arguments",
                "alloc::vec::Vec<core::option::Option<u8>>",
                "std::vec::Vec<std::option::Option<u8>>",
            ),
            (
                "first segment only",
                "alloc::alloc::alloc",
                "std::alloc::alloc",
            ),
            ("identifier ending in core", "my_core::x", "my_core::x"),
            ("module core under another", "x::core::y", "x::core::y"),
        ];
        for (name, key, spelled) in rows {
            assert_eq!(std_spelling(key), spelled, "{name}");
        }
    }

    #[test]
    fn keys_of_both_schemas_spell_alike_where_they_name_one_function() {
        // (case, key of schema 1, key of schema 2, whether they spell alike)
        let rows = [
            (
                "crate hash",
                "hold::<foo::Thing#0123456789abcdef>",
                "hold::<foo@foo1::Thing>",
                true,
            ),
            (
                "core path",
                "<T as core::default::Default>::default",
                "<T as std::default::Default>::default",
                true,
            ),
            (
                "lifetimes",
                "Parser::<'a>::next_token::<'_, std::slice::Iter<'_, u8>>",
                "Parser::next_token::<std::slice::Iter<u8>>",
                true,
            ),
            (
                "reference and object lifetimes",
                "scan::<&'a str, dyn std::any::Any + 'static>",
                "scan::<&str, dyn std::any::Any>",
                true,
            ),
            (
                "impl of a trait",
                "frame::<impl codec::Decode for frame::Frame>::decode",
                "<frame::Frame as codec::Decode>::decode",
                true,
            ),
            (
                "inherent impl on a slice",
                "alloc::slice::<impl [T]>::to_vec",
                "<[T]>::to_vec",
                true,
            ),
            (
                "default allocator",
                "keep::<std::vec::Vec<u8, std::alloc::Global>>",
                "keep::<std::vec::Vec<u8>>",
                true,
            ),
            (
                "crate beside a root item of its name",
                "dep::make#0123456789abcdef",
                "::dep::make",
                true,
            ),
            (
                "crate beside a root item of its name, in an argument",
                "helper::<u8, dep::Thing#0123456789abcdef>",
                "helper::<u8, ::dep::Thing>",
                true,
            ),
            (
                "closure by span and by path",
                "each::<u8, {closure@src/lib.rs:4:9: 4:17}>",
                "each::<u8, {closure@main::{closure#0}}>",
                false,
            ),
        ];
        for (case, old, new, alike) in rows {
            assert_eq!(
                pairing_spelling(old, 1) == pairing_spelling(new, 2),
                alike,
                "{case}: {} vs {}",
                pairing_spelling(old, 1),
                pairing_spelling(new, 2)
            );
        }
    }
}
