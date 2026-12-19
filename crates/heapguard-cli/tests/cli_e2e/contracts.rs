//! Trait contracts (`[contracts]`, `--contract`): the `dyn` calls of a contracted trait method take
//! the effect of the contract, and the impls that the run analyzes are checked against it.

use super::cli_bin;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

/// Writes the workspace `ws` of [`cli_contracts_settle_dyn_calls_and_check_every_impl`] under
/// `root`, beside the dependencies `logface` and `noisy`; its directory.
fn write_workspace(root: &Path) -> PathBuf {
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
    let logface = "{ path = \"../../logface\" }";
    package(
        "logface",
        "logface",
        "",
        "mod api {\n    pub trait Log {\n        fn log(&self, message: &str);\n        \
         fn flush(&self);\n    }\n}\n\n\
         pub use api::Log;\n\n\
         impl<T: Log + ?Sized> Log for &T {\n    \
             fn log(&self, message: &str) {\n        (**self).log(message)\n    }\n    \
             fn flush(&self) {\n        (**self).flush()\n    }\n}\n\n\
         pub fn emit(logger: &dyn Log, message: &str) {\n    logger.log(message)\n}\n\n\
         pub fn emit_generic<L: Log + ?Sized>(logger: &L, message: &str) {\n    \
             logger.log(message)\n}\n",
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
        &format!(
            "logface = {logface}\nnoisy = {{ path = \"../../noisy\" }}\n\
             relay = {{ path = \"../relay\" }}\n"
        ),
        "pub fn log_it(logger: &dyn logface::Log, message: &str) {\n    logger.log(message)\n}\n\n\
         pub fn emit_it(logger: &dyn logface::Log) {\n    logface::emit(logger, \"x\")\n}\n\n\
         pub fn emit_dyn(logger: &dyn logface::Log) {\n    \
             logface::emit_generic(logger, \"x\")\n}\n\n\
         pub fn emit_ref(logger: &dyn logface::Log) {\n    \
             logface::emit_generic(&logger, \"x\")\n}\n\n\
         pub fn relay_dyn(logger: &dyn logface::Log) {\n    relay::emit(logger, \"x\")\n}\n\n\
         pub fn relay_ref(logger: &dyn logface::Log) {\n    relay::emit(&logger, \"x\")\n}\n\n\
         pub fn flush_it(logger: &dyn logface::Log) {\n    logger.flush()\n}\n\n\
         pub struct Quiet;\n\n\
         impl logface::Log for Quiet {\n    fn log(&self, _: &str) {}\n    fn flush(&self) {}\n}\n\n\
         pub fn install() -> &'static dyn logface::Log {\n    noisy::logger()\n}\n",
    );
    package(
        "ws/relay",
        "relay",
        &format!("logface = {logface}\n"),
        "pub fn emit<L: logface::Log + ?Sized>(logger: &L, message: &str) {\n    \
             logger.log(message)\n}\n",
    );
    package(
        "ws/loud",
        "loud",
        &format!("logface = {logface}\n"),
        &allocating_impl("Loud"),
    );
    let ws = root.join("ws");
    fs::write(
        ws.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\", \"loud\", \"relay\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    fs::write(
        ws.join("heapguard.toml"),
        "[contracts]\n\"logface::Log\" = \"alloc-free\"\n\
         \"logface::Log::flush\" = \"may-allocate\"\n",
    )
    .unwrap();
    ws
}

