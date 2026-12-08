$ErrorActionPreference = "Stop"

cargo build --release -p heapguard-cli -p heapguard_lint

$cargoBin = Join-Path $env:USERPROFILE ".cargo\bin"
New-Item -ItemType Directory -Force -Path $cargoBin | Out-Null

$targetDir = Join-Path $PSScriptRoot "target\release"
Copy-Item -Force (Join-Path $targetDir "cargo-heapguard.exe") (Join-Path $cargoBin "cargo-heapguard.exe")

$lintDlls = Get-ChildItem -Path $targetDir -Filter "heapguard_lint@*.dll"
if (-not $lintDlls) {
    throw "No heapguard_lint@*.dll found in $targetDir"
}
foreach ($dll in $lintDlls) {
    Copy-Item -Force $dll.FullName (Join-Path $cargoBin $dll.Name)
}

Write-Host "Installed cargo-heapguard and $($lintDlls.Name -join ', ') to $cargoBin"
