# Agent rules

GitHub Actions (`.github/workflows/ci.yml`) runs `mise run ci` and an install smoke test on
Linux, macOS and Windows after a push to `main` and on each pull request. Before you report a
change as complete, run `mise run lint` and `cargo nextest run -p <each changed package>`. Before
a push, run `mise run ci`. The repositories that gate their hot paths with `cargo heapguard`
(such as napbat/cfglib) run `mise run heapguard`; after a change of the analysis, install it
(`install.ps1` or `install.sh`) and run those tasks.

## Toolchain

The lint links `rustc_driver`, so the workspace builds with the nightly of
`rust-toolchain.toml` and its `rustc-dev` component, and `dylint-link` links the lint
library (`.cargo/config.toml`). A `RUSTUP_TOOLCHAIN` in the environment overrides the
toolchain file: mise exports `stable` in projects with `rust = "stable"`. The tasks of
`mise.toml` remove it. Outside them, unset it or run `cargo +<the pinned nightly> ...`.
`dylint-link` needs the full toolchain name that rustup sets (`nightly-YYYY-MM-DD-<host>`); do not
export a short name.

The crates that use compiler APIs (`heapguard-rustc`, `heapguard-lint`, `heapguard-driver`)
declare `#![feature(rustc_private)]` and an `extern crate` for each compiler crate. The other
crates stay compiler-independent.

## Code

- The workspace lints of `Cargo.toml` hold in every crate (`[lints] workspace = true`):
  warnings, Clippy `pedantic` and missing documentation are errors.
- Silence a lint with `#[expect(lint, reason = "...")]` on the one item that needs it, never
  `#[allow]`. `unsafe` code needs `#[expect(unsafe_code, reason = "...")]` and a
  `// SAFETY:` comment.
- Every file starts with `//!` documentation of its responsibility. A file holds at most 1000
  lines; split a larger one by responsibility.
- The crates follow the [Pragmatic Rust Guidelines](https://microsoft.github.io/rust-guidelines/)
  of Microsoft. Public types implement `Debug`. Errors that a caller can act on are typed and
  give their cause through `source()`, not a `String`; a conversion keeps the cause.
- Do not write a tuning value inline. A limit, threshold, size, fraction or count is a named
  `const` with a doc comment that states its unit and why it has that value; tests use the
  constant, not a copy of its value. A value that a user or a machine may need to change,
  such as a memory budget, a worker count or a limit that trades precision for time, is a
  setting of the configuration, with a named, documented default.
- Each public item has one path: modules stay private and the crate root re-exports their
  items with `#[doc(inline)]`. Do not re-export with globs, and do not re-export a single item
  of another crate. Only the members of this workspace use its libraries, and each names
  `rustc_hash` and `serde_json` through its own dependency, so no library re-exports another
  crate whole either.
- The analysis keeps no process-wide cache. The summary caches of the cross-crate modes are
  files that a run reads and writes (`cache_out_path`).
- Use `rustc_hash::FxHashMap`/`FxHashSet`, not the `std` hash maps (`clippy.toml`).

## Test value

nextest runs each test in a process of its own. Each test costs build time and run time, so
each test must check a behavior that no other test checks.

- Test a behavior that a caller can see. Do not test a derive, a getter, a constructor that
  only stores its fields, a constant, or the text of the source.
- Do not add a test that runs the same path with the same assertions as another test.
- Write one table test for cases of one function that differ only in their input. Give each
  row a name, and put the name in the failure message.
- A behavior of the analysis gets a fixture in `crates/heapguard-lint/ui` (its `.stderr` holds
  the diagnostics) or a test in `crates/heapguard-cli/tests/cli_e2e` when it needs the command
  line. Put a new test in a module of an existing test binary.
- Do not remove or weaken a test to make a change pass.

## Performance

- The analysis runs inside `cargo check` of large workspaces. Do not allocate or copy where a
  borrow does, and do not compute a name, a layout or a body that the result does not need.
- Fix the cause of a cost. Do not hide repeated work behind a process-wide cache, a special case
  for tests, or a smaller input. If the proper fix is large, state it instead of a workaround.
