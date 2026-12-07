# DPI, multi-monitor, refresh rate, and resolution audit (session O)

Robustness audit of Slipstream's software-rendered Slint 1.19 shelf (`cloudwind-agent` + `cloudwind-shelf-ui` + `cloudwind-platform`) and winit-based desktop app (`cloudwind-desktop`) across Windows, macOS, and Linux (X11 and Wayland).

All geometry, coordinate conversion, scale resolution, clamping, hit-testing, and animation pacing rules are factored into pure functions and tested against simulated monitor/DPI/refresh-rate tables. Real-hardware checks are tracked in [LINUX_HANDOFF.md](../LINUX_HANDOFF.md) and [MACOS_HANDOFF.md](../MACOS_HANDOFF.md).

## Audit matrix

Status key:
- **found → fixed**: real bug identified in audit, fixed in code, covered by unit tests and/or CI.
- **verified clean**: audited code path already handled the scenario correctly; unit-tested to lock behavior.
- **needs hardware**: fixed/verified in code & headless/CI harnesses, requires final sign-off on real physical displays.

| Scenario | Windows | macOS | Linux X11 | Linux Wayland |
| --- | --- | --- | --- | --- |
| **Per-monitor DPI / scale manifest & awareness** | **found → fixed** (`PerMonitorV2` + `true/pm` added to both `cloudwind-agent` and `cloudwind-desktop` manifests alongside runtime `SetProcessDpiAwarenessContext`) | **verified clean** (`NSHighResolutionCapable` default on macOS 12+; `NSScreen.backingScaleFactor` tracked) | **found → fixed** (`Xft.dpi` read from `RESOURCE_MANAGER`; `GDK_SCALE` bridged to `WINIT_X11_SCALE_FACTOR` when `Xft.dpi` absent) | **verified clean** (`winit 0.30` handles `wp_fractional_scale_v1` + `wp_viewport` and `wl_surface.preferred_buffer_scale`) |
| **Closed-state hover zone & initial open scale** | **verified clean** (`Monitor::scale` from `GetDpiForMonitor`) | **verified clean** (logical points from `NSScreen`) | **found → fixed** (`Host::scale()` previously hardcoded `1.0` while closed, shrinking HiDPI hover bands by 1.5–2×) | **n/a** (floating shelf; layer-shell pending) |
| **Live scale change while shelf/app open (`WM_DPICHANGED` / `ScaleFactorChanged`)** | **found → fixed** (`WM_DPICHANGED` now updates scale, repositions IME, invalidates monitor caches, and notifies host to re-place shelf; `present()` always syncs DPI) | **found → fixed** (`ShelfHost` now handles `ScaleFactorChanged` → `relayout_current_screen()`) | **found → fixed** (`ScaleFactorChanged` now re-queries monitor work area and recomputes `layout()` + `fit_canvas()`) | **found → fixed** (`ScaleFactorChanged` now recomputes `layout()` so fractional-scale monitors clamp cleanly) |
| **Desktop app caption hit-testing & HiDPI thumbnails** | **found → fixed** (`hit_test_client` right-edge caption button rounding drift at 125%/175%; `Library::set_scale` evicts low-DPI thumbnail cache on move to higher DPI) | **found → fixed** (`Library::set_scale` evicts 1× thumbs when moving to Retina 2×) | **found → fixed** (`hit_test_client` + `Library::set_scale` + `init_x11_scale_env`) | **found → fixed** (`hit_test_client` + `Library::set_scale`) |
| **Text crispness & concave notch flare seams (100–250%)** | **verified clean** (headless 100/125/150/200/250% renders reviewed: zero blur, zero 1 px flare seams) | **verified clean** (shared Slint software renderer; Retina 2× CI check added) | **found → fixed** (`x11::place` now sets explicit `width` + `height` in `ConfigureWindowAux` alongside `x`/`y` to prevent 1 px fractional seams) | **verified clean** (shared Slint software renderer; needs real fractional-scale compositor check) |
| **Cursor monitor selection & negative-origin / vertical monitors** | **verified clean** (`MonitorFromPoint` + `rect_contains`; unit-tested across negative X/Y & portrait monitors) | **found → fixed** (`cocoa_point_to_top_down` half-open y-flip bug placed bottom-edge `y = 0` outside screen rect; fixed with exact Cocoa top-down clamping) | **found → fixed** (`read_pointer` now uses `monitor_for_point` clamping and passes true `monitor` rect separately from `work` rect in hover samples) | **needs hardware** (floating shelf positioned by compositor; multi-output pointer placement awaits layer-shell) |
| **Hotplug (connect/disconnect) & work-area / taskbar / Dock changes** | **found → fixed** (`WM_DISPLAYCHANGE` and `WM_SETTINGCHANGE(SPI_SETWORKAREA)` now bump `DISPLAY_EPOCH`, immediately invalidating 15 s hover/hot-zone caches and re-laying out an open shelf) | **verified clean** (live `NSScreen` query per open/move + `ScaleFactorChanged` relayout; **needs hardware** for live unplug while open) | **found → fixed** (`output_work_area` falls back cleanly on degenerate `[0,0,0,0]` `_NET_WORKAREA`; **needs hardware** for live RandR hotplug) | **needs hardware** (compositor output hotplug while open) |
| **Time-based animations across 60/90/120/144/165/240 Hz** | **found → fixed** (`VideoView` settle changed from frame-counted `45` frames to `Duration::from_millis(750)`; `Motion`/`CardSendState`/`StatusNotchState` verified identical wall-clock settle across 60–240 Hz) | **found → fixed** (shared `VideoView` + `notch_motion` time-based fix) | **found → fixed** (shared `VideoView` + `notch_motion` time-based fix) | **found → fixed** (shared `VideoView` + `notch_motion` time-based fix) |
| **Presenter frame pacing (no judder) & mixed Hz** | **found → fixed** (`wait_for_compositor_frame` no longer double-sleeps after `DwmFlush()`; `PreviewView` uses DWM `FrameDriver` clock instead of 16 ms timer; **needs hardware** on 144/240 Hz + mixed Hz) | **verified clean** (`CVDisplayLink`/winit vsync; **needs hardware** on 120 Hz ProMotion + 60 Hz external) | **verified clean** (winit/X11 event-driven redraw; **needs hardware** on 144 Hz Xorg) | **verified clean** (`wl_surface.frame` callbacks; **needs hardware** on mixed-Hz Wayland) |
| **Idle rendering (open idle & closed)** | **verified clean** (0 renders/s when idle; `PreviewView` detaches `FrameDriver` on settle; closed shelf drops DIB) | **verified clean** (0 renders/s when idle; controller dropped in `autoreleasepool` on hide) | **verified clean** (0 renders/s when idle; X11 window/SHM released on hide) | **verified clean** (0 renders/s when idle; Wayland window/SHM released on hide) |
| **Small laptops (1366×768 @ 125–175%) & vertical monitors (1080×1920 @ 200%)** | **found → fixed** (`ShelfLayout::panel_width` & `max_panel_height` clamp inside remaining `work_depth`; `cloudwind-desktop` clamps initial window to work area with `min-width: 720px; min-height: 440px`) | **found → fixed** (shared `ShelfLayout` + `cloudwind-desktop` clamping) | **found → fixed** (shared `ShelfLayout` + `cloudwind-desktop` clamping; CI tests `1366x768 @ 125%`) | **found → fixed** (shared `ShelfLayout` + `cloudwind-desktop` clamping) |
| **4K/5K/32:9 ultrawide layout clamping & strip-only buffer memory** | **verified clean** (shelf caps at `992×258` logical px; DIB scales only with strip area, never full monitor; closed = 0 B) | **found → fixed** (`third-party/softbuffer/src/backends/cg.rs` now shrinks `render_buffer` capacity when preview collapses on Retina 2×; closed = 0 B) | **verified clean** (X11 SHM sized to strip only; closed = 0 B) | **verified clean** (Wayland SHM sized to strip, pow2-rounded double buffer; closed = 0 B) |

