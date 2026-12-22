# Compiles the per-user Windows installer (dist\slipstream-<version>-windows-x64-setup.exe)
# with Inno Setup 6.
#
#   .\packaging\package-installer.ps1              # stages (with -Shelf) if needed, then builds installer
#   .\packaging\package-installer.ps1 -SkipStage   # uses an existing dist\slipstream-<version>-windows-x64 stage dir
param(
    [switch]$SkipStage
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
& (Join-Path $PSScriptRoot "check-release-env.ps1")

function Find-Iscc {
    $cmd = Get-Command iscc -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }

    $candidates = @(
        (Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe"),
        (Join-Path ${env:ProgramFiles(x86)} "Inno Setup 6\ISCC.exe"),
        (Join-Path $env:ProgramFiles "Inno Setup 6\ISCC.exe")
    )
    foreach ($c in $candidates) {
        if ($c -and (Test-Path $c)) { return $c }
    }
    throw "Inno Setup 6 (ISCC.exe) not found. Install it with: winget install --id JRSoftware.InnoSetup --scope user"
}

Push-Location $root
try {
    $version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' |
        Select-Object -First 1).Matches[0].Groups[1].Value

    $stage = Join-Path $root "dist\slipstream-$version-windows-x64"
    if (-not $SkipStage -or -not (Test-Path $stage)) {
        & (Join-Path $PSScriptRoot "package-windows.ps1") -Shelf
    }

    $iscc = Find-Iscc
    $iss = Join-Path $PSScriptRoot "slipstream.iss"

    & $iscc "/DMyAppVersion=$version" "/DStageDir=$stage" $iss
    if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE" }

    $setupExe = Join-Path $root "dist\slipstream-$version-windows-x64-setup.exe"
    if (-not (Test-Path $setupExe)) { throw "Expected installer not found at $setupExe" }
    Write-Host "Wrote $setupExe"
}
finally {
    Pop-Location
}
