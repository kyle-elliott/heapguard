//! Crates that share a name, such as two versions of a dependency or two workspace members with
//! one `[lib] name`, and a module named like a dependency: each keeps its own effects and its own
//! report, the summary of a workspace member stands only for its own crate, and the keys that tell
//! their functions apart depend only on the code.

use super::cli_bin;
use std::fmt::Write;
use std::fs;
use std::path::Path;
use std::process::Command;

mod impl_headers;
mod std_copies;

/// Writes the library crate `name` at `version` to `dir`, with the manifest lines `tail` after its
/// package and the source `lib`.
fn write_lib(dir: &Path, name: &str, version: &str, tail: &str, lib: &str) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        format!(
            "[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2024\"\n{tail}\n"
        ),
    )
    .unwrap();
    fs::write(dir.join("src/lib.rs"), lib).unwrap();
}

/// The functions of the crate `app` in the JSON report of `check --mode <mode>` of the workspace
/// of `manifest`: their names, sorted, and whether each is allocation-free; and the report.
fn app_allocation_free(manifest: &Path, mode: &str) -> (Vec<(String, bool)>, serde_json::Value) {
    let out = Command::new(cli_bin())
        .args(["check", "--mode", mode, "--workspace", "--format", "json"])
        .arg("--manifest-path")
        .arg(manifest)
        .output()
        .expect("run cargo-heapguard check");
    assert!(
        out.status.success(),
        "`check` runs:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("JSON report");
    let mut functions: Vec<(String, bool)> = report["crates"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|krate| krate["crate_name"] == "app")
        .flat_map(|krate| krate["functions"].as_array().unwrap())
        .map(|f| {
            (
                f["key"].as_str().unwrap().to_owned(),
                f["allocation_free"] == true,
            )
        })
        .collect();
    functions.sort();
    (functions, report)
}

/// kyle-elliott/heapguard#66: two versions of `foo` outside the workspace, each reached through a
/// wrapper, print their `make` alike, and each keeps its own effects in either order of the
/// callers: `make` of version 1 allocates, that of version 2 does not. The witness names `make` by
/// its path.
#[test]
fn cli_two_versions_of_a_crate_keep_their_own_effects() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    for (dir, version, lib) in [
        (
            "foo1",
            "1.0.0",
            "pub fn make() -> usize {\n    vec![1u8, 2, 3].len()\n}\n",
        ),
        ("foo2", "2.0.0", "pub fn make() -> usize {\n    3\n}\n"),
    ] {
        write_lib(&root.join(dir), "foo", version, "", lib);
    }
    for (wrapper, foo) in [("w1", "foo1"), ("w2", "foo2")] {
        write_lib(
            &root.join(wrapper),
            wrapper,
            "0.1.0",
            &format!("[dependencies]\nfoo = {{ path = \"../{foo}\" }}"),
            "pub fn call() -> usize {\n    foo::make()\n}\n",
        );
    }
    let app = "[dependencies]\nw1 = { path = \"../w1\" }\nw2 = { path = \"../w2\" }\n\n[workspace]";
    write_lib(&root.join("app"), "app", "0.1.0", app, "");
    let through = |v: u8| format!("pub fn through_v{v}() -> usize {{\n    w{v}::call()\n}}\n");
    for order in [[1, 2], [2, 1]] {
        let source: String = order.into_iter().map(through).collect();
        fs::write(root.join("app/src/lib.rs"), source).unwrap();
        let (functions, report) = app_allocation_free(&root.join("app/Cargo.toml"), "deep");
        assert_eq!(
            functions,
            [
                ("through_v1".to_owned(), false),
                ("through_v2".to_owned(), true)
            ],
            "`through_v1` allocates and `through_v2` does not, `through_v{}` first: {report}",
            order[0]
        );
        let witness: Vec<&str> = report["crates"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|krate| krate["functions"].as_array().unwrap())
            .filter(|f| f["key"] == "through_v1")
            .flat_map(|f| f["primary_witness"].as_array().into_iter().flatten())
            .take(3)
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert_eq!(
            witness,
            ["through_v1", "w1::call", "foo@foo1::make"],
            "`through_v{}` first: {report}",
            order[0]
        );
    }
}

