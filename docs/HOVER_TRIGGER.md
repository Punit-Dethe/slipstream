# Top-Center Hover Trigger & Auto-Close (WP-V3)

This document explains the design, trade-offs, state machines, settings, and measured idle cost of Cloudwind Shelf's
top-center hover-to-open and hover auto-close behavior on Windows.

## 1. Approach Comparison

Three Windows mechanisms were evaluated for detecting pointer rest at the top-center of any monitor without intercepting
clicks on maximized browser tabs or interfering with Aero Snap:

| Mechanism | Idle CPU & wakeups | Active mouse overhead (e.g. 1000 Hz mouse) | Input / cursor risk | Compatibility (touchpad, RDP, `SetCursorPos`) | Click-through |
| --- | --- | --- | --- | --- | --- |
| **Adaptive `GetPhysicalCursorPos` polling** (chosen) | ~0.00% CPU, ~6–7 wakes/s at 150 ms backoff (1 syscall/wake); 0 wakes/s when disabled | Bounded: 12.5 wakes/s far from top; 60 wakes/s only inside top 120-px approach zone | None — never sits in the OS input dispatch path | 100% — reads the compositor's final cursor coordinates | 100% — zero windows created at the edge |
| **`WH_MOUSE_LL` low-level hook** | 0 wakes/s when stationary | Synchronous cross-process wakeup on *every* mouse packet system-wide (up to 1000+ wakes/s anywhere on screen) | Stall risk in win32k input path; Windows silently unhooks on `LowLevelHooksTimeout`; often disliked by game anti-cheats | Good for physical mice; misses `SetCursorPos`; still needs a timer for dwell and auto-close | 100% |
| **`WM_INPUT` (`RIDEV_INPUTSINK`)** | 0 wakes/s when stationary | Async message wakeups on *every* raw mouse packet anywhere on screen | Low stall risk, but floods queue on high-Hz mice | Relative deltas only (still requires `GetPhysicalCursorPos`); inconsistent across RDP, touch, pen, and synthetic positioning | 100% (message-only window) |

**Decision:** **Adaptive `GetPhysicalCursorPos` polling on a dedicated thread** (`crates/cloudwind-platform/src/windows/hover_zone.rs`).

- Never injects a global hook into the system input chain and never creates an invisible hit-tested window at the top edge.
- Naturally shares the same lightweight thread for both hover-open dwell timing and hover auto-close bounds tracking.
- Runs with `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2` and caches `(HMONITOR, rcMonitor, dpi_scale)` for 2 s while the
  cursor stays on the same monitor, so an idle far-from-top tick performs only a single `GetPhysicalCursorPos` call and
  skips all button, foreground, DWM, and Shell notification queries.
- Never raises Windows' global timer resolution (`timeBeginPeriod` is not called), preserving laptop power coalescing.
- When `hover_open_enabled` (or `shelf.enabled`) is `false`, the watcher thread is dropped completely (0 threads, 0 wakeups).

## 2. Geometry & Per-Monitor DPI Scaling

All bands are computed in physical screen pixels (`crates/cloudwind-platform/src/hover.rs`) from logical-pixel defaults
multiplied by each monitor's effective DPI scale (`GetDpiForMonitor(..., MDT_EFFECTIVE_DPI) / 96.0`), supporting
100% / 125% / 150% / 175% / 200% scaling and negative monitor origins (monitors left of or above primary):

- **Activation band:** horizontally centered on `rcMonitor`, `±150` logical px (`300` logical px total width),
  `3` logical px tall (minimum `2` physical px) flush with `rcMonitor.top`.
- **Exit hysteresis band:** widens the activation band by `10` logical px left/right/down (`320 × 13` logical px at 100%)
  so micro-tremor at the edge after a click, Snap release, or Esc dismissal cannot spuriously re-arm hover.
- **Approach zone:** full monitor width, `120` logical px deep from `rcMonitor.top`. Entering this zone shifts polling
  from `80–150 ms` to `16 ms` (~60 Hz), keeping dwell entry latency under one frame on normal pointer approach.
- **Keep-open auto-close bounds:** the notch's current physical width and height, centered at the top of the native
  window rectangle. Expand these bounds by `24` logical px (DPI-scaled) on left, right, and bottom. The top extends to
  `min(shelf.top - margin, monitor.top)`.

## 3. State Machines & False-Open Prevention

### Dwell trigger (`HoverTriggerMachine`)

States: `Idle` → `Dwelling { entered_at, monitor }` → `TriggeredUntilExit`, plus `SuppressedUntilExit`.

- **Default dwell delay:** `220 ms` (configurable in `80..=1000 ms`, persisted in `config.json`, applied live via
  `HoverZone::set_open_delay`).
- **Fast passes:** leaving the 3-logical-px strip before `open_delay` elapses resets directly to `Idle`.
- **Maximized browser tabs & clicks:** on entering the band, `GetAsyncKeyState` checks all 5 mouse buttons (bit 15) and
  primes bit 0; while dwelling, both bit 15 (held) and bit 0 (clicked between 16 ms ticks) cancel the dwell and latch
  `SuppressedUntilExit`. Leaving the cursor resting on a clicked tab at `y = 0` will not open the Shelf until the cursor
  exits the hysteresis band.
- **Aero Snap & drag-mode coexistence:** any held mouse button entering or inside the band latches `SuppressedUntilExit`
  (even after releasing a Snap drag at `y = 0`). Dragging a file to the top center still hits `hot_zone.rs`'s OLE
  `IDropTarget::DragEnter` strip and opens **drag mode**, while hover stays suppressed so the two never fight.
