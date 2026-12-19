//! The output of runs: the terminal output of runs that take several `cargo check` passes, where
//! each crate prints its final diagnostics once, the ones of the report; the source locations that
//! the report gives, and the names of the items of the standard library, by their crate, and the
//! I/O effects of its modules; the entries of the report, one for each function and instance, and
//! the failures that the gates print for them; its diagnostics, one for each function at a span.

use super::cli_bin;
use std::fs;
use std::path::Path;
use std::process::Command;

/// The rustc warnings of a terminal run, sorted: the headline and the `file:line:col` of each.
fn terminal_warnings(stderr: &str) -> Vec<(String, String)> {
    let mut lines = stderr.lines().peekable();
    let mut warnings = Vec::new();
    while let Some(line) = lines.next() {
        if let Some(headline) = line.strip_prefix("warning: ")
            && let Some(location) = lines
                .peek()
                .and_then(|next| next.trim_start().strip_prefix("--> "))
        {
            warnings.push((headline.to_owned(), location.to_owned()));
        }
    }
    warnings.sort();
    warnings
}

/// The diagnostics of a JSON report that the terminal shows, sorted as [`terminal_warnings`]:
/// all but the deallocations (`heap_deallocation` is allowed by default).
fn shown_report_diagnostics(report: &serde_json::Value) -> Vec<(String, String)> {
    let mut diagnostics: Vec<(String, String)> = report["crates"]
        .as_array()
        .expect("crates")
        .iter()
        .flat_map(|c| c["diagnostics"].as_array().expect("diagnostics"))
        .filter(|d| d["category"] != "heap_deallocation")
        .map(|d| {
            let span = &d["span"];
            (
                d["headline"].as_str().expect("headline").to_owned(),
                format!(
                    "{}:{}:{}",
                    span["file"].as_str().expect("file"),
                    span["line"],
                    span["col"]
                ),
            )
        })
        .collect();
    diagnostics.sort();
    diagnostics
}

/// kyle-elliott/heapguard#39: the `byte_start..byte_end` of a diagnostic in the JSON report is the
/// expression in its file as it is on disk: in a module file, which the compiler loads after the
/// crate root, and after a byte order mark and `\r\n` line ends, which the compiler drops.
#[test]
fn cli_report_span_bytes_are_offsets_in_the_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"offsets\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "//! The crate root, whose text comes before `m.rs` in the compiler's source map.\n\n\
         pub mod m;\n",
    )
    .unwrap();
    let module = "\u{feff}pub fn in_module() -> Vec<u8> {\r\n    vec![1, 2, 3]\r\n}\r\n";
    fs::write(root.join("src/m.rs"), module).unwrap();
    let report_path = root.join("report.json");
    let out = Command::new(cli_bin())
        .arg("check")
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .args(["--format", "json", "-o"])
        .arg(&report_path)
        .output()
        .expect("run cargo-heapguard check");
    assert!(
        out.status.success(),
        "check failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let report: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&report_path).expect("read the report"))
            .expect("parse the report");
    let spans: Vec<&serde_json::Value> = report["crates"]
        .as_array()
        .expect("crates")
        .iter()
        .flat_map(|c| c["diagnostics"].as_array().expect("diagnostics"))
        .map(|d| &d["span"])
        .filter(|span| span["file"].as_str().expect("file").replace('\\', "/") == "src/m.rs")
        .collect();
    assert!(!spans.is_empty(), "a diagnostic in `src/m.rs`: {report}");
    for span in spans {
        let offset = |field: &str| {
            usize::try_from(span[field].as_u64().expect(field)).expect("an offset in memory")
        };
        assert_eq!(
            module.get(offset("byte_start")..offset("byte_end")),
            Some("vec![1, 2, 3]"),
            "the bytes of {span} in `src/m.rs`"
        );
    }
}