/// The keys of the functions of the crate `app` in the JSON report of `check --mode deep` of the
/// workspace of `manifest`, sorted, with `rustflags` as `RUSTFLAGS`.
fn app_keys(manifest: &Path, rustflags: &str) -> Vec<String> {
    let out = Command::new(cli_bin())
        .args(["check", "--mode", "deep", "--workspace", "--format", "json"])
        .arg("--manifest-path")
        .arg(manifest)
        .env("RUSTFLAGS", rustflags)
        .output()
        .expect("run cargo-heapguard check");
    assert!(
        out.status.success(),
        "`check` runs with `RUSTFLAGS={rustflags}`:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("JSON report");
    let mut keys: Vec<String> = report["crates"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|krate| krate["crate_name"] == "app")
        .flat_map(|krate| krate["functions"].as_array().unwrap())
        .map(|f| f["key"].as_str().unwrap().to_owned())
        .collect();
    keys.sort();
    keys
}

/// kyle-elliott/heapguard#71: the keys of a report depend only on the code, not on the
/// `-C metadata` of the crates, which changes with the build of HeapGuard: the keys of the
/// instances of `hold` over the `Thing` of two versions of `foo`, which name each `foo` by the end
/// of the path of its root file, and those of the instances of `helper` over the closure of two
/// instances of `each`, which name the closure by its path.
#[test]
fn cli_keys_stay_under_another_crate_metadata() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    for (dir, version) in [("foo1", "1.0.0"), ("foo2", "2.0.0")] {
        write_lib(
            &root.join(dir),
            "foo",
            version,
            "",
            "pub struct Thing(pub u8);\n",
        );
    }
    for (wrapper, foo) in [("w1", "foo1"), ("w2", "foo2")] {
        write_lib(
            &root.join(wrapper),
            wrapper,
            "0.1.0",
            &format!("[dependencies]\nfoo = {{ path = \"../{foo}\" }}"),
            "pub fn thing() -> foo::Thing {\n    foo::Thing(1)\n}\n",
        );
    }
    write_lib(
        &root.join("app"),
        "app",
        "0.1.0",
        "[dependencies]\nw1 = { path = \"../w1\" }\nw2 = { path = \"../w2\" }\n\n[workspace]",
        "fn hold<T>(t: T) -> usize {\n    drop(t);\n    0\n}\n\n\
         pub fn hold_v1() -> usize {\n    hold(w1::thing())\n}\n\n\
         pub fn hold_v2() -> usize {\n    hold(w2::thing())\n}\n\n\
         pub fn helper<T, F: Fn(&T) -> T>(f: F, v: &[T]) -> Vec<T> {\n    \
         v.iter().map(f).collect()\n}\n\n\
         pub fn each<T: Clone>(v: &[T]) -> Vec<T> {\n    helper(|x: &T| x.clone(), v)\n}\n\n\
         pub fn bytes(v: &[u8]) -> Vec<u8> {\n    each(v)\n}\n\n\
         pub fn words(v: &[u16]) -> Vec<u16> {\n    each(v)\n}\n",
    );
    let manifest = root.join("app/Cargo.toml");
    let keys = app_keys(&manifest, "-C metadata=x");
    for key in [
        "hold::<foo@foo1::Thing>",
        "hold::<foo@foo2::Thing>",
        "helper::<u8, {closure@each::<u8>::{closure#0}}>",
        "helper::<u16, {closure@each::<u16>::{closure#0}}>",
    ] {
        assert!(keys.iter().any(|k| k == key), "a key `{key}`: {keys:#?}");
    }
    assert_eq!(
        app_keys(&manifest, "-C metadata=y"),
        keys,
        "another `-C metadata` keeps the keys"
    );
}

