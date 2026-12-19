//! Runs of `--mode cached` that summarize the dependencies outside the workspace.

use super::cli_bin;
use std::fs;
use std::process::Command;

/// kyle-elliott/heapguard#85: `--mode cached` summarizes a dependency outside the workspace when it
/// builds it, beside its artifacts: `buffer` allocates through `outside::make` and `sum` allocates
/// nothing, also in a later run that finds `outside` fresh. A rule that changes the summary of a
/// dependency (`inner::zeros`) has the dependencies built and summarized again, and counts once,
/// although `a` reads the summaries of `inner` both directly and through those of `outside`. The
/// frames that come from the summaries name the items of `outside` and `inner` as `a` does, the
/// private `inner::zeros` too, through the summary of `outside` that spliced those of `inner`.
#[test]
fn cli_cached_mode_summarizes_dependencies_outside_the_workspace() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let package = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n")
    };
    for (dir, manifest, lib) in [
        (
            "ws/a",
            package("a")
                + "[dependencies]\noutside = { path = \"../../outside\" }\n\
                   inner = { path = \"../../inner\" }\n",
            "pub fn buffer(n: usize) -> usize { outside::make(n).len() }\n\
             pub fn sum(a: usize, b: usize) -> usize { outside::add(a, b) }\n\
             pub fn size() -> usize { inner::size() }\n",
        ),
        (
            "outside",
            package("outside") + "[dependencies]\ninner = { path = \"../inner\" }\n",
            "pub fn make(n: usize) -> Vec<u8> { inner::fill(n) }\n\
             pub fn add(a: usize, b: usize) -> usize { a.wrapping_add(b) }\n",
        ),
        (
            "inner",
            package("inner"),
            "pub fn fill(n: usize) -> Vec<u8> { zeros(n) }\n\
             fn zeros(n: usize) -> Vec<u8> { vec![0; n] }\n\
             pub fn size() -> usize { 8 }\n",
        ),
    ] {
        fs::create_dir_all(root.join(dir).join("src")).unwrap();
        fs::write(root.join(dir).join("Cargo.toml"), manifest).unwrap();
        fs::write(root.join(dir).join("src/lib.rs"), lib).unwrap();
    }
    let ws = root.join("ws");
    fs::write(ws.join("Cargo.toml"), "[workspace]\nmembers = [\"a\"]\n").unwrap();
    let report_path = root.join("report.json");
    let check = |rules: &[&str]| {
        let out = Command::new(cli_bin())
            .args([
                "check",
                "--mode",
                "cached",
                "--workspace",
                "--format",
                "json",
            ])
            .arg("--manifest-path")
            .arg(ws.join("Cargo.toml"))
            .arg("-o")
            .arg(&report_path)
            .args(rules)
            .output()
            .expect("run cargo-heapguard check");
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "`check` runs:\n{stderr}");
        let report: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
        let function = |key: &str| {
            report["crates"][0]["functions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|f| f["key"] == key)
                .cloned()
                .unwrap_or_else(|| panic!("no `{key}` in the report: {report}"))
        };
        let rule_matches = report["crates"][0]["rule_matches"].clone();
        (function("buffer"), function("sum"), stderr, rule_matches)
    };
    // The summaries of `outside`, beside its artifacts in the build directory of the mode.
    let summary_modified = || {
        let mut dirs = vec![ws.join("target/heapguard/cached")];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if path.is_dir() {
                    dirs.push(path);
                } else if name.starts_with("liboutside-") && name.ends_with(".heapguard.json") {
                    return entry.metadata().unwrap().modified().unwrap();
                }
            }
        }
        panic!("no summaries of `outside`");
    };

    let mut built = None;
    for run in ["first", "fresh"] {
        let (buffer, sum, _, _) = check(&[]);
        assert!(
            buffer["allocation_free"] == false && buffer["effects"]["incomplete"] == false,
            "{run} run: `buffer` allocates through the summary of `outside`: {buffer}"
        );
        assert_eq!(
            buffer["primary_witness"].as_array().unwrap()[..4],
            ["buffer", "outside::make", "inner::fill", "inner::zeros"],
            "{run} run: {buffer}"
        );
        assert!(
            sum["allocation_free"] == true,
            "{run} run: `sum` allocates nothing: {sum}"
        );
        let modified = summary_modified();
        assert!(
            built.is_none_or(|first| first == modified),
            "the second run finds `outside` fresh"
        );
        built = Some(modified);
    }

    let (buffer, _, stderr, rule_matches) = check(&["--assume-alloc-free", "inner::zeros"]);
    assert!(
        buffer["allocation_free"] == true,
        "the rule changes the summaries of `inner` and `outside`: {buffer}"
    );
    assert!(
        !stderr.contains("matched no function"),
        "the rule matches in the analysis of `inner`:\n{stderr}"
    );
    assert_eq!(
        rule_matches,
        serde_json::json!([{"flag": "assume_alloc_free", "rule": "inner::zeros", "matches": 1}]),
        "the one call of `zeros` in `inner` counts once"
    );
}