- **Fullscreen & workstation lock (`should_suppress_hover`):**
  - Locked workstation / UAC secure desktop: suppressed via both `SHQueryUserNotificationState == QUNS_NOT_PRESENT` and
    `GetPhysicalCursorPos` returning `FALSE` (`ERROR_ACCESS_DENIED` on Windows 11 LockApp/secure desktop).
  - Exclusive Direct3D games & presentation mode: suppressed globally via `QUNS_RUNNING_D3D_FULL_SCREEN` /
    `QUNS_PRESENTATION_MODE`.
  - Borderless fullscreen video/games/F11 browsers: suppressed on that monitor when an unmaximized foreground window covers
    `rcMonitor` (or a maximized window covers `rcMonitor` *and* Windows Shell reports `QUNS_BUSY`). Normal maximized windows
    (even with an auto-hidden taskbar) remain enabled.
- **Esc / hide bounce protection:** while the Shelf is visible, hover stays disarmed; if the Shelf is dismissed while the
  cursor is still parked at `(center, 0)`, `TriggeredUntilExit` prevents immediate re-opening until the pointer moves away.

### Auto-close (`HoverAutoCloseMachine`)

States: `Disarmed` → `Watching` ↔ `Leaving { left_at }` → `CloseRequested`.

- Armed **only** when `opened_by_hover == true`. Hotkey (`Ctrl+Shift+V`) and tray opens leave `opened_by_hover = false`
  and behave identically to before (Esc / hotkey / tray / click-outside to close).
- When the pointer leaves `hover_keep_open_rect` for `400 ms`, `on_hover_close` hides the Shelf. Re-entering before
  `400 ms` cancels the countdown.
- **Engaged signals** (pauses and resets `left_at` so a full `400 ms` grace starts after disengagement):
  - Context menu or overlay open (`category_menu_open`, `adding_category`, `show_about`)
  - Drag active in or out (`UiShelfMode::Drag`, `controller.is_dragging()`, `drop_pending`, `drag_position.is_some()`)
  - Quick Send active or awaiting dismissal (`send_status.active`)

### Keyboard focus (owner decision, 2026-12-08)

A hover-open does **not** take keyboard focus on any OS: no foreground request, no
`AttachThreadInput`, no search focus. Activating the window makes Windows load the text-input
framework (TSF, about 2 MiB private for the rest of the process life; see
`docs/perf/F-tsf-edge.md`), so mouse-only browsing never pays it. The shelf still shows, scrolls,
hovers cards and drags while unfocused. It takes the keyboard on user intent only: a press inside
the shelf (Windows: the window is `WS_EX_NOACTIVATE`, so `poll_input` activates it on a press
inside), a click on the search box, the shelf hotkey, or `Ctrl+F`. Once focused, **`/`** jumps to
search without typing a slash (it types normally inside any text field). The hotkey path still
activates and focuses as before. macOS and Linux hosts already opened without focus on hover.

### UI handle contract

`ShelfUiHandle` (`crates/cloudwind-agent/src/shelf_runtime.rs`) gained one additive method with a default implementation:

```rust
fn hover_window_state(&self) -> cloudwind_platform::HoverWindowState {
    cloudwind_platform::HoverWindowState::default()
}
```

`SlintShelfUi` publishes visibility, open origin, engagement, the HWND, and the visible notch's physical size
via a lock-free `HoverStateSnapshot` read by the hover watcher thread.

## 4. Measured Idle Cost (Windows 11)

Measured locally on Windows 11 x64 (`cargo build --release -p cloudwind-agent --features shelf`, `GetProcessTimes` +
`Win32_PerfRawData_PerfProc_Thread` context-switch counters; and `cargo test -p cloudwind-platform
live_hover_zone_idle_cost -- --ignored --nocapture`):

| Benchmark | Window | CPU time (`GetProcessTimes`) | CPU % | Wakeups / Context switches |
| --- | --- | --- | --- | --- |
| Isolated `HoverZone` (steady-state idle after 2 s backoff) | 3.00 s | `0.00 ms` | `0.0000%` | `6.33` polls/s (`19` polls in 3 s) |
| Release `cloudwind.exe`, `hover_open_enabled = false`, `hot_zone_enabled = false` (baseline) | 7.47 s | `0.00 ms` | `0.0000%` | `47.6` ctx switches/s |
| Release `cloudwind.exe`, `hover_open_enabled = true`, `hot_zone_enabled = false` | 7.42 s | `0.00 ms` | `0.0000%` | `57.3` ctx switches/s (+`9.7`/s) |
| Release `cloudwind.exe`, `hover_open_enabled = true`, `hot_zone_enabled = true` | 9.06 s | `15.63 ms` (1 OS tick) | `0.1724%` | `47.4` ctx switches/s |

Notes:
- During the live benchmark session, the Windows workstation was on the lock screen (`GetPhysicalCursorPos` returned
  `ERROR_ACCESS_DENIED`), which directly verified the secure-desktop / lock-screen suppression path (zero errors, zero
  phantom opens, steady `6.33` wakes/s at `0.0000%` CPU).
- Interactive cursor-movement checks (`live_hover_zone_cursor_dwell_and_fast_pass`, browser tab clicks, fullscreen video,
  multi-monitor, mixed DPI, and live auto-close with engaged states) require an unlocked desktop session and are covered
  by the `#[ignore]` cursor test and the manual checklist in `docs/TESTING.md`.
