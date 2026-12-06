# Video playback in the preview (round 4, V1)

Clicking a video card opens the preview as before: the Shell poster with a Play button. Pressing
Play or Space now plays the video inline at panel size, with sound on. A control bar appears on hover,
while paused and while scrubbing. It holds play/pause, elapsed time, a seek bar (click or drag),
total time and mute. Arrowing to another card, closing the preview or hiding the shelf stops
playback and releases everything. Formats Windows can't decode show "This video can't play here"
with **Open in player** (the default app). Screenshots: `docs/screenshots/shelf/55_preview_video.png`
(pre-rolled, Play), `55b_preview_video_playing.png`, `55c_preview_video_paused.png`,
`55d_preview_video_unsupported.png`.

## Decision: a helper process (A), not Media Foundation in the agent (B)

Both options use the same player: the Media Foundation **Media Engine** in frame-server mode.
D3D11 decodes in hardware, the GPU scales the frame to the panel's box and converts it to BGRA,
and it is read back once per frame. The difference is where the player runs.

- **A — helper process.** The player runs in the same executable started as
  `cloudwind-app.exe --slipstream-video-helper <ring> <w> <h> <file>`. Frames reach the agent
  through a named shared-memory ring; commands go over the helper's stdin.
- **B — in process, loaded on demand.** The same engine runs on a thread in the agent, with
  `MFStartup` on open and `MFShutdown` on stop.

Measured with `video_bench` on a 1080p60 H.264 screen recording, 1100×620 box (a 1.5× panel),
playing 6 s. Raw output is in `results/V1-video-bench/`.

| | A: helper | B: in process |
| --- | --- | --- |
| Agent private bytes after stopping (+ trim) | **+0.0 MiB** (+2.6 MiB while open, which is the frame copy) | **+91 MiB** (1.5 → 92.8), never returned |
| Agent threads / DLLs after stopping | +0 / +1 (`sechost.dll`, already loaded in the agent) | +7 / +35 (`mfcore`, `nvppex`, audio, crypto, shell, …) |
| Stop (drop the player) | 0.5–0.8 ms, never blocks | **242 ms** blocking the UI thread (`Shutdown` + `MFShutdown`) |
| Open → first frame | 250 ms | 245 ms |
| Play → first moving frame | 50–58 ms | 50 ms |
| Frame rate / interval p50 | 59.1 fps / 20.0 ms | 59.5 fps / 20.0 ms |
| CPU while playing (1080p60) | agent 2.9 % + helper 20–32 % | agent 34.6 % |

B is rejected because Media Foundation never unloads. After `Shutdown`, `MFShutdown`,
`CoUninitialize` and the agent's own trim, 91 MiB of commit, 7 threads and 35 DLLs stay in the
process for its lifetime. That breaks the rule that memory returns to the pre-play level. A returns
everything because the helper process exits. Its latency and pacing match B's.

Where a player's memory goes (`video_bench stages`, cumulative in one process):

| Stage | Private MiB | Private WS MiB | Threads | DLLs |
| --- | ---: | ---: | ---: | ---: |
| nothing | 1.5 | 0.1 | 4 | 30 |
| + `MFStartup` | 1.5 | 0.4 | 4 | 30 |
| + D3D11 video device + DXGI device manager | 48.7 | 7.9 | 20 | 58 |
| + Media Engine pre-rolled on the first frame | 119.3 | 48.2 | 37 | 91 |

Most of a helper's ~110 MiB private bytes is driver and decoder commit that is never touched. Its
**private working set** is what costs RAM, so the helper trims itself whenever it goes idle
(pre-rolled or paused): `HeapCompact` plus `SetProcessWorkingSetSizeEx(-1, -1)`. This brings a
pre-rolled helper from ~48 MiB down to ~0.3–12 MiB of private working set. Set
`SLIPSTREAM_VIDEO_NO_TRIM=1` to compare.

## How it works

Shared code, platform-agnostic:

- `cloudwind-platform/src/video.rs`:
  - the `VideoPlayer` trait: `play`, `pause`, `seek(ms, exact)`, `set_muted`, `status`,
    `read_frame`;
  - `open_video(path, max_w, max_h)`, which returns at once; the player then pre-rolls paused on
    the first frame;
  - the `FrameRing`: a 4 KiB header of atomics plus 3 BGRA slots. A torn-read check drops a frame
    the writer lapped while it was being copied;
  - the line protocol for commands, `fit_frame` and `format_clock`.
- `cloudwind-shelf-ui/src/video_view.rs`: the lifecycle, polling, frame install and the
  properties the panel shows.
- `ui/preview.slint`: `VideoOverlay`, `SeekBar` and `VideoButton`, built from the existing dark
  chip and button styles.

Windows backend (`cloudwind-platform/src/windows/video.rs`):