/// kyle-elliott/heapguard#73: a module `dep` of `app` prints its `make` like the `make` of the
/// dependency `dep`, and its `Thing` like the `Thing` of `dep`, so the `size` of the impls of a
/// trait of `app` for both prints alike too. Each keeps its own effects in either order of the
/// callers: those of the dependency allocate, those of the module do not, also as the second of
/// two arguments of a generic function that prints alike whichever `Thing` comes first. The items
/// of `app` keep the keys that 0.1.3 gives them; the items of the crate `dep` start with `::`
/// (`::dep::make`, `<::dep::Thing as Size>::size`).
#[test]
fn cli_module_named_like_a_dependency_keeps_its_own_effects() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    write_lib(
        &root.join("dep"),
        "dep",
        "0.1.0",
        "",
        "pub fn make() -> usize {\n    vec![1u8, 2, 3].len()\n}\n\npub struct Thing;\n",
    );
    write_lib(
        &root.join("app"),
        "app",
        "0.1.0",
        "[dependencies]\ndep = { path = \"../dep\" }",
        "",
    );
    let items = "mod dep {\n    pub fn make() -> usize {\n        3\n    }\n\n    pub struct Thing;\n}\n\n\
                 pub trait Size {\n    fn size(&self) -> usize;\n}\n\n\
                 impl Size for self::dep::Thing {\n    fn size(&self) -> usize {\n        3\n    }\n}\n\n\
                 impl Size for ::dep::Thing {\n    fn size(&self) -> usize {\n        \
                 vec![1u8, 2, 3].len()\n    }\n}\n\n\
                 fn second<A, B: Size>(_a: A, b: B) -> usize {\n    b.size()\n}\n";
    let dep_callers = [
        ("through_dep", "::dep::make()"),
        ("size_dep", "::dep::Thing.size()"),
        ("second_dep", "second(self::dep::Thing, ::dep::Thing)"),
    ];
    let local_callers = [
        ("through_local", "self::dep::make()"),
        ("size_local", "self::dep::Thing.size()"),
        ("second_local", "second(::dep::Thing, self::dep::Thing)"),
    ];
    for (first, second) in [(dep_callers, local_callers), (local_callers, dep_callers)] {
        let mut source = items.to_owned();
        for (name, call) in first.into_iter().chain(second) {
            write!(source, "\npub fn {name}() -> usize {{\n    {call}\n}}\n").unwrap();
        }
        fs::write(root.join("app/src/lib.rs"), source).unwrap();
        let (functions, report) = app_allocation_free(&root.join("Cargo.toml"), "deep");
        assert_eq!(
            functions,
            [
                ("<::dep::Thing as Size>::size".to_owned(), false),
                ("<dep::Thing as Size>::size".to_owned(), true),
                ("dep::make".to_owned(), true),
                ("second::<::dep::Thing, dep::Thing>".to_owned(), true),
                ("second::<A, B>".to_owned(), false),
                ("second::<dep::Thing, ::dep::Thing>".to_owned(), false),
                ("second_dep".to_owned(), false),
                ("second_local".to_owned(), true),
                ("size_dep".to_owned(), false),
                ("size_local".to_owned(), true),
                ("through_dep".to_owned(), false),
                ("through_local".to_owned(), true)
            ],
            "the callers through the crate `dep` allocate, `{}` first: {report}",
            first[0].0
        );
        let witness: Vec<&str> = report["crates"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|krate| krate["functions"].as_array().unwrap())
            .filter(|f| f["key"] == "through_dep")
            .flat_map(|f| f["primary_witness"].as_array().into_iter().flatten())
            .take(2)
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert_eq!(
            witness,
            ["through_dep", "::dep::make"],
            "the witness names the `make` of the crate `dep`, `{}` first: {report}",
            first[0].0
        );
    }
}

/// kyle-elliott/heapguard#73: a dependency that `extern crate other as helper;` renames at the
/// root of `app` prints its `make` like the `make` in the function `helper` of `app`, and each
/// keeps its own effects in either order of the functions: `make` of `other` allocates, that of
/// `helper` does not.
#[test]
fn cli_crate_renamed_like_a_local_item_keeps_its_own_effects() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    write_lib(
        &root.join("other"),
        "other",
        "0.1.0",
        "",
        "pub fn make() -> usize {\n    vec![1u8, 2, 3].len()\n}\n",
    );
    write_lib(
        &root.join("app"),
        "app",
        "0.1.0",
        "[dependencies]\nother = { path = \"../other\" }",
        "",
    );
    let helper =
        "pub fn helper() -> usize {\n    fn make() -> usize {\n        3\n    }\n    make()\n}\n";
    let through_other = "pub fn through_other() -> usize {\n    helper::make()\n}\n";
    for (first, second) in [(helper, through_other), (through_other, helper)] {
        fs::write(
            root.join("app/src/lib.rs"),
            format!("extern crate other as helper;\n\n{first}\n{second}"),
        )
        .unwrap();
        let (functions, report) = app_allocation_free(&root.join("Cargo.toml"), "deep");
        assert_eq!(
            functions,
            [
                ("helper".to_owned(), true),
                ("helper::make".to_owned(), true),
                ("through_other".to_owned(), false)
            ],
            "`through_other` allocates through `make` of `other`, `helper` first: {}: {report}",
            first == helper
        );
    }
}

