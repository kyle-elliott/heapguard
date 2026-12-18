# Builds and installs cargo-heapguard, the heapguard_lint library and the Dylint driver of the
# pinned nightly (rust-toolchain.toml), and dylint-link when it is missing, and installs the agent
# skill of skills\heapguard.
$ErrorActionPreference = "Stop"
$PSNativeCommandUseErrorActionPreference = $true
Set-StrictMode -Version Latest

# The pinned nightly. `RUSTUP_TOOLCHAIN` is set explicitly: a version manager (mise) can export
# `RUSTUP_TOOLCHAIN=stable`, which overrides rust-toolchain.toml.
$toolchainFile = Join-Path $PSScriptRoot "rust-toolchain.toml"
$channel = (Select-String -Path $toolchainFile -Pattern '^channel\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
rustup toolchain install $channel --profile minimal --component rustc-dev,llvm-tools-preview
$env:RUSTUP_TOOLCHAIN = $channel
# The full toolchain name (`nightly-YYYY-MM-DD-<host>`) that names the driver directory.
$toolchain = Split-Path -Leaf (Split-Path -Parent (Split-Path -Parent (rustup which rustc --toolchain $channel)))

if (-not (Get-Command dylint-link -ErrorAction SilentlyContinue)) {
    cargo install dylint-link --version 6.7.0 --locked
}

# In the workspace, so its `.cargo/config.toml` (the `dylint-link` linker) applies.
Push-Location $PSScriptRoot
try {
    cargo build --release -p heapguard-cli -p heapguard_lint -p heapguard-driver
} finally {
    Pop-Location
}

$targetDir = Join-Path $PSScriptRoot "target\release"
$cargoBin = Join-Path $env:USERPROFILE ".cargo\bin"
New-Item -ItemType Directory -Force -Path $cargoBin | Out-Null
Copy-Item -Force (Join-Path $targetDir "cargo-heapguard.exe") (Join-Path $cargoBin "cargo-heapguard.exe")

# `dylint-link` writes the library beside the intermediates: under a configured `build.build-dir`
# that is `<build-dir>\release`, and a copy in `target\release` may be stale.
Push-Location $PSScriptRoot
try {
    $buildDir = (cargo metadata --format-version 1 --no-deps | ConvertFrom-Json).build_directory
} finally {
    Pop-Location
}
if (-not $buildDir) {
    $buildDir = Join-Path $PSScriptRoot "target"
}
$lintDll = Join-Path $buildDir "release\heapguard_lint@$toolchain.dll"
if (-not (Test-Path $lintDll)) {
    throw "$lintDll was not built (is dylint-link the linker?)"
}
# Libraries of other toolchains would make cargo-heapguard pick a toolchain at random.
Get-ChildItem -Path $cargoBin -Filter "heapguard_lint@*.dll" | Remove-Item -Force
Copy-Item -Force $lintDll $cargoBin

# Dylint looks for `dylint-driver`; Windows runs `dylint-driver.exe`. Install both names.
$driverDir = Join-Path $env:USERPROFILE ".dylint_drivers\$toolchain"
New-Item -ItemType Directory -Force -Path $driverDir | Out-Null
$driver = Join-Path $targetDir "dylint-driver.exe"
Copy-Item -Force $driver (Join-Path $driverDir "dylint-driver.exe")
Copy-Item -Force $driver (Join-Path $driverDir "dylint-driver")

# The agent skill, beside the binaries it describes: omp, Codex and Gemini CLI read
# `~\.agents\skills`, Claude Code reads `~\.claude\skills`. `SKILL.md`, `references\` and
# `agents\` (the metadata of Codex) ship; `evals\` stays in the repository. Replacing the directory
# drops files of an older skill.
$skillSource = Join-Path $PSScriptRoot "skills\heapguard"
$skillRoots = @(Join-Path $env:USERPROFILE ".agents\skills")
if (Test-Path (Join-Path $env:USERPROFILE ".claude")) {
    $skillRoots += Join-Path $env:USERPROFILE ".claude\skills"
}
$skillDirs = foreach ($skillRoot in $skillRoots) {
    $dest = Join-Path $skillRoot "heapguard"
    if (Test-Path $dest) {
        Remove-Item -Recurse -Force $dest
    }
    New-Item -ItemType Directory -Force -Path $dest | Out-Null
    Copy-Item (Join-Path $skillSource "SKILL.md") $dest
    Copy-Item -Recurse (Join-Path $skillSource "references") $dest
    Copy-Item -Recurse (Join-Path $skillSource "agents") $dest
    $dest
}

Write-Host "Installed cargo-heapguard and heapguard_lint@$toolchain.dll to $cargoBin, and dylint-driver to $driverDir"
Write-Host "Installed the heapguard skill to $($skillDirs -join ', ')"
