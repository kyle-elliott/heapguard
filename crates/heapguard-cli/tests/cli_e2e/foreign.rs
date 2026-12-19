//! The foreign functions of the data of the C libraries: the SIMD kernels of `blake3`, the stack
//! pointer read of `psm` and the system calls of `libc`, which use no heap, and the functions of
//! Python's C API that allocate from Python's allocator, without an assumption.

use super::cli_bin;
use std::fs;
use std::process::Command;

/// kyle-elliott/heapguard#20: the SIMD kernels of `blake3`, foreign functions without a body, hash
/// caller buffers: a caller passes `--assert-alloc-free` without an assumption.
#[test]
fn cli_blake3_simd_kernel_is_allocation_free() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"blake3\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        r#"unsafe extern "C" {
    fn blake3_compress_in_place_avx512(cv: *mut u32, block: *const u8, len: u8, counter: u64, flags: u8);
}

pub fn compress(cv: &mut [u32; 8], block: &[u8; 64]) {
    unsafe { blake3_compress_in_place_avx512(cv.as_mut_ptr(), block.as_ptr(), 64, 0, 0) }
}
"#,
    )
    .unwrap();
    let out = Command::new(cli_bin())
        .args(["check", "--mode", "fast", "--manifest-path"])
        .arg(root.join("Cargo.toml"))
        .args(["--format", "json", "--assert-alloc-free", "compress"])
        .output()
        .expect("run cargo-heapguard check");
    assert!(
        out.status.success(),
        "the blake3 kernel must not make `compress` unknown:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// kyle-elliott/heapguard#56: the functions of a dependency `libc` that wrap a system call use no
/// heap, so their callers are allocation-free and complete on Linux with glibc or musl, and keep
/// the `FFI` extended effect. A `libc` function that allocates (`strdup`) stays an unknown, and so
/// does every `libc` function on the other targets. A function matches by its name, whatever
/// module of `libc` declares it (`libc::unix::linux_like::linux::syscall`). The stack pointer read
/// of `psm` uses no heap on any target.
#[test]
fn cli_libc_system_calls_and_psm_stack_pointer_are_allocation_free() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"libc\", \"psm\", \"app\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    for (name, deps, lib) in [
        (
            "psm",
            "",
            r#"unsafe extern "C" {
    pub fn rust_psm_stack_pointer() -> *mut u8;
}
"#,
        ),
        (
            "libc",
            "",
            r#"pub mod unix {
    pub mod linux_like {
        pub mod linux {
            unsafe extern "C" {
                pub fn syscall(num: i64, ...) -> i64;
            }
        }
    }
}
pub use unix::linux_like::linux::syscall;

unsafe extern "C" {
    pub fn getsockopt(fd: i32, level: i32, name: i32, value: *mut u8, len: *mut u32) -> i32;
    pub fn epoll_ctl(epfd: i32, op: i32, fd: i32, event: *mut u64) -> i32;
    pub fn prctl(option: i32, ...) -> i32;
    pub fn strdup(s: *const u8) -> *mut u8;
}
"#,
        ),
        (
            "app",
            "libc = { path = \"../libc\" }\npsm = { path = \"../psm\" }\n",
            r#"pub fn receive_buffer(fd: i32) -> i32 {
    let mut value = [0u8; 4];
    let mut len = 4u32;
    unsafe { libc::getsockopt(fd, 1, 8, value.as_mut_ptr(), &mut len) };
    i32::from_ne_bytes(value)
}

pub fn thread_id() -> i64 {
    unsafe { libc::syscall(186) }
}

pub fn watch(epfd: i32, fd: i32) -> i32 {
    let mut event = 1u64;
    unsafe { libc::epoll_ctl(epfd, 1, fd, &mut event) }
}

pub fn name_thread() -> i32 {
    unsafe { libc::prctl(15, c"worker".as_ptr()) }
}

pub fn copy_name() -> *mut u8 {
    unsafe { libc::strdup(c"worker".as_ptr().cast()) }
}