/// kyle-elliott/heapguard#66: the summary of the workspace member `foo` stands for its own `make`,
/// not for the `make` of another version of `foo` outside the workspace, which allocates.
#[test]
fn cli_summary_cache_stands_only_for_its_own_crate() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ws = tmp.path().join("ws");
    let ext = tmp.path().join("ext");
    fs::create_dir_all(&ws).unwrap();
    fs::write(
        ws.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\", \"foo\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    write_lib(
        &ext.join("foo1"),
        "foo",
        "1.0.0",
        "",
        "pub fn make() -> usize {\n    vec![1u8, 2, 3].len()\n}\n",
    );
    write_lib(
        &ext.join("w1"),
        "w1",
        "0.1.0",
        "[dependencies]\nfoo = { path = \"../foo1\" }",
        "pub fn call() -> usize {\n    foo::make()\n}\n",
    );
    write_lib(
        &ws.join("foo"),
        "foo",
        "2.0.0",
        "",
        "pub fn make() -> usize {\n    3\n}\n",
    );
    write_lib(
        &ws.join("app"),
        "app",
        "0.1.0",
        "[dependencies]\nfoo = { path = \"../foo\" }\nw1 = { path = \"../../ext/w1\" }",
        "pub fn through_v1() -> usize {\n    w1::call()\n}\n\n\
         pub fn through_v2() -> usize {\n    foo::make()\n}\n",
    );
    let (functions, report) = app_allocation_free(&ws.join("Cargo.toml"), "deep");
    assert_eq!(
        functions,
        [
            ("through_v1".to_owned(), false),
            ("through_v2".to_owned(), true)
        ],
        "`through_v1` allocates through `make` of `foo` 1: {report}"
    );
}

/// Writes the files of `files` under `root`, each at its path.
fn write_files(root: &Path, files: &[(&str, &str)]) {
    for (path, content) in files {
        let path = root.join(path);
        fs::create_dir_all(path.parent().expect("parent")).unwrap();
        fs::write(path, content).unwrap();
    }
}

