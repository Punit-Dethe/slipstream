# Optimisations across platforms (session I)

Round 2 of the 1.1 optimisation phase, 2026-12-06 ([PLAN.md](PLAN.md), Session I). The owner wants
Slipstream to stay platform-agnostic, so optimisations shouldn't end up Windows-only when a
cross-platform version exists. This doc lists what sessions A–H changed and where each change
lives, and what a native macOS/Linux shelf has to do to match Windows.

## Where things stand

- **Only Windows has a shelf today.** The agent's desktop shelf (`shelf_ui.rs`), the native
  platform (`cloudwind-shelf-ui/src/windows.rs`, `cloudwind-platform/src/windows/`) and the shelf
  UI dependency itself are `cfg(windows)`. On macOS/Linux the agent runs the shelf *runtime*
  (store, capture services, LAN/web shelf) without a window. `cloudwind-shelf-ui` builds there
  with Slint's winit software backend, and `cloudwind-platform` uses `stub.rs`: thumbnails go
  through the shared decoder, and everything else returns `Unsupported`.
- **Build status** (this session, cross-checked from Windows with `cargo check --target …`):

  | Target | shelf-core | platform | shelf-ui | agent `--features shelf` |
  | --- | --- | --- | --- | --- |
  | `x86_64-unknown-linux-gnu` | ✅ | ✅ | ✅ (was ✅, see note) | ✅ |
  | `aarch64-apple-darwin` | ✅ | ✅ | ✅ (was ❌) | ✅ (was ❌) |

  All with `--all-targets` (tests and examples), so non-Windows tests type-check too. Nothing was
  run: there's no Mac, WSL or Linux machine here.
  - **Fixed: shelf-ui failed on macOS and Linux.** `perf.rs` (plain std) was `cfg(windows)`, but the
    shared preview view calls `perf::mark`. The module now builds on every OS.
  - **Fixed: the agent's `build.rs` checked the host, not the target.** It used `#[cfg(windows)]`
    to embed the Windows icon, version info and segment-heap manifest, so any cross build from
    Windows tried to embed a Windows resource (the macOS check panicked). It now also checks
    `CARGO_CFG_TARGET_OS == "windows"`. `cloudwind-desktop/build.rs` has the same bug, but it's
    outside this phase's scope and isn't fixed here.
  - **Cross-checking from Windows** needs the C dependencies stubbed, because there's no Linux or
    macOS sysroot here: ring, bundled SQLite and fontconfig. The recipe below type-checks all Rust
    code and links nothing. On a real Linux or Mac, plain `cargo check` / `cargo build` works with
    the normal toolchain (Linux needs `libfontconfig-dev` and `pkg-config`).

    ```bash
    # Git Bash. fakecc.exe: a 15-line Rust program that creates the file named by -o (or the
    # .a archive) and exits 0. pkg-config.bat: echoes "-lfontconfig -lfreetype" (and a version
    # for --modversion).
    export PKG_CONFIG=…/pkg-config.bat PKG_CONFIG_ALLOW_CROSS=1 CRATE_CC_NO_DEFAULTS=1
    export CC_x86_64_unknown_linux_gnu=…/fakecc.exe AR_x86_64_unknown_linux_gnu=…/fakecc.exe
    export CC_aarch64_apple_darwin=…/fakecc.exe AR_aarch64_apple_darwin=…/fakecc.exe
    cargo check --target aarch64-apple-darwin --workspace --exclude cloudwind-desktop \
      --features cloudwind-agent/shelf --all-targets
    ```

    `RUST_FONTCONFIG_DLOPEN=1` gets past pkg-config, but then fontique doesn't compile (it imports
    the fontconfig symbols directly). That's why the recipe uses the fake pkg-config.
  - Non-Windows builds have a few dead-code warnings that were already there before this phase
    (e.g. `autostart.rs`, `install.rs`, `shelf_services::capture_input`). They aren't in this
    session's area.

## Each optimisation, by platform

Legend: **shared** = platform-independent code that runs on every OS · **Win** = Windows-only
implementation · **n/a** = there's no shelf window on that OS yet, so the item only applies once a
native shelf exists.