pub fn stack_pointer() -> *mut u8 {
    unsafe { psm::rust_psm_stack_pointer() }
}
"#,
        ),
    ] {
        fs::create_dir_all(root.join(name).join("src")).unwrap();
        fs::write(
            root.join(name).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n{deps}"
            ),
        )
        .unwrap();
        fs::write(root.join(name).join("src/lib.rs"), lib).unwrap();
    }
    let out = Command::new(cli_bin())
        .args(["check", "--mode", "fast", "--manifest-path"])
        .arg(root.join("Cargo.toml"))
        .args(["--format", "json"])
        .output()
        .expect("run cargo-heapguard check");
    assert!(
        out.status.success(),
        "check failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("JSON report");
    let app = report["crates"]
        .as_array()
        .and_then(|crates| crates.iter().find(|krate| krate["crate_name"] == "app"))
        .unwrap_or_else(|| panic!("no crate `app` in {report}"));
    let reviewed = cfg!(all(
        target_os = "linux",
        any(target_env = "gnu", target_env = "musl")
    ));
    for (name, callee, heap_free) in [
        ("receive_buffer", "libc::getsockopt", reviewed),
        ("thread_id", "libc::syscall", reviewed),
        ("watch", "libc::epoll_ctl", reviewed),
        ("name_thread", "libc::prctl", reviewed),
        ("copy_name", "libc::strdup", false),
        ("stack_pointer", "psm::rust_psm_stack_pointer", true),
    ] {
        let entry = app["functions"]
            .as_array()
            .and_then(|functions| functions.iter().find(|f| f["key"] == name))
            .unwrap_or_else(|| panic!("no `{name}` in {app}"));
        assert_eq!(
            entry["allocation_free"], heap_free,
            "`{name}` calls `{callee}`: {entry}"
        );
        assert_eq!(
            entry["effects"]["incomplete"], !heap_free,
            "`{name}` calls `{callee}`: {entry}"
        );
        assert!(
            entry["extended_effects"]
                .as_str()
                .is_some_and(|effects| effects.contains("FFI")),
            "`{name}` calls `{callee}` through FFI: {entry}"
        );
        if !heap_free {
            let item = callee.rsplit("::").next().unwrap_or(callee);
            assert!(
                entry["unknown_witness"]["condition"] == "FFI boundary"
                    && entry["unknown_witness"]["frames"]
                        .as_array()
                        .and_then(|frames| frames.last())
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|frame| frame.ends_with(&format!("::{item} (FFI)"))),
                "`{name}` is unknown at `{callee}`: {entry}"
            );
        }
    }
}

