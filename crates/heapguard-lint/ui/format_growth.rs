//! `format!` starts its string at an estimate of the length and grows it by each piece and
//! argument, like the same code written by hand, so it may reallocate; a literal without
//! arguments is a copy of the literal, and an empty one allocates nothing.
#![crate_type = "lib"]

/// Writes `name` into an empty string, then grows it by `.dll`.
pub fn dll(name: &str) -> String {
    format!("{name}.dll")
}

/// The same code written by hand.
pub fn grow_twice(name: &str) -> String {
    let mut s = String::new();
    s.push_str(name);
    s.push_str(".dll");
    s
}

/// A copy of the literal: one allocation of its 7 bytes.
pub fn literal() -> String {
    format!("literal")
}

/// An empty literal: no allocation.
pub fn empty() -> String {
    format!("")
}
