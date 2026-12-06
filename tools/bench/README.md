# Slipstream stress bench

Use a PowerShell prompt from the repository root to build and install the tools. The measured process uses the same shelf runtime as the Windows desktop app. Its private Windows desktop stays offscreen.

```powershell
$env:CARGO_TARGET_DIR = Join-Path (Get-Location) target
cargo build --release -p cloudwind-agent --features shelf --bin cloudwind --bin cloudwind-app
cargo build --release -p cloudwind-agent --features shelf --example shelf_perf --example stress_library
$bench = 'D:\SlipstreamBench'
New-Item -ItemType Directory -Force "$bench\bin" | Out-Null
Copy-Item target\release\cloudwind.exe, target\release\cloudwind-app.exe, target\release\examples\shelf_perf.exe, target\release\examples\stress_library.exe "$bench\bin"
Copy-Item tools\bench\*.ps1, tools\bench\README.md $bench
```

## Generate a library

```powershell
D:\SlipstreamBench\bin\stress_library.exe --items 2000 --seed 42 --pregen-thumbs --init-exe D:\SlipstreamBench\bin\cloudwind.exe
```

The default count is 2,000 and the maximum is 5,000. Use `--suffix=-trial` to write a new profile alongside the default library. The generator reuses an existing matching profile only for thumbnail preparation. Run from the checkout used to build the generator. The seed, item count, generator version and tracked source corpus determine the images and snippets. App-generated row identifiers and keys vary. `library.csv` lists the newest-first content, dimensions, formats and payload sizes.

Images are procedurally rendered landscapes and UI captures, with several formats, some alpha, and JPEG EXIF rotation. Files refer to generated assets within the profile. Code excerpts come from tracked repository source. Text, colors and link URLs are generated offline. Some links have cached synthetic artwork or favicons. Stars and four collections include a **Pinned** collection for pinned examples. The store also creates a Grain collection from two dictation captures.

The thumbnail option uses the production bounded decoder and thumbnail worker, including its regular PNG publishing and database update. Omit it to leave the generated profile cold. You can prepare thumbnails later by rerunning the generator with the same profile arguments and `--pregen-thumbs`.

## Measure

Close the manual bench instance and let other builds finish first. With thumbnails prepared, run both cases against the same profile.

```powershell
& D:\SlipstreamBench\run-bench.ps1 -Items 2000 -Thumbnails Cold
& D:\SlipstreamBench\run-bench.ps1 -Items 2000 -Thumbnails Ready
```

Cold clears image-thumbnail references in a scratch database before agent startup, so normal background thumbnail generation runs during the benchmark. Ready verifies all original image thumbnails exist. Each run uses a fresh agent, a temporary copy of the database, and scratch loopback ports. The originals and prepared artwork are read from D:. Scroll movement follows the shelf's real scroll animation with a one-viewport target change per page. It traverses both endpoints three times, sampling when each target is reached. Each run also takes samples before opening, after first open, after 10 seconds open, during the decoded high-resolution preview, and after 20 open/close cycles.

Results go under `D:\SlipstreamBench\results\<timestamp>-<case>`. `summary.md` contains the lifecycle and round-trip tables. `samples.csv` has per-page samples, `pages.csv` joins by run and state and locates each viewport against `library.csv`, and `timings.csv` contains open latency and frame percentiles.

- **Private bytes** measures committed process-private memory. **Private WS** measures the resident private memory reported by Task Manager's Memory column.
- **Total WS** includes resident shared pages. **Peak WS** and **peak commit** are process lifetime high-water marks.
- **Scroll frame p50/p95** measures time in the presentation path. **Cold open first frame** measures the time from the probe's open command through the first presentation.
- The runner calls a plateau when all page samples in rounds 2 and 3 span at most 1 MiB and the round 3 return is within 1 MiB of round 1. Compare both working set and commit. Cold startup includes asynchronous thumbnail work, and mixed page content alone cannot establish a cause.

## Open by hand

Quit normal Slipstream from its own tray menu first. The manual launcher refuses to start while a Slipstream process is running because the tray icons have the same label and the visible desktop surfaces can overlap.

```powershell
& D:\SlipstreamBench\launch-slipstream-bench.ps1 -Items 2000
```

Press **Ctrl+Alt+Shift+F11** or use the tray menu to open the shelf. The profile disables clipboard capture, hover-open, the drag hot zone, and link fetching. Quit using the bench tray menu before reopening normal Slipstream. Manual edits affect the bench library. Use a separate `--suffix` profile for manual edits you want to keep out of repeated measurements.