- **Nothing loads before it is needed.** `mfplat.dll` and `d3d11.dll` are loaded with
  `LoadLibraryExW` in the helper only, and their functions are resolved with `GetProcAddress`. The
  agent's import table is unchanged: `dumpbin /dependents` lists the same 32 DLLs. The new imports
  (`OpenFileMappingW`, `TerminateProcess`, `CoCreateInstance`, …) all come from DLLs the agent
  already imported.
- **The helper can't outlive the shelf.** The agent holds the helper's stdin. When the pipe
  reaches end-of-file (the preview closed, the agent exited or crashed), the helper calls
  `TerminateProcess` on itself. Dropping the player also closes stdin, kills the child and unmaps
  the ring, and it never waits.
- **Only the shipped executables can start a helper.** `run_video_helper_if_requested()` at the
  top of `main` (in `cloudwind.exe` and `cloudwind-app.exe`, shelf feature) is the only thing that
  enables `open_video`. Test and example binaries report Unsupported instead of spawning copies of
  themselves; they inject a scripted player with `set_player_factory`.
- The helper:
  - is spawned with `CREATE_NO_WINDOW`;
  - creates a hardware D3D11 device with `VIDEO_SUPPORT`, then a `MFCreateDXGIDeviceManager`;
  - uses a BGRA render target the size of the box, plus a staging texture for the readback;
  - falls back to a WIC bitmap in system memory if D3D fails (`SLIPSTREAM_VIDEO_CPU=1` forces
    it; it costs ~160 MiB working set and 53 % CPU, so it is only a fallback);
  - waits on the compositor clock (`DwmFlush`-style `wait_for_compositor_frame`) while playing or
    settling, and blocks on its command channel otherwise. It uses no CPU while paused.
- **Unsupported:** the engine reports an error, or no first frame arrives within 20 s. The agent
  side also falls back to Unsupported if the helper can't be started.

The agent side (`video_view.rs`):

- **When the player starts.** A click that opens a video's preview starts the player at once (the
  owner's call: Play must start instantly). Arrowing onto a video while the preview is open starts
  it after 150 ms, so fast arrowing never spawns and kills helpers back to back. Nothing starts on
  hover, scroll or shelf open. There is no autoplay.
- **Poster first.** The pre-rolled frame stays off screen while the Shell poster is shown. It
  replaces the poster only once the user presses Play or scrubs, or when there is no poster.
  The first decoded frame is exactly what Play starts on, so the switch is invisible.
- **Frames.** Each new frame is copied from the ring into one of two `SharedPixelBuffer<Rgb8Pixel>`
  (ping-pong, BGRA → RGB, ≈2 MiB each at 1100×620). It is installed on its own
  `preview-video-frame` property, so a frame marks only the video rectangle dirty. With partial
  redraw, the layered window updates just that rectangle.
- **Polling.** The view is a `FrameDriver` on the shelf window's compositor clock. It runs only
  while loading, playing or settling a command (45 frames), and stops while paused. The playback
  position is pushed to the window together with a new frame, or every 250 ms when there is no
  frame, not on every display tick. On other OSes (and in tests) a 16 ms timer stands in.
- **Seeking.** While scrubbing, seeks go out at most every 40 ms in approximate (key frame) mode.
  On release, an exact seek goes out, and playback resumes if the video was playing.
- **Stopping.** Switching items, closing the preview, hiding the shelf or deleting the item drops
  the player and both buffers, and clears the frame property.

## Measured: the agent with the harness

`shelf_perf --items 500 --runs 3 --video rec-1080p60-h264.mp4`, release builds:

- **Before:** `31b01a4`, the commit before this work. Its video preview is the poster plus a Play
  button that opens the default app.
- **After:** this branch.

Medians in MiB; raw data in `results/V1-video-before/` and `results/V1-video-after/`.
The harness clicks the video card (`video_preview_open`), presses Play for 4 s (`video_playing`)
and closes the preview (`video_preview_closed`). `_helper` rows are the helper process alone.

| State | Private bytes before → after | Private WS before → after |
| --- | ---: | ---: |
| never opened (startup) | 5.19 → 5.11 | 3.86 → 3.79 |
| idle closed 5 s | 4.26 → 4.20 | 0.34 → 0.34 |
| first open (cold) | 6.91 → 6.80 | 4.27 → 4.18 |
| scrolled | 7.04 → 6.97 | 4.45 → 4.38 |
| image preview open | 13.21 → 13.15 | 10.25 → 10.17 |
| closed after 20 cycles | 8.02 → 7.97 | 1.85 → 1.14 |
| notch gone | 8.02 → 7.94 | 0.76 → 0.75 |
| **video preview open, not played** (agent) | 14.09 (poster) → 14.04 | 11.31 → 11.23 |
| ↳ helper (pre-rolled, trimmed) | — → 108.1 | — → **10.9** [0.7–13.7] |
| **video playing** (agent) | (14.09, poster) → 16.75 | (11.32) → 13.93 |
| ↳ helper (playing) | — → 116.4 | — → **31.7** [21.8–34.6] |
| **video preview closed** (agent) | 10.04 → 9.98 | 7.28 → 7.21 |
| helpers left after close | — → 0 | |