/// Writes a workspace of four members into `root`: `traits` with its workspace traits and a `dyn`
/// call, `impls` with their impls (one of which makes a `dyn` call itself), `user` that calls
/// `traits` without a `dyn` call of its own, and the independent `plain`.
fn write_workspace(root: &Path) {
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"traits\", \"impls\", \"user\", \"plain\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    for (name, dep, body) in [
        (
            "traits",
            "",
            r"pub trait Leaf {
    fn make(&self) -> u64;
}

pub trait Codec {
    fn encode(&self) -> u64;
}

pub fn run(codec: &dyn Codec) -> u64 {
    codec.encode()
}
",
        ),
        (
            "impls",
            "traits",
            r"pub struct BoxLeaf;

impl traits::Leaf for BoxLeaf {
    fn make(&self) -> u64 {
        let boxed = Box::new(7u64);
        *boxed
    }
}

pub struct Chain<'a> {
    pub leaf: &'a dyn traits::Leaf,
}

impl traits::Codec for Chain<'_> {
    fn encode(&self) -> u64 {
        self.leaf.make()
    }
}
",
        ),
        (
            "user",
            "traits",
            r"pub fn call_run(codec: &dyn traits::Codec) -> u64 {
    traits::run(codec)
}
",
        ),
        (
            "plain",
            "",
            r"pub fn boxed(x: u64) -> Box<u64> {
    Box::new(x)
}
",
        ),
    ] {
        fs::create_dir_all(root.join(name).join("src")).unwrap();
        let deps = if dep.is_empty() {
            String::new()
        } else {
            format!("\n[dependencies]\n{dep} = {{ path = \"../{dep}\" }}\n")
        };
        fs::write(
            root.join(name).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{deps}"
            ),
        )
        .unwrap();
        fs::write(root.join(name).join("src/lib.rs"), body).unwrap();
    }
}

/// The library of `std_paths`: functions that reach the allocator through the standard library,
/// in a crate whose dependency `reexport` re-exports `alloc`.
const STD_PATHS_LIB: &str = r"pub use reexport;

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

/// # Safety
///
/// `layout` has a non-zero size.
pub unsafe fn raw(layout: std::alloc::Layout) -> *mut u8 {
    unsafe { std::alloc::alloc(layout) }
}

pub fn zeroed(n: usize) -> Vec<u8> {
    vec![0u8; n]
}

pub fn arc_slice(v: Vec<u32>) -> Arc<[u32]> {
    v.into()
}

pub fn rc_slice(v: Vec<u32>) -> Rc<[u32]> {
    v.into()
}

pub fn insert(m: &mut BTreeMap<u32, u32>) {
    *m.entry(1).or_default() += 1;
}
";