/// kyle-elliott/heapguard#89: `--mode cached` instantiates the conditions of the summary of a
/// generic function of a dependency with the arguments of each instance, as `--mode deep` walks the
/// instance: an instance over `u32` is allocation-free, one over `String` (a clone), an iterator
/// that clones (a step) or a type whose `Drop` allocates allocates. So do the closure of a generic
/// function that another generic function calls (`FnOnce::call_once` of a `Fn` closure) and the
/// clone of a tuple of type parameters, whose shims the compiler builds only for an instance, as
/// they are allocation-free when their instances are. The `to_string` of a type parameter runs the
/// `Display` impl of each instance: its effects, here the unknown call of a `dyn Fn`, are those
/// that deep finds. A condition whose type holds a `dyn` type does not instantiate from the
/// summary. `--max-conditions` makes a generic function with more conditions unknown, and
/// summarizes the dependencies again.
#[test]
fn cli_cached_mode_settles_the_conditions_of_dependency_summaries() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let package = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n")
    };
    for (dir, manifest, lib) in [
        (
            "ws/a",
            package("a") + "[dependencies]\ngdep = { path = \"../../gdep\" }\n",
            r"use std::fmt::Debug;

pub struct Cloning<'a>(pub std::slice::Iter<'a, String>);

impl Iterator for Cloning<'_> {
    type Item = String;
    fn next(&mut self) -> Option<String> {
        self.0.next().cloned()
    }
}

pub struct Noisy;

impl Drop for Noisy {
    fn drop(&mut self) {
        drop(vec![1u8]);
    }
}

pub struct Logger;

impl gdep::Sink<Box<dyn Debug>> for Logger {
    fn put(&self, _: &Box<dyn Debug>) {}
}

