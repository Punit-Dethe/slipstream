# Session H — Capture thumbnails and combined measurements

## Capture thumbnails

The capture worker now tries Session G's bounded, colour-managed decoder at 256 px
on every platform. The decoder lives in `cloudwind-shelf-core` and has no Windows
dependency. On Windows the Shell remains the fallback for video, PDF, HEIC and
images that require a system codec or profile. macOS and Linux use the existing
portable thumbnail decoder as their fallback. The thumbnail worker still encodes and
publishes PNGs through the existing cache. Already stored thumbnails retain their pixels.

Windows-specific additions in this session are the explicit Shell fallback gate
and the measurement code that compares the Shell decoder and reads Win32 process
counters. The straight-alpha regression test exercises the common capture path.

### Method

Windows 11, Core i5-14600KF, Rust 1.96.0 MSVC, release. Seven fresh processes per fixture
and decoder, alternating the execution order within each pair. Each pair uses a new
source path with warm file data to avoid timing a Shell thumbnail-cache hit. The
benchmark uses the same decoder calls and image bound as the worker. It measures the
decoder in isolation, excluding the worker queue, PNG encoding and SQLite writes.
Private bytes, working sets, DLLs and thread counts are sampled immediately after the
child drops the decoded image. The process has the example's heap configuration, so
its retained commit is an isolated decoder cost rather than a whole-agent prediction.

```powershell
cargo run --release -p cloudwind-shelf-ui --example preview_decode_compare -- "$env:TEMP/slipstream-H-cards" 7 --card
```

### Results

Median [min–max], Shell → shared decoder. Commit is incremental, in MiB. See the
[per-trial CSV](results/H-card-decode.csv) for private and total working sets,
peak working set, and the per-format DLL and thread counts.

| 256 px thumbnail | Decode wall time (ms) | Retained commit | Peak commit above start |
| --- | ---: | ---: | ---: |
| JPEG 24 MP | 97.5 [95.3–115.5] → 114.7 [104.6–117.8] | 1.79 [1.76–1.87] → 0.36 [0.26–0.81] | 2.31 [2.28–2.39] → 2.67 [2.59–2.88] |
| JPEG 12 MP EXIF 6 | 70.8 [70.4–72.9] → 62.5 [53.7–64.1] | 1.81 [1.78–1.86] → 0.81 [0.44–1.18] | 2.36 [2.32–2.40] → 1.54 [1.47–1.54] |
| JPEG 12 MP Display P3 | 71.8 [71.2–72.7] → 55.9 [53.6–64.4] | 1.78 [1.76–1.84] → 0.77 [0.22–0.93] | 2.34 [2.32–2.40] → 1.51 [1.43–1.79] |
| JPEG 6 MP greyscale | 53.7 [50.8–55.2] → 16.9 [13.8–17.4] | 1.79 [1.72–1.87] → 0.44 [0.40–0.86] | 2.31 [2.25–2.38] → 0.48 [0.44–1.04] |
| PNG 4K RGB | 115.4 [113.2–116.5] → 54.3 [53.3–55.0] | 1.77 [1.70–1.86] → 0.57 [0.57–0.57] | 2.66 [2.61–2.76] → 0.57 [0.57–0.57] |
| PNG 4 MP RGBA | 67.2 [66.0–68.1] → 24.7 [24.6–25.1] | 1.81 [1.74–1.83] → 0.68 [0.68–0.68] | 2.76 [2.70–2.79] → 0.68 [0.68–0.68] |
| BMP 3 MP | 50.8 [49.4–53.0] → 17.7 [17.6–18.0] | 1.80 [1.73–1.92] → 0.37 [0.37–0.37] | 2.36 [2.28–2.49] → 8.97 [8.97–8.97] |
| WebP 3 MP lossless | 93.3 [90.6–145.0] → 46.0 [45.5–47.1] | 1.86 [1.79–1.92] → 0.37 [0.37–0.38] | 2.43 [2.34–2.48] → 20.13 [20.11–20.17] |
| GIF 800×600 | 46.6 [44.4–47.9] → 3.8 [3.6–3.9] | 1.79 [1.76–1.86] → 0.53 [0.53–0.53] | 2.34 [2.30–2.41] → 2.36 [2.36–2.36] |

The Shell added 24 DLLs for each fixture except WebP, which added 27. It left 6–9
additional threads. The shared decoder added zero DLLs and zero remaining threads
across all trials. JPEG decoding can create short-lived threads during the call.