/// The report of `check` of the workspace of `manifest` with the options `args`, which name the
/// JSON file `-o <root>/report.json`, and what it printed on stdout.
fn check_workspace(root: &Path, args: &[&str]) -> (serde_json::Value, String) {
    let report_path = root.join("report.json");
    let out = Command::new(cli_bin())
        .args(["check", "--workspace"])
        .args(args)
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .arg("-o")
        .arg(&report_path)
        .output()
        .expect("run cargo-heapguard check");
    assert!(
        out.status.success(),
        "`check` runs:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = serde_json::from_str(&fs::read_to_string(&report_path).expect("read the report"))
        .expect("JSON report");
    (report, String::from_utf8_lossy(&out.stdout).into_owned())
}

/// kyle-elliott/heapguard#72: each crate of a workspace keeps a report of its own where two members
/// give their libraries or their binaries one name (`[lib] name = "shared"`, `[[bin]] name =
/// "tool"`), and where the library, the binary, their unit tests, an example, an integration test
/// and a bench of a package share its name. The summary table tells them apart, and a member that
/// depends on both `shared` reads the summary cache of each: `third` allocates through `first`,
/// and `fourth` is allocation-free through `second`, though the procedural macro `m` of `a3` uses
/// `a2` as well, so that Cargo compiles `a2` twice.
#[test]
fn cli_crates_that_share_a_name_keep_their_own_reports() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let bin = |function: &str| {
        format!(
            "fn {function}() -> Box<u8> {{\n    Box::new(1)\n}}\n\nfn main() {{\n    let _ = {function}();\n}}\n"
        )
    };
    let tool = |package: &str| {
        format!(
            "[package]\nname = \"{package}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[[bin]]\nname = \"tool\"\npath = \"src/main.rs\"\n"
        )
    };
    let (in_bin, in_example, in_bench, one, two, t1, t2) = (
        bin("in_bin"),
        bin("in_example"),
        bin("in_bench"),
        bin("one"),
        bin("two"),
        tool("t1"),
        tool("t2"),
    );
    write_files(
        root,
        &[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"a1\", \"a2\", \"a3\", \"m\", \"p\", \"t1\", \"t2\"]\n\
                 resolver = \"3\"\n",
            ),
            ("p/src/main.rs", &in_bin),
            ("p/examples/p.rs", &in_example),
            ("p/benches/p.rs", &in_bench),
            (
                "p/tests/p.rs",
                "fn in_test() -> u8 {\n    1\n}\n\n#[test]\nfn t() {\n    let _ = in_test();\n}\n",
            ),
            ("t1/Cargo.toml", &t1),
            ("t1/src/main.rs", &one),
            ("t2/Cargo.toml", &t2),
            ("t2/src/main.rs", &two),
        ],
    );
    let shared = "[lib]\nname = \"shared\"";
    let first = "pub fn first() -> Vec<u8> {\n    vec![1]\n}\n";
    write_lib(&root.join("a1"), "a1", "0.1.0", shared, first);
    let second = "pub fn second() -> u8 {\n    2\n}\n";
    write_lib(&root.join("a2"), "a2", "0.1.0", shared, second);
    write_lib(
        &root.join("a3"),
        "a3",
        "0.1.0",
        "[dependencies]\nshared = { path = \"../a1\", package = \"a1\" }\n\
         s2 = { path = \"../a2\", package = \"a2\" }\nm = { path = \"../m\" }",
        "pub fn third() -> Vec<u8> {\n    shared::first()\n}\n\n\
         pub fn fourth() -> u8 {\n    s2::second()\n}\n",
    );
    write_lib(
        &root.join("m"),
        "m",
        "0.1.0",
        "[lib]\nproc-macro = true\n\n[dependencies]\ns2 = { path = \"../a2\", package = \"a2\" }",
        "#[proc_macro]\npub fn same(input: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \
         let _ = s2::second();\n    input\n}\n",
    );
    let bench = "[[bench]]\nname = \"p\"\nharness = false\ntest = true";
    write_lib(&root.join("p"), "p", "0.1.0", bench, "pub fn in_lib() {}\n");

    let (report, stdout) = check_workspace(
        root,
        &[
            "--lib",
            "--bins",
            "--tests",
            "--examples",
            "--format",
            "summary",
        ],
    );
    let crates = report["crates"].as_array().expect("crates");
    let functions: Vec<(&str, &str, &str, Vec<&str>)> = crates
        .iter()
        .map(|krate| {
            let mut names: Vec<&str> = krate["functions"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|f| f["key"].as_str())
                .filter(|&name| !matches!(name, "main" | "main#test"))
                .collect();
            names.sort_unstable();
            let field = |name: &str| krate[name].as_str().unwrap();
            (
                field("package"),
                field("crate_name"),
                field("target_kind"),
                names,
            )
        })
        .collect();
    let expected: Vec<(&str, &str, &str, Vec<&str>)> = [
        ("a3", "a3", "lib", &["fourth", "third"][..]),
        ("a3", "a3", "lib_test", &["fourth", "third"]),
        ("m", "m", "lib", &["same"]),
        ("m", "m", "lib_test", &["same"]),
        ("p", "p", "lib", &["in_lib"]),
        ("p", "p", "lib_test", &["in_lib"]),
        ("p", "p", "bin", &["in_bin"]),
        ("p", "p", "bin_test", &["in_bin"]),
        ("p", "p", "example", &["in_example"]),
        ("p", "p", "test", &["in_test", "t"]),
        ("p", "p", "bench", &["in_bench"]),
        ("a1", "shared", "lib", &["first"]),
        ("a1", "shared", "lib_test", &["first"]),
        ("a2", "shared", "lib", &["second"]),
        ("a2", "shared", "lib_test", &["second"]),
        ("t1", "tool", "bin", &["one"]),
        ("t1", "tool", "bin_test", &["one"]),
        ("t2", "tool", "bin", &["two"]),
        ("t2", "tool", "bin_test", &["two"]),
    ]
    .into_iter()
    .map(|(package, krate, kind, names)| (package, krate, kind, names.to_vec()))
    .collect();
    assert_eq!(functions, expected, "a report of each crate: {report}");

    let mut effects: Vec<(&str, bool, bool)> = crates
        .iter()
        .filter(|krate| {
            krate["target_kind"] == "lib"
                && matches!(krate["package"].as_str(), Some("a1" | "a2" | "a3"))
        })
        .flat_map(|krate| krate["functions"].as_array().unwrap())
        .map(|f| {
            (
                f["key"].as_str().unwrap(),
                f["allocation_free"] == true,
                f["effects"]["incomplete"] == true,
            )
        })
        .collect();
    effects.sort_unstable();
    assert_eq!(
        effects,
        [
            ("first", false, false),
            ("fourth", true, false),
            ("second", true, false),
            ("third", false, false),
        ],
        "each function with its own effects, through the cache of its own crate: {report}"
    );

    let labels: Vec<String> = stdout
        .lines()
        .skip_while(|line| !line.starts_with("Crate "))
        .skip(2)
        .take_while(|line| !line.starts_with("---"))
        .map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            // The label, then the seven counts.
            fields[..fields.len() - 7].join(" ")
        })
        .collect();
    assert_eq!(
        labels,
        [
            "a3",
            "a3 (lib test)",
            "m",
            "m (lib test)",
            "p",
            "p (lib test)",
            "p (bin)",
            "p (bin test)",
            "p (example)",
            "p (test)",
            "p (bench)",
            "shared (a1)",
            "shared (a1, lib test)",
            "shared (a2)",
            "shared (a2, lib test)",
            "tool (t1, bin)",
            "tool (t1, bin test)",
            "tool (t2, bin)",
            "tool (t2, bin test)",
        ],
        "the summary table:\n{stdout}"
    );
}

