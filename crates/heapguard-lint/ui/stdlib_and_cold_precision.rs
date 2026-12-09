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
