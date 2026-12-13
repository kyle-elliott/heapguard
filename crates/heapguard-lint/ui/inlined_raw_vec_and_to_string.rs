//! Soundness of the growth that optimized MIR inlines down to `RawVecInner<A>`, whose one type
//! argument is the allocator rather than the element (`Vec::split_off`, `Vec::from(Bytes)` of a
//! dependency at `opt-level = 3`), and of `<str as ToString>::to_string`, an instance of the
//! blanket `impl<T: Display> ToString for T`.
#![crate_type = "lib"]

/// `Vec::split_off` allocates the tail with `Vec::with_capacity_in`, which the optimized MIR of
/// the standard library inlines down to `RawVecInner::<Global>::with_capacity_in`.
pub fn split_off_allocates(v: &mut Vec<u64>) -> Vec<u64> {
    v.split_off(1)
}

/// `str::to_string` copies the string.
pub fn str_to_string_allocates(s: &str) -> String {
    s.to_string()
}