/// kyle-elliott/heapguard#92: a function of Python's C API that allocates from Python's allocator
/// (`PyTuple_New`) is complete and allocates nothing from the heap where the crate that declares
/// it also declares `PyErr_GetRaisedException`, as `pyo3-ffi` does for Python 3.12 and later: its
/// caller passes `--assert-alloc-free` and carries the `FOREIGN_ALLOC` effect, on which
/// `--deny-foreign-alloc` fails the assertion. Declared by a crate without it, for an older Python
/// whose allocation may run the finalizers of a collection, the call stays unknown.
#[test]
fn cli_python_allocator_is_a_foreign_allocation_from_python_3_12() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"ffi312\", \"ffi311\", \"app\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    let gate = "    pub fn PyErr_GetRaisedException() -> *mut u8;\n";
    for (name, deps, lib) in [
        (
            "ffi312",
            "",
            format!(
                "unsafe extern \"C\" {{\n    pub fn PyTuple_New(size: isize) -> *mut u8;\n{gate}}}\n"
            ),
        ),
        (
            "ffi311",
            "",
            "unsafe extern \"C\" {\n    pub fn PyTuple_New(size: isize) -> *mut u8;\n}\n"
                .to_owned(),
        ),
        (
            "app",
            "ffi312 = { path = \"../ffi312\" }\nffi311 = { path = \"../ffi311\" }\n",
            "pub fn pair() -> *mut u8 {\n    unsafe { ffi312::PyTuple_New(2) }\n}\n\n\
             pub fn pair_before_3_12() -> *mut u8 {\n    unsafe { ffi311::PyTuple_New(2) }\n}\n"
                .to_owned(),
        ),
    ] {
        fs::create_dir_all(root.join(name).join("src")).unwrap();
        fs::write(
            root.join(name).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n{deps}"
            ),
        )
        .unwrap();
        fs::write(root.join(name).join("src/lib.rs"), lib).unwrap();
    }
    let check = |gate: &[&str]| {
        Command::new(cli_bin())
            .args(["check", "--mode", "fast", "--manifest-path"])
            .arg(root.join("Cargo.toml"))
            .args(["--format", "json", "--assert-alloc-free", "app::pair"])
            .args(gate)
            .output()
            .expect("run cargo-heapguard check")
    };
    let out = check(&[]);
    assert!(
        out.status.success(),
        "Python's allocator must not fail the assertion:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("JSON report");
    let entry = |key: &str| {
        report["crates"]
            .as_array()
            .and_then(|crates| crates.iter().find(|krate| krate["crate_name"] == "app"))
            .and_then(|app| app["functions"].as_array())
            .and_then(|functions| functions.iter().find(|f| f["key"] == key))
            .unwrap_or_else(|| panic!("no `{key}` in {report}"))
    };
    let pair = entry("pair");
    assert!(
        pair["allocation_free"] == true
            && pair["effects"]["incomplete"] == false
            && pair["extended_effects"]
                .as_str()
                .is_some_and(|effects| effects.contains("FOREIGN_ALLOC")),
        "`pair` is complete, allocation-free and allocates from Python's allocator: {pair}"
    );
    let older = entry("pair_before_3_12");
    assert!(
        older["effects"]["incomplete"] == true
            && older["unknown_witness"]["condition"] == "FFI boundary"
            && !older["extended_effects"]
                .as_str()
                .is_some_and(|effects| effects.contains("FOREIGN_ALLOC")),
        "`pair_before_3_12` is unknown at `PyTuple_New`: {older}"
    );
    let denied = check(&["--deny-foreign-alloc"]);
    let stderr = String::from_utf8_lossy(&denied.stderr);
    assert!(
        !denied.status.success() && stderr.contains("Foreign alloc:     May"),
        "`--deny-foreign-alloc` must fail the assertion on `pair`:\n{stderr}"
    );
}

/// kyle-elliott/heapguard#92: an allocation of a foreign allocator has a witness, as an allocation
/// does: the path from the function to the allocator, through the summary of a dependency and the
/// condition of a generic function that the instance settles in `--mode cached`. Under
/// `--deny-foreign-alloc` an in-source marker fails on it, in the lint and in the gate, with that
/// path.
#[test]
fn cli_foreign_allocation_has_a_witness_through_summaries_and_conditions() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"pyobj\", \"app\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    for (name, deps, lib) in [
        (
            "pyobj",
            "",
            r#"unsafe extern "C" {
    pub fn PyTuple_New(size: isize) -> *mut u8;
    pub fn PyErr_GetRaisedException() -> *mut u8;
}

pub trait Alloc {
    fn alloc() -> *mut u8;
}

pub struct Tuple;

impl Alloc for Tuple {
    fn alloc() -> *mut u8 {
        unsafe { PyTuple_New(2) }
    }
}

