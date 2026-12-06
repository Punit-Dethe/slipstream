# Slipstream stress bench

Neither run showed sustained growth across the three round trips. Return-to-start private working set moved from 10.92 to 11.36 MiB with cold thumbnails and from 11.04 to 10.14 MiB with prepared thumbnails. Individual pages varied by more than the 1 MiB plateau criterion in both cases.

The prepared run built up from 12.57 MiB private bytes after open idle to 17.85 MiB on the first return, then finished at 16.84 MiB. In the cold run, lifetime peak commit hit 100.27 MiB and peak total working set hit 120.46 MiB within the first six outbound pages, while the agent was actively generating thumbnails. The prepared run reached 19.41 MiB peak commit during scrolling and 25.71 MiB with the subsequent high-resolution preview. The cold run's earlier lifetime peaks persisted in later samples.

The mixed timeline gives little evidence for a specific card type driving page-to-page growth. For trips 2 and 3 in both cases, the absolute Pearson correlations between adjacent-page memory change and each visible content count stayed below 0.11, including high-resolution originals. The first outbound prepared leg showed a weak negative association between visible image count and private working set change (r = −0.15). Correlations use approximate viewport ranges from the scroll geometry. The two sequential runs give no measure of run-to-run variation, and the prepared case could benefit from warm filesystem caches.

## Measurements

Windows 11 Pro build 26300, Intel Core i5-14600KF, Rust 1.96.0 MSVC release, shelf code at `2cae4e7` with the benchmark probe. One fresh process per case, cold first. Both covered 446 pages in each direction on every trip, for 2,676 per-page samples per case. The Windows desktop was in use during the runs.

All memory columns are MiB. First open is sampled after the presentation settles.

| Thumbnail case | State | Private bytes | Private WS | Total WS | Peak WS | Peak commit | Threads |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Cold | Closed idle | 11.83 | 7.65 | 27.70 | 34.22 | 18.38 | 22 |
| Cold | First open | 19.18 | 14.93 | 40.85 | 45.53 | 24.29 | 23 |
| Cold | Open idle for 10 s | 16.09 | 11.95 | 37.88 | 45.53 | 24.29 | 23 |
| Cold | Trip 1 far end | 18.00 | 11.54 | 18.18 | 120.46 | 100.27 | 15 |
| Cold | Trip 1 return | 17.93 | 10.92 | 15.98 | 120.46 | 100.27 | 17 |
| Cold | Trip 2 far end | 17.49 | 10.95 | 16.97 | 120.46 | 100.27 | 15 |
| Cold | Trip 2 return | 18.15 | 11.32 | 16.52 | 120.46 | 100.27 | 12 |
| Cold | Trip 3 far end | 17.33 | 10.75 | 16.53 | 120.46 | 100.27 | 12 |
| Cold | Trip 3 return | 18.17 | 11.36 | 16.57 | 120.46 | 100.27 | 12 |
| Cold | Decoded 48 MP preview | 20.84 | 14.89 | 24.80 | 120.46 | 100.27 | 12 |
| Cold | Closed after 20 cycles | 9.38 | 0.87 | 1.88 | 120.46 | 100.27 | 11 |
| Ready | Closed idle | 9.56 | 5.42 | 24.72 | 26.00 | 11.83 | 20 |
| Ready | First open | 12.98 | 8.72 | 34.01 | 34.01 | 12.98 | 21 |
| Ready | Open idle for 10 s | 12.57 | 8.39 | 33.68 | 34.01 | 12.98 | 21 |
| Ready | Trip 1 far end | 17.68 | 11.27 | 17.95 | 40.72 | 19.09 | 15 |
| Ready | Trip 1 return | 17.85 | 11.04 | 16.20 | 40.72 | 19.09 | 15 |
| Ready | Trip 2 far end | 17.20 | 10.41 | 15.54 | 40.72 | 19.41 | 15 |
| Ready | Trip 2 return | 17.42 | 10.68 | 15.91 | 40.72 | 19.41 | 12 |
| Ready | Trip 3 far end | 17.21 | 10.43 | 15.55 | 40.72 | 19.41 | 13 |
| Ready | Trip 3 return | 16.84 | 10.14 | 15.36 | 40.72 | 19.41 | 12 |
| Ready | Decoded 48 MP preview | 20.67 | 14.75 | 24.68 | 40.72 | 25.71 | 12 |
| Ready | Closed after 20 cycles | 9.16 | 0.78 | 1.78 | 40.72 | 25.71 | 11 |

