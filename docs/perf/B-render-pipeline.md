# Session B: render pipeline and windows (shelf + notches)

Scope: everything from "Slint wants a frame" to "pixels on screen" for the shelf window and the
notch windows: per-frame cost, buffers, partial redraw, open latency, frame pacing and compiler
settings. Date: 2026-12-06. Machine: 20-thread desktop, 100 Hz display. Other sessions were
building in parallel, so absolute times wander between runs. Every comparison below is
interleaved A/B runs of the same scenario, and the spread is stated.

## Results

| What | Before | After | How |
|---|---|---|---|
| Open-spring frame, render (real pipeline, 100%) | 1.38-1.42 ms median | 1.02-1.05 ms | opaque blend fast path |
| Wheel-scroll frame, render (real pipeline) | 1.10-1.33 ms | 0.86-0.91 ms | same |
| Hover frame, render (real pipeline) | 0.39-0.44 ms | 0.36-0.38 ms | same |
| Open-spring frame, render (headless, 150%) | 2.46 ms (p95 3.1-3.8) | 1.57-1.59 ms (p95 2.0-2.2) | same |
| Present interval during the open spring | 11.50 ms (clock 10.35 ms) | 10.52 ms (= clock) | tick request pipelined |
| Frames presented in the 700 ms open phase | 128-130 | 140 | same |
| Close spring present interval p95 | 10.96-11.26 ms | 10.62-10.64 ms | same |

Both changes are bit-identical in output. Memory is unchanged: neither keeps anything alive.

## Tools (reusable)

- `crates/cloudwind-shelf-ui/examples/render_bench.rs` is a headless rasteriser benchmark. It
  renders the real `ShelfWindow` with the same pixel type and `ReusedBuffer` mode as the Win32
  adapter and times each frame of a scripted session: cold frame, fresh reveal-0 frame (the
  first frame of an open), open and close springs (the `NotchMotion` constants), a pointer
  sweep over the cards, wheel scrolling, idle redraws and full repaints. It prints the median,
  p95, p99, max and dirty area per scenario.
  `cargo run --release -p cloudwind-shelf-ui --example render_bench -- [scale] [runs]`
  - `RENDER_BENCH_HASH=1` switches to a virtual 16 ms clock and prints an FNV hash of every
    rendered frame. Two builds with the same hash rendered identical pixels in every frame of
    the session. Use this to prove a renderer change keeps the look.
  - `RENDER_BENCH_PROFILE=1` turns on a sampling profiler that needs no admin rights (ETW does).
    A thread suspends the UI thread every ~0.5 ms and unwinds it with the x64 unwind tables,
    and dbghelp adds symbols at the end. It prints self time, inclusive time and self time by
    source line. `RENDER_BENCH_CALLERS=a,b` also prints the callers of chosen functions. Build
    with `cargo build --profile profiling ...`, a new profile that is release with line tables
    and no strip, then run the exe from `target/profiling/examples`.
- `crates/cloudwind-shelf-ui/examples/present_bench.rs` runs the real pipeline: the native Win32
  platform, the layered DIB, `UpdateLayeredWindowIndirect`, `NotchMotion` on the compositor
  clock. The window is parked at x = -20000 and shown without activation. It never appears on
  the desktop or takes focus. Input is posted to the window's own HWND. Each cycle runs:
  open (700 ms), hover (400 ms), scroll (500 ms), idle (1 s), close (500 ms). It reports, per
  phase: render and ULW time (median/p95/p99), dirty %, present intervals vs. the clock and
  late frames (> 1.5 periods). It also reports open() → first present (cold and warm), the
  first frame's render/ULW split, frame-clock evenness, CPU time and memory.
  `cargo run --release -p cloudwind-shelf-ui --example present_bench -- [cycles]`
- `CLOUDWIND_SHELF_FRAME_TRACE=<csv>` (existing) now writes
  `present_qpc_elapsed_ns,render_ns,ulw_ns,dirty_px,frame_px` per present. It can be used on
  the real agent too. It is still zero cost when unset (one `Option` check per frame).

