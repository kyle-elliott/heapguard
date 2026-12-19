//! The writes of I/O types that take methods from their trait (`write_all` of `File`, `write_fmt`
//! of the lock of standard error), which the models of 0.1.4 named but never matched, and the
//! writes to standard error, which is unbuffered. Writing all of a buffer to a file or reading one
//! exactly makes the system calls until done, without the heap; so does each write to standard
//! error, also a `writeln!`, whose formatted values keep their own effects, and writing through a
//! `BufWriter` over a file.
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

/// Proven allocation-free: the lock takes `write_fmt` from the trait, which writes the number
/// through the lock's `write_all`.
pub fn write_line_to_stderr_lock(lock: &mut std::io::StderrLock<'_>, x: u32) {
    let _ = writeln!(lock, "x = {x}");
}

/// Proven allocation-free: `Stderr` and `&Stderr` write to the unbuffered stream.
pub fn write_to_stderr(bytes: &[u8], x: u32) -> bool {
    let mut stderr = std::io::stderr();
    let written = stderr.write_all(bytes).is_ok() && writeln!(stderr, "x = {x}").is_ok();
    let mut shared = &stderr;
    written && shared.write(bytes).is_ok() && shared.flush().is_ok()
}

/// A value whose `Display` allocates.
pub struct BoxedDisplay;

impl std::fmt::Display for BoxedDisplay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if *Box::new(1u8) == 1 { "1" } else { "0" })
    }
}

/// Allocates through the `Display` of the value that it formats, not through the lock.
pub fn write_boxed_to_stderr_lock(lock: &mut std::io::StderrLock<'_>) {
    let _ = writeln!(lock, "{}", BoxedDisplay);
}

/// Proven allocation-free and complete: `BufWriter` copies into its buffer or flushes it to the
/// file, through the guard that `flush_buf` defines in its body. `std` re-exports `BufWriter`
/// from the crate that defines it.
pub fn write_buffered(writer: &mut std::io::BufWriter<std::fs::File>, bytes: &[u8]) -> bool {
    writer.write_all(bytes).is_ok()
}
