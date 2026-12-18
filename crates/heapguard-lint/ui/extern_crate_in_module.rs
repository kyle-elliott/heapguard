//! kyle-elliott/heapguard#6: a crate that declares `extern crate alloc;` in a module (`block`) names the
//! items of the standard library by their crate, not through that module.
#![no_std]
#![crate_type = "lib"]

pub mod block {
    extern crate alloc;

    use alloc::string::String;
    use alloc::vec::Vec;

    /// `Vec::push` of a vector of strings: both types print as `alloc::..`.
    pub fn push(names: &mut Vec<String>, name: String) {
        names.push(name);
    }
}
