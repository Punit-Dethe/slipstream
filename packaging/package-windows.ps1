# Builds the Windows portable release zip: dist\slipstream-<version>-windows-x64-portable.zip
# (and optionally the per-user Inno Setup installer with -Installer) containing:
# cloudwind.exe, cloudwind-app.exe, cloudwind-desktop.exe, README.md and THIRD_PARTY_LICENSES.md.
#
#   .\packaging\package-windows.ps1 -Shelf              # portable zip with the Shelf (--features shelf)
#   .\packaging\package-windows.ps1 -Shelf -Installer   # portable zip + Windows setup.exe installer
#   .\packaging\package-windows.ps1 -Shelf -SkipBuild   # repackage existing target\release binaries
#
# Needs cargo-about (see packaging\third-party-licenses.ps1). The Slint Royalty-free License also
# requires the "Made with Slint" badge on the download page: copy it from README.md into the
# GitHub release notes of any release that includes cloudwind-desktop.exe or the Shelf.
param(
    [switch]$Shelf,
    [switch]$Installer,
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot

Push-Location $root
try {
    $version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' |
        Select-Object -First 1).Matches[0].Groups[1].Value

    if (-not $SkipBuild) {
        $features = @()
        if ($Shelf) { $features = @("--features", "shelf") }
        if ($Shelf -and -not $env:SLIPSTREAM_WAKE_RELAY_URL) {
            # Compiled in as the push-wake default (docs/PUSH_WAKE_SETUP.md); config.json can still override.
            Write-Warning "SLIPSTREAM_WAKE_RELAY_URL is not set: this build ships with Android push wake off."
        }

        # Build cloudwind-agent and cloudwind-desktop separately so Cargo feature unification
        # does not leak winit/TLS/SQLite features across binaries (see docs/SIZE_MEMORY.md).
        & cargo build --release --locked -p cloudwind-agent @features
        if ($LASTEXITCODE -ne 0) { throw "cargo build (cloudwind-agent) failed" }

        & cargo build --release --locked -p cloudwind-desktop
        if ($LASTEXITCODE -ne 0) { throw "cargo build (cloudwind-desktop) failed" }
    }

    $stageName = "slipstream-$version-windows-x64"
    $stage = Join-Path $root "dist\$stageName"
    if (Test-Path $stage) { Remove-Item $stage -Recurse -Force -Confirm:$false }
    New-Item -ItemType Directory -Force -Path $stage | Out-Null

    & (Join-Path $PSScriptRoot "third-party-licenses.ps1") -Output (Join-Path $stage "THIRD_PARTY_LICENSES.md")
    Copy-Item target\release\cloudwind.exe, target\release\cloudwind-app.exe, target\release\cloudwind-desktop.exe, README.md -Destination $stage

    $zip = Join-Path $root "dist\$stageName-portable.zip"
    if (Test-Path $zip) { Remove-Item $zip -Force }
    Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zip -Force
    Write-Host "Wrote $zip"

    if ($Installer) {
        & (Join-Path $PSScriptRoot "package-installer.ps1") -SkipStage
    }
}
finally {
    Pop-Location
}