| # | Optimisation (session) | Where | Windows | macOS | Linux |
| --- | --- | --- | --- | --- | --- |
| 1 | Segment heap via the exe manifest (A) | `cloudwind-agent/build.rs` | ✅ done | Nothing to do: the default magazine/nano malloc already returns freed regions; item 2 covers what's left | Plan: glibc has no manifest switch. If a Linux shelf shows commit growth, first try capping arenas (`mallopt(M_ARENA_MAX, 2)` early in `main`), then measure. Not done: it can't be measured here |
| 2 | Release free heap memory on hide/idle (A) | `runtime::trim_memory` → `os_memory.rs` (shared call sites, per-OS body) | ✅ `HeapCompact` + `HeapOptimizeResources` | ✅ **done this session**: `malloc_zone_pressure_relief(NULL, 0)` | ✅ **done this session**: `malloc_trim(0)` on glibc (musl: no-op) |
| 3 | Working-set trim after hide (earlier work) | `os_memory::trim_working_set` | ✅ `SetProcessWorkingSetSizeEx(-1,-1)` | No-op by design: there's no equivalent, and the kernel reclaims clean pages under pressure | No-op by design (same reason; `madvise(MADV_PAGEOUT)` per region isn't worth it) |
| 4 | SQLite page cache released on hide (A) | `ItemStore::release_memory` (shelf-core, `sqlite3_db_release_memory`) | ✅ called from `finish_hide` | shared code; n/a until a native shelf calls it on hide | same as macOS |
| 5 | Slint item-tree flush on `suspend()`, freeing hidden cards, thumbnails and overlays (D) | `ShelfController::suspend` → `flush_item_tree` | ✅ | ✅ **done this session**. It was a no-op stub because `i-slint-core` was a Windows-only dependency; it's now a dependency on every OS (it's already compiled as part of slint) | ✅ same as macOS |
| 6 | On-demand Slint subtrees, the notch as a rectangle plus flares, static glyph paths, minute-tick skip (D) | `ui/*.slint`, `lib.rs` | ✅ | shared | shared |
| 7 | Bounded card window and model, incremental store updates, artwork LRU dropped on hide, artwork decoded on a worker (C) | `lib.rs`, `adapter.rs`, shelf-core | ✅ | shared | shared |
| 8 | Event-driven store/device → UI wake, no polling while open (C) | `lib.rs` (Slint event loop) | ✅ | shared | shared |
| 9 | Shelf runtime sleeps until a store/settings/LAN event or deadline (E) | `shelf_runtime.rs`, `wake.rs` (Condvar) | ✅ | shared | shared. Only the hotkey thread's `wait_or_message` is Windows (it also wakes on window messages) |
| 10 | Hover poll ends at the dwell/grace deadline (E) | `hover::hover_deadline` + `cap_poll_at_deadline` (**moved to shared code this session**), used by `windows/hover_zone.rs` | ✅ | shared logic ready; n/a until there's a hover watcher (macOS: `NSEvent` global monitor or a tracking-area strip; Linux: no global pointer on Wayland, use a layer-shell edge surface) | same as macOS |
| 11 | Event-driven edge detection (F) | none: rejected, the Windows poll stays | Win (poll) | Plan: a macOS hover watcher should be event-driven from the start (`NSEvent.addGlobalMonitorForEvents(.mouseMoved)` costs nothing while the pointer is still) | Plan: a Wayland layer-shell strip gets enter/motion events; X11 can use XInput2 raw motion |
| 12 | Opaque fast path in the pixel blend (B) | `windows.rs` `PremultipliedBgra::blend` | ✅ | ❌ Slint's winit `SoftBufferPixel::blend` converts each pixel to `PremultipliedRgbaColor` and back, with no opaque path. Cross-platform fix: B's upstream Slint patch (opaque runs through `blend_slice`, path mask cache), or a native platform with its own pixel type like Windows | ❌ same as macOS |
| 13 | Present on the compositor clock, next tick requested before rendering (B) | `windows.rs` `Win32Platform` + `notch_motion.rs` | ✅ DWM clock | winit software path: Slint calls `pre_present_notify` and `present_with_damage`; redraws come from AppKit's display cycle. The status notch's `StatusNotchMotion` falls back to a **16 ms Slint timer** off Windows (no compositor backing). Plan: drive it from `CADisplayLink`/`CVDisplayLink` (`NSView.displayLink` on macOS 14+) in a native platform | Wayland: winit throttles on frame callbacks through `pre_present_notify`; the status notch uses the same 16 ms timer fallback. X11: no frame clock, so keep the timer |
| 14 | One buffer per visible window, released on hide; no staging copy (B) | `windows.rs` / `layered.rs` DIB | ✅ | softbuffer owns the buffer (Slint renders straight into it). Plan: drop the surface on hide | same |
| 15 | Partial redraw end to end (B, earlier work) | Slint dirty region → `prcDirty` | ✅ | ❌ softbuffer 0.4.8's CoreGraphics backend always reports buffer age 0 (`cg.rs`), so Slint's winit renderer picks `NewBuffer`: a **full re-render and upload every frame**. Plan: a native platform should keep one `CALayer` buffer and repaint only the dirty region (`ReusedBuffer`), like Windows | Wayland/X11 softbuffer report a real age (`ReusedBuffer`/`SwappedBuffers`) and Slint passes damage to `present_with_damage`, so this already works |
| 16 | Own bounded image decoder instead of the Shell for previews (G) | `shelf-core::thumbs::decode_preview_image` (shared); `preview.rs` falls back to the Shell only under `cfg(windows)` | ✅ | ✅ shared; the fallback is the shared `decode_thumbnail` | ✅ shared |
| 17 | Capture thumbnails through the same decoder (H, running in parallel) | `shelf_services.rs` `ServiceOptions::thumbnailer`, `thumbs.rs` | H: Shell → own decoder, Shell as fallback | Already the shared decoder (`stub::shell_thumbnail` → `decode_thumbnail`). After H merges, check that the non-Windows thumbnailer calls H's decoder at card size directly and keeps `cfg(windows)` only around the Shell fallback | same as macOS |
| 18 | Prepared (cached) capture insert (G) | shelf-core SQLite | ✅ | shared | shared |
| 19 | TSF loads on first activation; can't be avoided (F) | Windows-only by nature | Win | Plan: winit enables the input method only when Slint focuses a `TextInput` (`set_ime_allowed`). Measure what AppKit's `NSTextInputContext` costs on the first focus; nothing is known yet | Plan: IBus/Fcitx connect over D-Bus when IME is allowed; the same measurement applies |
| 20 | Input and frame traces (A, B, E) | `shelf-ui/perf.rs` (shared now), `platform/input_trace.rs` (Win, QPC), `layered.rs` frame CSV | ✅ | `perf.rs` builds; a native platform wraps its present in `perf::FrameTrace` | same |
| 21 | Harness and benchmarks (A–G) | `shelf_perf`, `present_bench`, `render_bench`, `data_path_perf`, `ui_tree_perf` | ✅ | `render_bench` (headless `MinimalSoftwareWindow`) and the shared parts of the data and UI-tree benches can run anywhere; the process-memory samplers are Win32 | same |

