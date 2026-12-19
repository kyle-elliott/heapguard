//! Soundness of formatting: `to_string` of a `Display` type and `fmt::write` have the effects of
//! the writer of their formatter, a `format_args!` argument runs the formatting trait
//! implementation of its type, and one that only writes to its `Formatter` stays allocation-free.
#![crate_type = "lib"]
#![feature(formatting_options)]

use std::fmt;

/// Writes a number to its formatter: the owner of the writer pays for the growth.
pub struct Rec(pub u32);

impl fmt::Display for Rec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "rec {}", self.0)
    }
}

/// `to_string` formats into the `String` that it returns.
pub fn rec_to_string(r: u32) -> String {
    Rec(r).to_string()
}

/// `io::Error::to_string` formats into the `String` that it returns.
pub fn io_error_to_string(e: &std::io::Error) -> String {
    e.to_string()
}

/// A formatter that a body builds over a `String` grows it.
pub fn formatter_over_string(out: &mut String) -> fmt::Result {
    let mut f = fmt::Formatter::new(out, fmt::FormattingOptions::new());
    fmt::Display::fmt(&Rec(1), &mut f)
}

/// A `Display` that allocates.
pub struct Boxed;

impl fmt::Display for Boxed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if *Box::new(1u8) == 1 { "1" } else { "0" })
    }
}

/// `write!` runs the `Display` of its argument.
pub struct Outer;

impl fmt::Display for Outer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "outer {}", Boxed)
    }
}

/// The `Display` of a trait object may run any implementation.
pub fn format_dyn(f: &mut fmt::Formatter<'_>, value: &dyn fmt::Display) -> fmt::Result {
    write!(f, "{value}")
}

/// A `Debug` that allocates.
pub struct BoxedDebug;

impl fmt::Debug for BoxedDebug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if *Box::new(1u8) == 1 { "1" } else { "0" })
    }
}

/// A derived `Debug` runs the `Debug` of each field.
#[derive(Debug)]
pub struct Fields {
    pub id: u32,
    pub payload: BoxedDebug,
}

/// A derived `Debug` of numbers and flags writes them to the formatter.
#[derive(Debug)]
pub struct Plain {
    pub id: u32,
    pub flag: bool,
}

/// `<Fields as Debug>::fmt` runs `<BoxedDebug as Debug>::fmt`.
pub fn debug_fields(f: &mut fmt::Formatter<'_>, value: &Fields) -> fmt::Result {
    fmt::Debug::fmt(value, f)
}

/// `<Plain as Debug>::fmt` only writes to the formatter.
pub fn debug_plain(f: &mut fmt::Formatter<'_>, value: &Plain) -> fmt::Result {
    fmt::Debug::fmt(value, f)
}

/// The `Debug` of a slice runs the `Debug` of each element.
pub fn debug_entries(f: &mut fmt::Formatter<'_>, values: &[BoxedDebug]) -> fmt::Result {
    fmt::Debug::fmt(values, f)
}

/// `io::Error` formats a custom error through `dyn Error` and an OS error through `std`.
pub fn display_io_error(f: &mut fmt::Formatter<'_>, e: &std::io::Error) -> fmt::Result {
    fmt::Display::fmt(e, f)
}

/// The `Debug` of `PathBuf`, which the standard library ships without MIR, only writes to the
/// formatter.
pub struct SetFile {
    pub path: std::path::PathBuf,
}

impl fmt::Debug for SetFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetFile").field("path", &self.path).finish()
    }
}

/// Counts the bytes written to it: no heap.
pub struct Counter(pub usize);

impl fmt::Write for Counter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0 += s.len();
        Ok(())
    }
}

/// `write!` calls `fmt::write`, which writes into the writer: counting the bytes of a padded
/// number uses no heap.
pub fn count_into_counter(x: u32) -> usize {
    use fmt::Write as _;
    let mut counter = Counter(0);
    let _ = write!(counter, "x = {x:>8}");
    counter.0
}

/// Collects the bytes written to it into a `Vec`.
pub struct Collect(pub Vec<u8>);

impl fmt::Write for Collect {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

/// `fmt::write` grows the `Vec` of the writer.
pub fn format_into_collect(out: &mut Collect, x: u32) -> fmt::Result {
    fmt::write(out, format_args!("x = {x}"))
}

/// `fmt::write` into a trait object may run any writer.
pub fn format_into_dyn(out: &mut dyn fmt::Write, x: u32) -> fmt::Result {
    fmt::write(out, format_args!("x = {x}"))
}

/// `fmt::write` into a writer of a type parameter runs the writer of each instance.
pub fn format_into_param<W: fmt::Write>(out: &mut W, x: u32) -> fmt::Result {
    fmt::write(out, format_args!("x = {x}"))
}

/// `write!` into a `File` writes through its `io::Write::write_all`, a system call.
pub fn print_to_file(file: &mut std::fs::File, x: u32) -> std::io::Result<()> {
    use std::io::Write as _;
    write!(file, "x = {x}")
}

/// The `Debug` of `ManuallyDrop`, a type of a leaf module of `core`, runs the `Debug` of its value.
pub fn debug_manually_drop(
    f: &mut fmt::Formatter<'_>,
    value: &std::mem::ManuallyDrop<BoxedDebug>,
) -> fmt::Result {
    fmt::Debug::fmt(value, f)
}