pub fn clone_u32(x: &u32) -> u32 { gdep::first_clone(x) }
pub fn clone_string(x: &String) -> String { gdep::first_clone(x) }
pub fn clone_string_via(x: &String) -> String { gdep::first_clone_via(x) }
pub fn count_array(v: [u32; 4]) -> usize { gdep::count_items(v) }
pub fn count_cloning(v: &[String]) -> usize { gdep::count_items(Cloning(v.iter())) }
pub fn drop_u32(x: u32) { gdep::drop_it(x) }
pub fn drop_noisy(x: Noisy) { gdep::drop_it(x) }
pub fn put_logger(l: &Logger, d: Box<dyn Debug>) { gdep::put_all(l, d) }
pub fn solve_u8(n: usize) -> usize { gdep::solve::<u8>(n) }
pub fn pick_u32(x: u32) -> u32 { gdep::pick(x) }
pub fn pair_u32(p: &(u32, u8)) -> (u32, u8) { gdep::pair_clone(p) }
pub fn pair_string(p: &(u32, String)) -> (u32, String) { gdep::pair_clone(p) }
pub fn show_u32(x: u32) -> String { gdep::show(x) }
pub fn show_dyn(d: gdep::Dyn) -> String { gdep::show(d) }
",
        ),
        (
            "gdep",
            package("gdep"),
            r#"pub fn first_clone<T: Clone>(x: &T) -> T { x.clone() }
pub fn first_clone_via<T: Clone>(x: &T) -> T { first_clone(x) }
pub fn count_items<I: IntoIterator>(i: I) -> usize { i.into_iter().count() }
pub fn drop_it<T>(x: T) { drop(x) }
pub trait Sink<D> { fn put(&self, d: &D); }
pub fn put_all<T: Sink<Box<dyn std::fmt::Debug>>>(s: &T, d: Box<dyn std::fmt::Debug>) { s.put(&d) }
fn call<T>(f: impl FnOnce() -> T) -> T { f() }
pub fn solve<T: Clone + Default>(n: usize) -> usize { call(|| vec![T::default(); n]).len() }
pub fn pick<T: Copy>(x: T) -> T { call(|| x) }
pub fn pair_clone<K: Clone, V: Clone>(p: &(K, V)) -> (K, V) { p.clone() }
pub fn show<M: std::fmt::Display>(m: M) -> String { m.to_string() }
pub struct Dyn(pub Box<dyn Fn() -> u32>);
impl std::fmt::Display for Dyn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "{}", (self.0)()) }
}
"#,
        ),
    ] {
        fs::create_dir_all(root.join(dir).join("src")).unwrap();
        fs::write(root.join(dir).join("Cargo.toml"), manifest).unwrap();
        fs::write(root.join(dir).join("src/lib.rs"), lib).unwrap();
    }
    let ws = root.join("ws");
    fs::write(ws.join("Cargo.toml"), "[workspace]\nmembers = [\"a\"]\n").unwrap();
    let check = |mode: &str, args: &[&str]| {
        let out = Command::new(cli_bin())
            .args(["check", "--mode", mode, "--workspace", "--format", "json"])
            .arg("--manifest-path")
            .arg(ws.join("Cargo.toml"))
            .args(args)
            .output()
            .expect("run cargo-heapguard check");
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(
            out.status.success(),
            "`check --mode {mode}` runs:\n{stderr}"
        );
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        report["crates"][0]["functions"].as_array().unwrap().clone()
    };
    let entry = |functions: &[serde_json::Value], key: &str| {
        functions
            .iter()
            .find(|f| f["key"] == key)
            .cloned()
            .unwrap_or_else(|| panic!("no `{key}` in {functions:?}"))
    };

    let mut shown = Vec::new();
    for mode in ["cached", "deep"] {
        let functions = check(mode, &[]);
        for (key, allocation_free) in [
            ("clone_u32", true),
            ("clone_string", false),
            ("count_array", true),
            ("count_cloning", false),
            ("drop_u32", true),
            ("drop_noisy", false),
            ("solve_u8", false),
            ("pick_u32", true),
            ("pair_u32", true),
            ("pair_string", false),
            ("show_u32", false),
        ] {
            let f = entry(&functions, key);
            assert!(
                f["allocation_free"] == allocation_free && f["effects"]["incomplete"] == false,
                "{mode}: `{key}` is complete, allocation-free: {allocation_free}: {f}"
            );
        }
        let clone_string = entry(&functions, "clone_string");
        assert_eq!(
            clone_string["primary_witness"].as_array().unwrap()[..3],
            [
                "clone_string",
                "gdep::first_clone::<std::string::String>",
                "<std::string::String as std::clone::Clone>::clone"
            ],
            "{mode}: {clone_string}"
        );
        // The summary of `first_clone_via` keeps the frame of its callee on the path.
        let via = entry(&functions, "clone_string_via");
        let frames = via["primary_witness"].as_array().unwrap();
        assert!(
            frames[2]
                .as_str()
                .is_some_and(|frame| frame.starts_with("gdep::first_clone::<"))
                && frames[3] == "<std::string::String as std::clone::Clone>::clone",
            "{mode}: {via}"
        );
        let put_logger = entry(&functions, "put_logger");
        if mode == "cached" {
            assert_eq!(
                put_logger["unknown_witness"]["condition"],
                "condition that the call cannot instantiate",
                "the summary holds no type for `<T as Sink<Box<dyn Debug>>>::put`: {put_logger}"
            );
        } else {
            assert_eq!(
                put_logger["allocation_free"], true,
                "deep walks the instance: {put_logger}"
            );
        }
        let show_dyn = entry(&functions, "show_dyn");
        assert_eq!(
            show_dyn["unknown_witness"]["condition"], "unresolved dynamic dispatch",
            "{mode}: the `Display` impl of `Dyn` calls a `dyn Fn`: {show_dyn}"
        );
        shown.push(["show_u32", "show_dyn"].map(|key| {
            let f = entry(&functions, key);
            (f["effects"].clone(), f["extended_effects"].clone())
        }));
    }
    assert_eq!(
        shown[0], shown[1],
        "cached settles `to_string` with the effects that deep finds"
    );

    // `count_items` has two conditions: past the limit it is unknown, so its summary changes.
    let functions = check("cached", &["--max-conditions", "1"]);
    let count_array = entry(&functions, "count_array");
    assert_eq!(
        count_array["unknown_witness"]["condition"], "condition limit reached",
        "the dependency is summarized again under the limit: {count_array}"
    );
}

