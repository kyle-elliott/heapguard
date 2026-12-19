//! Crates that share a name, such as two versions of a dependency, and a module named like a
//! dependency: each keeps its own effects, the summary of a workspace member stands only for its
//! own crate, and the keys that tell their functions apart depend only on the code.

use super::cli_bin;
use std::fmt::Write;
use std::fs;
use std::path::Path;
use std::process::Command;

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
                f["display_name"].as_str().unwrap().to_owned(),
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
            .filter(|f| f["display_name"] == "through_v1")
            .flat_map(|f| f["primary_witness"].as_array().into_iter().flatten())
            .take(3)
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert_eq!(
            witness,
            ["through_v1", "w1::call", "foo::make"],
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
/// instances of `hold` over the `Thing` of two versions of `foo`, which print alike and differ by
/// the hash of their crates, and those of the instances of `helper` over the closure of two
/// instances of `each`.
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
    let things = keys
        .iter()
        .filter(|key| key.starts_with("hold::<foo::Thing>#"))
        .count();
    assert_eq!(
        things, 2,
        "an instance of `hold` for each `Thing`: {keys:#?}"
    );
    for each in ["u8", "u16"] {
        let helper = format!("helper::<{each}, {{closure@each::<{each}>::{{closure#0}}}}>");
        assert!(
            keys.iter().any(|key| key.starts_with(&helper)),
            "an instance `{helper}`: {keys:#?}"
        );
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
/// of `app` keep the keys that 0.1.3 gives them; the `size` of the impl for the `Thing` of `dep`
/// ends in a hash.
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
                ("<dep::Thing as Size>::size".to_owned(), false),
                ("<dep::Thing as Size>::size".to_owned(), true),
                ("dep::make".to_owned(), true),
                ("second::<A, B>".to_owned(), false),
                ("second::<dep::Thing, dep::Thing>".to_owned(), false),
                ("second::<dep::Thing, dep::Thing>".to_owned(), true),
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
        let mut keys: Vec<&str> = report["crates"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|krate| krate["crate_name"] == "app")
            .flat_map(|krate| krate["functions"].as_array().unwrap())
            .map(|f| {
                let key = f["key"].as_str().unwrap();
                // The hash itself, without its value.
                key.find('#').map_or(key, |hash| &key[..=hash])
            })
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "<dep::Thing as Size>::size",
                "<dep::Thing as Size>::size#",
                "dep::make",
                "second::<A, B>",
                "second::<dep::Thing, dep::Thing>#",
                "second::<dep::Thing, dep::Thing>#",
                "second_dep",
                "second_local",
                "size_dep",
                "size_local",
                "through_dep",
                "through_local"
            ],
            "only the items that name `Thing` of `dep` have a hash, `{}` first: {report}",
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