/// kyle-elliott/heapguard#35: `std::alloc::alloc` and `vec![0; n]` are complete: the walk stops at
/// the allocator entry points that `std` prints, and the marker that `alloc` calls before an
/// allocation uses no heap. kyle-elliott/heapguard#41: so are `Arc<[T]>` and `Rc<[T]>` from a
/// `Vec<T>`, whose layout helpers use no heap. kyle-elliott/heapguard#40: the dependency `reexport`
/// re-exports `alloc` (`pub extern crate alloc;`), through which the compiler prints the items of
/// `alloc` that `std` does not re-export; the witnesses name them by their crate.
#[test]
fn cli_report_names_std_items_by_their_crate() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("reexport/src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"std_paths\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
         [dependencies]\nreexport = { path = \"reexport\" }\n",
    )
    .unwrap();
    fs::write(root.join("src/lib.rs"), STD_PATHS_LIB).unwrap();
    fs::write(
        root.join("reexport/Cargo.toml"),
        "[package]\nname = \"reexport\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        root.join("reexport/src/lib.rs"),
        "#![no_std]\n\npub extern crate alloc;\n",
    )
    .unwrap();
    let out = Command::new(cli_bin())
        .args([
            "check",
            "--mode",
            "deep",
            "--format",
            "json",
            "--manifest-path",
        ])
        .arg(root.join("Cargo.toml"))
        .output()
        .expect("run cargo-heapguard check");
    assert!(
        out.status.success(),
        "check failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("JSON report");
    let functions: Vec<&serde_json::Value> = report["crates"]
        .as_array()
        .expect("crates")
        .iter()
        .flat_map(|c| c["functions"].as_array().expect("functions"))
        .collect();
    let function = |name: &str| {
        functions
            .iter()
            .find(|f| f["key"] == name)
            .unwrap_or_else(|| panic!("no `{name}` in {report}"))
    };
    for name in ["raw", "zeroed", "arc_slice", "rc_slice"] {
        let entry = function(name);
        assert_eq!(
            entry["effects"]["incomplete"], false,
            "`{name}` is complete: {entry}"
        );
    }
    let insert = function("insert");
    let frames = insert["primary_witness"]
        .as_array()
        .expect("primary witness");
    assert!(
        frames.iter().any(|frame| frame.as_str().is_some_and(|f| f.starts_with(
            "alloc::collections::btree::node::NodeRef::<alloc::collections::btree::node::marker::Owned"
        ))),
        "`insert` creates a leaf of the B-tree: {insert}"
    );
    for entry in functions {
        assert!(
            !entry["primary_witness"].to_string().contains("reexport::"),
            "a witness names `alloc` through `reexport`: {entry}"
        );
    }
}

/// kyle-elliott/heapguard#67: the dependency `reexp` re-exports items of `std`
/// (`pub use std::sync::Condvar;`), through which the compiler prints them in every crate that sees
/// `reexp`, also where the code names them by their path in `std`. The models still apply to
/// them: `Condvar::notify_one` is allocation-free both ways, and the witnesses name the items by
/// their path in `std`.
#[test]
fn cli_std_items_that_a_dependency_reexports_keep_their_models_and_names() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    for dir in ["app/src", "reexp/src"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\", \"reexp\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    fs::write(
        root.join("reexp/Cargo.toml"),
        "[package]\nname = \"reexp\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        root.join("reexp/src/lib.rs"),
        "pub use std::collections::HashMap;\npub use std::sync::Condvar;\n",
    )
    .unwrap();
    fs::write(
        root.join("app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
         [dependencies]\nreexp = { path = \"../reexp\" }\n",
    )
    .unwrap();
    fs::write(
        root.join("app/src/lib.rs"),
        r"pub fn wake_reexported(c: &reexp::Condvar) {
    c.notify_one();
}

pub fn wake_std(c: &std::sync::Condvar) {
    c.notify_one();
}

pub fn count(m: &mut reexp::HashMap<u32, u32>) {
    *m.entry(1).or_default() += 1;
}
",
    )
    .unwrap();
    let out = Command::new(cli_bin())
        .args(["check", "--mode", "deep", "--workspace", "--format", "json"])
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .output()
        .expect("run cargo-heapguard check");
    assert!(
        out.status.success(),
        "check failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("JSON report");
    let functions: Vec<&serde_json::Value> = report["crates"]
        .as_array()
        .expect("crates")
        .iter()
        .flat_map(|c| c["functions"].as_array().expect("functions"))
        .collect();
    let function = |name: &str| {
        functions
            .iter()
            .find(|f| f["key"] == name)
            .unwrap_or_else(|| panic!("no `{name}` in {report}"))
    };
    for name in ["wake_reexported", "wake_std"] {
        let entry = function(name);
        assert!(
            entry["allocation_free"] == true && entry["effects"]["incomplete"] == false,
            "`{name}` is allocation-free and complete: {entry}"
        );
    }
    let count = function("count");
    assert_eq!(
        count["primary_witness"][1], "std::collections::HashMap::<u32, u32>::entry",
        "`count` allocates in the `entry` of `std`: {count}"
    );
    for entry in functions {
        assert!(
            !entry.to_string().contains("reexp::"),
            "an entry names an item of `std` through `reexp`: {entry}"
        );
    }
}

/// The `IO` of the I/O modules of `std` (`std::fs`) comes from their functions and the impls of
/// the I/O traits (`Write`, `Seek`), not from their other trait impls: the clone of `Permissions`
/// does no I/O. The `write_all` that `File` takes from `Write` stays allocation-free.
#[test]
fn cli_io_effects_of_std_fs_come_from_its_io_trait_impls() {
    let (report, stderr) = check_package(
        "fsio",
        r"use std::io::{Seek, Write};

pub fn clone_permissions(p: &std::fs::Permissions) -> std::fs::Permissions {
    p.clone()
}

pub fn seek_file(f: &mut std::fs::File) -> bool {
    f.stream_position().is_ok()
}

pub fn write_file(f: &mut std::fs::File, b: &[u8]) -> bool {
    f.write_all(b).is_ok()
}
",
        &[],
    );
    let functions = functions(&report);
    for (name, io) in [
        ("clone_permissions", false),
        ("seek_file", true),
        ("write_file", true),
    ] {
        let entry = functions
            .iter()
            .find(|f| f["key"] == name)
            .unwrap_or_else(|| panic!("no `{name}` in {report}\n{stderr}"));
        let has_io = entry["extended_effects"]
            .as_str()
            .is_some_and(|flags| flags.split(" | ").any(|flag| flag == "IO"));
        assert!(
            entry["allocation_free"] == true && has_io == io,
            "`{name}` is allocation-free, with IO {io}: {entry}"
        );
    }
}

/// A model reports every effect of the code that it stands for: `format!` grows its string
/// like the same code written by hand, a growth panics on capacity overflow unless it returns
/// the error (`try_reserve`), `Vec::remove` checks its index, `HashMap::new` reads the random
/// keys of the system, and `HashMap::insert` frees the old table when it grows.
#[test]
fn cli_models_report_every_effect_of_their_code() {
    let (report, stderr) = check_package(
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
    let functions = functions(&report);
    let flags = |name: &str, field: &str| -> Vec<String> {
        let entry = functions
            .iter()
            .find(|f| f["key"] == name)
            .unwrap_or_else(|| panic!("no `{name}` in {report}\n{stderr}"));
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
    };
    let has = |name: &str, field: &str, flag: &str| flags(name, field).iter().any(|f| f == flag);
    assert_eq!(
        flags("dll", "may"),
        flags("grow_twice", "may"),
        "`format!` reallocates like the same code by hand: {report}"
    );
    assert!(has("dll", "may", "REALLOCATE"), "{report}");
    assert!(
        has("literal", "may", "ALLOCATE") && !has("literal", "may", "REALLOCATE"),
        "`format!` of a literal copies it: {report}"
    );
    for (name, field, flag, expected) in [
        ("push", "ext", "PANIC", true),
        ("dll", "ext", "PANIC", true),
        ("try_reserve", "ext", "PANIC", false),
        ("remove", "ext", "PANIC", true),
        ("new_map", "ext", "IO", true),
        ("new_map", "ext", "PANIC", true),
        ("insert", "may", "DEALLOCATE", true),
    ] {
        assert_eq!(
            has(name, field, flag),
            expected,
            "`{name}` has {flag}: {expected}: {report}"
        );
    }
}

/// Runs `check --mode deep --format json` with `args` on a package `name` whose `src/lib.rs` is
/// `source`: the JSON report on stdout, and the terminal output.
pub(super) fn check_package(
    name: &str,
    source: &str,
    args: &[&str],
) -> (serde_json::Value, String) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
    )
    .unwrap();
    fs::write(root.join("src/lib.rs"), source).unwrap();
    let out = Command::new(cli_bin())
        .args([
            "check",
            "--mode",
            "deep",
            "--format",
            "json",
            "--manifest-path",
        ])
        .arg(root.join("Cargo.toml"))
        .args(args)
        .output()
        .expect("run cargo-heapguard check");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let report = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|err| panic!("no JSON report ({err}):\n{stderr}"));
    (report, stderr)
}