## Win32 Per-Monitor DPI v2 verification

Audited against Win32 Per-Monitor DPI v2 rules:

1. **Manifest + runtime awareness:** Both `crates/cloudwind-agent/build.rs` and `crates/cloudwind-desktop/build.rs` embed `<dpiAware>true/pm</dpiAware>` and `<dpiAwareness>PerMonitorV2</dpiAwareness>` (alongside `<heapType>SegmentHeap</heapType>`), matching `cloudwind_platform::windows::set_dpi_aware()` (`SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)`).
2. **`WM_DPICHANGED` handling (`crates/cloudwind-shelf-ui/src/windows.rs`):** Reads `HIWORD(wparam) / 96.0`, updates cached scale, dispatches Slint `WindowEvent::ScaleFactorChanged`, repositions the IME composition window (`position_ime()`), and fires the coalesced `on_display_change` callback so `crates/cloudwind-agent/src/shelf_ui/windows.rs` bumps `DISPLAY_EPOCH` and re-lays out an open shelf.
3. **`WM_DISPLAYCHANGE` and `WM_SETTINGCHANGE(SPI_SETWORKAREA)`:** Captured on the shelf HWND; bumps `DISPLAY_EPOCH` so `hover_zone.rs` and `hot_zone.rs` immediately discard their 15 s monitor cache instead of operating on stale monitor bounds/DPI, and re-places an open shelf onto the current monitor/work area without feedback loops.
4. **Per-monitor DPI queries:** `Monitor::from_handle` uses `GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI)` (falling back to 96 DPI), and `NotchSurface::sync_dpi` uses `GetDpiForWindow(hwnd)` on every `present()` even when `pending_bounds` is queued.

