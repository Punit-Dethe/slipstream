param(
    [ValidateRange(5, 5000)] [int] $Items = 2000,
    [ValidatePattern('^[a-zA-Z0-9-]*$')] [string] $Suffix = '',
    [ValidateSet('Cold', 'Ready')] [string] $Thumbnails = 'Ready'
)
$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$profile = Join-Path $root "library-$Items$Suffix"
$harness = Join-Path $root 'bin\shelf_perf.exe'
$agent = Join-Path $root 'bin\cloudwind.exe'
if (!(Test-Path -LiteralPath (Join-Path $profile 'stress-profile.txt'))) {
    throw "Generate the library first: $profile"
}
if (!(Test-Path -LiteralPath $harness) -or !(Test-Path -LiteralPath $agent)) {
    throw 'Install the bench binaries using the README.'
}
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss-fff'
$out = Join-Path $root "results\$stamp-$($Thumbnails.ToLowerInvariant())"
$port = Get-Random -Minimum 49000 -Maximum 49980
while (Get-NetTCPConnection -State Listen -LocalPort @($port, ($port + 1)) -ErrorAction SilentlyContinue) {
    $port = Get-Random -Minimum 49000 -Maximum 49980
}

$arguments = @('--stress-profile', $profile, '--exe', $agent, '--loopback-cli',
    '--port-base', $port, '--runs', 1, '--cycles', 20, '--label', $Thumbnails, '--out', $out)
if ($Thumbnails -eq 'Cold') { $arguments += '--cold-thumbs' } else { $arguments += '--ready-thumbs' }
$ErrorActionPreference = 'Continue'
& $harness @arguments
$ErrorActionPreference = 'Stop'
if ($LASTEXITCODE -ne 0) { throw "Shelf perf harness exited with code $LASTEXITCODE." }

$samples = Import-Csv -LiteralPath (Join-Path $out 'samples.csv')

$report = @(
    '## Scroll distance and memory',
    '',
    '| Round trip | Private bytes at far end | Private bytes back at start | Private WS at far end | Private WS back at start |',
    '| --- | ---: | ---: | ---: | ---: |'
)
foreach ($pass in 1..3) {
    $end = $samples | Where-Object state -eq "scroll_${pass}_end"
    $start = $samples | Where-Object state -eq "scroll_${pass}_start"
    $report += "| $pass | $($end.private_bytes_mib) | $($start.private_bytes_mib) | $($end.private_ws_mib) | $($start.private_ws_mib) |"
}
$report += ''
foreach ($metric in 'private_bytes_mib', 'private_ws_mib') {
    $latePages = $samples | Where-Object state -Match '^page_[23]_'
    $band = $latePages.$metric | ForEach-Object { [double] $_ } | Measure-Object -Minimum -Maximum
    $firstReturn = [double] ($samples | Where-Object state -eq 'scroll_1_start').$metric
    $lastReturn = [double] ($samples | Where-Object state -eq 'scroll_3_start').$metric
    $drift = $lastReturn - $firstReturn
    $width = $band.Maximum - $band.Minimum
    $finding = if ($width -le 1 -and [Math]::Abs($drift) -le 1) { 'plateau within 1 MiB' }
        elseif ($drift -gt 1) { 'higher after repeated scrolling' }
        else { 'varies by more than 1 MiB across later pages' }
    $report += ('- {0}: {1}. Rounds 2–3 page range {2:F2}–{3:F2} MiB, round 3 versus round 1 return {4:+0.00;-0.00;0.00} MiB.' -f
        $metric, $finding, $band.Minimum, $band.Maximum, $drift)
}
$report | Add-Content -LiteralPath (Join-Path $out 'summary.md') -Encoding UTF8
$report | Write-Output
Write-Output "Results in $out"
