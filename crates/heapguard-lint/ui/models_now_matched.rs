//! The methods that an I/O type takes from its trait (`write_all` of `File`, `write_fmt` of the
//! lock of standard error), which the models of 0.1.4 named but never matched. Writing all of a
//! buffer to a file or reading one exactly makes the system calls until done, without the heap.
//! `write_fmt` into the lock has no model: the walk reads the body of the trait, which writes
//! through the `write_all` of the lock.
#![crate_type = "lib"]

use std::io::{Read, Write};

/// Proven allocation-free: `write_all` calls `write` until the buffer is written.
pub fn write_all_to_file(file: &mut std::fs::File, bytes: &[u8]) -> bool {
    file.write_all(bytes).is_ok()
}

/// Proven allocation-free: `read_exact` calls `read` until the buffer is full.
pub fn read_exact_from_file(file: &mut std::fs::File, bytes: &mut [u8]) -> bool {
    file.read_exact(bytes).is_ok()
}

/// `write_fmt` formats the number and writes through the lock.
pub fn write_line_to_stderr(lock: &mut std::io::StderrLock<'_>, x: u32) {
    let _ = writeln!(lock, "x = {x}");
}
