// rustc-env:DYLINT_TOML=heapguard_lint = { max_specializations = 32 }
//! Precision of non-`Vec` `Iterator::collect`, zero-alloc buffer moves, empty string literals,
//! `Vec::resize` within capacity, and cold `Err` returns via temporary locals with drop glue.
#![crate_type = "lib"]

/// `collect::<()>()` drains a pure iterator without allocating.
pub fn collect_unit_pure(xs: &[u32]) {
    xs.iter().map(|_| ()).collect::<()>();
}

/// `collect::<Result<(), u8>>()` on a pure iterator does not allocate.
pub fn collect_result_unit_pure(xs: &[Result<(), u8>]) -> Result<(), u8> {
    xs.iter().copied().collect()
}

/// `collect::<()>()` still catches allocations inside the iterator.
pub fn collect_unit_allocating(xs: &[u64]) {
    xs.iter()
        .map(|&x| {
            let _ = Box::new(x);
        })
        .collect::<()>();
}

/// `Box<[T]>::into_vec` transfers ownership of the existing buffer without allocating.
pub fn box_slice_into_vec(b: Box<[u64]>) -> Vec<u64> {
    b.into_vec()
}

/// `String::from(Box<str>)` transfers ownership of the existing buffer without allocating.
pub fn string_from_box_str(b: Box<str>) -> String {
    String::from(b)
}

/// Empty string literal conversions do not allocate.
pub fn empty_string_conversions() -> (String, String, String) {
    (String::from(""), "".to_owned(), "".to_string())
}

/// `v.resize(8, 0u8)` fits within capacity 16 and copies `u8` without allocating.
pub fn preallocated_resize_u8() -> Vec<u8> {
    let mut v = Vec::with_capacity(16);
    v.resize(8, 0u8);
    v
}

/// Returning an `Err` stored in a temporary local across drop glue stays on the cold path.
pub fn err_through_temp_with_drop(b: u8) -> Result<u8, String> {
    let _guard = String::new();
    if b.is_ascii_digit() {
        Ok(b - b'0')
    } else {
        let err = Err(format!("bad: {b}"));
        return err;
    }
}

/// One module for each key type, so that each `HashMap` lookup compares its keys in a closure
/// of its own, which hashbrown's `RawTableInner::find_inner` calls through
/// `&mut dyn FnMut(usize) -> bool`. The crate has more of these closures than the 1-CFA
/// specializations of one function (`max_specializations = 32` above), and each lookup stays
/// allocation-free.
macro_rules! key_lookups {
    ($($key:ident)*) => {
        $(
            pub mod $key {
                use std::collections::HashMap;

                #[derive(Hash, PartialEq, Eq)]
                pub struct Key(pub u64);

                pub fn get(map: &HashMap<Key, u64>, key: u64) -> Option<u64> {
                    map.get(&Key(key)).copied()
                }

                pub fn contains_key(map: &HashMap<Key, u64>, key: u64) -> bool {
                    map.contains_key(&Key(key))
                }
            }
        )*
    };
}

key_lookups!(
    k00 k01 k02 k03 k04 k05 k06 k07 k08 k09 k10 k11 k12 k13 k14 k15 k16 k17 k18 k19
    k20 k21 k22 k23 k24 k25 k26 k27 k28 k29 k30 k31 k32 k33 k34 k35 k36 k37 k38 k39
);

/// A key whose comparison allocates.
#[derive(Hash, Eq)]
pub struct BoxedKey(pub u64);

impl PartialEq for BoxedKey {
    fn eq(&self, other: &Self) -> bool {
        Box::new(self.0) == Box::new(other.0)
    }
}

/// A lookup reports the allocation of the key comparison that hashbrown calls back.
pub fn get_boxed_key(map: &std::collections::HashMap<BoxedKey, u64>, key: u64) -> Option<u64> {
    map.get(&BoxedKey(key)).copied()
}

/// `CString::into_bytes` hands out the buffer of the string without its nul byte: the
/// re-export path that a `std` crate prints names the same function as the one of `alloc`.
pub fn cstring_into_bytes(c: std::ffi::CString) -> Vec<u8> {
    c.into_bytes()
}

/// A writer that only counts the bytes written to it.
pub struct ByteCounter(pub usize);

impl std::fmt::Write for ByteCounter {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0 += s.len();
        Ok(())
    }
}

/// A value whose `Display` allocates.
pub struct BoxedDisplay;

impl std::fmt::Display for BoxedDisplay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if *Box::new(1u8) == 1 { "1" } else { "0" })
    }
}

/// `write!` runs the allocating `Display` of its argument, which `fmt::write` calls through the
/// function pointer that `format_args!` stores; the writer never allocates.
pub fn format_into_counter(counter: &mut ByteCounter) -> std::fmt::Result {
    use std::fmt::Write;
    write!(counter, "{}", BoxedDisplay)
}
