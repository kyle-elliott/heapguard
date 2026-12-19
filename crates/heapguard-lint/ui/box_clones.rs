//! The clone of a box allocates a copy of its value, whatever the value: a sized value by the
//! model of `Box`, a string or a path by the body of its clone.
#![crate_type = "lib"]

use std::path::Path;

/// Allocates a copy of the number.
pub fn clone_box_u64(b: &Box<u64>) -> Box<u64> {
    b.clone()
}

/// Allocates a copy of the string.
pub fn clone_box_str(b: &Box<str>) -> Box<str> {
    b.clone()
}

/// Allocates a copy of the path.
pub fn clone_box_path(b: &Box<Path>) -> Box<Path> {
    b.clone()
}
