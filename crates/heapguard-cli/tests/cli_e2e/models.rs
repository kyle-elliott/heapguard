//! The effects that the models of the standard library report: each effect of the code that a
//! model stands for, as a walk of that code would see it.

use super::output::{check_package, functions};

/// The flags of `field` (`may`, the heap effects that a function may have, or `ext`, its extended
/// effects) of the function `name` of `report`.
fn flags(report: &serde_json::Value, name: &str, field: &str) -> Vec<String> {
    let entry = functions(report)
        .iter()
        .find(|f| f["key"] == name)
        .unwrap_or_else(|| panic!("no `{name}` in {report}"));
    let value = match field {
        "may" => &entry["effects"]["may"],
        _ => &entry["extended_effects"],
    };
    value
        .as_str()
        .unwrap_or_default()
        .split(" | ")
        .filter(|flag| !flag.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Asserts that each function of `expected` has (`true`) or lacks the flag of its field in
/// `report`.
fn assert_flags(report: &serde_json::Value, expected: &[(&str, &str, &str, bool)]) {
    for &(name, field, flag, has) in expected {
        assert_eq!(
            flags(report, name, field).iter().any(|f| f == flag),
            has,
            "`{name}` has {flag}: {has}: {report}"
        );
    }
}

/// A model reports every effect of the code that it stands for: `format!` grows its string
/// like the same code written by hand, a growth panics on capacity overflow unless it returns
/// the error (`try_reserve`), `Vec::remove` checks its index, `HashMap::new` reads the random
/// keys of the system, and `HashMap::insert` frees the old table when it grows.
#[test]
fn cli_models_report_every_effect_of_their_code() {
    let (report, _) = check_package(
        "modelflags",
        r#"use std::collections::HashMap;

pub fn dll(name: &str) -> String {
    format!("{name}.dll")
}

pub fn grow_twice(name: &str) -> String {
    let mut s = String::new();
    s.push_str(name);
    s.push_str(".dll");
    s
}

pub fn literal() -> String {
    format!("literal")
}

pub fn push(v: &mut Vec<u8>) {
    v.push(1);
}

pub fn try_reserve(s: &mut String) -> bool {
    s.try_reserve(8).is_ok()
}

pub fn remove(v: &mut Vec<u8>) -> u8 {
    v.remove(0)
}

pub fn new_map() -> HashMap<u32, u32> {
    HashMap::new()
}

pub fn insert(m: &mut HashMap<u32, u32>) {
    m.insert(1, 2);
}
"#,
        &[],
    );
    assert_eq!(
        flags(&report, "dll", "may"),
        flags(&report, "grow_twice", "may"),
        "`format!` reallocates like the same code by hand: {report}"
    );
    assert_flags(
        &report,
        &[
            ("dll", "may", "REALLOCATE", true),
            ("literal", "may", "ALLOCATE", true),
            ("literal", "may", "REALLOCATE", false),
            ("push", "ext", "PANIC", true),
            ("dll", "ext", "PANIC", true),
            ("try_reserve", "ext", "PANIC", false),
            ("remove", "ext", "PANIC", true),
            ("new_map", "ext", "IO", true),
            ("new_map", "ext", "PANIC", true),
            ("insert", "may", "DEALLOCATE", true),
        ],
    );
}

/// The runtime checks of the compiler panic when they fail: a bounds check, an overflow under the
/// `dev` profile, which checks overflow (also in the arithmetic of the standard library that a
/// generic function instantiates), a division by zero. A check whose condition folds cannot fail
/// (`a / 2`, `a[2]` of a `[u8; 4]`), and wrapping arithmetic checks nothing. The resume checks of
/// an `async` body, which only a broken executor triggers, do not count; its bounds check does.
#[test]
fn cli_runtime_checks_panic_when_they_may_fail() {
    let (report, _) = check_package(
        "runtimechecks",
        r"pub fn index(v: &[u8], i: usize) -> u8 {
    v[i]
}

pub fn add(a: u32, b: u32) -> u32 {
    a + b
}

pub fn divide(a: u32, b: u32) -> u32 {
    a / b
}

pub fn halve(a: u32) -> u32 {
    a / 2
}

pub fn third(a: [u8; 4]) -> u8 {
    a[2]
}

pub fn wrapping(a: u32, b: u32) -> u32 {
    a.wrapping_add(b)
}

fn sum<T: std::ops::Add<Output = T>>(a: T, b: T) -> T {
    a + b
}

pub fn generic_add(a: u32, b: u32) -> u32 {
    sum(a, b)
}

pub fn swap(v: &mut [u8], a: usize, b: usize) {
    v.swap(a, b);
}

pub async fn one() -> u32 {
    1
}

pub async fn async_index(v: &[u8], i: usize) -> u8 {
    v[i]
}
",
        &[],
    );
    assert_flags(
        &report,
        &[
            ("index", "ext", "PANIC", true),
            ("add", "ext", "PANIC", true),
            ("divide", "ext", "PANIC", true),
            ("halve", "ext", "PANIC", false),
            ("third", "ext", "PANIC", false),
            ("wrapping", "ext", "PANIC", false),
            ("generic_add", "ext", "PANIC", true),
            ("swap", "ext", "PANIC", true),
            ("one", "ext", "PANIC", false),
            ("one::{closure#0}", "ext", "PANIC", false),
            ("async_index", "ext", "PANIC", true),
            ("async_index::{closure#0}", "ext", "PANIC", true),
        ],
    );
}

/// The pure functions of `core` panic on the arguments that they check (`chunks(0)`, a borrowed
/// `RefCell`), and the call decides the panics that its arguments tell: an atomic ordering that
/// is not a constant one that the operation takes, the index of a slice by a range but not by
/// `..`. The default hasher of a `HashMap` reads the random keys of the system, not one that the
/// caller passes; `env::var` takes the lock of the environment.
#[test]
fn cli_calls_report_the_panics_and_locks_of_their_arguments() {
    let (report, _) = check_package(
        "corepanics",
        r#"use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::RandomState;
use std::sync::atomic::{AtomicUsize, Ordering};

pub fn chunks(v: &[u8], n: usize) -> usize {
    v.chunks(n).count()
}

pub fn borrow(c: &RefCell<u32>) {
    *c.borrow_mut() += 1;
}

pub fn load_acquire(a: &AtomicUsize) -> usize {
    a.load(Ordering::Acquire)
}

pub fn load_any(a: &AtomicUsize, order: Ordering) -> usize {
    a.load(order)
}

pub fn slice(v: &[u8], a: usize, b: usize) -> &[u8] {
    &v[a..b]
}

pub fn whole(v: &[u8]) -> &[u8] {
    &v[..]
}

pub fn vec_range(v: &Vec<u8>, a: usize) -> &[u8] {
    &v[a..]
}

pub fn vec_element(v: &Vec<u8>, i: usize) -> u8 {
    v[i]
}

pub fn string_range(s: &String, b: usize) -> &str {
    &s[..b]
}

pub fn default_map() -> HashMap<u32, u32> {
    HashMap::default()
}

pub fn given_hasher(s: RandomState) -> HashMap<u32, u32> {
    HashMap::with_hasher(s)
}

pub fn var() -> bool {
    std::env::var("HOME").is_ok()
}
"#,
        &[],
    );
    assert_flags(
        &report,
        &[
            ("chunks", "ext", "PANIC", true),
            ("borrow", "ext", "PANIC", true),
            ("load_acquire", "ext", "PANIC", false),
            ("load_any", "ext", "PANIC", true),
            ("slice", "ext", "PANIC", true),
            ("whole", "ext", "PANIC", false),
            ("vec_range", "ext", "PANIC", true),
            ("vec_element", "ext", "PANIC", true),
            ("string_range", "ext", "PANIC", true),
            ("default_map", "ext", "IO", true),
            ("given_hasher", "ext", "IO", false),
            ("var", "ext", "LOCK", true),
        ],
    );
}

/// Polymorphic `Clone` shims of function items and pointers are pure copies, and the modeled
/// `Cow<str>` `AddAssign`, `Condvar`/`Command`/`NulError` formatting, and `thread::park` calls
/// stay complete with their real effects.
#[test]
fn cli_polymorphic_fn_clone_and_stdlib_models() {
    let (report, _) = check_package(
        "stdlib_easy_wins",
        r#"use std::borrow::Cow;
use std::ffi::NulError;
use std::fmt::{self, Write};
use std::process::Command;
use std::sync::Condvar;

struct Sink;
impl Write for Sink {
    fn write_str(&mut self, _: &str) -> fmt::Result {
        Ok(())
    }
}

fn clone_any<F: Clone>(f: F) -> F {
    f.clone()
}

pub fn clone_generic_fn_item<T>() -> usize {
    let f = clone_any(std::mem::size_of::<T>);
    f()
}

pub fn cow_add_str(c: &mut Cow<'static, str>, s: &'static str) {
    *c += s;
}

pub fn cow_add_cow(c: &mut Cow<'static, str>, other: Cow<'static, str>) {
    *c += other;
}

pub fn fmt_condvar(c: &Condvar) -> fmt::Result {
    write!(Sink, "{c:?}")
}

pub fn fmt_command(c: &Command) -> fmt::Result {
    write!(Sink, "{c:?}")
}

pub fn fmt_nul_error(e: &NulError) -> fmt::Result {
    write!(Sink, "{e}")
}

pub fn park_thread() {
    std::thread::park();
}
"#,
        &[],
    );
    let funcs = functions(&report);
    let find = |key: &str| {
        funcs
            .iter()
            .find(|f| f["key"] == key)
            .unwrap_or_else(|| panic!("missing function `{key}`"))
    };
    for key in [
        "clone_generic_fn_item::<T>",
        "fmt_condvar",
        "fmt_command",
        "fmt_nul_error",
        "park_thread",
    ] {
        let f = find(key);
        assert_eq!(
            f["allocation_free"], true,
            "{key} should be alloc-free: {f}"
        );
        assert_eq!(
            f["effects"]["incomplete"], false,
            "{key} should be complete: {f}"
        );
    }
    assert_flags(
        &report,
        &[
            ("cow_add_str", "may", "ALLOCATE", true),
            ("cow_add_str", "may", "REALLOCATE", true),
            ("cow_add_str", "may", "DEALLOCATE", false),
            ("cow_add_cow", "may", "ALLOCATE", true),
            ("cow_add_cow", "may", "DEALLOCATE", true),
            ("park_thread", "ext", "BLOCKING", true),
        ],
    );
    for key in ["cow_add_str", "cow_add_cow"] {
        let f = find(key);
        assert_eq!(
            f["effects"]["incomplete"], false,
            "{key} should be complete: {f}"
        );
    }
}
