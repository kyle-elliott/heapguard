//! A crate named like a dependency of the standard library (`hashbrown`, `libc`): its keys name it
//! by its name alone, whatever its version, and the standard library's copy by `hashbrown@std`;
//! two versions of it keep the labels that tell them apart.

use super::{app_allocation_free, app_witness, write_lib};
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The version of the standard library's own `hashbrown` in the toolchain of the tests: the
/// directory of its root file, which the metadata in its `libhashbrown-*.rlib` records
/// (`…/hashbrown-0.17.1/src/lib.rs`).
fn std_hashbrown_version() -> String {
    let out = Command::new("rustc")
        .args(["--print", "target-libdir"])
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")))
        .output()
        .expect("run `rustc --print target-libdir`");
    assert!(out.status.success(), "`rustc --print target-libdir` runs");
    let libdir = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
    for entry in fs::read_dir(&libdir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy();
        if !(name.starts_with("libhashbrown-") && name.ends_with(".rlib")) {
            continue;
        }
        let bytes = fs::read(&path).unwrap();
        let version = String::from_utf8_lossy(&bytes)
            .split("/hashbrown-")
            .skip(1)
            .find_map(|after| {
                let len = after.len()
                    - after
                        .trim_start_matches(|c: char| c == '.' || c.is_ascii_digit())
                        .len();
                after[len..]
                    .starts_with("/src/lib.rs")
                    .then(|| after[..len].to_owned())
            });
        if let Some(version) = version {
            return version;
        }
    }
    panic!(
        "no `libhashbrown-*.rlib` in {} records its root file",
        libdir.display()
    );
}

/// kyle-elliott/heapguard#83: a dependency named like a crate of the standard library's own
/// dependencies keeps its name in the keys of the instances over its types, whatever its version:
/// `hashbrown` of another version than the standard library's copy and of that version, and
/// `libc`, on which `std` depends publicly. The frames of the standard library's copy of
/// `hashbrown` name it `hashbrown@std` beside a dependency `hashbrown`, and `hashbrown` alone.
/// Two versions of the dependency, one of them that of the standard library's copy, are told
/// apart by their directories alone.
#[test]
fn cli_crates_named_like_dependencies_of_std_keep_their_names() {
    let std_version = std_hashbrown_version();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    for (package, version) in [
        ("hashbrown", "0.1.0"),
        ("hashbrown", std_version.as_str()),
        ("libc", "0.1.0"),
    ] {
        write_lib(
            &root.join(format!("{package}-{version}")),
            package,
            version,
            "",
            "pub struct Map<K, V>(pub Vec<(K, V)>);\n",
        );
    }
    let items = "fn hold<T>(t: T) -> usize {\n    drop(t);\n    0\n}\n\n\
                 #[derive(Hash, Eq)]\npub struct BoxedKey(pub u64);\n\n\
                 impl PartialEq for BoxedKey {\n    fn eq(&self, other: &Self) -> bool {\n        \
                 Box::new(self.0) == Box::new(other.0)\n    }\n}\n\n\
                 pub fn get(map: &std::collections::HashMap<BoxedKey, u64>) -> Option<u64> {\n    \
                 map.get(&BoxedKey(1)).copied()\n}\n";
    let label = |version: &str| format!("hashbrown@hashbrown-{version}");
    for (dependencies, labels, std_copy) in [
        (
            vec![("hashbrown", "hashbrown", "0.1.0")],
            vec!["hashbrown".to_owned()],
            "hashbrown@std",
        ),
        (
            vec![("hashbrown", "hashbrown", std_version.as_str())],
            vec!["hashbrown".to_owned()],
            "hashbrown@std",
        ),
        (
            vec![
                ("h1", "hashbrown", "0.1.0"),
                ("h2", "hashbrown", std_version.as_str()),
            ],
            vec![label("0.1.0"), label(&std_version)],
            "hashbrown@std",
        ),
        (
            vec![("libc", "libc", "0.1.0")],
            vec!["libc".to_owned()],
            "hashbrown",
        ),
    ] {
        let mut manifest = "[dependencies]\n".to_owned();
        let mut source = items.to_owned();
        for (name, package, version) in &dependencies {
            writeln!(
                manifest,
                "{name} = {{ package = \"{package}\", path = \"../{package}-{version}\" }}"
            )
            .unwrap();
            write!(
                source,
                "\npub fn hold_{name}(m: {name}::Map<u8, u8>) -> usize {{\n    hold(m)\n}}\n"
            )
            .unwrap();
        }
        write_lib(
            &root.join("app"),
            "app",
            "0.1.0",
            &format!("{manifest}\n[workspace]"),
            &source,
        );
        let (functions, report) = app_allocation_free(&root.join("app/Cargo.toml"), "deep");
        let holds: Vec<&str> = functions
            .iter()
            .map(|(key, _)| key.as_str())
            .filter(|key| key.starts_with("hold::<") && key.ends_with("::Map<u8, u8>>"))
            .collect();
        let mut expected: Vec<String> = labels
            .iter()
            .map(|label| format!("hold::<{label}::Map<u8, u8>>"))
            .collect();
        expected.sort();
        assert_eq!(holds, expected, "{dependencies:?}: {report}");
        let witness = app_witness(&report, "get");
        assert!(
            witness
                .iter()
                .any(|frame| frame.starts_with(&format!("{std_copy}::HashMap::"))),
            "the standard library's copy is `{std_copy}`, {dependencies:?}: {witness:#?}"
        );
        assert!(
            witness.iter().all(|frame| frame
                .match_indices("hashbrown@")
                .all(|(at, _)| frame[at..].starts_with("hashbrown@std::"))),
            "only the standard library's copy has a label, {dependencies:?}: {witness:#?}"
        );
    }
}