/// The `functions` of the only crate of `report`.
pub(super) fn functions(report: &serde_json::Value) -> &[serde_json::Value] {
    report["crates"][0]["functions"]
        .as_array()
        .unwrap_or_else(|| panic!("no functions in {report}"))
}

/// kyle-elliott/heapguard#38: each function has one entry, with a name of its own. The calls of a
/// method of an impl that is generic over lifetimes only share the entry of its definition, so
/// an assertion on it fails once; a call from a generic function (`Crew::<D>::home`) adds no
/// entry either, nor do the calls of a generic constructor from generic functions with other
/// bounds (`Wrap::<N>::Node`). Each instance of a function that takes a closure of a generic
/// function names the instance whose closure it takes, also of a closure inside the arguments of
/// another closure.
#[test]
fn cli_each_function_has_one_entry_with_a_name_of_its_own() {
    let (report, stderr) = check_package(
        "names",
        r"pub struct S<'a>(pub &'a [u8]);

impl<'a> S<'a> {
    pub fn copy(&self) -> Vec<u8> {
        self.0.to_vec()
    }
}

pub fn use_s(s: &S<'_>) -> usize {
    s.copy().len()
}

pub struct Crew<'a, D>(pub &'a D);

impl<'a, D: Clone> Crew<'a, D> {
    pub fn home(&self) -> usize {
        1
    }
}

pub fn perform<D: Clone>(d: &D) -> usize {
    Crew(d).home()
}

pub fn each_leaf<F: FnMut(u32)>(mut f: F) {
    f(1);
}

pub fn names<G: FnMut(u32)>(mut g: G) {
    each_leaf(|x| g(x));
}

pub fn outer<T: Copy + Into<u64>>(t: T) -> u64 {
    let mut s = 0;
    names(&mut |x: u32| s += u64::from(x) + t.into());
    s
}

pub fn both() -> u64 {
    outer(1u8) + outer(2u16)
}

pub enum Wrap<N> {
    Node(N),
    Exit,
}

pub fn wrap_copy<N: Copy>(n: Option<N>) -> Option<Wrap<N>> {
    n.map(Wrap::Node)
}

pub fn wrap_clone<N: Clone>(n: Option<N>) -> Option<Wrap<N>> {
    n.map(Wrap::Node)
}

pub fn wrap_any<N>(n: Option<N>) -> Option<Wrap<N>> {
    n.map(Wrap::Node)
}
",
        &["--assert-alloc-free", "S::copy"],
    );
    let mut names: Vec<&str> = functions(&report)
        .iter()
        .map(|f| f["key"].as_str().expect("key"))
        .collect();
    for name in [
        "S::copy",
        "Crew::<D>::home",
        "Wrap::<N>::Node",
        "names::<&mut {closure@outer::<u8>::{closure#0}}>",
        "each_leaf::<{closure@names::<&mut {closure@outer::<u8>::{closure#0}}>::{closure#0}}>",
        "each_leaf::<{closure@names::<&mut {closure@outer::<u16>::{closure#0}}>::{closure#0}}>",
    ] {
        assert!(names.contains(&name), "no `{name}` in {names:?}");
    }
    for method in ["::copy", "::home", "::Node"] {
        assert_eq!(
            names.iter().filter(|name| name.ends_with(method)).count(),
            1,
            "one entry ends in `{method}`, that of the definition: {names:?}"
        );
    }
    let entries = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(
        names.len(),
        entries,
        "each entry has a name of its own: {names:?}"
    );
    assert_eq!(
        stderr.matches("FAILED allocation-free assertion").count(),
        1,
        "`S::copy` fails once:\n{stderr}"
    );
}

