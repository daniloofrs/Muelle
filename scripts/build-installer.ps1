# Builds the one-step installer: Muelle_<version>_x64-setup.exe.
# Usage: scripts/build-installer.ps1 [-WithSymbols] [-Clean]   (from any folder)
#
# With -WithSymbols, generates external PDB symbols (target/release/muelle.pdb)
# without changing Cargo.toml so crash dumps can be symbolized locally.
#
# With -Clean, disables incremental release cache, removes older installers
# from release/bundle/nsis, and deletes heavy Cargo intermediates after the
# installer finishes to save NVMe space.
#
# With TAURI_SIGNING_PRIVATE_KEY (and TAURI_SIGNING_PRIVATE_KEY_PASSWORD) set,
# it also writes the updater signature (<installer>.sig). Without them it
# builds an unsigned installer, fine for local testing.
param(
    [switch]$WithSymbols,
    [switch]$Clean
)

# Not 'Stop': Windows PowerShell turns cargo's progress on stderr into errors;
# each native step checks $LASTEXITCODE instead.
$ErrorActionPreference = 'Continue'
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    # Incremental cache adds little under LTO=true and eats gigabytes on disk.
    $env:CARGO_INCREMENTAL = '0'
    if ($WithSymbols) {
        $env:CARGO_PROFILE_RELEASE_DEBUG = 'line-tables-only'
        $env:CARGO_PROFILE_RELEASE_STRIP = 'none'
    }
    $target = (cargo metadata --format-version 1 --no-deps | ConvertFrom-Json).target_directory
    $triple = 'x86_64-pc-windows-msvc'
    $nsisDir = Join-Path $target 'release/bundle/nsis'
    if ($Clean -and (Test-Path $nsisDir)) {
        Get-ChildItem $nsisDir -Filter '*-setup.exe*' -ErrorAction SilentlyContinue |
            Remove-Item -Force -ErrorAction SilentlyContinue
    }

    cargo build --release -p muelle -p muelle-hook
    if ($LASTEXITCODE) { throw 'cargo build muelle failed' }

    # Tauri bundles sidecars from src-tauri/binaries/<name>-<target triple>.exe.
    $binaries = Join-Path $root 'apps/settings/src-tauri/binaries'
    New-Item -ItemType Directory -Force $binaries -ErrorAction Stop | Out-Null
    Copy-Item (Join-Path $target 'release/muelle.exe') (Join-Path $binaries "muelle-$triple.exe") -Force -ErrorAction Stop
    # The genie's minimize hook, installed next to muelle.exe (a bundle resource).
    Copy-Item (Join-Path $target 'release/muelle_hook.dll') (Join-Path $binaries 'muelle_hook.dll') -Force -ErrorAction Stop

    $configs = @('--config', 'src-tauri/tauri.bundle.conf.json')
    if (-not $env:TAURI_SIGNING_PRIVATE_KEY) {
        Write-Warning 'TAURI_SIGNING_PRIVATE_KEY is not set: building without the updater signature.'
        $unsigned = Join-Path $env:TEMP 'muelle-unsigned.conf.json'
        '{ "bundle": { "createUpdaterArtifacts": false } }' | Set-Content -Encoding ascii $unsigned
        $configs += @('--config', $unsigned)
    }

    Push-Location (Join-Path $root 'apps/settings')
    try {
        pnpm tauri build @configs
        if ($LASTEXITCODE) { throw 'tauri build failed' }
    } finally { Pop-Location }

    Get-ChildItem (Join-Path $target 'release/bundle/nsis/*-setup.exe*') |
        Select-Object FullName, @{ n = 'MB'; e = { [math]::Round($_.Length / 1MB, 2) } }
    if ($WithSymbols) {
        $pdb = Join-Path $target 'release/muelle.pdb'
        if (Test-Path $pdb) {
            Get-Item $pdb | Select-Object FullName, @{ n = 'MB'; e = { [math]::Round($_.Length / 1MB, 2) } }
        }
    }
    if ($Clean) {
        foreach ($rel in @('release/deps', 'release/build', 'release/incremental', 'debug/incremental')) {
            $dir = Join-Path $target $rel
            if (Test-Path $dir) {
                Remove-Item $dir -Recurse -Force -ErrorAction SilentlyContinue
            }
        }
    }
} finally { Pop-Location }