| Thumbnail case | First open to frame (ms) | Scroll frame p50 (ms) | Scroll frame p95 (ms) | Preview to decoded frame (ms) |
| --- | ---: | ---: | ---: | ---: |
| Cold | 7.01 | 1.00 | 2.49 | 175.34 |
| Ready | 9.94 | 1.39 | 2.71 | 192.93 |

| Thumbnail case | Private bytes, later pages | Private WS, later pages | Trip 3 minus trip 1, private bytes | Trip 3 minus trip 1, private WS |
| --- | ---: | ---: | ---: | ---: |
| Cold | 16.66–19.29 | 2.38–12.61 | +0.24 | +0.43 |
| Ready | 16.43–19.10 | 2.57–12.31 | -1.01 | -0.89 |

- Cold results in `D:\SlipstreamBench\results\20261206-130927-986-cold`.
- Ready results in `D:\SlipstreamBench\results\20261206-132513-065-ready`.

## Reproduce

Build the release CLI and both examples from your worktree. The CLI starts the same agent and shelf runtime as the windowless desktop executable.

```powershell
$env:CARGO_TARGET_DIR = Join-Path (Get-Location) target
cargo build --release -p cloudwind-agent --features shelf --bin cloudwind
cargo build --release -p cloudwind-agent --features shelf --example shelf_perf --example stress_library
$bench = 'D:\SlipstreamBench'
New-Item -ItemType Directory -Force "$bench\bin" | Out-Null
Copy-Item target\release\cloudwind.exe, target\release\examples\shelf_perf.exe, target\release\examples\stress_library.exe "$bench\bin"
Copy-Item tools\bench\*.ps1, tools\bench\README.md $bench
& "$bench\bin\stress_library.exe" --items 2000 --seed 42 --pregen-thumbs --init-exe "$bench\bin\cloudwind.exe"
& "$bench\run-bench.ps1" -Thumbnails Cold
& "$bench\run-bench.ps1" -Thumbnails Ready
```

The generator uses the regular capture planner and executor for every row. Images enter as file captures referencing generated assets inside the profile. Link artwork and favicons are populated via the production link metadata store with fetching disabled. The generated profile has starred items, a Pinned collection, three other procedural collections, and a Grain collection. The model exposes favorites and collections for saved items. Thumbnail preparation uses the production bounded image decoder and thumbnail cache worker.

The benchmark copies a closed database to a temporary profile, then launches a fresh agent on a private Windows desktop and two random loopback ports in the 49xxx range. It reads D: originals and cached link artwork from the generated profile. Cold starts with zero image thumbnail references in the database copy and lets the agent's startup recovery generate them. Ready starts with 800 valid image thumbnail paths. Both agents generate thumbnails for the 36 file references during startup recovery. Both show the Grain dictations in History so the shelf contains the full 2,000-card timeline.

The benchmark advances the same scroll target that wheel events update, one viewport at a time, and verifies each animated offset before sampling. Each direction ends when an additional page request returns the same target. Three round trips are followed by decoded preview of the first card (an 8,000 × 6,000 JPEG) and 20 open/close cycles. Each sample includes private bytes, private working set, total working set, both lifetime peaks, threads, handles and CPU time. Scroll frame percentiles measure presentation duration. The harness records open latency from the probe command through the first presentation.

The seed-42 dataset has 800 images, 430 text snippets, 336 source excerpts, 348 links, 48 colors, 36 file references and two Grain dictations. Slipstream classifies 305 of the source excerpts as code. The library has 142 starred rows, 130 rows in Pinned, 70 links with preview images and 61 links with favicons. The image tiers contain 200 low, 440 mid and 160 high resolution captures. On disk the originals total 1.30 GiB over 561 JPEGs, 214 PNGs, 10 WebPs, nine BMPs and six GIFs.

See the [bench README](../../tools/bench/README.md) for artifact locations, the manual launcher and column definitions.
