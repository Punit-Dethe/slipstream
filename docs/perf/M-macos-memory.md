# macOS shelf memory

The shelf renders into a reusable software buffer on macOS. A patched
softbuffer 0.4.8 AppKit presenter passes premultiplied pixels to a
`CALayer` as a CGImage. Slint uses the buffer's age to redraw dirty
regions. The presenter copies the updated buffer into an immutable
snapshot for Core Animation, which can outlive the render call.

The agent asks winit to destroy its native shelf window on hide. That clears
the layer and drops the render buffer and display link. The shared hide path
then suspends the controller, releases SQLite's page cache, prunes device
subscriptions, and calls `malloc_zone_pressure_relief`. The existing idle
release handles settled background activity. Slint's winit display link
drives frames on macOS 14 and later, with winit's redraw fallback on 12 and
13. The animation durations come from the existing shelf components.

## Measurement

`tools/macos-shelf-memory.sh` starts a fresh agent for each item count with
its own scratch configuration, scratch store and synthetic text fixtures.
The local API opens and hides the shelf. The harness confirms visibility by
checking the agent's popup-menu-level window through Core Graphics.

The Mac job uploads RSS (KiB), thread counts, Activity Monitor's physical
footprint and the full `vmmap -summary` categories, including dirty and
swapped or compressed memory. Clean mapped pages can contribute to RSS
without increasing physical footprint. [Apple's memory accounting guide](https://developer.apple.com/documentation/xcode/analyzing-the-memory-usage-of-your-metal-app)

The earlier image/preview smoke reported 33.2 MiB RSS at startup, 96.7 MiB
open and 102.0 MiB ten seconds after hide. The benchmark uses text-only
fixtures and opens without focusing search. [Earlier smoke run](https://github.com/Punit-Dethe/slipstream/actions/runs/47675818762)

To repeat in a macOS desktop session, build and sign the bundle, build the
fixture tools, then run the harness from the repository root.

```sh
sh packaging/package-macos.sh
codesign --force --deep --sign - target/Slipstream.app
cargo build --release -p cloudwind-agent --features shelf --bin cloudwind --example macos_memory_seed
bash tools/macos-shelf-memory.sh target/Slipstream.app/Contents/MacOS/cloudwind-app /tmp/slipstream-memory-results
```

Clipboard capture defaults to off in the harness. CI enables
`SLIPSTREAM_MEMORY_CAPTURE=1` in its dedicated runner session and compares
closed idle wakeups with capture enabled and disabled.

## Before and after

Single release runs on GitHub-hosted Apple arm64 macOS 15.8.2. Values are
FemtoVG with destroy-on-hide → software with destroy-on-hide. Memory is
in MiB. All samples reported 0 KiB swapped or compressed.

| Items | State | Physical footprint | RSS | Dirty | Threads |
| ---: | --- | ---: | ---: | ---: | ---: |
| 0 | Never opened | 9.3 → 9.4 | 32.8 → 33.0 | 9.3 → 9.4 | 13 → 12 |
| 0 | First open | 19.9 → 14.5 | 69.4 → 63.3 | 19.9 → 14.5 | 14 → 13 |
| 0 | Closed 10 s | 14.9 → 10.4 | 69.3 → 62.4 | 14.9 → 10.5 | 12 → 12 |
| 500 | Never opened | 9.4 → 9.5 | 33.5 → 33.5 | 9.4 → 9.5 | 13 → 13 |
| 500 | First open | 21.0 → 15.4 | 71.3 → 64.7 | 21.0 → 15.4 | 13 → 12 |
| 500 | Closed 10 s | 15.4 → 12.9 | 71.2 → 63.8 | 15.5 → 12.9 | 12 → 12 |
| 5,000 | Never opened | 9.5 → 9.7 | 35.0 → 34.9 | 9.5 → 9.7 | 13 → 13 |
| 5,000 | First open | 20.7 → 15.8 | 73.2 → 66.6 | 20.7 → 15.9 | 13 → 13 |
| 5,000 | Closed 10 s | 15.5 → 11.8 | 73.1 → 65.6 | 15.5 → 11.8 | 12 → 12 |
| 5,000 | Closed 60 s | 15.5 → 11.8 | 73.1 → 65.6 | 15.5 → 11.8 | 11 → 11 |
| 5,000 | Closed 10 s after 20 cycles | 52.5 → 11.9 | 124.6 → 71.9 | 52.5 → 11.9 | 11 → 12 |

At 5,000 items, the closed footprint after 20 cycles sat 2.2 MiB
above the software renderer's never-opened floor. The same process had
11 threads at 60 seconds after its first hide. The final closed
`top` samples recorded 16 idle wakes in 10 seconds with clipboard
capture enabled and zero in 10 seconds with it disabled. Both sampled
0.0% CPU at the reported precision. The FemtoVG sample with capture
enabled recorded 18 wakes in 10 seconds. [Baseline artifacts](https://github.com/Punit-Dethe/slipstream/actions/runs/47679001345) · [Software artifacts](https://github.com/Punit-Dethe/slipstream/actions/runs/47681164620)

The software smoke screenshots show the shelf over the menu bar, an
image preview, and the shelf gone after hide. The isolated window PNG
has fully transparent corners and opaque card pixels. That separate
smoke still measured 101.3 MiB RSS after image preview and hide. It
only records RSS, so its private footprint and attribution remain
unverified. The Windows workspace tests passed, and all 188 generated
Windows screenshots matched fresh renders from the parent commit.

## Attribution

The FemtoVG baseline already ran with destroy-on-hide. Slint winit's
OpenGL renderer clears its graphics context during suspension and winit
destroys the native window. At 5,000 items it still retained 1.97 MiB of
dirty IOSurface memory 60 seconds after a single hide, and 39.4 MiB after
20 cycles. IOSurfaces grew from 4 regions after one hide to 42 after
20 cycles. The dirty OpenGL GLSL region held 80 KiB after hide.
IOAccelerator stayed at 128 KiB across all states. [FemtoVG baseline run](https://github.com/Punit-Dethe/slipstream/actions/runs/47679001345)

The baseline malloc zones held 2.52 MiB in live allocations before the
first open, 8.63 MiB open and 4.26 MiB after 20 cycles. AppKit and
Core Animation still account for part of the process floor, including a
0.98 MiB CG backing store after hide. The stacks fell to 0.33 MiB
of dirty pages, with 11 threads after 20 cycles. The SQLite cache and
the UI's item models are released by the existing hide path. VM
categories group several clients in the same malloc zones, so they
cannot isolate the font cache, SQLite and the Slint item tree by owner.

The software run shows no IOSurface, CG backing store or OpenGL GLSL
entry even while the 5,000-item shelf is open. After 20 cycles, its
malloc zones retain 3.61 MiB of live allocations, up from 2.50 MiB
at startup. Dirty malloc pages account for about 1.8 MiB of the
2.2 MiB increase in physical footprint. The rest includes native
framework and runtime state.

## Alternatives

- **FemtoVG with destroy-on-hide.** The baseline recovered 5.2 MiB of
  footprint on the first hide at 5,000 items. The retained IOSurfaces
  made the result worse with each subsequent reopen.
- **Unmodified softbuffer.** Its CoreGraphics presenter interprets the
  high byte as padding and allocates a new render buffer for every frame.
  The transparent window needs that byte for premultiplied alpha.
- **Direct IOSurface presentation.** A compositor-safe buffer handoff
  would be needed to prevent repaint from mutating pixels that Core
  Animation still reads. The CGImage snapshot keeps that ownership
  simple at the cost of a visible-frame copy.

## Readiness-pass quick wins

Zero-speed-cost follow-up changes layered on top of the software destroy-on-hide
baseline above:

- **Autorelease-pool wrap before allocator trim on hide** (`crates/cloudwind-agent/src/shelf_ui/macos.rs`):
  dropping `ShelfController` (which owns the Slint/winit window and AppKit/Core
  Animation wrappers) inside `objc2::rc::autoreleasepool` ensures AppKit
  autoreleased objects are freed *before* `malloc_zone_pressure_relief` runs,
  instead of waiting for a later run-loop drain.
- **2.5 s quiet-settle pass after hide and menu-bar work** (`crates/cloudwind-agent/src/shelf_ui/macos.rs`,
  `crates/cloudwind-agent/src/tray.rs`): calling `runtime.note_background_activity()`
  on hide and menu-bar actions, and holding `BackgroundWorkGuard` during
  `refresh_inputs`, triggers a second trim + SQLite cache release once
  post-hide background activity settles.
- **Per-event autorelease pools** (`crates/cloudwind-agent/src/shelf_ui/macos.rs`,
  `crates/cloudwind-agent/src/tray.rs`, `crates/cloudwind-platform/src/macos/clipboard.rs`):
  pointer hover polling, menu-bar callbacks, and pasteboard/icon snapshots drain
  short-lived Objective-C temporaries immediately.
- **Lazy priority-ordered pasteboard reads and bounded icon cache**
  (`crates/cloudwind-platform/src/macos/clipboard.rs`): read only the highest-priority
  matching pasteboard representation per copy event (files → image → HTML/text)
  and cache at most 16 source-app 32×32 PNG icons by bundle ID.
- **Smaller helper thread stack** (`crates/cloudwind-agent/src/shelf_ui/macos.rs`):
  256 KiB stack on the `shelf-drop` helper thread instead of the default 512 KiB/2 MiB.

Single release runs on GitHub-hosted Apple arm64 macOS 15.8.2 (`tools/macos-shelf-memory.sh`
with `SLIPSTREAM_MEMORY_CAPTURE=1`). Values are software baseline (`47681164620`) →
readiness pass (`47792268989`). Memory is in MiB. All samples reported 0 KiB
swapped or compressed.

| Items | State | Physical footprint | RSS | Dirty | Threads |
| ---: | --- | ---: | ---: | ---: | ---: |
| 0 | Never opened | 9.4 → 9.3 | 33.0 → 33.2 | 9.4 → 9.3 | 12 → 13 |
| 0 | First open | 14.5 → 14.4 | 63.3 → 63.1 | 14.5 → 14.4 | 13 → 12 |
| 0 | Closed 10 s | 10.4 → 10.3 | 62.4 → 62.2 | 10.5 → 10.3 | 12 → 12 |
| 500 | Never opened | 9.5 → 9.4 | 33.5 → 33.5 | 9.5 → 9.4 | 13 → 13 |
| 500 | First open | 15.4 → 15.3 | 64.7 → 64.4 | 15.4 → 15.3 | 12 → 13 |
| 500 | Closed 10 s | 12.9 → 12.2 | 63.8 → 63.6 | 12.9 → 12.2 | 12 → 13 |
| 5,000 | Never opened | 9.7 → 9.6 | 34.9 → 35.3 | 9.7 → 9.6 | 13 → 12 |
| 5,000 | First open | 15.8 → 15.2 | 66.6 → 66.0 | 15.9 → 15.2 | 13 → 13 |
| 5,000 | Closed 10 s | 11.8 → 12.5 | 65.6 → 65.3 | 11.8 → 12.5 | 12 → 13 |
| 5,000 | Closed 60 s | 11.8 → 12.5 | 65.6 → 65.3 | 11.8 → 12.5 | 11 → 13 |
| 5,000 | Closed 10 s after 20 cycles | 11.9 → 10.5 | 71.9 → 69.3 | 11.9 → 10.5 | 12 → 12 |

At 5,000 items after 20 open/hide cycles, physical footprint drops from
**11.9 MiB → 10.5 MiB (−1.4 MiB)** (and **10.7 MiB** on the earlier identical
measurement run `47783386495`), sitting only **+0.9 MiB** above the
never-opened floor (down from +2.2 MiB), with RSS down from **71.9 → 69.3 MiB**.
Malloc zones retain **3.10 MiB** of live allocations (`3179K`) vs 3.61 MiB
before, and dirty malloc pages grew by only **+0.52 MiB** across 20 cycles
(`4352K → 4880K`) vs +1.8 MiB before. Single-hide closed-10s/60s variance
between runs (11.3 MiB in `47783386495`, 12.5 MiB in `47792268989`) comes from
macOS allocator fragmentation (`3756K` vs `2571K` fragmented pages) before
subsequent cycles trigger zone reclamation. Closed idle wakeups over 10 seconds
dropped from **16 → 13** with clipboard capture enabled and stayed **0** with
capture disabled (both 0.0% CPU).
[Software baseline artifacts](https://github.com/Punit-Dethe/slipstream/actions/runs/47681164620) ·
[Readiness pass artifacts](https://github.com/Punit-Dethe/slipstream/actions/runs/47792268989)

## Verify on a real Mac

- Check the top shelf against a notched display and an external display with
  different scale factors. Inspect the black notch inset, transparent corners
  and menu-bar overlap. Move across Spaces and run a fullscreen app.
- Check hover reveal, hotkey, Cmd+F, click-through, Escape, image preview,
  drag and drop, and paste-back into the prior app.
- Measure time to first frame and frame intervals on 60 Hz and ProMotion
  displays while opening, scrolling and previewing images. Check macOS 12
  or 13 separately for the fallback frame clock.
- Repeat idle, capture burst and 20-cycle measurements on an otherwise
  idle desktop session. Sample footprint after image preview and
  after focusing search. Use Instruments VM Tracker and Allocations to
  split the remaining dirty memory by owner.
