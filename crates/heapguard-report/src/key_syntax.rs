//! A small parser of the paths that keys and the rules of the user spell, and the forms in which
//! [`spell`] writes them: a path that the user writes as the keys spell it ([`KeyForm::Query`]),
//! a type that rustc names by the source of its bounds as the keys print it ([`KeyForm::Type`]),
//! and the keys of two reports as `diff` pairs them across versions of HeapGuard
//! ([`KeyForm::Pairing`], [`KeyForm::LoosePairing`]).
//!
//! The text reads as words, lifetimes, `::`, whitespace, brace groups (`{closure#0}`) and other
//! characters, nested by angle brackets (`<` .. `>`, never the `>` of `->`). Text that is no path
//! reads all the same and keeps its characters.

/// The number of hex digits of the hash that a key of schema 1 ends a path segment with (`#` and
/// 16).
const IDENTITY_HASH_DIGITS: usize = 16;

/// How [`spell`] writes a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyForm {
    /// A path that the user writes (a function to check, a rule) as the keys spell it, without
    /// whitespace: without lifetimes (`'_`, `'a`) and the brackets that they leave empty
    /// (`Parser::<'a>::next` as `Parser::next`), without the default allocator argument
    /// (`Vec<u8, std::alloc::Global>` as `Vec<u8>`), without parentheses around a `dyn` type
    /// (`&(dyn Any + Send)` as `&dyn Any + Send`), with each path that starts with `core::` or
    /// `alloc::` starting with `std::`.
    Query,
    /// A type that rustc names by the source of its bounds (the parameter of an `impl Trait`
    /// argument) as the keys print types: as [`Self::Query`], with whitespace.
    Type,
    /// A key as `diff` pairs it with a key of another version of HeapGuard: as [`Self::Query`],
    /// with whitespace, and also without what keys of schema 1 and of schema 2 spell otherwise:
    /// - the hash that schema 1 ends a crate name with (`foo#0123456789abcdef`) and the
    ///   distinguisher of a crate label of schema 2 (`foo@foo1`), and the `::` that starts a
    ///   label (`::dep::make` as `dep::make`);
    /// - the impl paths of schema 1 as schema 2 prints their methods, by the self type
    ///   (`m::<impl Trait for Ty>::f` as `<Ty as Trait>::f`, `m::<impl Ty<A>>::f` as `Ty<A>::f`,
    ///   `m::<impl [T]>::f` as `<[T]>::f`), but not an argument of an `impl Trait` parameter
    ///   (`get::<impl AsRef<str>>`), which no item follows;
    /// - the `::` of generic arguments in a path (`Selector::<T>::send` as `Selector<T>::send`).
    Pairing,
    /// As [`Self::Pairing`], with each path inside brackets by its last segment
    /// (`<Map<K> as serde_core::Serialize>::serialize` as `<Map<K> as Serialize>::serialize`):
    /// schema 1 prints the items of other crates through the re-exports that the analyzed crate
    /// sees (`serde::Serialize`), schema 2 by their definition paths.
    LoosePairing,
}

/// `text` in the form `form`.
pub(crate) fn spell(text: &str, form: KeyForm) -> String {
    let pairing = matches!(form, KeyForm::Pairing | KeyForm::LoosePairing);
    let nodes = normalize(parse(text, pairing), form, false);
    let mut out = String::with_capacity(text.len());
    write(&nodes, form, 0, &mut out);
    out
}