/// kyle-elliott/heapguard#72: two members with one `[lib] name` implement a trait of the workspace
/// with impls at one path, and `--closed-world` closes a `dyn` call over both: `run` allocates
/// through the impl of `a1` and changes an atomic through that of `a2`.
#[test]
fn cli_closed_world_closes_over_the_impls_of_members_that_share_a_name() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"codec\", \"a1\", \"a2\", \"app\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    let codec = "[dependencies]\ncodec = { path = \"../codec\" }";
    write_lib(
        &root.join("codec"),
        "codec",
        "0.1.0",
        "",
        "pub trait Codec {\n    fn encode(&self) -> usize;\n}\n",
    );
    write_lib(
        &root.join("app"),
        "app",
        "0.1.0",
        codec,
        "pub fn run(c: &dyn codec::Codec) -> usize {\n    c.encode()\n}\n",
    );
    let shared = format!("[lib]\nname = \"shared\"\n\n{codec}");
    for (member, encode) in [
        ("a1", "vec![1u8].len()"),
        (
            "a2",
            "COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)",
        ),
    ] {
        let lib = format!(
            "static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);\n\n\
             pub struct S;\n\nimpl codec::Codec for S {{\n    fn encode(&self) -> usize {{\n        \
             {encode}\n    }}\n}}\n"
        );
        write_lib(&root.join(member), member, "0.1.0", &shared, &lib);
    }

    let (report, _) = check_workspace(root, &["--closed-world", "--format", "json"]);
    let run = report["crates"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|krate| krate["crate_name"] == "app")
        .flat_map(|krate| krate["functions"].as_array().unwrap())
        .find(|f| f["key"] == "run")
        .unwrap_or_else(|| panic!("no `run`: {report}"));
    let has = |field: &serde_json::Value, flag: &str| {
        field
            .as_str()
            .is_some_and(|flags| flags.split(" | ").any(|f| f == flag))
    };
    assert!(
        has(&run["effects"]["may"], "ALLOCATE") && has(&run["extended_effects"], "ATOMIC"),
        "`run` allocates through `a1` and changes an atomic through `a2`: {run}"
    );
}

/// The primary witness of the function `key` of the crate `app` in `report`.
fn app_witness<'a>(report: &'a serde_json::Value, key: &str) -> Vec<&'a str> {
    report["crates"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|krate| krate["crate_name"] == "app")
        .flat_map(|krate| krate["functions"].as_array().unwrap())
        .filter(|f| f["key"] == key)
        .flat_map(|f| f["primary_witness"].as_array().into_iter().flatten())
        .filter_map(serde_json::Value::as_str)
        .collect()
}

/// An item of a dependency prints by its public path in its own crate, never through the
/// re-export of another crate (`pub use other::Thing as T;`, `pub use std::sync::Condvar;`), in
/// keys and in witnesses.
#[test]
fn cli_reexported_items_keep_the_paths_of_their_crates() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_lib(
        &root.join("other"),
        "other",
        "0.1.0",
        "",
        "pub struct Thing;\n\nimpl Thing {\n    pub fn make() -> Vec<u8> {\n        vec![1, 2, 3]\n    }\n}\n",
    );
    write_lib(
        &root.join("reexp"),
        "reexp",
        "0.1.0",
        "[dependencies]\nother = { path = \"../other\" }",
        "pub use other::Thing as T;\npub use std::sync::Condvar;\n",
    );
    write_lib(
        &root.join("app"),
        "app",
        "0.1.0",
        "[dependencies]\nreexp = { path = \"../reexp\" }\n\n[workspace]",
        "fn hold<X>(x: X) -> usize {\n    drop(x);\n    0\n}\n\n\
         pub fn hold_thing() -> usize {\n    hold(reexp::T)\n}\n\n\
         pub fn hold_condvar(c: &reexp::Condvar) -> usize {\n    hold(c)\n}\n\n\
         pub fn make_thing() -> usize {\n    reexp::T::make().len()\n}\n",
    );
    let (functions, report) = app_allocation_free(&root.join("app/Cargo.toml"), "deep");
    let keys: Vec<&str> = functions.iter().map(|(key, _)| key.as_str()).collect();
    for key in ["hold::<other::Thing>", "hold::<&std::sync::Condvar>"] {
        assert!(keys.contains(&key), "a key `{key}`: {report}");
    }
    assert_eq!(
        app_witness(&report, "make_thing")[..2],
        ["make_thing", "other::Thing::make"],
        "{report}"
    );
}

