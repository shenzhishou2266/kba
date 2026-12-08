# Build a portable Windows package from the release binary.
# Usage: powershell -ExecutionPolicy Bypass -File scripts\package-portable.ps1

$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$cargoToml = Get-Content (Join-Path $root 'Cargo.toml') -Raw
$version = [regex]::Match($cargoToml, '(?m)^version\s*=\s*"([^"]+)"').Groups[1].Value
if (-not $version) {
    throw 'Could not read the workspace version from Cargo.toml'
}

$exe = Join-Path $root 'target\release\kba.exe'
if (-not (Test-Path $exe)) {
    throw "Missing $exe. Run: cargo build --release -p kba-app"
}

$name = "kba-$version-win64-portable"
$dist = Join-Path $root 'dist'
$out = Join-Path $dist $name
$zip = Join-Path $dist "$name.zip"

if (Test-Path $out) { Remove-Item $out -Recurse -Force }
if (Test-Path $zip) { Remove-Item $zip -Force }
New-Item -ItemType Directory -Path $out -Force | Out-Null
New-Item -ItemType Directory -Path (Join-Path $out 'data') -Force | Out-Null
Copy-Item (Join-Path $root 'packaging\DATA-README.txt') (Join-Path $out 'data\README.txt')

Copy-Item $exe (Join-Path $out 'kba.exe')
Copy-Item (Join-Path $root 'README.md') $out
Copy-Item (Join-Path $root 'LICENSE') $out
Copy-Item (Join-Path $root 'THIRD_PARTY_NOTICES.md') $out
Copy-Item (Join-Path $root 'packaging\PORTABLE-README.txt') $out
Copy-Item (Join-Path $root 'screenshot') $out -Recurse
Copy-Item (Join-Path $root 'docs') $out -Recurse

$iconDir = Join-Path $out 'crates\kba-app\assets'
New-Item -ItemType Directory -Path $iconDir -Force | Out-Null
Copy-Item (Join-Path $root 'crates\kba-app\assets\app-icon.svg') $iconDir

$vendorDir = Join-Path $out 'vendor\app-core'
New-Item -ItemType Directory -Path $vendorDir -Force | Out-Null
Copy-Item (Join-Path $root 'vendor\app-core\VENDOR.md') $vendorDir
Copy-Item (Join-Path $root 'vendor\app-core\LICENSE') $vendorDir

Compress-Archive -Path (Join-Path $out '*') -DestinationPath $zip -Force

$sizeMb = [math]::Round((Get-Item $zip).Length / 1MB, 2)
Write-Host "Portable folder: $out"
Write-Host "Portable zip:    $zip ($sizeMb MB)"