/// kyle-elliott/heapguard#34: the entry of each instance of an `async fn` holds the effects of its
/// body, also of a future that the crate does not await, so its assertion fails. A generic body
/// that allocates apart from the calls through its type parameters fails its assertion even when
/// each of its analyzed instances holds (`make::<()>` boxes a zero-sized value).
#[test]
fn cli_async_fn_instances_and_generic_bodies_that_allocate_fail() {
    let (report, stderr) = check_package(
        "instances",
        r"pub async fn fetch<T: Clone>(x: &T) -> Vec<T> {
    vec![x.clone()]
}

pub async fn drive(x: &u32) -> usize {
    fetch(x).await.len()
}

pub fn build(x: &u64) -> impl Future<Output = Vec<u64>> + '_ {
    fetch(x)
}

pub fn make<T: Default>() -> Box<T> {
    Box::new(T::default())
}

pub fn make_unit() -> Box<()> {
    make::<()>()
}
",
        &[
            "--assert-alloc-free",
            "fetch",
            "--assert-alloc-free",
            "make",
        ],
    );
    let entry = |name: &str| {
        functions(&report)
            .iter()
            .find(|f| f["key"] == name)
            .unwrap_or_else(|| panic!("no `{name}` in {report}"))
    };
    for name in ["fetch::<u32>", "fetch::<u64>"] {
        let instance = entry(name);
        assert!(
            instance["allocation_free"] == false
                && instance["effects"]["may"]
                    .as_str()
                    .is_some_and(|may| may.contains("ALLOCATE")),
            "the body of `{name}` allocates: {instance}"
        );
    }
    assert_eq!(entry("make::<()>")["allocation_free"], true);
    for failed in [
        "instances::fetch::<T>",
        "instances::fetch::<u32>",
        "instances::fetch::<u64>",
        "instances::make::<T>",
    ] {
        assert!(
            stderr.contains(&format!("FAILED allocation-free assertion for `{failed}`:")),
            "`{failed}` allocates:\n{stderr}"
        );
    }
    assert!(
        !stderr.contains("analyzed instances"),
        "the bodies allocate apart from their type parameters, whatever their instances do:\n\
         {stderr}"
    );
}