**Summary.** Of the 21 rows, 12 are shared code (rows 4–10, 16–18 and 20, plus the harness parts
in row 21), 2 now have real macOS/Linux bodies (rows 2 and 5), 3 are Windows-only by nature
(rows 1, 3 and 19: manifest, working-set trim, TSF), and 4 belong to the native shelf platform
(rows 11–15), which only exists on Windows.

## Changed in this session

All Windows behaviour and performance is unchanged; see "Windows check" below.

1. `fix: non-Windows builds of the shelf crates`: the `perf` module on every OS, and the `build.rs`
   target check.
2. `perf: per-platform memory release behind trim_memory`: new `cloudwind-agent/src/os_memory.rs`.
   `release_free_heap()` and `trim_working_set()` each have a Windows, glibc-Linux, macOS and
   no-op body. `trim_memory()` keeps every call site and calls both. On Windows the calls and their
   order are the same as before.
3. `refactor: hover deadline logic moves to shared hover.rs`: `hover_deadline` and
   `cap_poll_at_deadline` are unit-tested on every OS. The Windows loop keeps only its trace marks.
4. `perf: shelf item-tree flush on hide on every OS`: `i-slint-core` (pinned `=1.19.1`, already in
   the build through slint) is now a dependency on all targets.

Not moved, and why:

