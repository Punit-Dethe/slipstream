# Generates THIRD_PARTY_LICENSES.md for the desktop releases with cargo-about.
#
#   cargo install cargo-about --locked --features cli     # once
#   .\packaging\third-party-licenses.ps1 [-Output <path>]
#
# Covers the desktop targets in packaging/about.toml with the agent's `shelf` feature on
# (agent and Shelf UI), so it is a superset of what any single release build
# contains. Only the permissive licenses accepted in packaging/about.toml pass; anything else
# fails the run. cargo-about cannot read Slint's own license file (LicenseRef-*.md), so the Slint
# Royalty-free License 2.0 section is appended here from packaging/licenses/ (the "has no license
# file" warnings cargo-about prints for the Slint crates are expected).
param(
    [string]$Output = "THIRD_PARTY_LICENSES.md"
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
if (-not [IO.Path]::IsPathRooted($Output)) {
    $Output = Join-Path (Get-Location) $Output
}
$Output = [IO.Path]::GetFullPath($Output)

if (-not (Get-Command cargo-about -ErrorAction SilentlyContinue)) {
    throw "cargo-about is not installed. Run: cargo install cargo-about --locked --features cli"
}

Push-Location $root
try {
    $generated = [IO.Path]::GetTempFileName()
    & cargo about generate --workspace --locked --fail `
        -c packaging/about.toml --features cloudwind-agent/shelf `
        packaging/about.hbs -o $generated
    if ($LASTEXITCODE -ne 0) { throw "cargo about generate failed" }

    $targets = [regex]::Match((Get-Content packaging/about.toml -Raw), '(?s)targets\s*=\s*\[([^\]]+)\]').Groups[1].Value
    $slintCrates = foreach ($target in [regex]::Matches($targets, '"([^"]+)"')) {
        & cargo tree --workspace --locked --features cloudwind-agent/shelf -e normal `
            --target $target.Groups[1].Value --prefix none -f "{p}|{l}|{r}"
        if ($LASTEXITCODE -ne 0) { throw "cargo tree failed" }
    }
    $slintCrates = $slintCrates |
        Where-Object { $_ -match "LicenseRef-Slint-Royalty-free-2\.0" } |
        ForEach-Object { ($_ -replace " \((\*|proc-macro)\)", "") } |
        Sort-Object -Unique

    $lines = New-Object System.Collections.Generic.List[string]
    $lines.Add("")
    $lines.Add("### Slint Royalty-free Desktop, Mobile, and Web Applications License 2.0")
    $lines.Add("")
    $lines.Add("Used by (offered as GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0; Slipstream uses the Royalty-free License 2.0):")
    foreach ($entry in $slintCrates) {
        $parts = $entry.Split("|")
        $name = $parts[0].Trim()
        $repo = if ($parts.Count -gt 2 -and $parts[2]) { $parts[2].Trim() } else { "https://slint.dev" }
        $lines.Add("- [$name]($repo)")
    }
    $lines.Add("")
    $lines.Add('```text')
    $lines.Add((Get-Content packaging/licenses/LicenseRef-Slint-Royalty-free-2.0.md -Raw -Encoding UTF8).TrimEnd())
    $lines.Add('```')

    $text = (Get-Content $generated -Raw -Encoding UTF8).TrimEnd() + "`n" + ($lines -join "`n") + "`n"
    $text = $text -replace "`r`n", "`n"
    $text = $text -replace '(?m)[ \t]+$', ''
    [IO.File]::WriteAllText($Output, $text, (New-Object System.Text.UTF8Encoding $false))
    Remove-Item $generated
    Write-Host "Wrote $Output ($($slintCrates.Count) Slint crates)"
}
finally {
    Pop-Location
}