/// kyle-elliott/heapguard#49: a local instance that calls reach only past `--max-recursion` is
/// not walked, so its entry is unknown (`polymorphic recursion limit reached`), not
/// allocation-free: `nest::<(String,)>` recurs on `nest::<String>` with a larger type argument.
#[test]
fn cli_instance_past_the_recursion_limit_is_unknown() {
    let (report, _) = check_package(
        "recursion",
        r"pub fn nest<T: Clone>(x: &T, n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    nest(&(x.clone(),), n - 1)
}

pub fn a(s: &String) -> usize {
    nest(s, 2)
}
",
        &["--max-recursion", "0"],
    );
    let instance = functions(&report)
        .iter()
        .find(|f| f["key"] == "nest::<(std::string::String,)>")
        .unwrap_or_else(|| panic!("no `nest::<(std::string::String,)>` in {report}"));
    assert!(
        instance["allocation_free"] == false
            && instance["effects"]["incomplete"] == true
            && instance["unknown_witness"]["condition"] == "polymorphic recursion limit reached",
        "the body of the instance was not read: {instance}"
    );
}

/// `--mode cached` checks the workspace once. `--closed-world` checks it and then, for two rounds
/// here, only the crates whose `dyn` calls the index of trait implementations closes (`traits`,
/// `impls`, and `user` after its dependency `traits`). Either way the terminal shows the
/// diagnostics of every crate once, those of its last check: of `plain` too, which only the first
/// pass checked. Each run starts from a fresh workspace, with nothing for cargo to replay.
#[test]
fn cli_several_checks_print_each_crate_once() {
    for closed_world in [&[][..], &["--closed-world"]] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        write_workspace(root);
        let report_path = root.join("report.json");
        let out = Command::new(cli_bin())
            .args(["check", "--mode", "cached"])
            .args(closed_world)
            .arg("--manifest-path")
            .arg(root.join("Cargo.toml"))
            .arg("-o")
            .arg(&report_path)
            .output()
            .expect("run cargo-heapguard check");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "check {closed_world:?} failed:\n{stderr}"
        );

        let report: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&report_path).expect("read the report"))
                .expect("parse the report");
        let expected = shown_report_diagnostics(&report);
        for krate in ["traits", "impls", "user", "plain"] {
            assert!(
                expected
                    .iter()
                    .any(|(_, location)| location.starts_with(&format!("{krate}/"))),
                "expected a diagnostic of `{krate}` in the report of {closed_world:?}: {expected:?}"
            );
        }
        assert_eq!(
            terminal_warnings(&stderr),
            expected,
            "check {closed_world:?}: the terminal must show the diagnostics of the report, each \
             once:\n{stderr}"
        );
    }
}

/// kyle-elliott/heapguard#48, #89: the drop of a value of a type parameter is a condition of the
/// generic body, so an assertion on the body holds under it without an instance, holds with an
/// instance whose type needs no drop, and fails with an instance whose destructor allocates. A
/// body that also calls through `dyn` is unknown through the dynamic call and lists the drop.
#[test]
fn cli_drop_of_a_type_parameter_is_a_condition() {
    let source = r"pub fn drop_it<T>(x: T) {
    drop(x)
}

