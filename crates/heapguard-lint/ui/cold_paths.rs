//! kyle-elliott/heapguard#5: allocations that run only on the way to a panic or an `Err` return, or in a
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

// kyle-elliott/heapguard#16: the error completions of futures and the closures that only cold calls
// reach are cold too.
use std::pin::Pin;
use std::task::{Context, Poll};

/// The async body completes with `Poll::Ready(Err(..))`: the `format!` is cold.
pub async fn async_err(ok: bool) -> Result<u32, String> {
    if !ok {
        return Err(format!("bad {ok}"));
    }
    Ok(1)
}

/// The body of the closure runs only for the `Err` that `map_err` returns.
pub fn mapped(r: Result<u32, u8>) -> Result<u32, String> {
    r.map_err(|e| format!("bad {e}"))
}

pub struct Countdown(pub u32);

impl Future for Countdown {
    type Output = Result<u32, String>;

    /// `Poll::Ready(Err(..))` is an error completion; the success stays hot.
    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.0 == 0 {
            return Poll::Ready(Err(format!("zero {}", self.0)));
        }
        Poll::Ready(Ok(*Box::new(self.0) + 1))
    }
}

// kyle-elliott/heapguard#36: a call is cold when its hot paths neither allocate nor have an
// unknown effect, as the `--ignore-cold` gates count them; a drop on its hot paths stays a hot
// deallocation of its own.

#[cold]
#[inline(never)]
fn slow_buffer() -> Vec<u32> {
    Vec::with_capacity(64)
}

/// The call into the `#[cold]` function is cold; the drop of its `Vec` is on the hot path.
#[warn(heap_deallocation)]
fn buffer_len(slow: bool) -> usize {
    if slow { slow_buffer().len() } else { 0 }
}

/// `buffer_len` allocates only through its cold call: the call is cold.
pub fn through_wrapper(slow: bool) -> usize {
    buffer_len(slow)
}

// kyle-elliott/heapguard#99: the `#[cold]` functions of the standard library and its dependencies
// weigh branches, they mark no failure. hashbrown's `#[cold]` `reserve_rehash` grows the table on
// the path that succeeds, as `Vec::push` grows its buffer: both are hot.

/// The entry of a new word grows the table.
pub fn count_word(m: &mut std::collections::HashMap<u64, u32>, word: u64) {
    *m.entry(word).or_insert(0) += 1;
}

/// The growth of a `Vec`.
pub fn push_vec(v: &mut Vec<u32>, x: u32) {
    v.push(x);
}

// kyle-elliott/heapguard#99: a `match` on a local takes the arm of the variant that the local
// holds, so an error that a local holds until a `match` or `?` returns it is cold, as in
// serde_json's `deserialize_number`. A local that may hold `Ok`, or that a pointer may change,
// stays hot.

fn describe(b: u8) -> String {
    format!("not a digit: {b}")
}

fn located(err: String) -> String {
    err
}

/// `value` holds the `Err` of `describe` until the `match` re-wraps it: the call is cold.
pub fn number(b: u8) -> Result<u8, String> {
    let value = match b {
        b'0'..=b'9' => Ok(b - b'0'),
        _ => Err(describe(b)),
    };
    match value {
        Ok(value) => Ok(value),
        Err(err) => Err(located(err)),
    }
}

/// `?` returns the `Err` that `value` holds: the call is cold.
pub fn digit(b: u8) -> Result<u8, String> {
    let value = if b.is_ascii_digit() {
        Ok(b - b'0')
    } else {
        Err(describe(b))
    };
    Ok(value?)
}

/// `value` holds `Ok` after the call when `b` is a digit: the call is hot.
pub fn overwritten(b: u8) -> Result<u8, String> {
    let mut value = Err(describe(b));
    if b.is_ascii_digit() {
        value = Ok(b - b'0');
    }
    match value {
        Ok(value) => Ok(value),
        Err(err) => Err(located(err)),
    }
}

fn recover(value: &mut Result<u8, String>) {
    *value = Ok(0);
}

/// `recover` may change `value` through its pointer: the call is hot.
pub fn recovered(b: u8) -> Result<u8, String> {
    let mut value = if b.is_ascii_digit() {
        Ok(b - b'0')
    } else {
        Err(describe(b))
    };
    recover(&mut value);
    match value {
        Ok(value) => Ok(value),
        Err(err) => Err(located(err)),
    }
}

/// A pointer writes `Ok` into the value that the function returns: the call is hot.
pub fn replaced(b: u8) -> Result<u8, String> {
    let mut value = Err(describe(b));
    let slot = &mut value;
    *slot = Ok(b);
    value
}