/// Runs `check --format json -o <report>` with `args` and the contract `nope::Trait` on the
/// workspace `ws`: the exit status, the lines of `heapguard` on standard error with `/`
/// separators, and the report of `app`.
fn check(ws: &Path, args: &[&str]) -> (ExitStatus, Vec<String>, serde_json::Value) {
    let report_path = ws.join("report.json");
    let out = Command::new(cli_bin())
        .args(["check", "--format", "json", "-o"])
        .arg(&report_path)
        .args(args)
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
    let report: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
    let app = report["crates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["crate_name"] == "app")
        .cloned()
        .expect("the report of `app`");
    (out.status, lines, app)
}

/// Asserts that the entries `keys` of `list` (`functions` or `instances`) of the report of `app`
/// are allocation-free under the contract of `logface::Log` alone, in the run `run`.
fn assert_under_log_contract(run: &str, app: &serde_json::Value, list: &str, keys: &[&str]) {
    let contracts = serde_json::json!([{"method": "logface::Log", "effect": "alloc-free"}]);
    for key in keys {
        let entry = app[list]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["key"] == *key)
            .unwrap_or_else(|| panic!("{run}: no `{key}` in the {list} of {app}"));
        assert!(
            entry["allocation_free"] == true && entry["contracts"] == contracts,
            "{run}: `{key}` rests on the contract of `logface::Log`: {entry}"
        );
    }
}

/// kyle-elliott/heapguard#90: `logface` stands for a trait of crates.io (`log::Log`), outside the
/// workspace, which it defines in a module and re-exports. `heapguard.toml` gives the trait an
/// `alloc-free` contract and its method `flush` a `may-allocate` one, which comes first. Under
/// them, `log_it` (a `dyn` call of `logface::Log::log`) and `emit_it` (the same call in the
/// summary of `logface`, whose analysis names the trait by its public path) are allocation-free
/// and list the contract of the trait, and `flush_it` allocates under the contract of its method
/// instead of being unknown. A condition `<L as logface::Log>::log` that an instance makes a `dyn`
/// call (`L = dyn Log`, or `&dyn Log` through the impl for `&T`) takes the contract too, in
/// `--mode cached` (a summary of a dependency or of a workspace member settles it) and in
/// `--mode deep`, and so do the instances of `relay::emit` that `app` lists. The impl of the
/// workspace member `loud` breaks the contract and fails `check`; that of the dependency `noisy`,
/// which `--mode cached` summarizes, only warns, also when `check` names `app` alone, which then
/// passes, and its assertion of `log_it` names the contract. A contract that matches nothing
/// warns.
#[test]
fn cli_contracts_settle_dyn_calls_and_check_every_impl() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ws = write_workspace(tmp.path());
    let unmatched = "heapguard: warning: --contract `nope::Trait` matched no `dyn` call or impl \
                     of a trait method in any analyzed crate";
    let broken = "breaks the contract `logface::Log` (alloc-free): it may allocate";
    let noisy_warns = |line: &str| {
        line.starts_with(
            "heapguard: warning: in the dependency `noisy`, `<Noisy as logface::Log>::log` (",
        ) && line.ends_with(&format!("noisy/src/lib.rs:4:5) {broken}"))
    };
    let functions = [
        "log_it",
        "emit_it",
        "emit_dyn",
        "emit_ref",
        "relay_dyn",
        "relay_ref",
    ];
    let instances = [
        "relay::emit::<dyn logface::Log>",
        "relay::emit::<&dyn logface::Log>",
    ];

    let (status, lines, app) = check(&ws, &["--mode", "cached", "--workspace"]);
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
    assert_under_log_contract("cached", &app, "functions", &functions);
    assert_under_log_contract("cached", &app, "instances", &instances);
    let function = |key: &str| {
        app["functions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["key"] == key)
            .cloned()
            .unwrap_or_else(|| panic!("no `{key}` in {app}"))
    };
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

    let (status, lines, _) = check(
        &ws,
        &[
            "--mode",
            "cached",
            "-p",
            "app",
            "--assert-alloc-free",
            "log_it",
        ],
    );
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

    let (status, lines, app) = check(&ws, &["--mode", "deep", "-p", "app"]);
    assert!(status.success() && lines == [unmatched], "deep: {lines:#?}");
    assert_under_log_contract("deep", &app, "functions", &functions);
    assert_under_log_contract("deep", &app, "instances", &instances);
}