pub trait Sink {
    fn put(&self, n: u8);
}

#[inline(never)]
fn put_one(sink: &dyn Sink) {
    sink.put(1);
}

pub fn both<T>(x: T, sink: &dyn Sink) -> usize {
    put_one(sink);
    let _keep = x;
    0
}
";
    let gate = ["--assert-alloc-free", "drop_it"];
    let (report, stderr) = check_package("tdrop", source, &gate);
    assert!(
        stderr.contains("`tdrop::drop_it::<T>` is allocation-free if `drop(T)` is")
            && !stderr.contains("FAILED"),
        "the body holds under the drop of `T`:\n{stderr}"
    );
    let entry = |name: &str| {
        functions(&report)
            .iter()
            .find(|f| f["key"] == name)
            .unwrap_or_else(|| panic!("no `{name}` in {report}"))
    };
    let drop_it = entry("drop_it::<T>");
    assert_eq!(drop_it["allocation_free"], false, "{drop_it}");
    assert_eq!(drop_it["effects"]["incomplete"], false, "{drop_it}");
    assert_eq!(
        drop_it["conditions"][0]["witness"],
        serde_json::json!(["drop_it::<T>", "std::mem::drop::<T>", "drop(T)"]),
        "{drop_it}"
    );
    let both = entry("both::<T>");
    assert_eq!(
        both["unknown_witness"]["condition"], "unresolved dynamic dispatch",
        "the dynamic call is the unknown of `both`: {both}"
    );
    assert_eq!(both["conditions"][0]["text"], "drop(T)", "{both}");

    let (_, stderr) = check_package(
        "tdrop",
        &format!("{source}\npub fn drop_u32() {{\n    drop_it(0u32)\n}}\n"),
        &gate,
    );
    assert!(
        !stderr.contains("FAILED allocation-free assertion"),
        "the only instance drops a `u32`, which needs no drop:\n{stderr}"
    );

    let (_, stderr) = check_package(
        "tdrop",
        &format!(
            "{source}\npub struct Noisy;\n\nimpl Drop for Noisy {{\n    fn drop(&mut self) {{\n        \
             drop(vec![1u8]);\n    }}\n}}\n\npub fn drop_noisy() {{\n    drop_it(Noisy)\n}}\n"
        ),
        &gate,
    );
    assert!(
        stderr.contains(
            "FAILED allocation-free assertion for `tdrop::drop_it::<T>`: it is allocation-free if \
             `drop(T)` is, and 1 of its 1 analyzed instances"
        ),
        "the destructor of the instance's type allocates:\n{stderr}"
    );
}

/// kyle-elliott/heapguard#88: functions that a macro writes from the same tokens, as clap's derive
/// writes `from_arg_matches_mut` and `update_from_arg_matches_mut` from one field, allocate at one
/// span; the report has a diagnostic for each of them there, not one for the span.
#[test]
fn cli_report_has_a_diagnostic_for_each_function_at_a_shared_span() {
    let source = r#"macro_rules! twice {
    ($first:ident, $second:ident, $value:expr) => {
        pub fn $first() -> String {
            $value
        }

        pub fn $second() -> String {
            $value
        }
    };
}

twice!(make, remake, String::from("one"));
"#;
    let (report, stderr) = check_package("twice", source, &[]);
    let mut diagnostics: Vec<(&str, String)> = report["crates"][0]["diagnostics"]
        .as_array()
        .unwrap_or_else(|| panic!("no diagnostics in {report}\n{stderr}"))
        .iter()
        .map(|d| {
            let span = &d["span"];
            (
                d["function"].as_str().expect("function"),
                format!("{}:{}", span["line"], span["col"]),
            )
        })
        .collect();
    diagnostics.sort();
    assert_eq!(
        diagnostics,
        [("make", "13:22".to_owned()), ("remake", "13:22".to_owned())],
        "a diagnostic of each function at `String::from(\"one\")`: {report}"
    );
}