pub fn new_object<T: Alloc>() -> *mut u8 {
    T::alloc()
}
"#,
        ),
        (
            "app",
            "pyobj = { path = \"../pyobj\" }\n",
            "/// @heapguard:alloc_free\npub fn object() -> *mut u8 {\n    \
             pyobj::new_object::<pyobj::Tuple>()\n}\n",
        ),
    ] {
        fs::create_dir_all(root.join(name).join("src")).unwrap();
        fs::write(
            root.join(name).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n{deps}"
            ),
        )
        .unwrap();
        fs::write(root.join(name).join("src/lib.rs"), lib).unwrap();
    }
    let check = |args: &[&str]| {
        Command::new(cli_bin())
            .args(["check", "--mode", "cached", "--manifest-path"])
            .arg(root.join("Cargo.toml"))
            .args(args)
            .output()
            .expect("run cargo-heapguard check")
    };
    let out = check(&["--format", "json"]);
    assert!(
        out.status.success(),
        "Python's allocator must not fail the marker:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("JSON report");
    let object = report["crates"]
        .as_array()
        .and_then(|crates| crates.iter().find(|krate| krate["crate_name"] == "app"))
        .and_then(|app| app["functions"].as_array())
        .and_then(|functions| functions.iter().find(|f| f["key"] == "object"))
        .unwrap_or_else(|| panic!("no `object` in {report}"));
    let frames = object["extended_witnesses"]
        .as_array()
        .and_then(|witnesses| {
            witnesses
                .iter()
                .find(|witness| witness["effect"] == "FOREIGN_ALLOC")
        })
        .and_then(|witness| witness["frames"].as_array())
        .unwrap_or_else(|| panic!("`object` has no witness of its foreign allocation: {object}"));
    assert!(
        object["allocation_free"] == true
            && frames.first().is_some_and(|frame| frame == "object")
            && frames
                .iter()
                .any(|frame| frame.as_str().is_some_and(|frame| frame.contains("Alloc")))
            && frames
                .last()
                .is_some_and(|frame| frame == "Python (foreign allocator)"),
        "the witness leads from `object` through the settled condition to Python's allocator: \
         {object}"
    );
    let denied = check(&["--deny-foreign-alloc"]);
    let stderr = String::from_utf8_lossy(&denied.stderr);
    assert!(
        !denied.status.success()
            && stderr.contains("Allocation-free violation in `object` · Foreign allocation")
            && stderr.contains("Foreign allocation witness:")
            && stderr.contains("Python (foreign allocator)"),
        "`--deny-foreign-alloc` must fail the marker on `object` with its witness:\n{stderr}"
    );
}

/// kyle-elliott/heapguard#92: an `alloc-free` trait contract means what an allocation-free
/// assertion means. An impl that allocates from Python's allocator keeps it, and under
/// `--deny-foreign-alloc` breaks it, with the path to the allocator: a `dyn` call that assumes the
/// contract would otherwise hide the foreign allocation from the denying assertion.
#[test]
fn cli_deny_foreign_alloc_breaks_alloc_free_contracts() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"maker\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        r#"unsafe extern "C" {
    pub fn PyTuple_New(size: isize) -> *mut u8;
    pub fn PyErr_GetRaisedException() -> *mut u8;
}

pub trait Make {
    fn make(&self) -> *mut u8;
}

pub struct Tuple;

impl Make for Tuple {
    fn make(&self) -> *mut u8 {
        unsafe { PyTuple_New(2) }
    }
}

pub fn make_it(maker: &dyn Make) -> *mut u8 {
    maker.make()
}
"#,
    )
    .unwrap();
    let check = |args: &[&str]| {
        Command::new(cli_bin())
            .args(["check", "--mode", "deep", "--manifest-path"])
            .arg(root.join("Cargo.toml"))
            .args([
                "--contract",
                "Make::make=alloc-free",
                "--assert-alloc-free",
                "make_it",
            ])
            .args(args)
            .output()
            .expect("run cargo-heapguard check")
    };
    let out = check(&[]);
    assert!(
        out.status.success(),
        "Python's allocator keeps the contract:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let denied = check(&["--deny-foreign-alloc"]);
    let stderr = String::from_utf8_lossy(&denied.stderr);
    assert!(
        !denied.status.success()
            && stderr.lines().any(|line| {
                line.starts_with("heapguard: FAILED contract in `maker`: `<Tuple as Make>::make` (")
                    && line.ends_with("it allocates from a foreign allocator")
            })
            && stderr.contains("Python (foreign allocator)"),
        "`--deny-foreign-alloc` must break the contract with the path to the allocator:\n{stderr}"
    );
}