/// A dependency that builds with `opt-level = 3` would inline `LazyLock::force` into its own
/// functions, which would hide the call that the model of the lazy initializer describes: `fast`
/// and `deep` build the dependencies whose MIR they read without MIR inlining, as the driver
/// analyzes the crates that it compiles, so `--mode deep` sees the initializer that
/// `--mode cached` sees, and both find the allocation of `x86_conventions`.
#[test]
fn cli_deep_mode_reads_an_optimized_dependency_as_cached_mode_does() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let package = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n")
    };
    for (dir, manifest, lib) in [
        (
            "ws/a",
            package("a") + "[dependencies]\nconv = { path = \"../../conv\" }\n",
            "pub fn count(x86: bool) -> usize { conv::count(x86) }\n",
        ),
        (
            "conv",
            package("conv"),
            r"use std::sync::LazyLock;

fn x86_conventions() -> Vec<u16> {
    vec![1, 2]
}

fn conventions(x86: bool) -> &'static [u16] {
    static X86: LazyLock<Vec<u16>> = LazyLock::new(x86_conventions);
    static X64: LazyLock<Vec<u16>> = LazyLock::new(Vec::new);
    if x86 { &X86 } else { &X64 }
}

pub fn count(x86: bool) -> usize {
    conventions(x86).len()
}
",
        ),
    ] {
        fs::create_dir_all(root.join(dir).join("src")).unwrap();
        fs::write(root.join(dir).join("Cargo.toml"), manifest).unwrap();
        fs::write(root.join(dir).join("src/lib.rs"), lib).unwrap();
    }
    let ws = root.join("ws");
    fs::write(
        ws.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\"]\n\n[profile.dev.package.conv]\nopt-level = 3\n",
    )
    .unwrap();
    for mode in ["cached", "deep"] {
        let out = Command::new(cli_bin())
            .args(["check", "--mode", mode, "--workspace", "--format", "json"])
            .arg("--manifest-path")
            .arg(ws.join("Cargo.toml"))
            .output()
            .expect("run cargo-heapguard check");
        assert!(
            out.status.success(),
            "`check --mode {mode}` runs:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let count = report["crates"][0]["functions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["key"] == "count")
            .unwrap_or_else(|| panic!("{mode}: no `count` in {report}"));
        let witness = count["primary_witness"].as_array().unwrap();
        assert!(
            count["effects"]["incomplete"] == false
                && witness.iter().any(|frame| frame == "conv::x86_conventions"),
            "{mode}: `count` runs the initializer of `X86`: {count}"
        );
    }
}

