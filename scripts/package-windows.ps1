# Builds the portable Windows zips: build\LightWrite-<version>-windows-<arch>.zip for ARM64 and x64.
# Usage (on Windows, from anywhere): scripts\package-windows.ps1 [-Targets aarch64,x86_64] [-TargetDir <dir>]
# A target whose Rust standard library is not installed is skipped with a warning.
param(
    [string[]]$Targets = @("aarch64", "x86_64"),
    [string]$TargetDir = "$env:LOCALAPPDATA\lightwrite-package-target"
)
$ErrorActionPreference = "Stop"

$Root = Split-Path -Parent $PSScriptRoot
$Metadata = & cargo metadata --no-deps --format-version 1 --manifest-path (Join-Path $Root "Cargo.toml") | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw "cargo metadata failed" }
$Version = ($Metadata.packages | Where-Object { $_.name -eq "lightwrite-win" }).version
if (-not $Version) { throw "missing lightwrite-win version" }
$Out = Join-Path $Root "build"
New-Item -ItemType Directory -Force -Path $Out | Out-Null

# The C runtime is linked in statically, so the zip runs without the Visual C++ redistributable.
$Sysroot = (& rustc --print sysroot).Trim()
if ($LASTEXITCODE -ne 0) { throw "rustc --print sysroot failed" }
$CargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $HOME ".cargo" }
$Flags = @("-C", "target-feature=+crt-static", "--remap-path-prefix=$HOME=/home",
           "--remap-path-prefix=$Sysroot=/toolchain", "--remap-path-prefix=$CargoHome=/cargo",
           "--remap-path-prefix=$Root=/lightwrite")
$Built = @()

foreach ($arch in $Targets) {
    $triple = "$arch-pc-windows-msvc"
    $name = if ($arch -eq "aarch64") { "arm64" } else { "x64" }
    if (-not (Test-Path (Join-Path $Sysroot "lib\rustlib\$triple"))) {
        Write-Warning "skipping ${name}: the Rust target $triple is not installed"
        continue
    }
    $previous = $env:CARGO_ENCODED_RUSTFLAGS
    try {
        $env:CARGO_ENCODED_RUSTFLAGS = $Flags -join [char]31
        & cargo build --locked --release -p lightwrite-win --manifest-path (Join-Path $Root "Cargo.toml") --target $triple --target-dir $TargetDir
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed for $triple" }
    } finally {
        $env:CARGO_ENCODED_RUSTFLAGS = $previous
    }
    $exe = Join-Path $TargetDir "$triple\release\lightwrite.exe"
    # Check the result: no Visual C++ runtime DLL among the imports.
    $bytes = [System.IO.File]::ReadAllBytes($exe)
    $ascii = [System.Text.Encoding]::ASCII.GetString($bytes)
    if ($ascii -match '(?i)vcruntime\d+\.dll|msvcp\d+\.dll|ucrtbase\.dll|api-ms-win-crt-') {
        throw "$exe links the C runtime dynamically ($($Matches[0]))"
    }

    $stage = Join-Path $Out "LightWrite-windows-$name"
    Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Path $stage | Out-Null
    Copy-Item -LiteralPath $exe -Destination $stage
    # UTF-8 with a BOM and CRLF (this script itself stays ASCII: Windows PowerShell reads it in the ANSI code page).
    Copy-Item -LiteralPath (Join-Path $Root "win\res\README.txt") -Destination $stage
    Copy-Item -LiteralPath (Join-Path $Root "LICENSE") -Destination (Join-Path $stage "LICENSE.txt")
    Copy-Item -LiteralPath (Join-Path $Root "THIRD-PARTY-NOTICES.txt") -Destination $stage

    $zip = Join-Path $Out "LightWrite-$Version-windows-$name.zip"
    Remove-Item -LiteralPath $zip -Force -ErrorAction SilentlyContinue
    Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zip
    Remove-Item -LiteralPath $stage -Recurse -Force
    $Built += $zip
}

if ($Built.Count -eq 0) { throw "nothing was built" }
$Built | ForEach-Object { "Built $_" }
