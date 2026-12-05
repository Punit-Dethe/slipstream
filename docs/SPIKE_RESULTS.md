# Cloudwind Shelf spike results

WP-S1a ran on Windows 11 x64 26H2, build 26300.9974, with Rust 1.96.0 MSVC,
Slint 1.19.1, and an NVIDIA RTX 3080. The desktop had one 1920 × 1080
display at 100% scaling and a 1920 × 1032 work area. The overall G1
decision includes the drag tests below.

## Gate G1

| Criterion | S1a result | Evidence |
|---|---|---|
| 1. Keep foreground focus | Passed the Windows programmatic checks for all three renderers. | The same external HWND remained foreground immediately after the first reveal, after animation, after a `SendInput` hover and click, after a global-hotkey reopen, and after the posted tray command. Slint reported the pointer hover and exactly one card click. `WM_MOUSEACTIVATE` returned `MA_NOACTIVATE`. A separate WinForms text box received Escape and kept focus while the shelf hid. |
| 2. Blur on Windows 10 and 11, or a documented fallback | Windows 11 plain blur verified. Windows 10 hardware check pending. The fallback is the Slint dark tinted panel with 20 px corners. | DWM readback accepted acrylic, mica and the round-corner preference. Desktop pixel samples showed opaque acrylic and mica in this inactive window. Plain blur preserved broad contrast and removed fine stripes. |
| 6. Memory | Software passed both budgets for the spike workload. | Software added 0.76 MB of private working set while created and hidden, and 2.23 MB while open with 50 placeholder cards. WP-M needs to repeat the test with production thumbnails and the agent running. |

The recovered style after winit's first show was `0x08000198`. It includes
`WS_EX_NOACTIVATE`, `WS_EX_TOOLWINDOW` and `WS_EX_TOPMOST`, with
`WS_EX_APPWINDOW` clear. Primary and under-cursor placement both landed at
`(580, 0)` with a 760 × 224 window at 96 DPI. The geometry unit tests
also exercise 125%, 150%, 200%, negative display coordinates, work-area
clamping and a point between monitors. The manual checklist covers physical
mixed-DPI behavior and shell presentation.

### Backdrop and rounded corners