## Baseline (before any change)

Headless, scale 1.5, canvas 1488 × 387 px, 20 runs per process, 3 processes, opt-level "s":

| Scenario | Median | p95 | Dirty |
|---|---|---|---|
| Full repaint | 2.58-2.67 ms | 3.1-3.9 ms | 100% |
| Open spring | 2.53-2.59 ms | 3.97-4.00 ms | 83% |
| Close spring | 17-25 µs | 0.72-0.80 ms | 7% |
| Hover sweep | 0.59-0.62 ms | 1.05-1.12 ms | 12% |
| Wheel scroll | 1.85-1.92 ms | 2.85-3.03 ms | 33% |
| Idle redraw (nothing changed) | 80-84 µs | 0.42-0.48 ms | ~0 |

Real pipeline, scale 1.0, canvas 992 × 258, 100 Hz, 5 cycles, 3 runs. Open render 1.38-1.42 ms,
scroll 1.10-1.33 ms, hover 0.39-0.44 ms. ULW 40-100 µs median. 0 late frames in quiet runs.
Idle goes fully quiet: there are 0 presents more than 450 ms after the last wheel event, once
the 300 ms scroll ease ends. The hidden shelf does no frames.

### Where a frame goes (profile)

Before any change, **~80% of a shelf frame was the notch body**. The black notch is one big
`Path` (notch.slint). For every frame whose dirty area touches the notch (hover, scroll, open,
any card change), Slint's software renderer does three things:
1. It allocates a coverage mask of the full path size, `path_w × path_h` bytes. That is 520 KB
   at 150%, which is over the NT heap's VirtualAlloc threshold, so every frame pays
   VirtualAlloc/VirtualFree and page faults.
2. It re-rasterises the whole path into that mask with zeno, even if only one card changed.
3. It blends each covered pixel separately through `TargetPixel::blend`, using the general
   premultiplied "over" formula (4 multiply/divides per pixel), even for fully covered opaque
   black. This loop (`path.rs:102`, inlined `draw_mask`) alone was **~77% of render time**.

Text was ~12%, rounded and gradient rectangles ~10% (the card-row edge fades), and images a few
%. Allocation and ULW were small.

## Changes kept

### 1. Opaque fast path in the layered pixel blend (`windows.rs`, `PremultipliedBgra::blend`)

When the source alpha is 255, the pixel is replaced instead of blended. With `a = 255 - 255 = 0`,
the general formula reduces to exactly this, so the output is bit-identical. A unit test
(`opaque_blend_fast_path_is_bit_identical`) checks it against the old formula. This cuts the
per-pixel cost of the notch interior and of every opaque primitive Slint blends pixel by pixel.

- Headless, 2 interleaved pairs: open spring 2.46 → 1.57-1.59 ms median (p95 3.1-3.8 → 2.0-2.2),
  scroll 1.80-1.84 → 1.25-1.27 ms, hover 0.545 → 0.40-0.42 ms, full repaint 2.48 → 1.59-1.60 ms.
- Real pipeline, 3 interleaved pairs: open 1.38-1.42 → 1.02-1.05 ms, scroll 1.10-1.33 → 0.86-0.91
  ms, hover 0.39-0.44 → 0.36-0.38 ms.

### 2. Pipelined compositor tick request (`windows.rs`, `update_frames_inner`)

The compositor-clock thread waits for a tick only when asked. Before, the UI thread asked
**after** it had rendered and presented, so each animation frame interval was the clock period
plus the render time. A frame that rendered for just over one period also waited for a whole
extra tick, which halves the frame rate on a slow machine. Now the next tick is requested as
soon as a tick is taken, and the wait overlaps the render. A request already in the channel
counts as pending. Before, a full channel cleared `frame_pending`.