/// A `no_std` crate names the items of `core` and `alloc` by their paths in `std`, as a crate
/// that loads `std` does, whether or not a dependency loads `std`: its keys and witnesses stay the
/// same.
#[test]
fn cli_no_std_crate_keeps_its_names_whether_or_not_std_is_loaded() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_lib(
        &root.join("withstd"),
        "withstd",
        "0.1.0",
        "",
        "pub fn len(v: &[u8]) -> usize {\n    v.len()\n}\n",
    );
    let lib = "extern crate alloc;\n\nuse alloc::string::String;\nuse alloc::vec::Vec;\n\
               use core::fmt::Write;\n\n\
               pub fn push(v: &mut Vec<u8>) {\n    v.push(1);\n}\n\n\
               fn hold<T>(t: T) -> usize {\n    drop(t);\n    0\n}\n\n\
               pub fn hold_vec() -> usize {\n    hold(Vec::<u8>::new())\n}\n\n\
               pub fn format(out: &mut String, n: u8) -> core::fmt::Result {\n    \
               write!(out, \"{n}\")\n}\n\n\
               pub fn index(v: &[u8], i: usize) -> u8 {\n    v[i]\n}\n";
    let mut entries = Vec::new();
    for (dir, dependency, extra) in [
        ("alone", "", ""),
        (
            "beside_std",
            "withstd = { path = \"../withstd\" }",
            "extern crate withstd;\n",
        ),
    ] {
        write_lib(
            &root.join(dir),
            "app",
            "0.1.0",
            &format!("[dependencies]\n{dependency}\n\n[workspace]"),
            &format!("#![no_std]\n{extra}{lib}"),
        );
        let (_, report) = app_allocation_free(&root.join(dir).join("Cargo.toml"), "deep");
        assert!(
            app_witness(&report, "push").contains(&"std::vec::Vec::<u8>::push"),
            "`push` names `Vec` by its path in `std`, {dir}: {report}"
        );
        let mut functions: Vec<String> = report["crates"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|krate| krate["crate_name"] == "app")
            .flat_map(|krate| krate["functions"].as_array().unwrap())
            .map(|f| {
                format!(
                    "{} {} {} {}",
                    f["key"],
                    f["allocation_free"],
                    f["primary_witness"],
                    f["unknown_witness"]["frames"]
                )
            })
            .collect();
        functions.sort();
        entries.push(functions);
    }
    assert!(
        entries[0]
            .iter()
            .any(|entry| entry.starts_with("\"hold::<std::vec::Vec<u8>>\"")),
        "{entries:#?}"
    );
    assert_eq!(entries[0], entries[1], "the same names beside `std`");
}

/// The keys of a report are unique: the functions in the `const _` blocks that macros such as
/// derives generate are `_::helper`, `_#1::helper` and `_#2::helper`, each with its own effects;
/// the calls of a constructor from two generic functions, whose type parameters print alike
/// (`Wrap::<X>`), add no entry.
#[test]
fn cli_each_function_of_a_crate_has_a_key_of_its_own() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let mut source = String::new();
    for (index, body) in ["1", "vec![1u8].len()", "2"].into_iter().enumerate() {
        write!(
            source,
            "pub struct Kind{index};\n\n\
             const _: () = {{\n    fn helper() -> usize {{\n        {body}\n    }}\n\n    \
             impl Kind{index} {{\n        pub fn run(&self) -> usize {{\n            helper()\n        \
             }}\n    }}\n}};\n\n"
        )
        .unwrap();
    }
    source.push_str(
        "pub struct Wrap<T>(pub T);\n\n\
         pub fn wrap_one<X>(x: X) -> Wrap<X> {\n    Wrap(x)\n}\n\n\
         pub fn wrap_second<Y, X>(_y: &Y, x: X) -> Wrap<X> {\n    Wrap(x)\n}\n",
    );
    write_lib(&root.join("app"), "app", "0.1.0", "[workspace]", &source);
    let (functions, report) = app_allocation_free(&root.join("app/Cargo.toml"), "deep");
    assert_eq!(
        functions,
        [
            ("Kind0::run".to_owned(), true),
            ("Kind1::run".to_owned(), false),
            ("Kind2::run".to_owned(), true),
            ("_#1::helper".to_owned(), false),
            ("_#2::helper".to_owned(), true),
            ("_::helper".to_owned(), true),
            ("wrap_one::<X>".to_owned(), true),
            ("wrap_second::<Y, X>".to_owned(), true),
        ],
        "{report}"
    );
}