- **The hide sequence** (`finish_hide`: release the window buffer → `controller.suspend()` →
  `store.release_memory()` → refresh inputs → `trim_memory()`). Each step is already a shared
  function. Only the order lives in the Windows shell, and it interleaves with Windows input
  re-arming. A native shell should follow the checklist below rather than share one function with
  the Windows window code.
- **The opaque blend fast path.** It belongs to our Windows pixel type. Slint's winit pixel type
  is upstream code, and the cross-platform form is B's upstream patch.

## Checklist for a native macOS/Linux shelf platform

What the Windows platform taught us, in the order it paid off:

1. **One buffer per visible window, sized to the content, released on hide.** Render straight into
   the buffer the compositor reads (the DIB on Windows; an `IOSurface`/`CALayer` contents buffer
   on macOS; a `wl_shm` buffer on Wayland). No staging copy, no conversion pass. Hidden windows,
   notches included, hold no pixels.
2. **Partial redraw end to end.** Keep the buffer across frames (`RepaintBufferType::ReusedBuffer`),
   and pass Slint's dirty region to the compositor (`prcDirty`; `setNeedsDisplayInRect` /
   `CALayer` partial update; `wl_surface.damage_buffer`). Window-level moves and fades shouldn't
   re-rasterise content that didn't change.
3. **Present on the compositor clock.** Request the next tick *before* rendering the current frame,
   so the wait overlaps the render (B: open-spring interval 11.5 → 10.5 ms on a 10.4 ms clock).
   macOS: `CADisplayLink` (`NSView.displayLink`, macOS 14+) or `CVDisplayLink`. Wayland:
   `wl_surface.frame` callbacks. Never a fixed timer when a clock exists. Keep the owner's timings
   (notch 250 ms open / 200 ms close, ease-out).
4. **Cheap opaque pixels.** An opaque fast path in the target pixel's `blend` (bit-identical, see
   `opaque_blend_fast_path_is_bit_identical`), until Slint ships B's upstream fix.
5. **No polling when idle.** The closed shelf and the idle open shelf draw zero frames and run no
   timers. Hover detection is event-driven where the OS allows it (item 11 above), and otherwise
   uses the shared adaptive poll with `cap_poll_at_deadline`. Workers sleep on `Wake` until an
   event or deadline arrives.
6. **Release memory on hide**, in this order: drop the window buffer → `ShelfController::suspend()`
   (drops models, artwork LRU and the preview, and flushes the Slint item tree) →
   `ItemStore::release_memory()` → `runtime::trim_memory()` (allocator release on every OS).
   Keep the hidden window and Slint tree: A measured that dropping them saves ~0.1 MiB and costs
   ~2 ms on the next open.
7. **Lazy OS services.** Don't load imaging or text-input frameworks until they're needed. Use the
   shared decoder for previews and thumbnails, with the OS imaging stack only as a `cfg` fallback
   for formats it can't handle (HEIC, RAW, video posters). Measure what the first text-input focus
   loads (TSF on Windows cost +3 MiB and 9–11 threads for the life of the process).
8. **Measure with the same harness shape.** Private and resident memory per state (never opened,
   first open, open at 0/500/5,000 items, closed after 20 cycles), trigger → first present, and
   frame intervals against the clock. The headless `render_bench` already runs anywhere.

## Video playback (round 4, V1)

Shared: the `VideoPlayer` trait, `open_video`, the frame ring and command protocol
(`cloudwind-platform/src/video.rs`) and the whole shelf side (`cloudwind-shelf-ui/src/video_view.rs`,
the controls in `preview.slint`). Windows: a helper process running the Media Foundation Media Engine
(`cloudwind-platform/src/windows/video.rs`). Elsewhere `stub.rs` returns `Unsupported`, so the panel
shows "This video can't play here" with **Open in player** (the default app) and nothing else
changes. Details: [VIDEO_PLAYBACK.md](VIDEO_PLAYBACK.md).
Cross-checked with the recipe above: `cargo check --all-targets` passes for `x86_64-unknown-linux-gnu`
and `aarch64-apple-darwin` with no new warnings.

