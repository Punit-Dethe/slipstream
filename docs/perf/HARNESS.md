# Shelf perf harness

A reproducible, whole-process measurement of the **real** shelf agent (`cloudwind-app.exe`,
release, `--features shelf`). It never touches `%USERPROFILE%\.config\cloudwind`, never shows a
window on your screen, never moves the mouse and never takes focus.

```powershell
cargo build --release -p cloudwind-agent --features shelf
cargo build --release -p cloudwind-agent --features shelf --example shelf_perf
target\release\examples\shelf_perf.exe --items 0,500,5000 --runs 3 --label baseline --out docs\perf\results\baseline
```

Output in `--out`: `samples.csv` (one row per state per run), `timings.csv` (one row per metric per
run) and `summary.md` (median [min–max] over runs). Diff two `summary.md` files, or load the CSVs,
to compare builds. A full run (3 item counts × 3 runs, 20 cycles) takes about 8 minutes.

Options:

| Option | Default | Meaning |
| --- | --- | --- |
| `--exe` | `target\release\cloudwind-app.exe` | Agent under test. Build experiments into another target dir and point here. |
| `--init-exe` | `target\release\cloudwind.exe` | Used once per profile for `init` (creates the config and key). |
| `--items` | `0,500,5000` | Library sizes. |
| `--runs` | `3` | Fresh agent process (and fresh copy of the seeded profile) per run. |
| `--cycles` | `20` | Warm open/hide cycles. |
| `--label` | `run` | Written into the CSVs. |
| `--memdump` | off | After every sample the agent writes a heap walk, per-thread stacks (reserve/commit, start module), committed memory by kind and loaded modules (`mem-*.txt`, copied to `--out`). Slow: don't use for timing numbers. |
| `--skip` | none | Comma list of steps to leave out: `search` (no TSF load), `preview` (no shell imaging stack). Isolates what each costs. |
| `--ablate` | off | After `notch_gone`: drop the hidden shelf window and Slint tree (`ablate_window_dropped`), reopen (`ablate_reopen_first_frame`) and hide again (`ablate_reopened_closed`). Measures what the hidden window holds and what rebuilding it costs. |
| `--text-size`, `--text-weight` | `medium`, `regular` | Shelf card typography in the scratch profile. Also accepts `small` / `large` and `light` / `bold`. |
| `--keep` | off | Keep the scratch profiles under `%TEMP%\slipstream-perf-profiles-<pid>`. |
| `--loopback-cli` | off | Start the agent as `cloudwind.exe run --bind 127.0.0.1 --port … --ui-port …` (point `--exe` at `cloudwind.exe`) so both listeners bind to loopback. |
| `--hover-open` | off | Open with the hover reason (`Reveal::Hover`; since 2026-12-08 a hover-open requests no activation and no search focus) instead of the tray path. Disables the real hover watcher in the scratch config; the search step then checks every typed UTF-16 unit arrived (`QUERY_UNIT`). |
| `--activate` | off | After each open, locally activate and focus the shelf (`SetActiveWindow` + `SetFocus` on the UI thread). The private desktop refuses `SetForegroundWindow`, so without this the shelf never has keyboard focus; with it, focus and Windows text services behave as after a successful hover-open on the input desktop. Use with `--hover-open`. |
| `--idle-context` | off | Measure context switches/s from raw WMI thread counters in the closed and open idle windows. Keeps the hover watcher enabled with `--hover-open`. The private desktop has no live pointer, so the watcher follows its inaccessible-cursor path. |
| `--port-base` | `49000 + pid % 400 * 2` | Loopback LAN/API ports (49xxx). |

Report modes (no agent is started):

- `shelf_perf --summarize <dir>` rewrites `<dir>/summary.md` from its CSVs.
- `shelf_perf --compare <before-dir> <after-dir>` prints medians before → after (Δ) for private
  bytes, private WS, total WS and threads per state, and every timing metric.

### Allocation trace (diagnostics)

`--features cloudwind-agent/exp-alloc-trace` swaps in a tracking global allocator
(`crates/cloudwind-agent/src/alloc_trace.rs`): every live Rust allocation with its stack and the
probe phase it was made in. With `--memdump`, each `mem-*.txt` then ends with live bytes by phase,
by crate and by call site. Build it into its own target dir, with symbols, and point `--exe` at it:

```powershell
$env:CARGO_TARGET_DIR="target-exp\trace"; $env:CARGO_PROFILE_RELEASE_STRIP="none"; $env:CARGO_PROFILE_RELEASE_DEBUG="line-tables-only"
cargo build --release -p cloudwind-agent --features shelf,exp-alloc-trace --bin cloudwind-app
target\release\examples\shelf_perf.exe --items 500 --runs 1 --cycles 3 --memdump --exe target-exp\trace\release\cloudwind-app.exe --out $env:TEMP\sp-trace
```

