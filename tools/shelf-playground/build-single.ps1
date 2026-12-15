# Bundles tools/shelf-playground/ into a single self-contained HTML file
# (tools/shelf-playground/slipstream-shelf-lab.html) with zero external dependencies.

$ErrorActionPreference = "Stop"
$dir = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoRoot = Split-Path -Parent (Split-Path -Parent $dir)

$html = Get-Content "$dir\index.html" -Raw -Encoding UTF8
$css = Get-Content "$dir\styles.css" -Raw -Encoding UTF8
$icons = Get-Content "$dir\icons.js" -Raw -Encoding UTF8
$data = Get-Content "$dir\data.js" -Raw -Encoding UTF8
$app = Get-Content "$dir\app.js" -Raw -Encoding UTF8

$wallPath = "$dir\wallpaper.webp"
$iconPath = Join-Path $repoRoot "assets\brand\slipstream-icon-64.png"
if (-not (Test-Path $iconPath)) { $iconPath = "$dir\slipstream-icon.png" }

$wallDataUri = "data:image/webp;base64," + [Convert]::ToBase64String([IO.File]::ReadAllBytes($wallPath))
$iconDataUri = "data:image/png;base64," + [Convert]::ToBase64String([IO.File]::ReadAllBytes($iconPath))

# Keep main <style> clean of base64; inject wallpaper in a dedicated bottom <style> block
$cssClean = $css.Replace('url("./wallpaper.webp")', 'var(--embedded-wallpaper-url)')

# Deduplicate icon base64 once in JS and wire the taskbar icon automatically
$iconBootstrap = @"
window.SLIPSTREAM_ICON_URI = "$iconDataUri";
(function () {
  var tbImg = document.querySelector('#taskbarShelfBtn img');
  if (tbImg) tbImg.src = window.SLIPSTREAM_ICON_URI;
})();
"@

$appClean = $app.Replace('src="./slipstream-icon.png"', 'src="${window.SLIPSTREAM_ICON_URI}"')
$combinedJs = ($iconBootstrap + "`n`n" + $icons + "`n`n" + $data + "`n`n" + $appClean).Replace("</script>", "<\/script>")

$out = $html.Replace('<link rel="stylesheet" href="./styles.css" />', "<style>`n$cssClean`n</style>")
$out = $out.Replace('<img src="./slipstream-icon.png" alt="Slipstream" />', '<img src="" alt="Slipstream" />')

$scriptTags = @'
  <script src="./icons.js"></script>
  <script src="./data.js"></script>
  <script src="./app.js"></script>
'@
$out = $out.Replace($scriptTags, "<script>`n$combinedJs`n</script>")

$wallBlock = @"

<!-- Embedded Wallpaper Asset (kept at bottom so the source code above stays clean to read/share with AI tools) -->
<style id="embedded-wallpaper">
:root { --embedded-wallpaper-url: url("$wallDataUri"); }
</style>
</html>
"@
$out = $out.Replace("</html>", $wallBlock)

$outPath = "$dir\slipstream-shelf-lab.html"
[IO.File]::WriteAllText($outPath, $out, (New-Object System.Text.UTF8Encoding($false)))

Write-Host ("Built {0} ({1:N1} KB)" -f $outPath, ((Get-Item $outPath).Length / 1KB))