A native backend keeps the same shape: the helper is this executable started with
`--slipstream-video-helper <ring> <w> <h> <file>`, the ring is a named shared-memory mapping
(`shm_open` + `mmap` on both), control is lines on stdin, and stdin EOF ends the helper, so it can
never outlive the shelf. Only the decode-and-scale part is per OS:

- **macOS: AVFoundation.** `AVPlayer` + `AVPlayerItemVideoOutput` with
  `kCVPixelFormatType_32BGRA` and the box size in `AVVideoWidthKey`/`HeightKey` (VideoToolbox scales
  on the GPU), pulled with `copyPixelBufferForItemTime` on a `CVDisplayLink`/`CADisplayLink` tick;
  `preroll(atRate:)` for the paused first frame, `seek(to:toleranceBefore:toleranceAfter:)` with
  zero tolerance on scrub release and `.positiveInfinity` while scrubbing; `isMuted` for mute.
  Unsupported = `AVPlayerItem.status == .failed` or no video track. Audio goes through AVPlayer.
- **Linux: GStreamer.** `playbin3` with an `appsink` video sink behind `videoconvertscale`
  (caps `video/x-raw,format=BGRx,width=W,height=H`, `pixel-aspect-ratio=1/1`), `max-buffers=2
  drop=true`; paused pipeline = pre-roll (`PAUSED` state delivers the first frame via `preroll`
  sample); seeks with `KEY_UNIT` while scrubbing and `ACCURATE` on release; `mute` property.
  Load `libgstreamer-1.0` with `dlopen` in the helper only, so the shelf never links it; a
  missing plugin (`missing-plugin` message) = Unsupported. Hardware decode comes from `va`/`nvcodec`
  plugins when present.

What to measure on each, as on Windows: agent memory with a video preview open and after closing
(must return to the non-video numbers), helper memory pre-rolled and playing, click → pre-rolled,
play → first moving frame, and frame intervals against the display clock.

## Windows check

The Windows changes are refactors that make the same calls (`os_memory.rs`, `hover.rs`), a
dependency moved from a Windows-only table to the shared one (same crate and version on Windows),
and a `build.rs` condition that's true for every Windows target. Checked:

- `cargo test --workspace --features cloudwind-agent/shelf --no-fail-fast`: all pass, including
  the new `os_memory` and `hover` tests.
- The release `cloudwind-app.exe` still embeds the segment-heap manifest. Binary size:
  16,990,208 → 16,990,720 bytes (+512).
- Harness A/B (release `shelf_perf`, before = `46c34c1`, after = this branch). There were 3 rounds:
  0 and 500 items × 3 runs, then two more rounds at 0 items × 3 runs in reverse order (after
  first). Medians, MiB:

  | State | Items | Private bytes before → after | Private WS before → after |
  | --- | ---: | ---: | ---: |
  | open, cold | 500 | 6.23 → 6.21 | 4.45 → 4.42 |
  | searched | 500 | 10.31 → 10.08 | 7.96 → 7.75 |
  | preview open | 500 | 13.42 → 13.39 | 11.09 → 11.08 |
  | closed after 20 cycles | 0 | 6.46 / 6.46 / 6.43 → 6.45 / 6.45 / 6.45 | 0.92 / 0.90 / 0.90 → 0.91 / 0.91 / 0.91 |
  | closed after 20 cycles | 500 | 7.14 → 7.12 | 1.09 → 1.08 |

  Timings didn't move outside noise. Warm open → first frame p50 at 0 items: 3.26 / 1.59 / 2.33
  → 2.23 / 1.82 / 2.41 ms. Scroll frame p95 at 500 items: 3.44 → 3.02 ms. Hide → hidden: 219 → 218 ms.
  `search_key_to_frame` falls in two clusters, ~4 and ~8 ms (the 120 ms search refresh
  timer's phase). The first round happened to sample different clusters (0 items: 4.10 → 8.59).
  Over all 9 runs per build the ranges cover both clusters for both builds (before 2.1–9.3,
  after 3.6–8.5), with medians 4.0 / 4.0 / 4.1 (before) and 8.1 / 4.1 / 8.6 (after). None of
  this session's Windows changes touch the search path.