/// `--mode cached` gives a call into a dependency the effects that `--mode deep` finds when it
/// walks the dependency: the specs of a crate that the models describe (`parking_lot`, whose
/// functions block unless their name starts with `try_`) hold in its own summaries, so
/// `parking_lot::try_wait` blocks through the function that it calls; a `drop_in_place::<T>` of a
/// generic function drops an instance's value through its drop glue in full, here the `Vec` of
/// `Holder`; and the clone of an `Arc` is an atomic operation, in the crate and in a dependency.
#[test]
fn cli_cached_mode_has_the_effects_of_deep_mode() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let package = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n")
    };
    for (dir, manifest, lib) in [
        (
            "ws/a",
            package("a")
                + "[dependencies]\ngdep = { path = \"../../gdep\" }\n\
                   parking_lot = { path = \"../../parking_lot\" }\n",
            r"use std::mem::ManuallyDrop;
use std::sync::Arc;

pub struct Holder {
    pub bytes: Vec<u8>,
}

pub fn try_wait() -> bool { parking_lot::try_wait() }
pub fn drop_holder(h: &mut ManuallyDrop<Holder>) { unsafe { gdep::drop_at::<Holder>(&mut **h) } }
pub fn share_here(a: &Arc<str>) -> Arc<str> { a.clone() }
pub fn share_there(a: &Arc<str>) -> Arc<str> { gdep::share(a) }
",
        ),
        (
            "gdep",
            package("gdep"),
            r"use std::sync::Arc;

/// # Safety
/// `p` points to a value that nothing uses again.
pub unsafe fn drop_at<T>(p: *mut T) { unsafe { std::ptr::drop_in_place(p) } }
pub fn share(a: &Arc<str>) -> Arc<str> { a.clone() }
",
        ),
        (
            "parking_lot",
            package("parking_lot"),
            "fn wait() -> bool { true }\npub fn try_wait() -> bool { wait() }\n",
        ),
    ] {
        fs::create_dir_all(root.join(dir).join("src")).unwrap();
        fs::write(root.join(dir).join("Cargo.toml"), manifest).unwrap();
        fs::write(root.join(dir).join("src/lib.rs"), lib).unwrap();
    }
    let ws = root.join("ws");
    fs::write(ws.join("Cargo.toml"), "[workspace]\nmembers = [\"a\"]\n").unwrap();
    let mut effects = Vec::new();
    for mode in ["cached", "deep"] {
        let out = Command::new(cli_bin())
            .args(["check", "--mode", mode, "--workspace", "--format", "json"])
            .arg("--manifest-path")
            .arg(ws.join("Cargo.toml"))
            .output()
            .expect("run cargo-heapguard check");
        assert!(
            out.status.success(),
            "`check --mode {mode}` runs:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let functions = report["crates"][0]["functions"].as_array().unwrap();
        let entry = |key: &str| {
            functions
                .iter()
                .find(|f| f["key"] == key)
                .unwrap_or_else(|| panic!("{mode}: no `{key}` in {functions:?}"))
        };
        for (key, effect) in [
            ("try_wait", "BLOCKING"),
            ("drop_holder", "HEAP_DEALLOCATE"),
            ("share_here", "ATOMIC"),
            ("share_there", "ATOMIC"),
        ] {
            let f = entry(key);
            assert!(
                f["effects"]["incomplete"] == false
                    && f["extended_effects"]
                        .as_str()
                        .is_some_and(|effects| effects.split(" | ").any(|e| e == effect)),
                "{mode}: `{key}` is complete with {effect}: {f}"
            );
            effects.push((key, f["effects"].clone(), f["extended_effects"].clone()));
        }
    }
    let (cached, deep) = effects.split_at(effects.len() / 2);
    assert_eq!(cached, deep, "cached and deep find the same effects");
}

