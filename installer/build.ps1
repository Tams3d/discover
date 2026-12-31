# Builds the Discover installer with NSIS (zlib license, MUI2 wizard).
#
# Requirements:
#   - NSIS 3  (winget install NSIS.NSIS)
#
# Usage:
#   powershell -File installer\build.ps1 [-Version 0.1.0]

param(
    [string]$Version = ""
)

$ErrorActionPreference = "Stop"

# Run from the repo root, wherever the script is called from
Set-Location (Split-Path $PSScriptRoot -Parent)
New-Item -ItemType Directory -Force -Path dist | Out-Null

# Releases are versioned from git tags (v0.1.0); without a tag, use the
# package version from Cargo.toml
if (-not $Version) {
    $previous = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    $tag = git describe --tags --abbrev=0 2>$null
    $ErrorActionPreference = $previous
    $Version = if ($LASTEXITCODE -eq 0 -and $tag) {
        $tag.Trim().TrimStart("v")
    } else {
        (Select-String -Path Cargo.toml -Pattern '^version = "([^"]+)"').Matches[0].Groups[1].Value
    }
}
Write-Host "Packaging Discover $Version"

$makensis = "C:\Program Files (x86)\NSIS\makensis.exe"
if (-not (Test-Path $makensis)) {
    $found = Get-Command makensis -ErrorAction SilentlyContinue
    if (-not $found) {
        throw "NSIS is not installed: winget install NSIS.NSIS"
    }
    $makensis = $found.Source
}

cargo build --release
if ($LASTEXITCODE -ne 0) {
    throw "cargo build failed"
}

# The resource block needs a purely numeric version
$BaseVersion = ($Version -split "-")[0]
& $makensis "/DVERSION=$Version" "/DBASEVERSION=$BaseVersion" installer\discover.nsi
if ($LASTEXITCODE -ne 0) {
    throw "makensis failed"
}

# Publish a checksum next to the installer, as release pages expect
$installer = "dist\Discover-$Version-Setup.exe"
$hash = (Get-FileHash $installer -Algorithm SHA256).Hash.ToLower()
Set-Content "dist\SHA256SUMS.txt" "$hash  $(Split-Path $installer -Leaf)" -Encoding ascii

Write-Host "Installer written to $installer"