Retained commit fell for every fixture. The 24 MP JPEG took 17 ms longer at the
median, and the full-raster BMP and WebP decoders raised transient peaks. These
costs occur on the bounded background worker. A lower-memory WebP and BMP decoder
would reduce the remaining peak without reintroducing the Shell load.

### Image checks

The paired 256 px crops have matching dimensions for all nine fixtures. The 4K RGB
PNG matches pixel for pixel. The EXIF 6 JPEG is upright in both crops, and the P3 crop
preserves the reference colours to the eye. The transparent PNG shows the largest
pixel difference. The new output keeps the original colours through the soft edge,
where the Shell output produces bright bands. A test checks the default capture
thumbnailer against a known straight-alpha pixel.

For a real-app spot check, copy a new transparent PNG, a portrait phone JPEG and a
P3 image file. The cards should have clean edges, upright orientation and natural
colours. Copy a video, HEIC or PDF to check its system thumbnail or file icon.
An executable's source-app icon can still bring in parts of the Shell stack.

The decoder comparison measures fresh requests. Session G's preview comparison
shows why a repeat hit in the Windows thumbnail cache can still beat a fresh decode.
The capture worker saves its own thumbnail and resumes from that PNG on subsequent
shelf opens.

## Combined phase measurement

See the dated section in [SIZE_MEMORY.md](../SIZE_MEMORY.md) for the comparison.
The two measured agents are release builds of `16777f2` with measurement hooks
and `0780886`, the production revision after the thumbnail change. Use the same
current harness for both. It starts the CLI agent on a private desktop with
loopback listeners, scratch profiles and five fresh processes per item count.
The portability follow-up `5ae8479` makes the existing Windows fallback explicit
and routes other platforms directly to the same portable fallback they already used.
Both Windows release binaries had the same file sizes after rebuilding that follow-up.

For the baseline, export `16777f2` into a scratch directory in the build tree.
Build both binaries there and record their sizes before adding any instrumentation.
Apply the `16777f2..1a73ea3` harness diff for `Cargo.lock`, the agent manifest
and example, `shelf_ui.rs`, and the shelf UI's `lib.rs` and `windows.rs`.
Copy the current `perf_probe.rs` and shelf UI `perf.rs` into that source tree
so the baseline supports the same hover reveal, focus and trace commands. Leave
`exp-alloc-trace` disabled. Add the same `crate::perf::mark("preview_pixels")` call
at the baseline's `pending.has_image = true` installation point. Rebuild the
baseline CLI agent. Its production shelf paths are otherwise those of `16777f2`.

```powershell
cargo build --release --locked -p cloudwind-agent --features shelf --bins --example shelf_perf
$harness = 'target/release/examples/shelf_perf.exe'
$scenario = '--loopback-cli', '--hover-open', '--activate', '--idle-context', '--runs', '5', '--cycles', '20'
& $harness @scenario --exe $baselineCli --items 500 --label before --out $beforeDir
& $harness @scenario --exe target/release/cloudwind.exe --items 500 --label after --out $afterDir
& $harness --compare $beforeDir $afterDir
```

Repeat for 0 and 5,000 items. The measured batches alternated the build that ran
first at each size. Both builds finished before timing began.

`--activate` establishes local focus after the first reveal settles and the harness
checks that each posted search character arrives. First-frame times start at
the hover reveal command, before local activation, and end at the submitted
layered frame. The edge poll, dwell and display scan-out are outside that
interval. Idle context switches count threads present at both snapshots and
include Windows input services once they load.

The main memory costs still visible in this scenario are text services after
focus and the preview canvas while open. Further work can profile preview frame
cost at 500 items and reduce the temporary full-raster allocations in the BMP
and WebP thumbnail paths. In the real app, check focused hover-open and the first
IME composition, then scroll and open or zoom a photo on a high-DPI display.
These exercises cover physical input, compositor pacing and large zoom rasters.

Verification passed with `cargo test --workspace --features cloudwind-agent/shelf --no-fail-fast`.
The shared decoder also passed `cargo check --locked -p cloudwind-shelf-core --features thumbnails`
for `x86_64-unknown-linux-gnu` and `aarch64-apple-darwin`. Full-agent cross-checks
stopped at native dependencies because the host lacks the Linux and macOS C cross-compilers.