## Bugs found and fixed (summary)

### Shared (`cloudwind-platform`, `cloudwind-shelf-ui`, `cloudwind-desktop`)
- **`crates/cloudwind-shelf-ui/src/preview.rs`:** `ShelfLayout::panel_width()` and `max_panel_height()` previously enforced minimum dimensions (`320` / `280` / `200` logical px) larger than the remaining `work_depth` on vertical 1080×1920 @ 200% and shallow 1366×768 @ 175% screens, cropping preview panels. Both now clamp cleanly inside available depth.
- **`crates/cloudwind-shelf-ui/src/video_view.rs`:** `SETTLE_FRAMES: u32 = 45` was frame-counted (750 ms at 60 Hz, 187 ms at 240 Hz). Replaced with wall-clock `SETTLE_DURATION = Duration::from_millis(750)`.
- **`crates/cloudwind-desktop/src/titlebar.rs`:** `hit_test_client` accumulated fractional rounding error across right-edge caption buttons at 125% and 175% DPI. Switched to exact distance-from-right-edge (`dx_from_right`) bounds in physical pixels.
- **`crates/cloudwind-desktop/src/library.rs` & `main.rs` & `ui/main.slint`:** `Library` now tracks live `set_scale(f32)` on `ScaleFactorChanged` and clears cached low-DPI thumbnails when scale increases. Initial desktop window size clamps via `clamp_window_size_logical` to the active monitor's work area (`min-width: 720px; min-height: 440px` so 1366×768 @ 150% fits cleanly).

### Windows
- **`crates/cloudwind-agent/build.rs` & `crates/cloudwind-desktop/build.rs`:** Added `PerMonitorV2` + `true/pm` DPI awareness declarations to the embedded Win32 manifests.
- **`crates/cloudwind-platform/src/windows/{mod,hover_zone,hot_zone}.rs`:** Added `DISPLAY_EPOCH` / `bump_display_epoch()` so display/DPI/work-area changes invalidate 15 s cached monitor tables immediately.
- **`crates/cloudwind-platform/src/windows/layered.rs`:** Fixed `wait_for_compositor_frame()` via `fallback_sleep_duration()` so a real `DwmFlush()` wait no longer double-sleeps `period - elapsed` past the next vblank.
- **`crates/cloudwind-shelf-ui/src/preview_view.rs`:** Registered `PreviewView` with the Windows DWM `FrameDriver` while animating (eliminating 16 ms timer beat judder at 90/120/144/165/240 Hz while detaching cleanly when settled).
- **`crates/cloudwind-shelf-ui/src/windows.rs` & `crates/cloudwind-agent/src/shelf_ui/windows.rs`:** Wired `WM_DPICHANGED`, `WM_DISPLAYCHANGE`, and `WM_SETTINGCHANGE(SPI_SETWORKAREA)` to IME repositioning, `sync_dpi()` on every `present()`, `DISPLAY_EPOCH` invalidation, and open-shelf re-layout.