It only sees Rust allocations (not SQLite's C allocations or Windows DLLs) and is very slow, so
use it for attribution only, never for numbers.

## How it works

1. **Profiles.** For each item count the harness seeds a template profile under `%TEMP%` with
   `SqliteStore` directly: 20% images (640×400 originals with 256×160 PNG thumbnails, each unique),
   ~40% text (one in ten ~16 KiB, the rest 8–70 words), 20% links, 10% colours, 5% Grain
   dictations (creates the Grain collection), three shared 32×32 source-app icons. The newest 400
   items are in History, the rest in three coloured categories (so retention keeps all 5,000).
   Each run copies the template and writes a config with `cloudwind.exe init`, scratch ports,
   `receive_dir` in the profile, clipboard capture and link previews off, and an unused hotkey
   (`Ctrl+Alt+Shift+F11`). Hover trigger and hot zone keep their defaults.
2. **Private desktop.** The harness creates a new desktop (`CreateDesktopW`, never switched to),
   starts the agent on it (`STARTUPINFOW.lpDesktop`) and moves its own thread onto it
   (`SetThreadDesktop`), because window messages don't cross desktops. Windows, layered surfaces,
   DWM composition and the compositor clock work as usual there, but nothing reaches your screen,
   `SetForegroundWindow` can't take your focus, `GetCursorPos`/`GetAsyncKeyState` see nothing (so
   your real mouse and keys can't dismiss or disturb the shelf), and the tray icon can't register
   (the taskbar lives on your desktop).
3. **Probe.** With `CLOUDWIND_PERF_PROBE=<dir>` the agent creates a message-only window
   (`crates/cloudwind-agent/src/perf_probe.rs`) and writes its HWND to `<dir>/probe.hwnd`. Without
   the variable nothing is created. Commands run the same code paths as real triggers:
   `Host::reveal(Reveal::Browse)` (tray "Open shelf"), `Host::hide`, a real `WM_MOUSEWHEEL` posted
   at the card row, `focus-search` then real `WM_CHAR`s, `click_card(0)` (preview), the status
   notch (`Host::show_notch`). `STATUS` answers shown/mapped/preview/notch bits, foreground/focus bits, whether `msctf.dll` and `TextInputFramework.dll` are loaded (recorded as `<state>_foreground/_focus/_msctf/_tif` metrics after `idle_closed_5s`, `open_cold`, `searched` and the cycles) and the time since
   the last presented frame, so the harness waits for animations to finish instead of sleeping.
4. **Frame trace.** `cloudwind_shelf_ui::perf` records start/end of every `present` (Slint render
   plus `UpdateLayeredWindowIndirect`) once the probe enables it; off, it costs one relaxed atomic
   load per frame. The probe also logs command and `hidden` (end of `finish_hide`) events.
5. **Sampling** from outside after each step: `GetProcessMemoryInfo` with
   `PROCESS_MEMORY_COUNTERS_EX2` (private bytes = `PrivateUsage`, private WS =
   `PrivateWorkingSetSize`, total WS, peak WS, peak commit), Toolhelp thread count,
   `GetProcessHandleCount`, `GetGuiResources` (GDI/USER), and CPU time (`GetProcessTimes`,
   15.6 ms resolution) since the previous sample.

## Scenario (per run)

| State | What happened before the sample |
| --- | --- |
| `startup` | Agent started, probe answered, 3 s settle. |
| `idle_closed_5s` | 5 s idle, shelf never opened. |
| `open_cold` | First open (creates the window, Slint tree, model); waits until no frame for 300 ms. |
| `open_idle_3s` | 3 s idle while open. |
| `scrolled` | 24 wheel notches over the card row, 40 ms apart (12 one way, 12 back). |
| `searched` | Focus search, type `notes` (120 ms per key). Focusing a text input loads Windows text services (TSF) for the UI thread, as a hover open does. |
| `preview_open` / `preview_closed` | Click the first card (preview panel), then close it. Skipped with 0 items. |
| `closed` | Hide, 1 s settle (the production hide path trims the working set). |
| `closed_after_<n>` | n warm open/hide cycles, 1.5 s settle. |
| `closed_idle_5s` | 5 s idle closed. |
| `notch_shown` / `notch_gone` | Status notch drops, holds, retracts, then 3.5 s for the idle trim. |
| `ablate_window_dropped` / `ablate_reopened_closed` | Only with `--ablate`: probe `DROP_WINDOW` (drops the hidden window and its Slint tree, then trims), 1 s; then open, hide, 1 s. |

Timing metrics (ms unless a count): `*_first_frame` = command → end of the first presented frame,
`*_settled` = command → end of the last frame of the animation, `*_frame_p50/p95/max` = time
inside `present`, `*_interval_*` = time between frame starts (the compositor period when smooth),
`hide_to_hidden` = hide → `finish_hide`, `search_key_to_frame` = `WM_CHAR` → next frame,
`*_frames` = frames presented in that phase (0 is right for idle phases).

## Caveats

- The private desktop has no real input. `--hover-open` measures from dispatch of the
  hover reveal through presentation. Physical pointer sampling, dwell and drag are outside the
  scenario. With `--activate`, local focus exercises the Windows text-services load.
- The compositor clock on the private desktop ran at 100 Hz (10 ms intervals) on the test PC;
  frame *times* are comparable across builds, intervals reflect that desktop's clock.
- Timing numbers move with machine load: run comparisons back to back on an idle machine, and
  never while a build is running.
