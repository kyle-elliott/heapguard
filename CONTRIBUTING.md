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
| [`heapguard-models`](crates/heapguard-models) | Yes | The `HeapEffects` / `EffectSummary` lattice, `ExtendedEffects`, allocator terminals (layer 1) and standard library models (layer 2) |
| [`heapguard-analysis`](crates/heapguard-analysis) | Yes | Instance-sensitive call graph, fixed-point solver over strongly connected components, shortest-path witnesses, interval and relational abstract interpreter |
| [`heapguard-report`](crates/heapguard-report) | Yes | Witness trees, diagnostic projection, summary tables, effect cards, JSON and SARIF reports, cross-crate summary caches |
| [`heapguard-rustc`](crates/heapguard-rustc) | No (`rustc_private`) | Demand-driven `Instance<'tcx>` discovery, MIR extraction, layout queries, loop and string-literal lowering, `fn` pointer and `dyn` devirtualization, cold paths, macro call-site spans |
| [`heapguard_lint`](crates/heapguard-lint) | No (`rustc_private`) | The Dylint `LateLintPass`: the six lints, deduplicated macro expansions, the JSON reports and caches |
| [`heapguard-cli`](crates/heapguard-cli) | Yes | `cargo-heapguard`: the modes, the order of crates and the caches between them, gates, outputs, `doctor` |
| [`heapguard-driver`](crates/heapguard-driver) | No (`rustc_private`) | The Dylint driver (`dylint-driver`) that `cargo-heapguard` loads the lint into |

Only the three compiler crates declare `#![feature(rustc_private)]` and an `extern crate` for each
compiler crate they use.

The driver is built from this workspace (`heapguard-driver`) with the Dylint revision of
`Cargo.toml`, not by Dylint's driver builder, which builds the crates.io release of
`dylint_driver`: the driver and the lint library come from one Dylint version and one toolchain,
and an install needs no `cargo-dylint`.

[docs/reference.md](docs/reference.md) describes what the analysis resolves and how
`cargo heapguard` runs the compiler.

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