/// kyle-elliott/heapguard#91: `--mode deep` reads the function pointers of the private fields of a
/// dependency from the writes of that crate, as `--mode cached` does in the analysis of the
/// dependency: the `#[derive(Clone)]` of `Searcher`, which copies its field, and the promoted
/// table that `table` returns write no other function, so `search` and `run` are complete and
/// allocation-free in both modes.
#[test]
fn cli_deep_mode_reads_the_function_pointer_fields_of_a_dependency() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let package = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n")
    };
    for (dir, manifest, lib) in [
        (
            "ws/a",
            package("a") + "[dependencies]\nptrs = { path = \"../../ptrs\" }\n",
            "pub fn search(s: &ptrs::Searcher, h: &[u8]) -> usize { s.find(h) }\n\
             pub fn run(t: &ptrs::Task) -> usize { t.run() }\n",
        ),
        (
            "ptrs",
            package("ptrs"),
            r"#[derive(Clone)]
pub struct Searcher {
    call: fn(&[u8]) -> usize,
}

impl Searcher {
    pub fn new(fast: bool) -> Searcher {
        Searcher { call: if fast { scan_fast } else { scan_slow } }
    }

    pub fn find(&self, haystack: &[u8]) -> usize {
        (self.call)(haystack)
    }
}

fn scan_fast(haystack: &[u8]) -> usize {
    haystack.len()
}

fn scan_slow(haystack: &[u8]) -> usize {
    haystack.iter().filter(|&&b| b == 0).count()
}

struct Table {
    run: fn() -> usize,
}

fn table<T>() -> &'static Table {
    &Table { run: size::<T> }
}

fn size<T>() -> usize {
    size_of::<T>()
}

pub struct Task {
    table: &'static Table,
}

impl Task {
    pub fn new<T>() -> Task {
        Task { table: table::<T>() }
    }

    pub fn run(&self) -> usize {
        (self.table.run)()
    }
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
        let out = Command::new(cli_bin())
            .args(["check", "--mode", mode, "--workspace", "--format", "json"])
            .arg("--manifest-path")
            .arg(ws.join("Cargo.toml"))
            .output()
            .expect("run cargo-heapguard check");
        assert!(
            out.status.success(),
            "`check --mode {mode}` runs:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        for key in ["search", "run"] {
            let f = report["crates"][0]["functions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|f| f["key"] == key)
                .unwrap_or_else(|| panic!("{mode}: no `{key}` in {report}"));
            assert!(
                f["allocation_free"] == true && f["effects"]["incomplete"] == false,
                "{mode}: `{key}` is complete and allocation-free: {f}"
            );
        }
    }
}

/// The calls of a function of a dependency through the function pointers of its arguments are
/// conditions of its summary, which each call settles with the functions that it passes: `apply`
/// calls its argument, `apply_twice` passes its own on, `count_matching` filters with it (the call
/// shape of kyle-elliott/heapguard#91), `run_rule` calls the field of its argument, and `check`
/// passes the method of its type parameter to a private function that calls it. A value of a type
/// parameter carries them too: `append_all` (the shape of `quote`'s) iterates a `Filter` of a
/// function pointer through `IntoIterator::into_iter` and `Iterator::next`, and `run_runner` runs
/// a function pointer that implements its trait. `--mode cached` reads the functions of `a` as
/// `--mode deep`, which walks the dependency: complete and allocation-free with `is_even`,
/// allocating with `alloc_pred`, and unknown for an argument whose functions `a` does not know,
/// or that a condition may change before another reads them (`step_then_run`).
#[test]
fn cli_cached_mode_settles_the_function_pointer_arguments_of_a_dependency() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let package = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n")
    };
    for (dir, manifest, lib) in [
        (
            "ws/a",
            package("a") + "[dependencies]\nargs = { path = \"../../args\" }\n",
            r"pub struct Even;

impl args::Probe for Even {
    fn probe(x: u32) -> bool {
        x % 2 == 0
    }
}

fn is_even(x: u32) -> bool {
    x % 2 == 0
}

fn is_even_ref(x: &&u32) -> bool {
    **x % 2 == 0
}

fn alloc_pred(x: u32) -> bool {
    vec![x].len() == 1
}

pub fn apply_even() -> bool {
    args::apply(is_even, 3)
}

pub fn apply_twice_even() -> bool {
    args::apply_twice(is_even, 3)
}

pub fn count_even(v: &[u32]) -> usize {
    args::count_matching(v, is_even_ref)
}

pub fn rule_even() -> bool {
    args::run_rule(&args::Rule { check: is_even }, 3)
}

pub fn check_even() -> bool {
    args::check::<Even>(3)
}

pub fn apply_alloc() -> bool {
    args::apply(alloc_pred, 3)
}

pub fn apply_param(f: fn(u32) -> bool) -> bool {
    args::apply(f, 3)
}

fn alloc_ref(x: &&u32) -> bool {
    vec![**x].len() == 1
}

pub fn emit_even(v: &[u32], out: &mut usize) {
    let pred: fn(&&u32) -> bool = is_even_ref;
    args::append_all(out, v.iter().filter(pred));
}

pub fn emit_alloc(v: &[u32], out: &mut usize) {
    let pred: fn(&&u32) -> bool = alloc_ref;
    args::append_all(out, v.iter().filter(pred));
}

pub fn run_runner_even() -> bool {
    let f: fn(u32) -> bool = is_even;
    args::run_runner(f, 3)
}

fn no_alloc() -> usize {
    0
}

fn alloc_fn() -> usize {
    vec![1u8].len()
}

pub struct Swapper {
    f: fn() -> usize,
}

impl Swapper {
    pub fn set(&mut self, f: fn() -> usize) {
        self.f = f;
    }
}

impl args::Step for Swapper {
    fn step(&mut self) {
        self.f = alloc_fn;
    }

    fn run(&self) -> usize {
        (self.f)()
    }
}

pub fn step_swapper() -> usize {
    args::step_then_run(Swapper { f: no_alloc })
}
",
        ),
        (
            "args",
            package("args"),
            r"pub trait Probe {
    fn probe(x: u32) -> bool;
}

pub fn apply(f: fn(u32) -> bool, x: u32) -> bool {
    f(x)
}

pub fn apply_twice(f: fn(u32) -> bool, x: u32) -> bool {
    apply(f, x) && apply(f, x + 1)
}

pub fn count_matching(v: &[u32], pred: fn(&&u32) -> bool) -> usize {
    v.iter().filter(pred).count()
}

pub struct Rule {
    pub check: fn(u32) -> bool,
}

pub fn run_rule(rule: &Rule, x: u32) -> bool {
    (rule.check)(x)
}

fn probe_with(probe: fn(u32) -> bool, x: u32) -> bool {
    probe(x)
}

pub fn check<T: Probe>(x: u32) -> bool {
    probe_with(T::probe, x)
}

pub trait Emit { fn emit(&self, out: &mut usize); }
impl Emit for u32 { fn emit(&self, out: &mut usize) { *out += *self as usize; } }
impl<T: Emit + ?Sized> Emit for &T { fn emit(&self, out: &mut usize) { (**self).emit(out); } }

pub fn append_all<I>(out: &mut usize, iter: I)
where
    I: IntoIterator,
    I::Item: Emit,
{
    for x in iter {
        x.emit(out);
    }
}

pub trait Runner { fn run_with(self, x: u32) -> bool; }
impl Runner for fn(u32) -> bool { fn run_with(self, x: u32) -> bool { self(x) } }

pub fn run_runner<R: Runner>(r: R, x: u32) -> bool {
    r.run_with(x)
}

pub trait Step {
    fn step(&mut self);
    fn run(&self) -> usize;
}

pub fn step_then_run<S: Step>(mut s: S) -> usize {
    s.step();
    s.run()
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
    // (function, complete, allocation-free) in both modes.
    let expected = [
        ("apply_even", true, true),
        ("apply_twice_even", true, true),
        ("count_even", true, true),
        ("rule_even", true, true),
        ("check_even", true, true),
        ("apply_alloc", true, false),
        ("apply_param", false, false),
        ("emit_even", true, true),
        ("emit_alloc", true, false),
        ("run_runner_even", true, true),
        ("step_swapper", false, false),
    ];
    assert_cached_as_deep(&ws, &expected);
}

/// Each function `key` of the first crate of the workspace `ws` is complete when `complete` and
/// allocation-free when `free`, in `--mode cached` and in `--mode deep`.
fn assert_cached_as_deep(ws: &std::path::Path, expected: &[(&str, bool, bool)]) {
    for mode in ["cached", "deep"] {
        let out = Command::new(cli_bin())
            .args(["check", "--mode", mode, "--workspace", "--format", "json"])
            .arg("--manifest-path")
            .arg(ws.join("Cargo.toml"))
            .output()
            .expect("run cargo-heapguard check");
        assert!(
            out.status.success(),
            "`check --mode {mode}` runs:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        for &(key, complete, free) in expected {
            let f = report["crates"][0]["functions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|f| f["key"] == key)
                .unwrap_or_else(|| panic!("{mode}: no `{key}` in {report}"));
            assert!(
                f["effects"]["incomplete"] == !complete && f["allocation_free"] == free,
                "{mode}: `{key}` is complete: {complete}, allocation-free: {free}: {f}"
            );
        }
    }
}

/// The generic functions of a dependency that read a `thread_local!` key, of their own crate
/// (`DATA.with(f)`, as `parking_lot_core`'s `with_thread_data` does) or one that the caller
/// passes (`key: &'static LocalKey<T>`), call its accessor in `--mode cached` as in
/// `--mode deep`: complete, and allocating when the lazy initializer of the key allocates.
#[test]
fn cli_cached_mode_reads_the_thread_locals_of_a_dependency() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let package = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n")
    };
    for (dir, manifest, lib) in [
        (
            "ws/a",
            package("a") + "[dependencies]\ntls = { path = \"../../tls\" }\n",
            r"use std::cell::{Cell, RefCell};
thread_local!(static MINE: Cell<u32> = const { Cell::new(1) });
thread_local!(static MINE_ALLOC: RefCell<Vec<u8>> = RefCell::new(vec![1]));
pub fn read_data() -> u32 { tls::with_data(|c| c.get()) }
pub fn try_read_data() -> Option<u32> { tls::try_data(|c| c.get()) }
pub fn read_key() -> u32 { tls::with_key(&MINE, |c| c.get()) }
pub fn read_key_alloc() -> usize { tls::with_key(&MINE_ALLOC, |v| v.borrow().len()) }
",
        ),
        (
            "tls",
            package("tls"),
            r"use std::{cell::Cell, thread::LocalKey};
thread_local!(static DATA: Cell<u32> = const { Cell::new(0) });
pub fn with_data<T>(f: impl FnOnce(&Cell<u32>) -> T) -> T { DATA.with(f) }
pub fn try_data<T>(f: impl FnOnce(&Cell<u32>) -> T) -> Option<T> { DATA.try_with(f).ok() }
pub fn with_key<T: 'static, R>(key: &'static LocalKey<T>, f: impl FnOnce(&T) -> R) -> R {
    key.with(f)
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
    assert_cached_as_deep(
        &ws,
        &[
            ("read_data", true, true),
            ("try_read_data", true, true),
            ("read_key", true, true),
            ("read_key_alloc", true, false),
        ],
    );
}

/// A trait of a dependency that a public supertrait in a private module seals (`pub trait
/// Sealed` in `mod private`) has only the impls of that crate: `--mode deep` resolves a `dyn`
/// call of it through them in the dependency's code, as `--mode cached` does in the analysis of
/// the dependency, so `total` is complete in both modes.
#[test]
fn cli_deep_mode_closes_a_sealed_trait_of_a_dependency() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let package = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n")
    };
    for (dir, manifest, lib) in [
        (
            "ws/a",
            package("a") + "[dependencies]\nshapes = { path = \"../../shapes\" }\n",
            "pub fn total(s: &[Box<dyn shapes::Shape>]) -> u32 { shapes::total_area(s) }\n",
        ),
        (
            "shapes",
            package("shapes"),
            r"mod private {
    pub trait Sealed {}
}

pub trait Shape: private::Sealed {
    fn area(&self) -> u32;
}

pub struct Square(pub u32);

impl private::Sealed for Square {}

impl Shape for Square {
    fn area(&self) -> u32 {
        self.0 * self.0
    }
}

pub struct Unit;

impl private::Sealed for Unit {}

impl Shape for Unit {
    fn area(&self) -> u32 {
        1
    }
}

pub fn total_area(shapes: &[Box<dyn Shape>]) -> u32 {
    shapes.iter().map(|s| s.area()).sum()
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
        let out = Command::new(cli_bin())
            .args(["check", "--mode", mode, "--workspace", "--format", "json"])
            .arg("--manifest-path")
            .arg(ws.join("Cargo.toml"))
            .output()
            .expect("run cargo-heapguard check");
        assert!(
            out.status.success(),
            "`check --mode {mode}` runs:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let total = report["crates"][0]["functions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["key"] == "total")
            .unwrap_or_else(|| panic!("{mode}: no `total` in {report}"));
        assert!(
            total["effects"]["incomplete"] == false && total["allocation_free"] == true,
            "{mode}: `total` is complete and allocation-free: {total}"
        );
    }
}
