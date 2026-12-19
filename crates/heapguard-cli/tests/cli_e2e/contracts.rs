//! Trait contracts (`[contracts]`, `--contract`): the `dyn` calls of a contracted trait method take
//! the effect of the contract, and the impls that the run analyzes are checked against it.

use super::cli_bin;
use std::fs;
use std::process::{Command, ExitStatus};

/// kyle-elliott/heapguard#90: `logface` stands for a trait of crates.io (`log::Log`), outside the
/// workspace, which it defines in a module and re-exports. `heapguard.toml` gives the trait an
/// `alloc-free` contract and its method `flush` a `may-allocate` one, which comes first. Under
/// them, `log_it` (a `dyn` call of `logface::Log::log`) and `emit_it` (the same call in the
/// summary of `logface`, whose analysis names the trait by its public path) are allocation-free
/// and list the contract of the trait, and `flush_it` allocates under the contract of its method
/// instead of being unknown. The impl of the workspace member `loud` breaks the contract
/// and fails `check`; that of the dependency `noisy`, which `--mode cached` summarizes, only
/// warns, also when `check` names `app` alone, which then passes, and its assertion of `log_it`
/// names the contract. A contract that matches nothing warns.
#[test]
fn cli_contracts_settle_dyn_calls_and_check_every_impl() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let package = |dir: &str, name: &str, dependencies: &str, lib: &str| {
        fs::create_dir_all(root.join(dir).join("src")).unwrap();
        fs::write(
            root.join(dir).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
                 [dependencies]\n{dependencies}"
            ),
        )
        .unwrap();
        fs::write(root.join(dir).join("src/lib.rs"), lib).unwrap();
    };
    let allocating_impl = |ty: &str| {
        format!(
            "pub struct {ty};\n\n\
             impl logface::Log for {ty} {{\n    \
                 fn log(&self, message: &str) {{\n        \
                     std::hint::black_box(message.to_owned());\n    \
                 }}\n    \
                 fn flush(&self) {{}}\n\
             }}\n"
        )
    };
    package(
        "logface",
        "logface",
        "",
        "mod api {\n    pub trait Log {\n        fn log(&self, message: &str);\n        \
         fn flush(&self);\n    }\n}\n\n\
         pub use api::Log;\n\n\
         pub fn emit(logger: &dyn Log, message: &str) {\n    logger.log(message)\n}\n",
    );
    package(
        "noisy",
        "noisy",
        "logface = { path = \"../logface\" }\n",
        &(allocating_impl("Noisy")
            + "\npub fn logger() -> &'static dyn logface::Log {\n    &Noisy\n}\n"),
    );
    package(
        "ws/app",
        "app",
        "logface = { path = \"../../logface\" }\nnoisy = { path = \"../../noisy\" }\n",
        "pub fn log_it(logger: &dyn logface::Log, message: &str) {\n    logger.log(message)\n}\n\n\
         pub fn emit_it(logger: &dyn logface::Log) {\n    logface::emit(logger, \"x\")\n}\n\n\
         pub fn flush_it(logger: &dyn logface::Log) {\n    logger.flush()\n}\n\n\
         pub struct Quiet;\n\n\
         impl logface::Log for Quiet {\n    fn log(&self, _: &str) {}\n    fn flush(&self) {}\n}\n\n\
         pub fn install() -> &'static dyn logface::Log {\n    noisy::logger()\n}\n",
    );
    package(
        "ws/loud",
        "loud",
        "logface = { path = \"../../logface\" }\n",
        &allocating_impl("Loud"),
    );
    let ws = root.join("ws");
    fs::write(
        ws.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\", \"loud\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    fs::write(
        ws.join("heapguard.toml"),
        "[contracts]\n\"logface::Log\" = \"alloc-free\"\n\
         \"logface::Log::flush\" = \"may-allocate\"\n",
    )
    .unwrap();
    let report_path = root.join("report.json");
    // The exit status and the lines of `heapguard` on standard error, with `/` separators.
    let check = |packages: &[&str]| -> (ExitStatus, Vec<String>) {
        let out = Command::new(cli_bin())
            .args(["check", "--mode", "cached", "--format", "json", "-o"])
            .arg(&report_path)
            .args(packages)
            .args(["--contract", "nope::Trait=alloc-free", "--manifest-path"])
            .arg(ws.join("Cargo.toml"))
            .output()
            .expect("run cargo-heapguard check");
        let stderr = String::from_utf8_lossy(&out.stderr).replace('\\', "/");
        let lines = stderr
            .lines()
            .filter(|line| line.starts_with("heapguard: "))
            .map(str::to_owned)
            .collect();
        (out.status, lines)
    };
    let unmatched = "heapguard: warning: --contract `nope::Trait` matched no `dyn` call or impl \
                     of a trait method in any analyzed crate";
    let broken = "breaks the contract `logface::Log` (alloc-free): it may allocate";
    let noisy_warns = |line: &str| {
        line.starts_with(
            "heapguard: warning: in the dependency `noisy`, `<Noisy as logface::Log>::log` (",
        ) && line.ends_with(&format!("noisy/src/lib.rs:4:5) {broken}"))
    };

    let (status, lines) = check(&["--workspace"]);
    assert!(
        status.code() == Some(1)
            && lines.len() == 3
            && lines[0] == unmatched
            && noisy_warns(&lines[1])
            && lines[2]
                == format!(
                    "heapguard: FAILED contract in `loud`: `<Loud as logface::Log>::log` \
                     (loud/src/lib.rs:4:5) {broken}"
                ),
        "`loud` fails, `noisy` warns: {lines:#?}"
    );
    let report: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
    let app = report["crates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["crate_name"] == "app")
        .expect("the report of `app`");
    let function = |key: &str| {
        app["functions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["key"] == key)
            .unwrap_or_else(|| panic!("no `{key}` in {app}"))
    };
    let log_contract = serde_json::json!([{"method": "logface::Log", "effect": "alloc-free"}]);
    for key in ["log_it", "emit_it"] {
        let entry = function(key);
        assert!(
            entry["allocation_free"] == true && entry["contracts"] == log_contract,
            "`{key}` rests on the contract of `logface::Log`: {entry}"
        );
    }
    assert_eq!(
        function("log_it")["primary_witness"],
        serde_json::json!(["log_it", "logface::Log::log (contract: alloc-free)"]),
    );
    let flush = function("flush_it");
    assert!(
        flush["effects"]["incomplete"] == false
            && flush["effects"]["may"] == "ALLOCATE | REALLOCATE | DEALLOCATE"
            && flush["contracts"][0]["effect"] == "may-allocate",
        "`flush_it` allocates under its contract: {flush}"
    );
    assert_eq!(
        app["contract_violations"][0]["function"], "<Noisy as logface::Log>::log",
        "`app` read the summaries of `noisy`: {app}"
    );

    let (status, lines) = check(&["-p", "app", "--assert-alloc-free", "log_it"]);
    assert!(
        status.success()
            && lines.len() == 3
            && lines[0] == unmatched
            && noisy_warns(&lines[1])
            && lines[2]
                == "heapguard: `app::log_it` is allocation-free under the trait contract \
                    `logface::Log` (alloc-free)",
        "`app` keeps its contracts, `noisy` only warns: {lines:#?}"
    );
}
