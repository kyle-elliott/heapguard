//! A small parser of the paths that keys and the rules of the user spell, and the forms in which
//! [`spell`] writes them: a path that the user writes as the keys spell it ([`KeyForm::Query`]),
//! and a type that rustc names by the source of its bounds as the keys print it
//! ([`KeyForm::Type`]).
//!
//! The text reads as words, lifetimes, `::`, whitespace, brace groups (`{closure#0}`) and other
//! characters, nested by angle brackets (`<` .. `>`, never the `>` of `->`). Text that is no path
//! reads all the same and keeps its characters.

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
}

/// `text` in the form `form`.
pub(crate) fn spell(text: &str, form: KeyForm) -> String {
    let nodes = normalize(parse(text), false);
    let mut out = String::with_capacity(text.len());
    write(&nodes, form, &mut out);
    out
}

/// A token of a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token<'k> {
    /// An identifier, keyword or number, with its mark (`_#1`, `t#test`).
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
    /// `<` .. `>`: generic arguments, a qualified path.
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
    /// Whether this node is the token `token`.
    fn is(&self, token: Token<'_>) -> bool {
        matches!(self, Node::Token(own) if *own == token)
    }
}

/// The nodes of `text`.
fn parse(text: &str) -> Vec<Node<'_>> {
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
            word(rest)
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
/// `text` that it takes: with its mark (`_#1`, `t#test`), a raw identifier without its `r#`
/// (`r#async` as `async`).
fn word(text: &str) -> (Option<Token<'_>>, usize) {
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
    if let Some(mark) = after.strip_prefix('#') {
        len += 1 + mark.len() - mark.trim_start_matches(is_ident_char).len();
    }
    (Some(Token::Word(&name[..len])), raw + len)
}

/// Whether `c` belongs to an identifier.
fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `nodes`, the nodes of one level of brackets (`in_angle` inside `<` .. `>`), as every form
/// spells them: [`write`] tells the forms apart by their whitespace.
fn normalize(nodes: Vec<Node<'_>>, in_angle: bool) -> Vec<Node<'_>> {
    let mut out: Vec<Node<'_>> = Vec::with_capacity(nodes.len());
    let mut nodes = nodes.into_iter().peekable();
    while let Some(node) = nodes.next() {
        match node {
            Node::Group {
                bracket,
                nodes: inner,
                closed,
            } => {
                let inner = normalize(inner, bracket == Bracket::Angle);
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
    out
}

/// Drops the parentheses around a `dyn` type (`Arc<(dyn Any + Send)>`, `&(dyn Any + Send)`),
/// which keys never print.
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

/// Appends `nodes` to `out` in the form `form`.
fn write(nodes: &[Node<'_>], form: KeyForm, out: &mut String) {
    for node in nodes {
        match node {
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
                write(nodes, form, out);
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
}