What this shows:

- **No state that doesn't involve video moved beyond noise.** Every after value is equal to or
  slightly below the before value. Never-opened, idle, first open, scrolling, the image preview and
  the closed shelf are unchanged.
- **"Video open, not played" costs nothing extra in the agent** (14.04 vs the poster-only 14.09).
  The helper adds about 11 MiB of private working set and about 108 MiB of commit. The commit is
  mostly untouched driver reservations, not RAM.
- **Playing costs the agent +2.7 MiB:** two frame buffers plus Slint's image of them. The helper
  uses about 32 MiB of private working set (1080p).
- **After closing, the agent is back to the level before the preview opened.** No helper is left.
- **Timings without video didn't move.** Cold open first frame: 6.24 → 5.99 ms. Scroll frame p95:
  2.19 → 2.53 ms. Preview first frame: 6.50 → 4.26 ms. Hide → hidden: 225 → 221 ms. Warm frame p95:
  3.07 → 2.93 ms.

Latency and pacing in the agent (after):

| | Value |
| --- | ---: |
| Click → player pre-rolled (trace / wall incl. probe) | 247 ms / 349 ms |
| Click → poster on screen (unchanged; shown meanwhile) | 39 ms |
| Play → first moving frame on screen | **3.5 ms** (pre-rolled: the next compositor tick) |
| Video frames in 4 s / interval p50 / p95 / max | 239 (59.8 fps) / 19.9 / 20.5 / 50.6 ms |
| Render pass p50 / p95 while playing | 1.14 / 2.40 ms |
| CPU while playing 1080p60: agent / helper | 12–18 % / 22–27 % of one core |

The display here runs at 100 Hz, so 60 fps content lands on alternating 10/20 ms ticks. That is
why the interval p50 is 20 ms. The agent's CPU fell from ~18 % to ~12 % (single run) once the position
was published only with new frames. Render passes stay at the display rate (400 in 4 s) because
the driver must look for a new frame on every tick. A tick without one has an empty dirty region,
and no window update happens.

## Measured: formats and sizes (helper)

`video_bench helper <clip> --secs 6`, 1100×620 box, procedurally generated 12 s screen recordings
with AAC audio (`examples/video_fixtures.rs`):

| Clip | Open → first frame | Play → moving | fps | Helper CPU | Helper private WS pre-rolled / playing | Helper private bytes playing |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1080p60 H.264 | 250 ms | 58 ms | 59.1 | 33 % | 12.0 / 31.4 MiB | 115 MiB |
| 1080p60 HEVC | 267 ms | 53 ms | 59.3 | 20 % | 0.3 / 16.3 MiB | 108 MiB |
| 2160p30 H.264 | 287 ms | 65 ms | 29.8 | 15 % | 0.3 / 42.5 MiB | 232 MiB |
| 2160p30 HEVC | 259 ms | 64 ms | 29.8 | 17 % | 0.3 / 16.1 MiB | 167 MiB |

In every run:

- the reader process (the agent's side) stays at +2.6 MiB private;
- seek → frame takes 7–24 ms;
- stop takes under 1 ms, and the helper is gone.

4K costs more commit in the helper (decoder surfaces at native resolution) but not in the agent:
frames always arrive at panel size. The HEVC clips come out 1094×620 instead of 1100×618 because
the encoder pads 1080 to 1088 rows. The engine reports that padded size, so a sliver of letterbox
is lost at the bottom. That is cosmetic and left as is.

## Checking it

- `cargo test --workspace --features cloudwind-agent/shelf --no-fail-fast`.
  `tests/preview_video.rs` covers:
  - the player starts on click, paused, with no autoplay;
  - Space and Play toggle playback;
  - arrowing onto a video is debounced;
  - switching, closing and hiding drop the player;
  - unsupported files show the fallback.

  `video.rs` unit tests cover the ring (order, torn frames), status, commands, `fit_frame` and
  `format_clock`.
- `cargo run -p cloudwind-shelf-ui --example screenshots` renders 55–55d with a scripted player.
- `cargo run --release -p cloudwind-platform --example video_fixtures` writes the test clips to
  `%TEMP%\slipstream-video\`. Then run
  `target\release\examples\video_bench.exe helper|inproc|stages <clip> [--box WxH] [--secs N]`.
- `shelf_perf --video <clip>` adds the video scenario to the harness (probe commands
  `VIDEO_TOGGLE` / `VIDEO_STATE`).

## Other platforms

macOS (AVFoundation) and Linux (GStreamer) backends would keep the same helper shape. Notes:
[CROSS_PLATFORM.md](CROSS_PLATFORM.md#video-playback-round-4-v1). Until then `stub.rs` returns
Unsupported and the panel offers Open in player.