/// An item of a module in the body of a method prints after the path of that method
/// (`<Job as Run>::run::steps::Step::size`), as an item of the body itself does, never by the impl
/// that holds the method.
#[test]
fn cli_items_of_modules_in_method_bodies_print_after_the_method() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_lib(
        &root.join("app"),
        "app",
        "0.1.0",
        "[workspace]",
        "pub trait Run {\n    fn run(&self) -> usize;\n}\n\npub struct Job;\n\n\
         impl Run for Job {\n    fn run(&self) -> usize {\n        mod steps {\n            \
         pub struct Step;\n\n            impl Step {\n                \
         pub fn size(&self) -> usize {\n                    vec![1u8].len()\n                \
         }\n            }\n        }\n        steps::Step.size()\n    }\n}\n\n\
         impl Job {\n    pub fn plain(&self) -> usize {\n        mod parts {\n            \
         pub fn count() -> usize {\n                2\n            }\n        }\n        \
         parts::count()\n    }\n}\n",
    );
    let (functions, report) = app_allocation_free(&root.join("app/Cargo.toml"), "deep");
    assert_eq!(
        functions,
        [
            ("<Job as Run>::run".to_owned(), false),
            ("<Job as Run>::run::steps::Step::size".to_owned(), false),
            ("Job::plain".to_owned(), true),
            ("Job::plain::parts::count".to_owned(), true),
        ],
        "{report}"
    );
}

/// Keys print no lifetimes, also not in the parameter of an `impl Trait` argument, which rustc
/// names by its bounds as the source writes them, and print a `dyn` type of a closure trait with
/// its arguments in parentheses, as the source writes it.
#[test]
fn cli_keys_print_closure_traits_as_written_and_no_lifetimes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_lib(
        &root.join("app"),
        "app",
        "0.1.0",
        "[workspace]",
        "fn hold<X>(x: X) -> usize {\n    drop(x);\n    0\n}\n\n\
         pub fn count<'e>(items: impl IntoIterator<Item = &'e u8> + 'e) -> usize {\n    \
         items.into_iter().count()\n}\n\n\
         pub fn hold_fn_mut() -> usize {\n    \
         let f: Box<dyn FnMut(u8)> = Box::new(|_| {});\n    hold(f)\n}\n\n\
         pub fn hold_fn() -> usize {\n    \
         let g: Box<dyn Fn(&u8, u8) -> usize> = Box::new(|_, n| usize::from(n));\n    \
         hold(g)\n}\n",
    );
    let (functions, report) = app_allocation_free(&root.join("app/Cargo.toml"), "deep");
    assert!(
        functions
            .iter()
            .any(|(key, _)| key == "count::<impl IntoIterator<Item = &u8>>"),
        "{functions:#?}"
    );
    for (function, instance) in [
        (
            "hold_fn_mut",
            "hold::<std::boxed::Box<dyn std::ops::FnMut(u8)>>",
        ),
        (
            "hold_fn",
            "hold::<std::boxed::Box<dyn std::ops::Fn(&u8, u8) -> usize>>",
        ),
    ] {
        assert_eq!(
            app_witness(&report, function).get(1),
            Some(&instance),
            "{report}"
        );
    }
}

/// The methods of two impls of one trait for one type under specialization, whose headers print
/// alike, have keys of their own: the most general impl's `fill`, and `fill#1` of the impl that
/// specializes it, each with its own effects.
#[test]
fn cli_methods_of_specializing_impls_have_keys_of_their_own() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_lib(
        &root.join("app"),
        "app",
        "0.1.0",
        "[workspace]",
        "#![feature(specialization)]\n#![allow(incomplete_features)]\n\n\
         pub struct Wrap<T>(pub Vec<T>);\n\n\
         pub trait Fill {\n    fn fill(&self) -> usize;\n}\n\n\
         impl<T: Copy> Fill for Wrap<T> {\n    fn fill(&self) -> usize {\n        self.0.len()\n    }\n}\n\n\
         impl<T: Clone> Fill for Wrap<T> {\n    default fn fill(&self) -> usize {\n        \
         self.0.clone().len()\n    }\n}\n",
    );
    let (functions, report) = app_allocation_free(&root.join("app/Cargo.toml"), "deep");
    assert_eq!(
        functions,
        [
            ("<Wrap<T> as Fill>::fill".to_owned(), false),
            ("<Wrap<T> as Fill>::fill#1".to_owned(), true),
        ],
        "{report}"
    );
}