DWM reported backdrop values **3** for acrylic, **2** for mica and **1**
for plain blur and the no-material control. Plain blur comes from the
Win32 accent policy, so its DWM system-backdrop value is **1**. DWM
reported corner preference **2** for all three renderers. The native
rounding request is advisory. The Slint panel also draws its own rounded
corners. [DWM backdrop types](https://learn.microsoft.com/windows/win32/api/dwmapi/ne-dwmapi-dwm_systembackdrop_type) · [DWM corner preferences](https://learn.microsoft.com/windows/apps/desktop/modernize/ui/apply-rounded-corners)

The desktop pixel test put a synthetic WinForms pattern directly behind
the shelf. It sampled composited pixels after the reveal animation, in the
lower panel area without text. The background used alternating 4 px
black and white stripes and broad black and white blocks. All three
renderers had the same results below. Values are brightness differences
on a 0–255 scale.

| Material | Fine stripes | Broad blocks |
|---|---:|---:|
| Bare control | 255.0 | 255.0 |
| Shelf with tint only (`--backdrop none`) | 48.0 | 48.0 |
| DWM acrylic | 0.0 | 0.0 |
| DWM mica | 0.0 | 0.0 |
| Plain blur | 0.2 | 39.2 |

Windows can render desktop acrylic as a solid color on an inactive
window. That behavior is consistent with this test. Use `Backdrop::Blur`
for this design and keep the Slint tint for systems that do not apply blur.
The platform first requests DWM material for acrylic or mica. If the
system backdrop API or frame extension is unavailable, it tries the
legacy acrylic accent and then the plain blur accent. Those legacy
requests use a runtime-discovered Win32 export. This avoids a dependency
on a window styling crate. The Win10 automatic fallback and the visual
quality of animation and rounding still need the manual checks below.
[Microsoft acrylic guidance](https://learn.microsoft.com/windows/apps/design/style/acrylic)

### Renderer and memory comparison

Each process ran the same release example built with `renderer-skia` and
selected one renderer explicitly. The baseline is after tray creation
and before Slint/backend/hotkey setup. At the hidden sample Slint has a
native HWND and renderer, and the card model is empty. The visible
sample has 50 placeholder card entries in one horizontal scroller, with
about five visible in the viewport. The spike removes the model after
the hide animation and takes the last sample immediately after
`EmptyWorkingSet`. That last sample measures the trim and does not
represent settled idle usage after pages come back into use.

Each stage lists **private bytes / total working set / private working
set**, in MiB. Budget deltas use decimal MB and subtract the same
process's baseline private working set. On Windows versions without the
extended process counters, the spike prints private working set as
`unavailable`.

| Renderer | Before window | Created, hidden | Visible, 50 cards | Hidden, trimmed | Hidden / visible added private working set | Blur and rounding |
|---|---:|---:|---:|---:|---:|---|
| Software | 2.43 / 12.49 / 1.78 | 3.24 / 18.80 / 2.50 | 4.68 / 21.91 / 3.91 | 5.01 / 0.07 / 0.02 | 0.76 / 2.23 MB | Plain blur sampled, DWM corner preference 2 |
| FemtoVG | 2.43 / 12.50 / 1.78 | 49.06 / 57.28 / 28.59 | 73.61 / 74.11 / 42.39 | 75.61 / 0.07 / 0.02 | 28.11 / 42.58 MB | Plain blur sampled, DWM corner preference 2 |
| Skia | 2.41 / 12.48 / 1.77 | 135.27 / 89.12 / 43.70 | 211.44 / 139.13 / 86.57 | 211.44 / 0.07 / 0.02 | 43.97 / 88.92 MB | Plain blur sampled, DWM corner preference 2 |

Software is the recommendation for WP-M. FemtoVG also met both limits
in the plain-blur run, but an earlier acrylic run added about 84.8 MB
hidden and 99.1 MB visible. The spike does not isolate driver warmup
from the backdrop choice. Skia exceeded the 30 MB hidden limit. Both GPU
renderers retained substantial private bytes after the working set was
trimmed. The spike measures process memory, with GPU allocations and
real thumbnail caches outside its workload.

The existing release profile produced these executable sizes. The
`shelf` feature currently adds dependency wiring. WP-M must measure
again when the agent actually starts and uses the shelf.

| Agent executable | Without default features (bytes) | With `shelf` (bytes) | Delta (bytes) |
|---|---:|---:|---:|
| `cloudwind.exe` | 4,303,360 | 4,315,648 | +12,288 |
| `cloudwind-app.exe` | 3,861,504 | 3,874,304 | +12,800 |

The combined spike executable that enabled all three renderers was
20,333,056 bytes.

## WP-M integration

Use the Slint/winit event loop on the agent's main thread. Establish
per-monitor DPI awareness before any HWND is created. Construct the
`tray-icon` tray and register the hotkey on that same thread. The
spike checked both HWND thread IDs and posted the tray menu's
`WM_COMMAND` through the normal message pump. The command reached
`MenuEvent` and changed shelf visibility. An injected
`Ctrl+Shift+V` also reached `RegisterHotKey` via the UI thread's
message-only HWND and reopened the shelf.

Adapt the agent tray setup and handlers to the Slint loop in the
`shelf` feature path. Drive shutdown with `slint::quit_event_loop`
and preserve the existing server shutdown and worker joins after it
returns. Queue UI work with `slint::invoke_from_event_loop` or
`Weak::upgrade_in_event_loop`. Keep the hotkey guard on its registering
thread and drop it there. Its callback runs during native message
dispatch, so keep it short.

Create the Slint component with winit's `visible=false` and
`active=false` attributes and set Slint's `always-on-top` property.
Get the HWND while it is still hidden,
then apply the native styles and place it. The first Slint `show()`
initializes rendering and uses winit's non-activating first-show path.
Use `SetWindowPos` with `SWP_NOACTIVATE` for later visibility changes.
The platform subclass preserves the extended styles when winit rewrites
them and grants mouse input with `MA_NOACTIVATE`. Display the hotkey
shelf on the primary monitor and use under-cursor placement in drag
mode. Repeat the hardware check if a future winit or Slint update changes
its visibility behavior.

The prototype polls only Escape while open and lets the foreground app
also receive it. A tap entirely between polls can be missed. Decide how
the production UI should handle keyboard
search and card navigation while keeping foreground focus. The spike
search box is a placeholder. Drop the real thumbnail model or caches
on hide and call the existing agent memory trim. Consider lazy window
creation if the integrated hidden baseline grows.

## Windows manual test checklist

Build and launch the spike from the workspace. Use the desktop
interactively for the first command. Leave the foreground app and mouse
alone for the second.

```powershell
cargo run --release -p cloudwind-shelf-ui --example spike -- --renderer software
cargo build --release -p cloudwind-shelf-ui --example spike --features renderer-skia
foreach ($renderer in @("software", "femtovg", "skia")) {
    .\target\release\examples\spike.exe --renderer $renderer --measure --verify
}
```

- [ ] Put the insertion point in Notepad or a browser text box. Press
  **Ctrl+Shift+V**, continue typing, then hover and click a shelf card.
  Expect the shelf to animate in and respond to the pointer. Typing
  should continue in the original text box without moving its caret.
- [ ] Press **Esc**, then reopen and close the shelf repeatedly with the
  hotkey. Expect the panel to slide and fade in both directions. The
  foreground application should continue to receive Escape.
- [ ] Check the taskbar and Alt+Tab while the shelf is open. Expect a
  tray icon and no shelf taskbar button or Alt+Tab entry. The shelf
  should stay above ordinary application windows.
- [ ] Use the system tray overflow if needed, then right-click
  **Cloudwind Shelf Spike** and select **Toggle shelf** twice. Expect
  the shelf to open and close. Use **Quit spike** and expect the icon
  to disappear and the hotkey to be released.
- [ ] On Windows 11 and Windows 10, try the default plain blur against
  a high-detail window. Then repeat with `--backdrop acrylic`,
  `--backdrop mica` and `--backdrop none`. Expect a dark rounded
  panel in every mode. Where Windows applies blur, expect background
  detail to soften without stealing focus. The no-material control
  should show a tinted background. Check for seams or flashes at the
  corners, especially during the first reveal and when transparency
  effects are turned off.
- [ ] Set the primary display to 125%, 150% and 200%, or test multiple
  monitors at different scales. Expect the hotkey panel to stay at the
  top-center of the primary work area. With the pointer on a secondary
  display, run `--verify` and check that `placement UnderCursor`
  records the secondary display's coordinates and DPI before the
  primary show.
- [ ] Repeat ten open/close cycles and run `--measure`. For WP-M
  repeat with 50 representative cards and thumbnails, and sample
  settled memory as well as the immediate trim result.

## Build verification

- `cargo test --workspace` and `cargo build -p cloudwind-agent --no-default-features`
  passed on Windows. The suite had 87 passing tests after S1a.
- `cargo check -p cloudwind-platform --target x86_64-unknown-linux-gnu`
  passed for the platform stubs.
- `cargo build --release -p cloudwind-agent --no-default-features` and
  `cargo build --release -p cloudwind-agent --features shelf` passed
  and produced the binaries above.
- The release example exited successfully for all three renderers with
  `--measure --verify`. The separate Escape and desktop pixel
  checks used temporary WinForms fixtures.

## Drag-out (S1b)

*Reserved for WP-S1b evidence for G1 criterion 3.*

## Drag-in & hot zone (S1c)

*Reserved for WP-S1c evidence for G1 criteria 4 and 5.*

## Shelf integration (WP-M2a)

The agent now runs the real Slint shelf when it is built with `--features shelf` on Windows. The logging stand-in
(`LogShelfUi`) is used only when the tray is off (`run --no-tray`) or the Slint backend cannot start.

### What runs where

- `shelf_ui::select_backend` sets per-monitor-v2 DPI awareness and picks winit + the **software** renderer before the
  tray creates its HWND. The winit window attributes are `visible=false`, `active=false`, `skip_taskbar` and
  `drag_and_drop=false`, so winit's own OLE target is never registered.
- The tray, the global hotkey, the hot-zone strip and the shelf HWND all live on the main thread, inside
  `slint::run_event_loop_until_quit`. Settings are re-read every 200 ms by a Slint timer (`NativeInputs::refresh`). The
  ShelfRuntime worker thread and other threads reach the UI only through `slint::invoke_from_event_loop`
  (`SlintShelfUi::{show, hide, toggle, enter_drag_mode}`).
- The shelf window is created on first use. Before its first show it gets `apply_shelf_window_style` (blur backdrop,
  no-activate tool window), its native OLE drop target, and its `ShelfController`. Every reveal places it at the top
  center of the monitor under the cursor (SHELF_PLAN open question 4: cursor monitor). Every show and every reopen raises it to the top of the topmost band with `SetWindowPos(HWND_TOPMOST, SWP_NOACTIVATE)` (no `SWP_NOZORDER`), so an always-on-top window shown after it cannot cover it; hides use `SWP_NOZORDER`. `cargo run -p cloudwind-shelf-ui --example zorder_probe` checks this with its own windows.
- Hiding releases the card model and thumbnail cache (`ShelfController::suspend`) and calls `runtime::trim_memory()`.
- Tray **Quit** calls `slint::quit_event_loop`; `daemon()` then drops the desktop shelf, requests shutdown and joins
  the workers as before. The no-shelf build keeps the old `GetMessageW` loop.

### Keyboard focus

Hover, tray and arrival opens never activate the shelf. The shelf **hotkey** opens it on top *and* focused (the card
row takes the keyboard: arrows, Enter, Ctrl+F), since `WM_HOTKEY` grants the foreground right; pressing it again while
the shelf is focused hides it. Otherwise it activates (and remembers the previous foreground HWND) only after user input
aimed at it: a click in the search field, add-category field or PIN field; **Ctrl+F** (a global hotkey registered
only while the shelf is visible in normal mode, so `WM_HOTKEY` grants foreground rights); or the shelf hotkey pressed
again while the shelf is open. Esc, any hide, clicking outside, or picking an item (Enter/Copy) hides the shelf and
restores the remembered window. While unfocused, Esc is seen through the async key state and still reaches the app
underneath. While focused, Slint's key handler gets Esc first, so it closes the category menu, add-category prompt or
About screen before closing the shelf.

### Live verification (2026-12-04)

Release `cloudwind.exe run --bind 127.0.0.1` with a throwaway config and state dir, 50 seeded History
cards and a **Work** category. The test hotkey was Ctrl+Alt+Shift+V because an installed Cloudwind already held
Ctrl+Shift+V. Display: one 1920×1080 monitor at 96 DPI. A WinForms text box stood in for Notepad. A STA harness drove
`SendInput` and checked `GetForegroundWindow`, `IsWindowVisible` and OLE data. **33/33 checks passed:**

- There was no shelf HWND before the first show. The hotkey showed a 920×206 shelf at the top center, the target app
  stayed in the foreground, and typing kept going to it. Clicking a card left the target app in the foreground.
- Clicking the search field activated the shelf and typed text went into the search. Esc hid it and restored focus.
- Hotkey again while open activated the search; a third press hid the shelf and restored focus.
- **Ctrl+F** activated the shelf. Searching `number 4` and pressing Enter twice copied
  "Note number 48: the quick brown fox", hid the shelf and restored focus.
- Clicking outside hid the shelf. Esc while unfocused hid it and the target app kept focus.
- **Drag-out:** dragging the newest card (a link) into the text box delivered `UnicodeText` =
  `https://example.com/page/49` and no `FileDrop`.
- **Drag-in:** an OLE drag of a file from the target app to the top-center strip opened drag mode without taking
  focus. Dropping it on **Work** returned `DROPEFFECT_COPY` and stored a file item in category `work`, copied into
  `<state>\shelf\dropme.txt`. A text drag dropped on **History** stored a clipboard-lane text item. Esc during a drag
  over the shelf cancelled it (`None`) and closed the shelf.
- Tray **Open shelf** opened the shelf without taking focus, a second click closed it, and **Quit Cloudwind** ended the
  process with exit code 0.

### Memory

These values come from `GetProcessMemoryInfo` on the same process (MiB): private bytes / private working set / working
set. The hidden samples come about 2.5 s after the hide, so the working set reflects the trim, not settled use.

| Stage | Private bytes | Private WS | WS |
|---|---:|---:|---:|
| Running, shelf never opened (no window yet) | 3.3 | 1.3 | 7.5 |
| Visible, 50 cards (History tab) | 5.0 | 3.1 | 16.2 |
| Hidden after the focus tests | 6.1 | 0.4 | 1.1 |
| Hidden after the OLE drag-in/out tests | 10.5 | 0.5 | 1.3 |

Goals: under 30 MB hidden and under 90 MB visible. Both are met with a wide margin. The drag samples include OLE/COM
initialization and the copied file. Text cards have no thumbnails, so image-heavy shelves still need a check with real
thumbnails (TESTING.md).

### Binary size (release profile)

| Executable | `--no-default-features` (bytes) | `--features shelf` (bytes) | Delta |
|---|---:|---:|---:|
| `cloudwind.exe` | 4,378,624 | 18,425,344 | +14.0 MB |
| `cloudwind-app.exe` | 3,936,256 | 17,986,048 | +14.0 MB |

Slint (winit + software renderer + text stack), the SQLite store, thumbnails, and link previews now ship in
the shelf build. FemtoVG is no longer compiled into the agent: it is a default feature of `cloudwind-shelf-ui` that the
agent turns off.

### Not verified live

- Display scaling other than 100% and multi-monitor placement (only one 96-DPI display was available).
- Auto-reveal on a Quick Send arrival, and the idle hide after it.
- Quick Send drops, sends, and cancellation with a paired phone.
- Real Explorer, browser, WhatsApp and Telegram drag sources and targets (the harness used a WinForms source and
  target).
- `cloudwind-app.exe` (desktop launcher) as such. It runs the same `daemon()` path as `cloudwind run` but binds
  `0.0.0.0`. It was skipped to avoid a firewall prompt and a port clash with the installed instance.

## Windows notch (WP-V1)

The shelf keeps its winit HWND and Slint software renderer. A winit redraw hook takes the
software frame, converts straight RGBA to premultiplied BGRA in a reusable DIB, and submits it
using `WS_EX_LAYERED` and `UpdateLayeredWindow`. The same HWND keeps its non-activating tool
window style, native focus routing, and OLE drop target. Windows uses the alpha channel for hit
testing. The black body and antialiased flares have one shared Slint path in browse, drag and
About. DWM material, corner rounding and border are disabled. Placement uses the destination
display rectangle so the notch sits flush with the top edge. The top OLE strip is suspended
while the notch is mapped so its independent hit area cannot intercept clicks through the alpha
mask. The shelf's own OLE target stays registered.

We chose per-pixel layering because it gives native click-through and antialiasing with the
software renderer. Slint's stock winit software presenter uses an ordinary GDI blit. We retained
it for Slint redraw bookkeeping and use the separate layered frame for composition. That costs a
second rasterization on dirty frames and keeps the public Slint platform API in use. The earlier
renderer spike found substantially higher memory with FemtoVG and Skia. Those paths would still
need a native hit mask. A window region or color key would clip hard at the edges. This work
adds no dependencies.

The reveal and width springs use the analytic damped oscillator with preserved position and
velocity on retarget. Open uses damping ratio 0.76 and about 2.5% overshoot. Close is critically
damped and the HWND hides after it settles. The short opacity fade uses the Windows client-area
animation preference. The motion timer stops after the state settles. With the merged content
layout, the browse body is 652 logical px for up to four cards (four 148 px cards, three 12 px
gaps and 24 px padding) and 920 px otherwise. The drag layout uses 920 px to preserve space for
its fixed Quick Send box. The body is 222 px tall. The HWND is a larger transparent canvas so the
spring never needs to resize the HWND per frame. The hover watcher uses the current physical size
of the notch for its keep-open bounds.

### Windows 11 measurements

The release builds used the same disposable configuration, loopback ports, and SQLite shelf
with 33 images (256 × 256 thumbnails) and 17 text items. Link previews and clipboard
capture were off. The desktop fixture ran on one 1920 × 1080 monitor at 100%.
`GetProcessMemoryInfo` supplied private working set. The hidden sample was taken 2 s after
close and working-set trim.

| Release build | Cold private WS | Visible private WS | Hidden private WS | `cloudwind.exe` |
|---|---:|---:|---:|---:|
| Base (`d103508`) | 1.34 MiB | 5.04 MiB | 0.34 MiB | 18,425,344 bytes |
| Notch before integration | 1.23 MiB | 5.79 MiB | 0.45 MiB | 18,432,512 bytes |
| Notch after merging WP-V2, WP-V3 and WP-V4 | 1.27 MiB | 5.97 MiB | 0.50 MiB | 18,547,200 bytes |

The desktop captures measured about 58–61 distinct geometry updates/s during expansion.
The fixture saw a 10 px initial pill and a 227 px peak before the body settled at 222 px.
Visible idle CPU was 0 ms over 2 s in the merged build's normal-motion run and one 15.6 ms
process CPU quantum in the base and pre-integration runs. The notch adds no animation wakeups
after settling.

The Windows harness used the real release agent with an alternate hotkey
(`Ctrl+Alt+Shift+K`) and a separate test window under the shelf. It used screen pixels and
`WindowFromPoint` to confirm the black body, antialiased edge, and click-through at the
concave top and rounded bottom corners. The test window kept foreground focus on reveal,
received a click through the transparent canvas, and regained focus after Ctrl+F, search,
and Esc. Filtering 50 cards to four resized the merged body from 920 to 652 px. A rapid
focus/close/reopen hotkey sequence reversed the close and returned to a fully visible shelf.
The normal close took 280–284 ms. With the Windows animation setting temporarily off, the
desktop capture saw an opacity change at the final dimensions, with a 132–135 ms close.

A separate STA WinForms fixture received a real image file and exact Unicode text from
the shelf. Its file drag crossed the inset hot zone, entered the layered drag view, and landed
in **Work** without changing focus. Esc cancelled the next drag and hid the shelf. Posting
the tray's **Open shelf** command also exercised show, reversal during close, and hide.
The layered gallery opened and closed in the 500-card light preview, drag view, and About.
With hover enabled, dwelling at the top played the same reveal. Moving into the transparent
part of the HWND beyond the margin of the four-card notch triggered auto-close. Active search
and an open card menu each kept the notch open while the pointer left it.
Multi-monitor placement and mixed DPI, real browser or Explorer drops, and Quick Send to a
real device still need live coverage.

## Shelf drag entry and frame pacing (WP-V5)

The old OLE strip was three physical pixels tall and inset one pixel from the edge.
A drag that jumped to the outermost row missed it, and browse mode discarded the
strip while the notch HWND was mapped. Drags that did enter the visible notch left
it in browse mode. Starting a drag outside a visible shelf also triggered its
outside-click dismissal on mouse-down.

The strip now covers the outer 16 physical pixels along the whole configured edge
(it was the center 30% until the user found that drags to the top missed it; only
OLE drags can enter the strip, so the full edge adds no false opens). It is hit-testable while a mouse button is held and remains
behind the notch in the topmost window band. A real OLE entry opens the drag view.
The strip still suppresses fullscreen foreground windows. A drag into the visible
shelf switches it to drop targets, and a browse click outside dismisses on release.
The strip and notch allow a short gap while handing off the drag. Escape and leaving
both close drag mode. The drop target reads bounded file, text, URL or bitmap data
at drop time. Raw images use the same PNG encoding as shelf capture and can go to
History, a category or Quick Send.

The fixed 16 ms motion timer already integrated the spring using elapsed time.
The timer and separate redraw requests left irregular intervals between layered
presents. A dedicated thread now waits for the Windows compositor clock only
when the shelf requests a frame. The UI thread coalesces redraw requests, advances
the analytic spring using the clock timestamp, then presents the updated snapshot.
The open spring peaks around 2.8% over its target and the close spring is critically
damped. Content fades inside a moving clip at its destination layout size. The
fixed-size DIB is reused, and the layered upload includes the union of the current
and previous notch bounds so shrinking clears the exposed pixels.

These measurements were first taken on the winit backend. After the WP-S1 merge, the native
Win32 platform (`cloudwind-shelf-ui/src/windows.rs`) owns the same clock. The
`shelf-compositor` thread waits on `DCompositionWaitForCompositorClock` only after a window
needs a frame. On each tick, the message loop advances the spring at the clock timestamp and
renders and presents each visible window once. Redraw requests between ticks only set a flag.
The loop has no frame timer, and a settled shelf blocks in `MsgWaitForMultipleObjectsEx`.

### Windows 11 frame intervals

Both release runs used a 1920 × 1080 display at 100% scaling and **100 Hz**
(10 ms refresh interval), 33 thumbnails and 17 text cards, and the same throwaway
agent configuration with normal motion. The baseline was `c0308d3` with the same
frame probes. A fixture used the tray toggle to open and close ten times and
clicked the Favorites and All tabs to narrow and widen the shelf. The trace
recorded QPC-backed `Instant` timestamps immediately before each successful Win32
layered-window submission. The table includes adjacent submissions in the first
430 ms of each operation and excludes the gaps between operations. These are
application submission intervals. The display can coalesce submissions into a
single refresh.

| Operation | Build | Intervals | p50 | p95 | p99 | Max | >15 ms | <5 ms |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| Open | Before | 430 | 9.88 ms | 16.75 ms | 18.40 ms | 23.26 ms | 16.98% | 13.26% |
| Open | After | 289 | 10.04 ms | 10.98 ms | 12.89 ms | 20.14 ms | 0.69% | 0.69% |
| Width | Before | 624 | 10.21 ms | 17.27 ms | 24.04 ms | 39.40 ms | 37.02% | 13.94% |
| Width | After | 594 | 10.00 ms | 10.77 ms | 13.65 ms | 19.07 ms | 0.51% | 0.00% |
| Close | Before | 159 | 16.07 ms | 17.58 ms | 21.17 ms | 22.68 ms | 84.28% | 0.00% |
| Close | After | 208 | 9.96 ms | 10.39 ms | 10.54 ms | 10.94 ms | 0.00% | 0.00% |
| All | Before | 1,213 | 10.26 ms | 17.06 ms | 21.66 ms | 39.40 ms | 36.11% | 11.87% |
| All | After | 1,091 | 10.00 ms | 10.74 ms | 12.53 ms | 20.14 ms | 0.46% | 0.18% |
| Open | Native platform | 227 | 9.98 ms | 10.54 ms | 11.14 ms | 12.81 ms | 0.00% | 0.88% |
| Width | Native platform | 773 | 10.02 ms | 11.11 ms | 12.95 ms | 15.39 ms | 0.26% | 0.00% |
| Close | Native platform | 281 | 9.99 ms | 10.91 ms | 12.79 ms | 12.99 ms | 0.00% | 0.71% |
| All | Native platform | 1,281 | 10.00 ms | 10.99 ms | 12.81 ms | 15.39 ms | 0.16% | 0.31% |

The native platform rows come from the WP-V5b release build on the same 100 Hz display. That
run used 33 image cards and 17 text cards, with 3 favorites. It ran 10 hotkey opens and 10 Esc
closes, then 10 Favorites/All round trips, which gave 20 width changes. Presents were grouped
into one burst per operation, split at gaps of more than 150 ms.

Intervals above 15 ms exceeded 1.5× the measured refresh period. Intervals below
5 ms identify submissions closer than half a refresh period. The compositor
clock follows the display cadence and the spring has no 60 Hz cap. The live timing
run covered 100 Hz.

| Build | Cold private WS | Visible private WS | Hidden private WS |
|---|---:|---:|---:|
| Before | 1.24 MiB | 4.68 MiB | 1.02 MiB |
| After | 1.29 MiB | 4.52 MiB | 1.23 MiB |
| Native platform | not measured | 2.80 MiB | 0.35 MiB |

The compositor worker blocks between requests. Whole-process CPU time in the
three-second after samples was 31.25 ms each while visible and hidden, with the
agent's background services enabled. The shelf has no repeating animation timer
after settling. On the native platform, the GetProcessTimes delta over three seconds was
0 ms both visible and hidden, below its 15.6 ms resolution. The first open, before the working
set was trimmed, measured 4.50 MiB private. The 16 ms input poll that runs while the shelf is
visible (Esc and outside clicks) and the 200 ms settings poll are older than WP-V5. Neither
paces frames.

On the native platform, Slint's `mouse-cursor` and input-method requests reach Win32 through
i-slint-core's `WindowAdapterInternal`. That crate is pinned to the exact Slint release.
Cards, pills, buttons and menu items show `IDC_HAND`, and the search field shows `IDC_IBEAM`.
The search field attaches the IME context only while it has focus. Composition text is drawn
inline as Slint pre-edit text. The candidate list and the emoji panel (Win+.) open at the caret.
In a live run, Win+. inserted an emoji into the search field. Home, End, Delete, Backspace,
arrow keys and Ctrl+A/C/V edited the query. Esc closed the emoji panel, then the shelf, and
focus returned to the previous window. A Japanese or Chinese IME was not installed for that
run. The `tests/win32_platform.rs` test covers the cursor kinds, the IME context switching,
`WM_IME_CHAR` and the editing keys.

Set `CLOUDWIND_SHELF_FRAME_TRACE` to a CSV path to capture, per present, the submission
timestamp, render and ULW time and dirty area from a disposable run (`examples/present_bench.rs`
summarises them; see [docs/perf/B-render-pipeline.md](perf/B-render-pipeline.md)). Set `CLOUDWIND_SHELF_DRAG_TRACE=1` to log native drag entries
and offered format names to stderr. See [the Windows shelf checklist](TESTING.md#drag-out-drag-in-and-hot-zone-from-spike_results_dragmd)
for the real OLE drag harness.

## Shelf positions (top, bottom, left, right)

`ShelfSettings::position` (default `top`; older configs load as top) mounts the shelf on any
screen edge. It is set from **Settings → Shelf → Position** in the desktop app and applies live:
the settings watcher re-reads it, rebuilds the drag strip on the new edge, moves the hover band
and closes a shelf that is still open at the old edge. The next open mounts it on the new edge.
The legacy `hot_zone_edge` field is kept and mirrored from `position`.

Geometry (`cloudwind-platform/src/geometry.rs`, `hover.rs`, `drag.rs`):

- Everything is placed against the monitor's **effective work area**: `rcWork` minus any
  auto-hide app bar (from `ABM_GETAUTOHIDEBAREX`). The shelf never covers a taskbar on any edge
  and never leaves the screen (`edge_rect` clamps to the work area).
- The monitor choice is unchanged: hover opens on the hovered monitor, while the hotkey, tray,
  drag and arrival paths open on the monitor under the cursor.
- The canvas is flush with the shelf's edge of the work area and centered along it. Before
  placing, the agent hands the UI the work area in logical px (`work-along` x `work-depth`), so
  the canvas always fits: top/bottom bodies are at most `work − 72` px wide (920 max), and
  left/right columns are `clamp(work − 72, 320, 1100)` px tall and 312 px wide.
- Hover band: 300 x 3 logical px, centered on the shelf's edge, inside the work area (it never
  sits over a taskbar's icons). It is 8 px deep where that edge is not the monitor's physical
  edge. Exit, approach and keep-open bounds mirror the top logic per edge.
- Drag strip: 16 physical px against the work-area edge, spanning its length minus 24 logical px
  at each corner (Start, Show desktop and other corner targets still take drags).

The notch shape, its flares, the content clip and the reveal spring are written once in
edge-local coordinates (`ui/notch.slint`), so every edge slides out of its own edge. Left/right
use a column inside the same window: search on top, the tab pills in a horizontally scrolling
row (drop targets and auto-scroll are unchanged), full-width cards stacked one per row with
vertical virtualization, and up/down arrows for navigation. In drag mode, the drop zone fills
the column and the Quick Send box spans its width at the bottom.
Tests: `geometry.rs`, `hover.rs` and `drag.rs` unit tests (taskbar on each edge, DPI, small
screens, auto-hide) and `cloudwind-shelf-ui/tests/edge_layout.rs`.