/// A token of a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token<'k> {
    /// An identifier, keyword or number, with its mark (`_#1`, `t#test`), and without the
    /// distinguisher of a crate label where [`parse`] drops it.
    Word(&'k str),
    /// A lifetime (`'a`, `'_`, `'static`).
    Lifetime(&'k str),
    /// `::`.
    PathSep,
    /// Whitespace.
    Space,
    /// Any other character, and `->`.
    Punct(&'k str),
}

/// The brackets of a [`Node::Group`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bracket {
    /// `<` .. `>`: generic arguments, a qualified path, an impl of schema 1.
    Angle,
    /// `{` .. `}`: a closure-like or anonymous item (`{closure#0}`, `{closure@f::{closure#0}}`).
    Brace,
}

/// A token, or the nodes in a pair of brackets.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Node<'k> {
    /// A token outside of brackets of its own.
    Token(Token<'k>),
    /// A pair of brackets.
    Group {
        /// Their kind.
        bracket: Bracket,
        /// The nodes between them.
        nodes: Vec<Node<'k>>,
        /// Whether the text has the closing bracket.
        closed: bool,
    },
}

impl Node<'_> {
    /// Whether a `::` after this node continues its path, rather than starting one.
    fn ends_path_segment(&self) -> bool {
        matches!(self, Node::Group { .. } | Node::Token(Token::Word(_)))
    }

    /// Whether this node is a pair of angle brackets.
    fn is_angle(&self) -> bool {
        matches!(
            self,
            Node::Group {
                bracket: Bracket::Angle,
                ..
            }
        )
    }

    /// Whether this node is the token `token`.
    fn is(&self, token: Token<'_>) -> bool {
        matches!(self, Node::Token(own) if *own == token)
    }
}

/// The nodes of `text`; without the hashes and distinguishers of crates where `strip_crate_marks`.
fn parse(text: &str, strip_crate_marks: bool) -> Vec<Node<'_>> {
    // The open groups, innermost last, each with its bracket, after the nodes of `text` itself.
    let mut stack: Vec<(Option<Bracket>, Vec<Node<'_>>)> = vec![(None, Vec::new())];
    let mut at = 0;
    while let Some(c) = text[at..].chars().next() {
        let rest = &text[at..];
        let bracket = match c {
            '<' | '>' => Some(Bracket::Angle),
            '{' | '}' => Some(Bracket::Brace),
            _ => None,
        };
        let (token, len) = if is_ident_char(c) {
            // `{closure@f}` names a closure, `foo@foo1::x` a crate.
            let label = strip_crate_marks && !text[..at].ends_with('{');
            word(rest, label)
        } else if c == '#'
            && strip_crate_marks
            && let Some(len) = identity_hash_len(rest)
        {
            (None, len)
        } else if c == '\'' {
            let name = rest[1..].len() - rest[1..].trim_start_matches(is_ident_char).len();
            if name == 0 {
                (Some(Token::Punct("'")), 1)
            } else {
                (Some(Token::Lifetime(&rest[..=name])), name + 1)
            }
        } else if c.is_whitespace() {
            let len = rest.len() - rest.trim_start_matches(char::is_whitespace).len();
            (Some(Token::Space), len)
        } else if rest.starts_with("::") {
            (Some(Token::PathSep), 2)
        } else if rest.starts_with("->") {
            (Some(Token::Punct("->")), 2)
        } else if matches!(c, '<' | '{') {
            stack.push((bracket, Vec::new()));
            (None, 1)
        } else if matches!(c, '>' | '}') && stack.len() > 1 && stack[stack.len() - 1].0 == bracket {
            close_group(&mut stack, true);
            (None, 1)
        } else {
            (Some(Token::Punct(&rest[..c.len_utf8()])), c.len_utf8())
        };
        if let (Some(token), Some((_, nodes))) = (token, stack.last_mut()) {
            nodes.push(Node::Token(token));
        }
        at += len;
    }
    while stack.len() > 1 {
        close_group(&mut stack, false);
    }
    stack.pop().map_or_else(Vec::new, |(_, nodes)| nodes)
}