### macOS
- **`crates/cloudwind-platform/src/geometry.rs` & `macos/mod.rs` & `cloudwind-agent/src/shelf_ui/macos.rs`:** Fixed bottom-edge half-open coordinate inversion (`cocoa_point_to_top_down`) where `point.y == 0.0` flipped outside `[0, height)`, breaking Bottom-edge hover and multi-monitor bottom edges. Added `macos::screen_and_point()` and `ScaleFactorChanged` → `relayout_current_screen()`.
- **`third-party/softbuffer/src/backends/cg.rs`:** Added capacity shrink (`capacity > len * 2` → `shrink_to_fit()`) in `CGImpl::buffer_mut` so collapsing a large preview on Retina 2× immediately frees excess pixel-buffer capacity.

### Linux (X11 & Wayland)
- **`crates/cloudwind-platform/src/linux_logic.rs` & `linux/{mod,x11}.rs` & `cloudwind-agent/src/bin/cloudwind-app.rs` & `cloudwind-desktop/src/main.rs`:** Added `parse_xft_dpi()`, `resolve_x11_scale()`, and `init_x11_scale_env()` to bridge `GDK_SCALE` → `WINIT_X11_SCALE_FACTOR` on X11 when `Xft.dpi` is unset. Fixed degenerate `[0,0,0,0]` `_NET_WORKAREA` fallback, used `monitor_for_point` clamping in `read_pointer`, and passed explicit `width`/`height` in `x11::place` `ConfigureWindowAux`.
- **`crates/cloudwind-agent/src/shelf_ui/linux.rs`:** Used live `sample.scale` instead of hardcoded `1.0` while closed, passed true `sample.monitor` instead of `sample.work` in hover samples, and recomputed `layout()` + `fit_canvas()` on `WindowEvent::ScaleFactorChanged` (fixing Wayland `wp_fractional_scale_v1` and mixed-DPI clamping).

## Software surface memory per resolution

The shelf never allocates a full-monitor buffer. Its logical canvas caps at **992×258 logical px** (`800` content width + `192` padding/flares, `258` height including drop/flare headroom), and clamps narrower on small screens (`work_along` minus margins). On hide, the surface is dropped on every OS (**0 B** held while closed).

Measured physical surface sizes from `dpi_scale_shots` (`RGBA8` / `BGRA8` = 4 B/px):

