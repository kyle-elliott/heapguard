# Security

## Analyzing code runs it

`cargo heapguard` analyzes a workspace by running `cargo check` on it with the HeapGuard lint. As
with `cargo check`, the build scripts (`build.rs`) and procedural macros of the workspace and of
its dependencies run on your machine with your permissions. Analyze code you do not trust only in
a container or a virtual machine.

An analysis writes under `<cargo target dir>/heapguard` (or `--target-dir`) and deletes the
reports of the previous run there.

## What the install scripts change

`install.sh` and `install.ps1` install the nightly toolchain of `rust-toolchain.toml` with rustup,
install `dylint-link` from crates.io when it is missing, build HeapGuard from the checkout, and
write:

- `cargo-heapguard` and the lint library into `~/.cargo/bin` (`$CARGO_HOME/bin`);
- the Dylint driver into `~/.dylint_drivers/<toolchain>/`;
- the agent skill into `~/.agents/skills/heapguard` and, when `~/.claude` exists,
  `~/.claude/skills/heapguard`.

## Reporting a vulnerability

Report a vulnerability privately through the repository's **Security** tab (**Report a
vulnerability**), not in a public issue. Fixes land on `main`; there are no maintained release
branches.