/// Closes the innermost group of `stack` into its parent.
fn close_group(stack: &mut Vec<(Option<Bracket>, Vec<Node<'_>>)>, closed: bool) {
    if let Some((Some(bracket), nodes)) = stack.pop()
        && let Some((_, parent)) = stack.last_mut()
    {
        parent.push(Node::Group {
            bracket,
            nodes,
            closed,
        });
    }
}

/// The word that starts `text`, which starts with an identifier character, and the length of
/// `text` that it takes: with its mark (`_#1`, `t#test`) but not a hash of schema 1
/// (`#0123456789abcdef`), a raw identifier without its `r#` (`r#async` as `async`), and, where
/// `label`, without the distinguisher of a crate label of schema 2 (`@foo1` up to the next `::`),
/// which it takes all the same.
fn word(text: &str, label: bool) -> (Option<Token<'_>>, usize) {
    let raw = text
        .strip_prefix("r#")
        .filter(|name| {
            let ident = &name[..name.len() - name.trim_start_matches(is_ident_char).len()];
            ident.starts_with(|c: char| c.is_alphabetic() || c == '_') && ident != "test"
        })
        .map_or(0, |_| "r#".len());
    let name = &text[raw..];
    let mut len = name.len() - name.trim_start_matches(is_ident_char).len();
    let after = &name[len..];
    if after.starts_with('#') && identity_hash_len(after).is_none() {
        len += 1 + after[1..].len() - after[1..].trim_start_matches(is_ident_char).len();
    } else if label
        && after.starts_with('@')
        && let Some(label_end) = after.find("::")
    {
        return (Some(Token::Word(&name[..len])), raw + len + label_end);
    }
    (Some(Token::Word(&name[..len])), raw + len)
}

/// The length of the hash of schema 1 (`#0123456789abcdef`) that starts `text`, if one does.
fn identity_hash_len(text: &str) -> Option<usize> {
    let digits = text.strip_prefix('#')?;
    let len = digits.len() - digits.trim_start_matches(is_ident_char).len();
    (len == IDENTITY_HASH_DIGITS && digits[..len].bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some(1 + len)
}

/// Whether `c` belongs to an identifier.
fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `nodes`, the nodes of one level of brackets (`in_angle` inside `<` .. `>`), in the form `form`
/// but for the last segments of [`KeyForm::LoosePairing`], which [`write`] leaves out.
fn normalize(nodes: Vec<Node<'_>>, form: KeyForm, in_angle: bool) -> Vec<Node<'_>> {
    let pairing = matches!(form, KeyForm::Pairing | KeyForm::LoosePairing);
    let mut out: Vec<Node<'_>> = Vec::with_capacity(nodes.len());
    let mut nodes = nodes.into_iter().peekable();
    while let Some(node) = nodes.next() {
        match node {
            Node::Group {
                bracket,
                nodes: inner,
                closed,
            } => {
                let mut inner = normalize(inner, form, bracket == Bracket::Angle);
                if pairing && bracket == Bracket::Brace {
                    inner = coroutine_of_async_fn(inner);
                }
                if inner.is_empty() && closed && bracket == Bracket::Angle {
                    // Brackets that the lifetimes leave empty, with the `::` of `::<>` and the
                    // `for` of `for<> fn`.
                    if out.last().is_some_and(|last| last.is(Token::PathSep)) {
                        out.pop();
                    } else if out.last().is_some_and(|last| last.is(Token::Word("for"))) {
                        out.pop();
                        nodes.next_if(|next| next.is(Token::Space));
                    }
                    continue;
                }
                out.push(Node::Group {
                    bracket,
                    nodes: inner,
                    closed,
                });
            }
            Node::Token(Token::Lifetime(_)) => {
                // A generic argument (`<'a, T>`, `<T, 'a>`), a bound (`dyn Any + 'static`), or
                // the lifetime of a reference (`&'a T`).
                let before = out.iter().rev().find(|node| !node.is(Token::Space));
                let argument = before.is_none_or(|node| node.is(Token::Punct(",")));
                if argument && nodes.next_if(|next| next.is(Token::Punct(","))).is_some() {
                    nodes.next_if(|next| next.is(Token::Space));
                } else if argument || before.is_some_and(|node| node.is(Token::Punct("+"))) {
                    drop_trailing_separator(&mut out);
                } else {
                    nodes.next_if(|next| next.is(Token::Space));
                }
            }
            Node::Token(Token::PathSep)
                if pairing && !out.last().is_some_and(Node::ends_path_segment) => {}
            Node::Token(Token::PathSep)
                if pairing
                    && out.last().is_some_and(Node::ends_path_segment)
                    && nodes.peek().is_some_and(Node::is_angle) => {}
            Node::Token(Token::Word("core" | "alloc"))
                if !out.last().is_some_and(|last| last.is(Token::PathSep))
                    && nodes.peek().is_some_and(|next| next.is(Token::PathSep)) =>
            {
                out.push(Node::Token(Token::Word("std")));
            }
            node @ Node::Token(_) => out.push(node),
        }
    }
    if in_angle {
        drop_default_allocator(&mut out);
    }
    drop_dyn_parentheses(&mut out);
    if pairing {
        with_impls_by_self_type(out)
    } else {
        out
    }
}

/// `nodes`, the nodes in a pair of braces, as schema 2 names the body of an async function:
/// `async fn body of f::<T>()` as `coroutine@f::<T>::{closure#0}`.
fn coroutine_of_async_fn(mut nodes: Vec<Node<'_>>) -> Vec<Node<'_>> {
    const ASYNC_FN_BODY_OF: [Token<'_>; 8] = [
        Token::Word("async"),
        Token::Space,
        Token::Word("fn"),
        Token::Space,
        Token::Word("body"),
        Token::Space,
        Token::Word("of"),
        Token::Space,
    ];
    let starts = nodes.len() > ASYNC_FN_BODY_OF.len() + 2
        && nodes
            .iter()
            .zip(ASYNC_FN_BODY_OF)
            .all(|(node, token)| node.is(token));
    let ends = nodes.ends_with(&[
        Node::Token(Token::Punct("(")),
        Node::Token(Token::Punct(")")),
    ]);
    if !(starts && ends) {
        return nodes;
    }
    nodes.truncate(nodes.len() - 2);
    nodes.splice(
        ..ASYNC_FN_BODY_OF.len(),
        [
            Node::Token(Token::Word("coroutine")),
            Node::Token(Token::Punct("@")),
        ],
    );
    nodes.extend([
        Node::Token(Token::PathSep),
        Node::Group {
            bracket: Bracket::Brace,
            nodes: vec![Node::Token(Token::Word("closure#0"))],
            closed: true,
        },
    ]);
    nodes
}

/// Drops the parentheses around a `dyn` type (`Arc<(dyn Any + Send)>`, `&(dyn Any + Send)`),
/// which keys of schema 2 never print and keys of schema 1 print in some positions.
fn drop_dyn_parentheses(nodes: &mut Vec<Node<'_>>) {
    let mut at = 0;
    while at + 1 < nodes.len() {
        if nodes[at].is(Token::Punct("("))
            && nodes[at + 1].is(Token::Word("dyn"))
            && let Some(close) = closing_parenthesis(nodes, at)
        {
            nodes.remove(close);
            nodes.remove(at);
        } else {
            at += 1;
        }
    }
}

/// The index in `nodes` of the `)` that closes the `(` at `open`.
fn closing_parenthesis(nodes: &[Node<'_>], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (at, node) in nodes.iter().enumerate().skip(open) {
        if node.is(Token::Punct("(")) {
            depth += 1;
        } else if node.is(Token::Punct(")")) {
            depth -= 1;
            if depth == 0 {
                return Some(at);
            }
        }
    }
    None
}

/// Drops the separator that ends `out` before a lifetime that ends a list or a bound: `, ` of
/// `<T, 'a>`, ` + ` of `dyn Any + 'static`.
fn drop_trailing_separator(out: &mut Vec<Node<'_>>) {
    let space = |out: &mut Vec<Node<'_>>| {
        if out.last().is_some_and(|last| last.is(Token::Space)) {
            out.pop();
        }
    };
    let mut trimmed = out.len();
    while trimmed > 0 && out[trimmed - 1].is(Token::Space) {
        trimmed -= 1;
    }
    if trimmed > 0
        && (out[trimmed - 1].is(Token::Punct(",")) || out[trimmed - 1].is(Token::Punct("+")))
    {
        out.truncate(trimmed - 1);
        space(out);
    }
}

/// Drops each generic argument after the first that is the default allocator,
/// `std::alloc::Global`, from `nodes`, the nodes in a pair of angle brackets.
fn drop_default_allocator(nodes: &mut Vec<Node<'_>>) {
    const GLOBAL: [Token<'_>; 5] = [
        Token::Word("std"),
        Token::PathSep,
        Token::Word("alloc"),
        Token::PathSep,
        Token::Word("Global"),
    ];
    let mut at = 0;
    while at < nodes.len() {
        if nodes[at].is(Token::Punct(",")) {
            let mut start = at + 1;
            if nodes.get(start).is_some_and(|node| node.is(Token::Space)) {
                start += 1;
            }
            let end = start + GLOBAL.len();
            let is_global = nodes
                .get(start..end)
                .is_some_and(|path| path.iter().zip(GLOBAL).all(|(node, token)| node.is(token)));
            if is_global && nodes.get(end).is_none_or(|next| next.is(Token::Punct(","))) {
                nodes.drain(at..end);
                continue;
            }
        }
        at += 1;
    }
}

/// `nodes` with each impl segment of schema 1 and the path before it as schema 2 prints the
/// methods of the impl: `m::<impl Trait for Ty>` as `<Ty as Trait>`, `m::<impl Ty<A>>` as
/// `Ty<A>`, `m::<impl [T]>` as `<[T]>`. An impl segment is a pair of brackets that starts with
/// `impl ` and that `::` and a word follow; the argument of an `impl Trait` parameter
/// (`get::<impl AsRef<str>>`) has no item after it.
fn with_impls_by_self_type(nodes: Vec<Node<'_>>) -> Vec<Node<'_>> {
    let is_impl = |at: usize| {
        matches!(&nodes[at], Node::Group { bracket: Bracket::Angle, nodes: inner, closed: true }
            if inner.len() > 2 && inner[0].is(Token::Word("impl")) && inner[1].is(Token::Space))
            && nodes
                .get(at + 1)
                .is_some_and(|next| next.is(Token::PathSep))
            && matches!(nodes.get(at + 2), Some(Node::Token(Token::Word(_))))
    };
    let impls: Vec<bool> = (0..nodes.len()).map(is_impl).collect();
    if !impls.contains(&true) {
        return nodes;
    }
    let mut out = Vec::with_capacity(nodes.len());
    for (node, is_impl) in nodes.into_iter().zip(impls) {
        match node {
            Node::Group { nodes: inner, .. } if is_impl => {
                while out.last().is_some_and(|last: &Node<'_>| {
                    last.ends_path_segment() || last.is(Token::PathSep)
                }) {
                    out.pop();
                }
                self_type_path(inner, &mut out);
            }
            node => out.push(node),
        }
    }
    out
}

/// Appends to `out` the path of the methods of the impl whose bracketed nodes are `inner`
/// (`impl Trait for Ty`, `impl Ty`).
fn self_type_path<'k>(inner: Vec<Node<'k>>, out: &mut Vec<Node<'k>>) {
    let header = &inner[2..];
    let split = (0..header.len().saturating_sub(2)).find(|&at| {
        header[at].is(Token::Space)
            && header[at + 1].is(Token::Word("for"))
            && header[at + 2].is(Token::Space)
    });
    let mut header: Vec<Node<'k>> = inner.into_iter().skip(2).collect();
    if let Some(split) = split {
        let self_ty = header.split_off(split + 3);
        header.truncate(split);
        let mut nodes = self_ty;
        nodes.extend([
            Node::Token(Token::Space),
            Node::Token(Token::Word("as")),
            Node::Token(Token::Space),
        ]);
        nodes.append(&mut header);
        out.push(Node::Group {
            bracket: Bracket::Angle,
            nodes,
            closed: true,
        });
    } else if matches!(header.first(), Some(Node::Token(Token::Word(_))))
        && header
            .iter()
            .all(|node| node.ends_path_segment() || node.is(Token::PathSep))
    {
        out.append(&mut header);
    } else {
        out.push(Node::Group {
            bracket: Bracket::Angle,
            nodes: header,
            closed: true,
        });
    }
}

/// Appends `nodes`, at `depth` levels of brackets, to `out` in the form `form`.
fn write(nodes: &[Node<'_>], form: KeyForm, depth: usize, out: &mut String) {
    let last_segments = form == KeyForm::LoosePairing && depth > 0;
    // Where the path that `out` ends with starts in `out`, and whether it starts with a qualified
    // path (`<T as Trait>::f::Item`), which stays whole.
    let mut path_start = out.len();
    let mut qualified = false;
    for (at, node) in nodes.iter().enumerate() {
        let previous = at.checked_sub(1).map(|previous| &nodes[previous]);
        let continues = node.is(Token::PathSep)
            || previous.is_some_and(|previous| {
                previous.is(Token::PathSep) || node.is_angle() && previous.ends_path_segment()
            });
        if !continues {
            path_start = out.len();
            qualified = node.is_angle();
        }
        match node {
            Node::Token(Token::PathSep)
                if last_segments
                    && !qualified
                    && previous.is_some_and(Node::ends_path_segment)
                    && nodes.get(at + 1).is_some_and(Node::ends_path_segment) =>
            {
                out.truncate(path_start);
            }
            Node::Token(token) => out.push_str(match *token {
                Token::Word(text) | Token::Lifetime(text) | Token::Punct(text) => text,
                Token::PathSep => "::",
                Token::Space if form == KeyForm::Query => "",
                Token::Space => " ",
            }),
            Node::Group {
                bracket,
                nodes,
                closed,
            } => {
                let (open, close) = match bracket {
                    Bracket::Angle => ('<', '>'),
                    Bracket::Brace => ('{', '}'),
                };
                out.push(open);
                write(nodes, form, depth + 1, out);
                if *closed {
                    out.push(close);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_read_as_the_keys_spell_them() {
        // (case, text, as a query)
        let rows = [
            ("path of core", "core::x", "std::x"),
            (
                "trait of core in a qualified path",
                "<T as core::fmt::Debug>::fmt",
                "<Tasstd::fmt::Debug>::fmt",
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
            (
                "lifetimes and the brackets they leave empty",
                "Parser::<'a>::next::<'_, Iter<'_, u8>>",
                "Parser::next::<Iter<u8>>",
            ),
            (
                "reference, bound and binder lifetimes",
                "f::<&'a mut T, dyn Any + 'static, for<'b> fn(&'b u8)>",
                "f::<&mutT,dynAny,fn(&u8)>",
            ),
            (
                "default allocator after the first argument only",
                "Vec<u8, alloc::alloc::Global>",
                "Vec<u8>",
            ),
            (
                "crate labels and hashes stay",
                "::dep::make::<foo@foo1::X, bar#0123456789abcdef>",
                "::dep::make::<foo@foo1::X,bar#0123456789abcdef>",
            ),
            ("dyn in parentheses", "&(dyn Any + Send)", "&dynAny+Send"),
            ("raw identifier", "r#type::send::<T>", "type::send::<T>"),
            ("item of the test harness", "r#test", "r#test"),
            ("unclosed brackets stay", "Vec<u8", "Vec<u8"),
        ];
        for (case, text, query) in rows {
            assert_eq!(spell(text, KeyForm::Query), query, "{case}");
        }
    }

    /// Asserts of each row (a case, a key of schema 1, a key of schema 2, whether they are alike
    /// in [`KeyForm::Pairing`], and in [`KeyForm::LoosePairing`]) whether the keys read alike.
    fn assert_pairing(rows: &[(&str, &str, &str, bool, bool)]) {
        for &(case, old, new, alike, loosely_alike) in rows {
            for (form, alike) in [
                (KeyForm::Pairing, alike),
                (KeyForm::LoosePairing, loosely_alike),
            ] {
                let (old, new) = (spell(old, form), spell(new, form));
                assert_eq!(old == new, alike, "{case}, {form:?}: {old} vs {new}");
            }
        }
    }

    #[test]
    fn types_named_by_their_bounds_read_as_the_keys_print_types() {
        // (case, name of an `impl Trait` parameter, as a type of a key)
        let rows = [
            (
                "lifetime of a reference in an associated type",
                "impl IntoIterator<Item = &'e CoreEdge>",
                "impl IntoIterator<Item = &CoreEdge>",
            ),
            (
                "bound and the lifetimes of a closure signature",
                "impl Fn(&'a u8) -> &'s LoopScev + 'static",
                "impl Fn(&u8) -> &LoopScev",
            ),
            (
                "dyn in parentheses",
                "impl Fn(&(dyn core::any::Any + Send))",
                "impl Fn(&dyn std::any::Any + Send)",
            ),
        ];
        for (case, text, spelled) in rows {
            assert_eq!(spell(text, KeyForm::Type), spelled, "{case}");
        }
    }

    #[test]
    fn keys_of_both_schemas_pair_where_they_name_one_function() {
        assert_pairing(&[
            (
                "crate hash",
                "hold::<foo::Thing#0123456789abcdef>",
                "hold::<foo@foo1::Thing>",
                true,
                true,
            ),
            (
                "core path",
                "<T as core::default::Default>::default",
                "<T as std::default::Default>::default",
                true,
                true,
            ),
            (
                "lifetimes",
                "Parser::<'a>::next_token::<'_, std::slice::Iter<'_, u8>>",
                "Parser::next_token::<std::slice::Iter<u8>>",
                true,
                true,
            ),
            (
                "lifetimes of references and arguments",
                "<&'a TA as schemars_0_8::JsonSchemaAs<&'a T>>::schema_id",
                "<&TA as schemars_0_8::JsonSchemaAs<&T>>::schema_id",
                true,
                true,
            ),
            (
                "lifetime bound before another argument",
                "scan::<&'a str, dyn std::any::Any + 'static, for<'b> fn(&'b u8)>",
                "scan::<&str, dyn std::any::Any, fn(&u8)>",
                true,
                true,
            ),
            (
                "crate hash after a closure, lifetimes in a closure named by its path",
                "Function::<EndianSlice<'_, RunTimeEndian>>::parse::{closure#0}#9cf89f395eadcf67",
                "Function::<EndianSlice<RunTimeEndian>>::parse::{closure#0}",
                true,
                true,
            ),
            (
                "closure named by its path in an argument",
                "for_each_range::<{closure@Functions::<R<'_>>::parse::{closure#0}}>",
                "for_each_range::<{closure@Functions::<R>::parse::{closure#0}}>",
                true,
                true,
            ),
            (
                "dyn in parentheses",
                "ahocorasick::<impl automaton::Automaton for \
                 std::sync::Arc<(dyn ahocorasick::AcAutomaton + 'static)>>::start_state",
                "<std::sync::Arc<dyn ahocorasick::AcAutomaton> as automaton::Automaton>::start_state",
                true,
                true,
            ),
            (
                "impl of a trait",
                "frame::<impl codec::Decode for frame::Frame>::decode",
                "<frame::Frame as codec::Decode>::decode",
                true,
                true,
            ),
            (
                "impl of a trait in a module",
                "ser::impls::<impl ser::SerializeAs<[(K, V)]> for Map<KAs, VAs>>::serialize_as::<S>",
                "<Map<KAs, VAs> as ser::SerializeAs<[(K, V)]>>::serialize_as::<S>",
                true,
                true,
            ),
            (
                "impl of a trait in a `const _` block",
                "backend::thread::futex::_::<impl std::fmt::LowerHex for \
                 backend::thread::futex::Flags>::fmt",
                "<backend::thread::futex::Flags as std::fmt::LowerHex>::fmt",
                true,
                true,
            ),
            (
                "inherent impl in a `const _` block",
                "backend::event::types::_::<impl backend::event::types::EventfdFlags>::from_bits_truncate",
                "backend::event::types::EventfdFlags::from_bits_truncate",
                true,
                true,
            ),
            (
                "impl for an item in the body of a method",
                "<from_str::Attrs as syn::parse::Parse>::parse::ident::_::<impl \
                 syn::__private::CustomToken for \
                 <from_str::Attrs as syn::parse::Parse>::parse::ident::error>::peek",
                "<<from_str::Attrs as syn::parse::Parse>::parse::ident::error as \
                 syn::__private::CustomToken>::peek",
                true,
                true,
            ),
            (
                "inherent impl on a slice",
                "alloc::slice::<impl [T]>::to_vec",
                "<[T]>::to_vec",
                true,
                true,
            ),
            (
                "inherent impl on a generic type",
                "select::<impl select::Selector<'a, T>>::send",
                "select::Selector::<T>::send",
                true,
                true,
            ),
            (
                "raw identifier",
                "r#async::SendFut::<'a, T>::is_full",
                "async::SendFut::<T>::is_full",
                true,
                true,
            ),
            (
                "argument of an impl Trait parameter",
                "params::Params::<'k, 'v>::get::<impl AsRef<str>>::{closure#1}",
                "params::Params::get::<impl AsRef<str>>::{closure#1}",
                true,
                true,
            ),
            (
                "generic arguments of a type in a path",
                "<select::Selector<'a, T>::send::SendSelection<'a, T, F, U> as \
                 select::Selection<'a, T>>::deinit",
                "<select::Selector::<T>::send::SendSelection<T, F, U> as \
                 select::Selection<T>>::deinit",
                true,
                true,
            ),
            (
                "default allocator",
                "keep::<std::vec::Vec<u8, std::alloc::Global>>",
                "keep::<std::vec::Vec<u8>>",
                true,
                true,
            ),
            (
                "crate beside a root item of its name",
                "dep::make#0123456789abcdef",
                "::dep::make",
                true,
                true,
            ),
            (
                "crate beside a root item of its name, in an argument",
                "helper::<u8, dep::Thing#0123456789abcdef>",
                "helper::<u8, ::dep::Thing>",
                true,
                true,
            ),
            (
                "body of an async function",
                "join::<{async fn body of process::Child::wait_on<u8>()}>",
                "join::<{coroutine@process::Child::wait_on::<u8>::{closure#0}}>",
                true,
                true,
            ),
        ]);
    }

    #[test]
    fn keys_pair_loosely_by_the_last_segments_of_paths_in_brackets() {
        assert_pairing(&[
            (
                "trait through the re-export of another crate",
                "<value::de::Visitor as serde::de::Visitor<'de>>::visit_str::<E>",
                "<value::de::Visitor as serde_core::de::Visitor>::visit_str::<E>",
                false,
                true,
            ),
            (
                "crate re-exported by another in an argument",
                "Aes256::decrypt::<cipher::BlockCtx<'_, '_, cipher::typenum::B0>>",
                "Aes256::decrypt::<cipher::BlockCtx<typenum::B0>>",
                false,
                true,
            ),
            (
                "item in a method of an impl of a re-exported trait",
                "<<A as serde::Deserialize<'de>>::deserialize::__Visitor as serde::de::Visitor>::visit_u8",
                "<<A as serde_core::Deserialize>::deserialize::__Visitor as serde_core::de::Visitor>::visit_u8",
                false,
                true,
            ),
            (
                "items in methods of impls for two types",
                "<<A as serde::Deserialize<'de>>::deserialize::__Visitor as serde::de::Visitor>::visit_u8",
                "<<B as serde_core::Deserialize>::deserialize::__Visitor as serde_core::de::Visitor>::visit_u8",
                false,
                false,
            ),
            (
                "functions of two modules",
                "ring::push",
                "queue::push",
                false,
                false,
            ),
            (
                "function in another `const _` block",
                "_::helper",
                "_#1::helper",
                false,
                false,
            ),
            (
                "closure by span and by path",
                "each::<u8, {closure@src/lib.rs:4:9: 4:17}>",
                "each::<u8, {closure@main::{closure#0}}>",
                false,
                false,
            ),
        ]);
    }
}