| Display / resolution | Scale | Logical work area | Open shelf px | Preview open px | Windows DIB / X11 SHM (shelf / preview) | macOS CGImage + CG buffer (shelf / preview) | Wayland softbuffer pow2 ×2 (shelf / preview) | Full-monitor 1-buffer baseline | Strip savings (open shelf) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| **1366×768** laptop | 100% | 1366×728 | 992×258 | 992×382 | 0.98 / 1.45 MiB | 1.95 / 2.89 MiB | 2.00 / 4.00 MiB | 4.00 MiB | 4.1× smaller |
| **1366×768** laptop | 125% | 1092×582 | 1240×322 | 1240×477 | 1.52 / 2.26 MiB | 3.05 / 4.51 MiB | 4.00 / 8.00 MiB | 4.00 MiB | 2.6× smaller |
| **1366×768** laptop (clamped) | 150% | 910×464 | 1366×387 | 1366×573 | 2.02 / 2.99 MiB | 4.03 / 5.97 MiB | 8.00 / 8.00 MiB | 4.00 MiB | 2.0× smaller |
| **1920×1080** FHD | 100% | 1920×1040 | 992×258 | 992×382 | 0.98 / 1.45 MiB | 1.95 / 2.89 MiB | 2.00 / 4.00 MiB | 7.91 MiB | 8.1× smaller |
| **1920×1080** FHD | 125% | 1536×832 | 1240×322 | 1240×477 | 1.52 / 2.26 MiB | 3.05 / 4.51 MiB | 4.00 / 8.00 MiB | 7.91 MiB | 5.2× smaller |
| **1920×1080** FHD | 150% | 1280×693 | 1488×387 | 1488×573 | 2.20 / 3.25 MiB | 4.39 / 6.50 MiB | 8.00 / 8.00 MiB | 7.91 MiB | 3.6× smaller |
| **2560×1440** QHD | 125% | 2048×1120 | 1240×322 | 1240×477 | 1.52 / 2.26 MiB | 3.05 / 4.51 MiB | 4.00 / 8.00 MiB | 14.06 MiB | 9.2× smaller |
| **2560×1440** QHD | 150% | 1706×933 | 1488×387 | 1488×573 | 2.20 / 3.25 MiB | 4.39 / 6.50 MiB | 8.00 / 8.00 MiB | 14.06 MiB | 6.4× smaller |
| **3840×2160** 4K | 150% | 2560×1413 | 1488×387 | 1488×573 | 2.20 / 3.25 MiB | 4.39 / 6.50 MiB | 8.00 / 8.00 MiB | 31.64 MiB | 14.4× smaller |
| **3840×2160** 4K / Retina 2× | 200% | 1920×1060 | 1984×516 | 1984×764 | 3.91 / 5.78 MiB | 7.81 / 11.57 MiB | 8.00 / 16.00 MiB | 31.64 MiB | 8.1× smaller |
| **5120×2880** 5K | 200% | 2560×1420 | 1984×516 | 1984×764 | 3.91 / 5.78 MiB | 7.81 / 11.57 MiB | 8.00 / 16.00 MiB | 56.25 MiB | 14.4× smaller |
| **5120×2880** 5K | 250% | 2048×1136 | 2480×645 | 2480×955 | 6.10 / 9.03 MiB | 12.20 / 18.07 MiB | 16.00 / 32.00 MiB | 56.25 MiB | 9.2× smaller |
| **5120×1440** 32:9 ultrawide | 100% | 5120×1400 | 992×258 | 992×382 | 0.98 / 1.45 MiB | 1.95 / 2.89 MiB | 2.00 / 4.00 MiB | 28.13 MiB | 28.8× smaller |
| **1080×1920** vertical (Right) | 200% | 540×940 | 516×1824 | 1048×1824 | 3.59 / 7.29 MiB | 7.18 / 14.58 MiB | 8.00 / 16.00 MiB | 7.91 MiB | 2.2× smaller |
| **Closed shelf (all resolutions)** | any | any | 0×0 | 0×0 | **0 B** | **0 B** | **0 B** | — | 100% released |

Notes:
- **macOS CGImage:** `softbuffer`'s CG backend retains `render_buffer` (`Vec<u32>`) plus a `CGDataProvider` snapshot owned by `CALayer.contents` (2× single-buffer footprint while open). With our `shrink_to_fit()` fix in `third-party/softbuffer/src/backends/cg.rs`, closing a tall preview immediately returns the extra capacity.
- **Wayland `softbuffer`:** Double-buffered `wl_shm` pools rounded up to the next power of 2 per buffer (`2 × next_power_of_two(bytes)`). Destroyed cleanly on hide (`SLINT_DESTROY_WINDOW_ON_HIDE=1` / controller drop).

## Software render CPU at high refresh rates (60–240 Hz)

Measured locally in `--release` with `cargo run --release -p cloudwind-shelf-ui --example render_bench -- <scale> 5` (headless Slint 1.19 software renderer, Windows x86_64 host, 5 iterations per stage). Single-core CPU% while actively animating is `median_render_ms / (1000 / Hz) × 100%`.

