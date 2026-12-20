//! The generic functions under their own declaration that an indirect call reaches: the methods of
//! the generic impls that a closed trait has, which the walk enters under the typing environment
//! of the impl, whatever values the caller passes.

use super::cli_bin;
use std::fs;
use std::path::Path;
use std::process::Command;

/// The functions of the report of the first crate of the workspace or package at `manifest`,
/// in `mode`.
fn report(manifest: &Path, mode: &str) -> Vec<serde_json::Value> {
    let out = Command::new(cli_bin())
        .args(["check", "--mode", mode, "--workspace", "--format", "json"])
        .arg("--manifest-path")
        .arg(manifest)
        .output()
        .expect("run cargo-heapguard check");
    assert!(
        out.status.success(),
        "`check --mode {mode}` runs:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    report["crates"][0]["functions"].as_array().unwrap().clone()
}

/// The function `key` of `functions`.
fn function<'a>(functions: &'a [serde_json::Value], key: &str) -> &'a serde_json::Value {
    functions
        .iter()
        .find(|f| f["key"] == key)
        .unwrap_or_else(|| panic!("no `{key}` in {functions:?}"))
}

/// A dependency's generic function calls a method of a sealed trait on a value of its type
/// parameter (`value.write_endian(..)` in `bitstream-io`'s `write_checked`): the trait is closed,
/// and its impl has a constant parameter of its own (`impl<const BITS: u32, U> for Fixed<BITS, U>`).
/// The walk that makes the summary of the generic function enters that impl under the impl's
/// environment, not under the caller's, which knows no `BITS`: the compiler aborted there.
#[test]
fn cli_cached_mode_walks_a_const_generic_impl_of_a_sealed_trait() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let package = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n")
    };
    for (dir, manifest, lib) in [
        (
            "ws/a",
            package("a") + "[dependencies]\nbits = { path = \"../../bits\" }\n",
            r"pub fn write_three(w: &mut bits::Writer) -> usize {
    w.write(bits::Fixed::<3, u8> { value: 1, count: bits::Width })
}
",
        ),
        (
            "bits",
            package("bits"),
            r"use std::io::Write;
mod private {
    pub trait Checkable {
        fn write_endian<W: std::io::Write>(self, w: &mut W) -> usize;
    }
}
pub struct Count<const BITS: u32>(pub u32);
pub struct Width<const BITS: u32>;
impl<const BITS: u32> From<Width<BITS>> for Count<BITS> {
    fn from(_: Width<BITS>) -> Self { Count(BITS) }
}
pub struct Fixed<const BITS: u32, U> { pub value: U, pub count: Width<BITS> }
pub trait Checkable: private::Checkable {}
impl<const BITS: u32, U: Into<u8>> Checkable for Fixed<BITS, U> {}
impl<const BITS: u32, U: Into<u8>> private::Checkable for Fixed<BITS, U> {
    fn write_endian<W: Write>(self, w: &mut W) -> usize {
        let count: Count<BITS> = self.count.into();
        w.write(&[self.value.into(), count.0 as u8]).unwrap_or(0)
    }
}
pub struct Writer { pub out: Vec<u8> }
impl Writer {
    pub fn write<C: Checkable>(&mut self, value: C) -> usize { value.write_endian(&mut self.out) }
}
",
        ),
    ] {
        fs::create_dir_all(root.join(dir).join("src")).unwrap();
        fs::write(root.join(dir).join("Cargo.toml"), manifest).unwrap();
        fs::write(root.join(dir).join("src/lib.rs"), lib).unwrap();
    }
    let ws = root.join("ws");
    fs::write(ws.join("Cargo.toml"), "[workspace]\nmembers = [\"a\"]\n").unwrap();
    for mode in ["cached", "deep"] {
        let functions = report(&ws.join("Cargo.toml"), mode);
        let write_three = function(&functions, "write_three");
        assert!(
            write_three["allocation_free"] == false,
            "{mode}: `write_three` grows the `Vec`: {write_three}"
        );
    }
}

/// A generic function makes a `dyn` call of a closed trait whose impl is generic
/// (`erased-serde`'s `visit_newtype_struct::<D>` calls `erased_visit_newtype_struct` of the
/// `erase::Visitor<T>` impl), passing a value of its own type parameter (`&mut EraseSource<D>`
/// as `&mut dyn Source`): the walk enters the impl under the impl's environment, so the
/// allocation that the impl makes through the function item that it passes on
/// (`unsafe_map(Out::new)`) stays an effect of the caller.
#[test]
fn cli_a_dyn_call_keeps_the_effects_of_a_generic_impl() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"er\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        r"pub struct Out(*mut (), unsafe fn(*mut ()));
impl Out {
    unsafe fn new<T>(t: T) -> Self {
        unsafe fn ptr_drop<T>(ptr: *mut ()) { drop(unsafe { Box::from_raw(ptr as *mut T) }) }
        Out(Box::into_raw(Box::new(t)) as *mut (), ptr_drop::<T>)
    }
}
trait ResultExt<T, E> { unsafe fn unsafe_map<U>(self, op: unsafe fn(T) -> U) -> Result<U, E>; }
impl<T, E> ResultExt<T, E> for Result<T, E> {
    unsafe fn unsafe_map<U>(self, op: unsafe fn(T) -> U) -> Result<U, E> {
        match self { Ok(t) => Ok(unsafe { op(t) }), Err(e) => Err(e) }
    }
}
pub trait Visitor { type Value; fn visit(self, v: u32) -> Result<Self::Value, ()>; }
pub trait Source { fn get(&mut self) -> u32; }
trait ErasedVisitor { fn erased_visit(&mut self, d: &mut dyn Source) -> Result<Out, ()>; }
struct Erase<T>(Option<T>);
impl<T: Visitor> ErasedVisitor for Erase<T> {
    fn erased_visit(&mut self, d: &mut dyn Source) -> Result<Out, ()> {
        let v = self.0.take().ok_or(())?;
        unsafe { v.visit(d.get()).unsafe_map(Out::new) }
    }
}
struct EraseSource<D>(D);
impl<D: Iterator<Item = u32>> Source for EraseSource<D> {
    fn get(&mut self) -> u32 { self.0.next().unwrap_or(0) }
}
#[allow(private_interfaces)]
pub fn visit_with<D: Iterator<Item = u32>>(v: &mut dyn ErasedVisitor, d: D) -> Result<Out, ()> {
    let mut s = EraseSource(d);
    v.erased_visit(&mut s)
}
",
    )
    .unwrap();
    for mode in ["deep", "cached"] {
        let functions = report(&root.join("Cargo.toml"), mode);
        let visit_with = function(&functions, "visit_with::<D>");
        assert!(
            visit_with["effects"]["may"]
                .as_str()
                .is_some_and(|may| may.contains("ALLOCATE")),
            "{mode}: `visit_with` allocates through `Out::new`: {visit_with}"
        );
    }
}
