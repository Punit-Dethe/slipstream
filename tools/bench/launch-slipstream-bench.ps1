param(
    [ValidateRange(5, 5000)] [int] $Items = 2000,
    [ValidatePattern('^[a-zA-Z0-9-]*$')] [string] $Suffix = ''
)
$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$profile = Join-Path $root "library-$Items$Suffix"
$agent = Join-Path $root 'bin\cloudwind.exe'
$config = Join-Path $profile 'config.json'
if (!(Test-Path -LiteralPath (Join-Path $profile 'stress-profile.txt')) -or !(Test-Path -LiteralPath $agent)) {
    throw 'Generate the library and install the bench binaries using the README.'
}
# A custom port bypasses the normal mutex, but both tray icons use the same name
# and desktop notches can overlap. Require the desktop to be free for manual use.
if (Get-Process -Name 'cloudwind-app', 'cloudwind' -ErrorAction SilentlyContinue) {
    throw 'Quit your normal Slipstream first. Close any active bench run as well.'
}
$port = Get-Random -Minimum 49000 -Maximum 49980
while (Get-NetTCPConnection -State Listen -LocalPort @($port, ($port + 1)) -ErrorAction SilentlyContinue) {
    $port = Get-Random -Minimum 49000 -Maximum 49980
}
$instance = Start-Process -FilePath $agent -ArgumentList @(
    '--config', ('"{0}"' -f $config), 'run', '--bind', '127.0.0.1', '--port', $port,
    '--ui-port', ($port + 1)
) -WindowStyle Hidden -PassThru
Write-Output "Slipstream Bench PID $($instance.Id). Open the shelf with Ctrl+Alt+Shift+F11. Quit via the tray."
