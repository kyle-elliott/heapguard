# Contributing to HeapGuard

[AGENTS.md](AGENTS.md) holds the rules of the code: the lints, the documentation, the tests and
the performance rules. They apply to people and agents alike. This file covers the build, the
layout and how to check a change.

A contribution is dual licensed under the Apache License, Version 2.0 and the MIT license, as the
[README](README.md#license) states.

## Build and test

The workspace builds with the nightly of [`rust-toolchain.toml`](rust-toolchain.toml) and its
`rustc-dev` and `llvm-tools-preview` components: the lint links `rustc_driver`. `dylint-link` (the
linker of `.cargo/config.toml`) links the lint library. The tests of `--target` analyze for
`wasm32-unknown-unknown`, the target of the toolchain file; `rustup toolchain install` in the
checkout installs it, or `rustup target add --toolchain nightly-2026-12-07 wasm32-unknown-unknown`.

```bash
cargo install dylint-link --version 6.7.0 --locked
cargo build --workspace
cargo nextest run --workspace
mise run lint   # formatting and Clippy, as the pre-push hooks of prek.toml
mise run ci     # every check: lint, tests, doc tests, rustdoc, `[lints]` and the 1000-line gate
```

Without [mise](https://mise.jdx.dev), run the commands of the `lint` and `ci` tasks of
[`mise.toml`](mise.toml) directly: `cargo fmt --all -- --check`,
`cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run --workspace`,
`cargo test --workspace --doc`, and `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`.
Tests need [cargo-nextest](https://nexte.st).

Run `mise run lint` and the tests of each changed package before you report a change, and
`mise run ci` before a push. [GitHub Actions](.github/workflows/ci.yml) runs `mise run ci`, and
installs HeapGuard on Linux, macOS and Windows to analyze the skill's fixtures, after a push to
`main` and on each pull request.

When `RUSTUP_TOOLCHAIN` is set (mise sets it to `stable` in projects with `rust = "stable"`), it
overrides `rust-toolchain.toml`: unset it, or run `cargo +nightly-2026-12-07 …` instead; the mise
tasks unset it. `dylint-link` needs the full toolchain name that rustup sets, so do not export a
short one.

The tests build the lint library and the driver of the workspace and run those, not the installed
ones.

### Moving to a newer nightly

The lint loads only into the `rustc_driver` it was built against, so the nightly is pinned. A move
to a newer nightly changes `channel` in `rust-toolchain.toml`, the toolchain named in the
`RUSTUP_TOOLCHAIN` note above and in [docs/reference.md](docs/reference.md), and, when the
compiler's private API changed, the Dylint revision of `Cargo.toml` and the code of the three
compiler crates. Everyone reinstalls with the install script afterwards.

## Layout

The workspace is split so that the models, the analysis, the reports and the command line stay
independent of the compiler's private API:

| Crate | Compiler-independent | Responsibility |
| --- | --- | --- |
| [`heapguard-models`](crates/heapguard-models) | Yes | The `HeapEffects` / `EffectSummary` lattice, `ExtendedEffects`, allocator terminals (layer 1), standard library models (layer 2) and the data of the C libraries (`data/c-libraries`) |
| [`heapguard-analysis`](crates/heapguard-analysis) | Yes | Instance-sensitive call graph, fixed-point solver over strongly connected components, shortest-path witnesses, interval and relational abstract interpreter |
| [`heapguard-report`](crates/heapguard-report) | Yes | Witness trees, diagnostic projection, summary tables, effect cards, JSON and SARIF reports, cross-crate summary caches |
| [`heapguard-rustc`](crates/heapguard-rustc) | No (`rustc_private`) | Demand-driven `Instance<'tcx>` discovery, MIR extraction, layout queries, loop and string-literal lowering, `fn` pointer and `dyn` devirtualization, cold paths, macro call-site spans |
| [`heapguard_lint`](crates/heapguard-lint) | No (`rustc_private`) | The Dylint `LateLintPass`: the six lints, deduplicated macro expansions, the JSON reports and caches |
| [`heapguard-cli`](crates/heapguard-cli) | Yes | `cargo-heapguard`: the modes, the order of crates and the caches between them, gates, outputs, `doctor` |
| [`heapguard-driver`](crates/heapguard-driver) | No (`rustc_private`) | The Dylint driver (`dylint-driver`) that `cargo-heapguard` loads the lint into |
| [`xtask`](xtask) | Yes | The tasks of the repository, not published: the corpus regression check and the release preparation |

Only the three compiler crates declare `#![feature(rustc_private)]` and an `extern crate` for each
compiler crate they use.

The driver is built from this workspace (`heapguard-driver`) with the Dylint revision of
`Cargo.toml`, not by Dylint's driver builder, which builds the crates.io release of
`dylint_driver`: the driver and the lint library come from one Dylint version and one toolchain,
and an install needs no `cargo-dylint`.

[docs/reference.md](docs/reference.md) describes what the analysis resolves and how
`cargo heapguard` runs the compiler.

## Describe a C library

The foreign functions that HeapGuard knows are data: one file per library in
[`crates/heapguard-models/data/c-libraries`](crates/heapguard-models/data/c-libraries), which the
build script of `heapguard-models` turns into tables; adding a library needs no code. A file names
the library (`name`), the crates that bind it (`crates`, as the compiler names them: `zstd_sys`),
the targets where its symbols name its functions (`targets`: `any`, or `glibc-or-musl` for the C
library of Linux), the prefix of its symbol versions if it has them (`symbol-versions`), the prefix
that its symbols carry around its version if they do (`symbol-prefix = "aws_lc_{version}_"`, where
`{version}` stands for groups of digits that `_` joins), and the
source it was reviewed against (`source`). Each `[[functions]]` entry lists `symbols` (as a
declaration links to them) and an `effect`:

- `heap-free`: uses no heap;
- `allocates`: may allocate from the heap through `malloc` or the allocator that the caller gave
  the library, and may free;
- `frees`: may free to the heap;
- `foreign-allocator` with `allocator = "<name>"`: allocates from an allocator that is not the heap
  (Python's).

An entry whose effect holds only from some version of the library on names a symbol that the
library added in that version: `requires-declared = "<symbol>"` applies the entry only where the
crate that declares the function also declares that symbol, as a binding crate does when it targets
that version (`pyo3-ffi` declares `PyErr_GetRaisedException` only under `cfg(Py_3_12)`); elsewhere
the call stays unknown. Cite where the binding crate declares it.

Its `reviewed` text cites the file and the function of the library's source that show the effect.
Leave out a function that you have not read, that runs a callback or code of the caller (a
deallocator of a type, a registered hook), or whose effect differs between the versions that the
crate supports in a way you cannot bound; say why in a comment of the file when it is a function
that callers use often. The build stops on an unknown key or effect, an entry without a review, a
symbol or required symbol that is no C identifier, an entry that requires one of its own symbols,
or a symbol that two entries name for one target. `cargo heapguard doctor` checks the data on its
toolchain against the specs and against the crates that it loads (`libc`).

## Tests

- A behavior of the analysis gets a fixture in [`crates/heapguard-lint/ui`](crates/heapguard-lint/ui):
  a Rust file and the `.stderr` of its diagnostics. A failed run saves the actual output (the
  path is in the failure message); compare it with the `.stderr` before you copy it over.
- A behavior that needs the command line gets a test in
  [`crates/heapguard-cli/tests/cli_e2e`](crates/heapguard-cli/tests/cli_e2e), in a module of that
  test binary.
- [AGENTS.md](AGENTS.md) says which tests are worth their cost.

## Check an analysis change on real code

Repositories that gate their hot paths with `cargo heapguard`, such as
[napbat/cfglib](https://github.com/napbat/cfglib), run `mise run heapguard`. After a change of the
analysis:

1. Install the build with `sh install.sh` (or `pwsh ./install.ps1`); `cargo heapguard --version`
   then names its commit.
2. Run the gates of such repositories (`mise run heapguard`, with `RUSTUP_TOOLCHAIN` unset) and
   compare a JSON report of a large workspace before and after with `cargo heapguard diff`.
3. For a change that can cost time, time the old and the new build on a large workspace with the
   same command, alternating the runs.
4. Compare the old and the new build on the corpus of crates.io (below). A change of a model or of
   the solver, and every release, gets this check.

### The corpus of crates.io

`mise run corpus-run` analyzes the crates of [`xtask/corpus.toml`](xtask/corpus.toml), 497 of the
500 most downloaded crates of crates.io at pinned versions and features, with one build of
HeapGuard, and `mise run corpus-compare` compares two such runs. It downloads crates and takes
minutes, so it is not part of `mise run ci`.

```bash
mise run corpus-run -- --dir ../heapguard-corpus before    # the installed cargo-heapguard
mise run corpus-run -- --dir ../heapguard-corpus after --heapguard /path/to/cargo-heapguard
mise run corpus-compare -- --dir ../heapguard-corpus before after
```

- `--dir` is a directory outside the repository. `corpus-run` fetches the crates that it lacks
  into `<dir>/src` with Cargo (`cargo metadata` of a generated package that depends on the crate
  downloads it), each a workspace of its own with the lock file that the crate ships or one
  generated once, so that every run builds the same dependencies. It then runs
  `cargo heapguard check --mode deep` (`--mode`) on each crate, with `--all-features` where the list
  says so, in the directory of the crate (the Cargo configuration of the repository does not
  apply) and in a target directory of its own that it removes afterwards. `--heapguard` names the
  `cargo-heapguard` to run, which finds its lint library and driver beside it; the options after a
  second `--` go to `check`, with absolute paths (`-- --lint-lib /path/to/lib`). `--crate <name>`
  analyzes only some crates.
- `--jobs` crates at a time (4), each with at most `--cargo-jobs` compilers (`CARGO_BUILD_JOBS`,
  4), bound the memory: the largest crate takes about 4.4 GB, nine of ten take under 0.5 GB.
  `--timeout` (2400 seconds) stops a hung analysis with its compilers.
- `<dir>/runs/<label>` holds the `report.json`, `log.txt` and `outcome.json` (exit code, time) of
  each crate and `run.json`, the build and the options of the run. Another `corpus-run` of the
  label goes on with the crates that it has not analyzed, and refuses another build or other
  options.
- `corpus-compare` prints the crates whose outcome or counts changed, the functions whose verdict
  (allocation-free, allocating, incomplete) or allocation sites changed by their verdicts and
  their kind of change, and the same functions by the end of the witness of their change: the
  allocation (`RawVec::grow_one > allocator::allocate`) or the unknown call, which gathers what
  one model or one call changed. It pairs and classifies functions as `cargo heapguard diff`
  does, and writes all of it, each changed function with its witness, to
  `<dir>/compare-<before>-<after>.json` (`-o`).

## Prepare a release

`mise run release-prep <version>` bumps the version of the workspace in every file that names it:
`Cargo.toml`, `Cargo.lock` (`cargo update --workspace`), `.claude-plugin/plugin.json`, the
`--version` example of `skills/heapguard/SKILL.md` and the `doctor` example of
`docs/reference.md`. It turns `## Unreleased` of the CHANGELOG into `## <version> (<date>)`, with
today's date in UTC or that of `--date YYYY-MM-DD`. Before it writes anything, it fails when the
CHANGELOG has no `## Unreleased` section or an empty one, when a file lacks its version line or
names another version than `Cargo.toml`, and when the workspace is at that version already or the
CHANGELOG has a section for it, so a second run changes nothing; afterwards it checks that each
package of the workspace has the new version in `Cargo.lock`. Then write the summary of the
release section and review the changes.

## The agent skill

[`skills/heapguard`](skills/heapguard) teaches coding agents to use HeapGuard, and the install
scripts install it. Change it with the command line it describes: a renamed option, a new output
field or a new failure message belongs in `SKILL.md` or its `references/` in the same change. Its
[evals](skills/heapguard/evals/README.md) check the skill against fixture repositories.

## Report a defect

Give the smallest crate that shows it, the command, the output (`cargo heapguard inspect <name>
--json` for one function), what you expected, and `cargo heapguard --version`. The profile matters:
copy the `[profile]` settings of the repository where you found it, since inlining changes the
MIR.