- Off-screen, 3 interleaved pairs: open-spring present interval median 11.50-11.55 → 10.52-10.53 ms.
  That equals the measured clock period of 10.35-10.44 ms. Frames in the 700 ms open phase went
  from 128-130 to 140, and close interval p95 from 10.96-11.26 to 10.62-10.64 ms.
- The cost is at most one extra wake after an animation settles (the tick arrives, nothing needs
  a frame, nothing is drawn).

## Measured and rejected

| Idea | Result | Why rejected |
|---|---|---|
| `opt-level = 3` for the whole release profile | Render median -1 to -8%, mean p95 -10 to -18% (6 interleaved pairs, headless). Real pipeline about -5 to -7% in quiet runs | Binary 11.2 → 14.3 MB (+27%), and working set after the run +0.2-0.4 MiB (more code pages touched). Memory comes first, and the speed gain is small next to change 1. Worth revisiting if a slow-machine test shows dropped frames. |
| `opt-level = 3` only for hot crates (`i-slint-core`, `i-slint-renderer-software`, `i-slint-common`, `zeno`, `skrifa`, `swash`, `cloudwind-shelf-ui`) | No measurable change, +2.7 MB | With fat LTO the merged module is re-optimised at the final binary's level ("s"), so per-package levels on dependencies do almost nothing. |
| `target-cpu` above baseline x86-64 | Not built | x86-64-v2 is required only by Windows 11 24H2. The agent still supports Windows 10, and the hot loop is Slint's scalar per-pixel code, not something wider vectors fix without runtime dispatch. |
| One `update_timers_and_animations` per loop wake instead of two (Slint reads the `SLINT_SLOW_ANIMATIONS` env var on every call) | The env lookup costs 0.1 µs in isolation (88 vars). The profiler's ~36 µs was sampling bias: it suspends the thread inside the env/heap lock. | Not measurable. Reverted. |
| Snap the frame clock to DWM `qpcVBlank` for even spring steps | Wake-time steps are already even: \|step − mean\| median 0.07-0.16 ms, p95 0.30-0.38 ms. `qpcVBlank` stops advancing while DWM is idle, which would give zero-length steps. | Worse. |
| Keep the DIB across hide for a faster first frame | The first frame of an open costs render 0.18-0.19 ms + ULW 0.11-0.13 ms + DIB creation 0.03-0.07 ms. Keeping the DIB would save ~0.1 ms of first-touch page faults. | 1.0 MB (100%) to 2.2 MB (150%) kept while closed, to save ~0.1 ms. Hover-open is already well under one frame. |
| Whole-window fades via `SourceConstantAlpha` (close-with-preview fade, reduced-motion fades) | Not built | Slint's `opacity` multiplies each primitive's alpha, while `SourceConstantAlpha` is group opacity. Mid-fade frames would differ (the black body would no longer show through a fading card), so the look changes. The fades are 120 ms (~12 frames), so the saving is small. |

## Open latency

Warm, real pipeline: from `NotchMotion::open()` to the first `UpdateLayeredWindowIndirect` takes
**0.7-0.8 ms** (cold 0.8-1.0 ms). Of that, rasterising the reveal-0 frame is 0.04-0.09 ms
headless (0.18-0.19 ms in the DIB, including first-touch page faults), ULW 0.11-0.13 ms, and
`CreateDIBSection` 0.03-0.07 ms. `SetWindowTextW` on every show is 17-31 µs. **The largest piece
is Slint's own `Window::show()` before it reaches our adapter: 0.6-1.6 ms right after
`ShelfController::resume()`, ~0.1 ms without it.** That is tree instantiation and property
evaluation after the model reload. It belongs to the model/tree side (sessions C/D) and shows
up in the agent's open path the same way.

## Buffers

- Shelf: exactly one full-size buffer, the DIB section (4 B/px of the canvas: 1.0 MB at 100%,
  2.2 MB at 150% for 1488 × 387). Slint renders straight into it (no staging copy, no
  conversion pass), and the ULW dirty rectangle is Slint's dirty bounding box. It is released
  on hide (`finish_hide` → `release_buffer`) and recreated on open. When the preview grows the
  canvas, the DIB is reallocated at the new size (the old one is freed as soon as the new one exists).
