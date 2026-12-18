#!/usr/bin/env sh
# Builds and installs cargo-heapguard, the heapguard_lint library and the Dylint driver of the
# pinned nightly (rust-toolchain.toml), and dylint-link when it is missing, and installs the agent
# skill of skills/heapguard.
set -eu

root=$(cd "$(dirname "$0")" && pwd)

# The pinned nightly. `RUSTUP_TOOLCHAIN` is set explicitly: a version manager (mise) can export
# `RUSTUP_TOOLCHAIN=stable`, which overrides rust-toolchain.toml.
channel=$(sed -n 's/^channel[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$root/rust-toolchain.toml")
rustup toolchain install "$channel" --profile minimal --component rustc-dev,llvm-tools-preview
RUSTUP_TOOLCHAIN=$channel
export RUSTUP_TOOLCHAIN
# The full toolchain name (`nightly-YYYY-MM-DD-<host>`) that names the driver directory.
toolchain=$(basename "$(dirname "$(dirname "$(rustup which rustc --toolchain "$channel")")")")

if ! command -v dylint-link >/dev/null 2>&1; then
    cargo install dylint-link --version 6.4.0 --locked
fi

# In the workspace, so its `.cargo/config.toml` (the `dylint-link` linker) applies.
cd "$root"
cargo build --release -p heapguard-cli -p heapguard_lint -p heapguard-driver

case "$(uname -s)" in
    Darwin) dll_suffix=.dylib ;;
    *) dll_suffix=.so ;;
esac

cargo_bin=${CARGO_HOME:-$HOME/.cargo}/bin
mkdir -p "$cargo_bin"
cp -f "$root/target/release/cargo-heapguard" "$cargo_bin/cargo-heapguard"

# `dylint-link` writes the library beside the intermediates: under a configured `build.build-dir`
# that is `<build-dir>/release`, and a copy in `target/release` may be stale.
build_dir=$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"build_directory":"\([^"]*\)".*/\1/p')
lint_lib="${build_dir:-$root/target}/release/libheapguard_lint@$toolchain$dll_suffix"
if [ ! -f "$lint_lib" ]; then
    echo "$lint_lib was not built (is dylint-link the linker?)" >&2
    exit 1
fi
# Libraries of other toolchains would make cargo-heapguard pick a toolchain at random.
rm -f "$cargo_bin"/libheapguard_lint@*"$dll_suffix"
cp -f "$lint_lib" "$cargo_bin/"

driver_dir=$HOME/.dylint_drivers/$toolchain
mkdir -p "$driver_dir"
cp -f "$root/target/release/dylint-driver" "$driver_dir/dylint-driver"

# The agent skill, beside the binaries it describes: omp, Codex and Gemini CLI read
# `~/.agents/skills`, Claude Code reads `~/.claude/skills`. `SKILL.md`, `references/` and
# `agents/` (the metadata of Codex) ship; `evals/` stays in the repository. Replacing the directory
# drops files of an older skill.
install_skill() {
    dest=$1/heapguard
    rm -rf "$dest"
    mkdir -p "$dest"
    cp "$root/skills/heapguard/SKILL.md" "$dest/"
    cp -R "$root/skills/heapguard/references" "$root/skills/heapguard/agents" "$dest/"
    skill_dirs="$skill_dirs $dest"
}
skill_dirs=
install_skill "$HOME/.agents/skills"
if [ -d "$HOME/.claude" ]; then
    install_skill "$HOME/.claude/skills"
fi

echo "Installed cargo-heapguard and $(basename "$lint_lib") to $cargo_bin, and dylint-driver to $driver_dir"
echo "Installed the heapguard skill to$skill_dirs"
