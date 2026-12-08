//! napbat/heapguard#5: allocations that run only on the way to a panic or an `Err` return, or in a
//! `#[cold]` function, are cold; `--ignore-cold` gates leave them out.
#![crate_type = "lib"]

/// The `format!` runs only for the `Err` return.
pub fn parse_digit(b: u8) -> Result<u8, String> {
    if b.is_ascii_digit() {
        Ok(b - b'0')
    } else {
        Err(format!("not a digit: {b}"))
    }
}

/// `?` returns the error of `parse_digit`, which allocates only on its error path.
pub fn parse_pair(a: u8, b: u8) -> Result<u8, String> {
    Ok(parse_digit(a)? * 10 + parse_digit(b)?)
}

/// `ok_or_else` runs the closure only for the `Err` it returns.
pub fn present(x: Option<u8>) -> Result<u8, String> {
    x.ok_or_else(|| String::from("missing"))
}

/// The message of a panic is cold.
pub fn checked_index(v: &[u8], i: usize) -> u8 {
    if i >= v.len() {
        let message = format!("index {i} out of range");
        panic!("{message}");
    }
    v[i]
}

#[cold]
#[inline(never)]
fn slow_fallback(x: u8) -> Box<u8> {
    Box::new(x)
}

/// The call into a `#[cold]` function is cold.
pub fn with_fallback(x: u8) -> u8 {
    if x > 200 { *slow_fallback(x) } else { x }
}

/// An allocation on the path that succeeds stays hot.
pub fn hot(x: u8) -> Result<Box<u8>, String> {
    if x == 0 {
        return Err(String::from("zero"));
    }
    Ok(Box::new(x))
}