- Status notch: its own small DIB, created lazily on the first present and freed with its window
  when the notch is dismissed (the component is dropped).
- Transient: Slint's path mask, `path_w × path_h` bytes per frame (520 KB at 150%), allocated
  and freed in every frame that draws the notch.
- Slint's vector glyph cache: a thread-local LRU of up to 1 MiB of rendered glyph masks. It is
  never freed and has no API to clear it (session A: it is part of the commit that stays after
  close).

## Biggest remaining opportunities

1. **Upstream to Slint (render pipeline, biggest win left).** I patched a local, uncommitted
   copy of `i-slint-renderer-software` 1.19.1 `path.rs` with two changes. The frame hashes stayed
   identical at 150% and 125% (bit-identical in every frame):
   - In `draw_mask`, fully covered runs (coverage 255) with a solid paint go through
     `TargetPixel::blend_slice` (a fill for opaque colours) instead of the per-pixel loop.
     `c * 255 / 255 == c`, so this is exact.
   - A per-thread cache of the last filled path mask (same commands, size and fill rule) skips
     the zeno re-raster and the 520 KB allocation when the notch shape did not change (hover,
     scroll, card changes). It costs one mask of memory while the shelf is open, and would need
     a hook to free it on hide.

   Measured on top of change 1 (best medians, 4-5 interleaved pairs, headless 150%): open spring
   1.52-1.59 → 1.05 ms (-31 to -34%), wheel scroll 1.21-1.25 → 0.85-0.88 ms (-29%), hover
   0.39-0.44 → 0.24-0.25 ms (-38 to -46%), full repaint 1.58-1.62 → 1.09-1.10 ms. Run fill alone
   gives most of the open/scroll gain. The mask cache alone gives most of the hover gain. I did
   not vendor the crate: that is an owner decision (a fork to maintain, and its licence). The
   better path is an upstream PR to Slint, then picking it up in the next Slint release.
2. **Notch shape cost on the Slint side (session D/owner).** With the patch above, the notch would
   be about as cheap as a rectangle. Without it, the only ways to avoid re-rasterising the whole
   notch each frame change pixels at the edges (splitting it into a rectangle plus small flare
   paths), so I did not do it.
3. **Model reload in `show()` (sessions C/D).** That 0.6-1.6 ms is the largest part of open
   latency the render pipeline does not control. Incremental updates on `resume()`, or deferring
   instantiation of off-screen cards, would cut it.
4. **Allocator (session A).** The per-frame 520 KB path mask goes through VirtualAlloc/VirtualFree
   with the default NT heap at 150%+. A segment heap or mimalloc would keep it in-process and
   remove those page faults (a few % of frame time at 150%).
5. **Not measurable here:** pacing at 120/144 Hz (this display is 100 Hz), and pacing while the
   shelf is on-screen. Off-screen, DWM is idle, so the compositor clock ran at ~95-96 Hz on a
   timer instead of at vblank. The pipelined request also helps in that mode. Also unknown:
   whether DWM keeps the hidden shelf's redirection surface (dwm.exe memory, not ours).
   Shrinking the window to 1 × 1 on hide could release it, but that needs a dwm.exe memory
   measurement first.

## What to test by hand in the real app

- Hover-open and hotkey-open: the reveal spring should feel the same or a little smoother.
  Frames now arrive every refresh during the spring, with no extra few-ms gap per frame. Watch
  the overshoot and settle for anything uneven.
- Close, and close with the preview open (the 120 ms fade): same look, nothing should stall at
  the end.
- Wheel-scroll the card row and hover across cards quickly: same visuals, lower CPU.
- Drag a card out (OLE modal loop): the Quick Send box fade-in should still animate while
  dragging (`with_modal_frames` uses the same frame path).
- The status notch open (250 ms) and close (200 ms): same timing and smoothness.