| Scale | Canvas (px) | Cold 1st | Full repaint (med) | Open spring med / p95 | Wheel scroll med / p95 | Hover sweep med / p95 | 60 Hz budget 16.67 ms (spring CPU) | 120 Hz budget 8.33 ms (spring CPU) | 144 Hz budget 6.94 ms (spring CPU) | 240 Hz budget 4.17 ms (spring CPU) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| **1.0×** | 992×258 | 2.27 ms | 0.54 ms | 0.52 / 0.90 ms | 0.45 / 0.62 ms | 0.20 / 0.40 ms | 3.1% | 6.2% | 7.5% | 12.4% |
| **1.25×** | 1240×322 | 2.27 ms | 0.81 ms | 0.66 / 0.96 ms | 0.53 / 0.78 ms | 0.19 / 0.34 ms | 3.9% | 7.9% | 9.4% | 15.7% |
| **1.5×** | 1488×387 | 2.45 ms | 0.89 ms | 0.82 / 1.36 ms | 0.66 / 0.94 ms | 0.26 / 0.48 ms | 4.9% | 9.9% | 11.9% | 19.8% |
| **2.0×** | 1984×516 | 3.03 ms | 1.30 ms | 1.21 / 2.00 ms | 0.86 / 1.28 ms | 0.29 / 0.62 ms | 7.3% | 14.6% | 17.5% | 29.1% |
| **2.5×** | 2480×645 | 3.80 ms | 2.07 ms | 1.70 / 2.90 ms | 1.23 / 3.10 ms | 0.35 / 0.88 ms | 10.2% | 20.5% | 24.6% | 40.9% |

Key takeaways:
- **Fits 240 Hz at every scale up to 2.5×:** Even at 2.5× (`2480×645`), median `open spring` is **1.70 ms** (p95 **2.90 ms**), well inside the 4.17 ms 240 Hz frame budget; at 2.0× Retina/4K, p95 is **2.00 ms** (< 25% of a 120 Hz ProMotion frame and < 48% of a 240 Hz frame).
- **Zero idle render cost:** When open and idle (no hover/scroll/spring/video active), no frames are requested or rasterized (`0 renders/s`, `0.0%` render CPU). `PreviewView` unregisters its DWM `FrameDriver` as soon as its open/close ease settles.

## Verification

- **Simulated monitor, DPI, hit-test, layout, and refresh-rate tests:**
  - `crates/cloudwind-platform/src/geometry.rs`: 14-monitor matrix across 100–250%, 1366×768 through 5K & 32:9 & portrait & negative origins, Cocoa bottom-edge y-flip, desktop window clamping, and shelf buffer byte budgets.
  - `crates/cloudwind-platform/src/linux_logic.rs`: `Xft.dpi` parsing, `GDK_SCALE` fallback, and degenerate `[0,0,0,0]` `_NET_WORKAREA` fallback.
  - `crates/cloudwind-platform/src/windows/layered.rs`: compositor fallback sleep math (`fallback_sleep_duration`).
  - `crates/cloudwind-shelf-ui/src/preview.rs` & `notch_motion.rs`: preview clamping on shallow laptops / vertical monitors and identical wall-clock settle across 60/90/120/144/165/240 Hz.
  - `crates/cloudwind-desktop/src/titlebar.rs`: caption button hit-testing across 1.0×–2.5×.
- **Headless multi-scale screenshot review:** Generated via `crates/cloudwind-shelf-ui/examples/dpi_scale_shots.rs` at 100%, 125%, 150%, 200%, 250% (shelf, preview, StatusNotch) plus clamped `1366×768 @ 150%` laptop and `1080×1920 @ 200%` portrait — visually inspected once; crisp text, zero flare seams, zero cropped cards or overlapping controls.
- **Cross-OS CI (`.github/workflows/cross-os.yml`):**
  - Linux Xvfb + openbox matrix: `1366×768 @ Xft.dpi 120` (125%), `1920×1080 @ Xft.dpi 144` (150%), and `2560×1440 @ GDK_SCALE=2` (200% without `Xft.dpi`), verifying physical window bounds and memory.
  - Linux Wayland: `weston --backend=headless --width=2560 --height=1440 --scale=2` open/hide/memory smoke check.
  - macOS: Swift `AppKit`/`CoreGraphics` Retina scale check verifying `NSScreen.backingScaleFactor`, display mode scale, screenshot pixel ratio, and on-screen shelf bounds.
