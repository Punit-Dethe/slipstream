# Cloudwind Size & Memory Baseline

## 1.1 optimisation phase, 2026-12-06

Windows 11 x64, Core i5-14600KF, Rust 1.96.0 MSVC. Release shelf agents from
`16777f2` and `0780886`, measured with five fresh processes per revision
and library size on a private desktop. Both agents run the same probe
and receive local keyboard focus after opening. The binary-size baseline
was built before adding the measurement hooks. [Reproduction notes](perf/H-thumbs-and-summary.md)

With 5,000 items, private commit fell by 6.66 MiB on first open and 7.99 MiB
after 20 cycles. The first warm reveal frame took 3.71 ms at the median,
down from 23.93 ms. The decoded preview image arrived in 24.91 ms, down from
54.61 ms. Working set after the 20 cycles rose by about
0.45 MiB private and 1.22 MiB total, then fell below baseline after the notch
and its idle trim.

The focused shelf still presents frames at idle, and the context-switch ranges
overlap at all three item counts in these runs. At 500 items, scroll-frame
p95 rose at the median with overlapping ranges. Preview-frame p95 rose from
4.35 [4.29–4.40] to 6.77 [4.41–10.45] ms at 500 items. The 5,000-item
preview-frame ranges overlap.

Full metrics and raw CSVs are in the [baseline results](perf/results/H-phase-before/summary.md)
and the [final results](perf/results/H-phase-after/summary.md).

### Windows release binaries

| Executable | Before | After | Change |
| --- | ---: | ---: | ---: |
| `cloudwind-app.exe` | 15,928,832 B | 16,990,720 B | +1,061,888 B (+1.01 MiB, +6.7%) |
| `cloudwind.exe` | 16,278,528 B | 17,340,416 B | +1,061,888 B (+1.01 MiB, +6.5%) |

### Whole-process memory

MiB and threads, before → after. Brackets show the range across five agents for
private bytes. The linked summaries give the spread for every counter, including
peak commit, handles, GDI/USER objects and CPU time at each sample.

| Items | State | Private bytes | Private WS | Total WS | Peak WS | Threads |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 0 | Never opened | 3.28 [3.26–3.33] → 3.19 [3.18–3.20] | 1.26 → 1.22 | 7.47 → 7.51 | 13.36 → 13.52 | 17 → 17 |
| 0 | First open | 8.04 [7.64–8.14] → 7.55 [7.39–7.57] | 5.51 → 5.17 | 31.04 → 30.61 | 31.04 → 30.61 | 26 → 27 |
| 0 | Open and focused | 8.04 [7.88–8.14] → 7.45 [7.39–7.45] | 5.33 → 5.06 | 30.99 → 30.63 | 31.18 → 30.66 | 26 → 27 |
| 0 | Closed after 20 cycles | 7.14 [6.84–7.26] → 6.45 [6.40–6.46] | 1.46 → 1.49 | 4.49 → 4.62 | 31.59 → 31.00 | 25 → 26 |
| 0 | Status notch shown | 7.22 [6.97–7.34] → 6.54 [6.49–6.55] | 2.01 → 1.96 | 7.26 → 7.26 | 31.59 → 31.00 | 25 → 26 |
| 0 | Status notch gone | 7.14 [6.89–7.26] → 6.46 [6.41–6.47] | 1.00 → 1.08 | 3.35 → 3.48 | 31.59 → 31.00 | 25 → 26 |
| 500 | Never opened | 4.09 [3.78–4.14] → 3.71 [3.69–3.74] | 2.10 → 1.85 | 9.11 → 8.92 | 14.06 → 14.34 | 17 → 17 |
| 500 | First open | 11.12 [11.10–11.51] → 9.10 [8.95–9.22] | 8.52 → 6.70 | 35.00 → 33.19 | 35.00 → 33.19 | 27 → 28 |
| 500 | Open and focused | 11.12 [11.10–11.51] → 8.95 [8.84–9.08] | 8.55 → 6.57 | 35.14 → 33.18 | 35.14 → 33.19 | 27 → 28 |
| 500 | Preview open | 17.32 [17.27–18.07] → 13.48 [13.38–13.58] | 14.68 → 11.17 | 50.91 → 40.78 | 50.91 → 43.19 | 28 → 28 |
| 500 | Preview closed, shelf open | 13.16 [12.76–14.56] → 10.22 [10.00–11.14] | 10.52 → 7.87 | 44.01 → 35.09 | 50.91 → 43.19 | 28 → 28 |
| 500 | Closed after 20 cycles | 11.79 [11.32–13.73] → 7.15 [7.11–7.21] | 1.21 → 1.69 | 3.55 → 4.85 | 50.91 → 43.19 | 28 → 26 |
| 500 | Status notch shown | 11.84 [11.38–13.77] → 7.26 [7.22–7.34] | 2.46 → 2.25 | 7.85 → 7.57 | 50.91 → 43.19 | 27 → 26 |
| 500 | Status notch gone | 11.77 [11.31–13.70] → 7.16 [7.12–7.62] | 1.15 → 1.14 | 3.59 → 3.55 | 50.91 → 43.19 | 27 → 26 |
| 5000 | Never opened | 5.64 [5.62–5.79] → 5.34 [5.33–5.36] | 3.60 → 3.53 | 10.62 → 10.60 | 15.74 → 16.04 | 17 → 17 |
| 5000 | First open | 17.20 [16.92–17.68] → 10.54 [10.39–10.59] | 13.16 → 8.19 | 39.62 → 34.67 | 39.62 → 34.72 | 27 → 28 |
| 5000 | Open and focused | 17.20 [16.92–17.68] → 10.39 [10.38–10.42] | 13.16 → 8.04 | 39.75 → 34.66 | 39.75 → 34.73 | 27 → 28 |
| 5000 | Preview open | 24.62 [23.19–24.90] → 14.43 [14.39–14.49] | 19.14 → 12.09 | 56.05 → 41.71 | 56.05 → 44.44 | 28 → 28 |
| 5000 | Preview closed, shelf open | 20.11 [19.81–20.62] → 11.04 [11.00–12.10] | 15.77 → 8.72 | 49.28 → 35.97 | 56.05 → 44.44 | 28 → 28 |
| 5000 | Closed after 20 cycles | 15.07 [14.32–15.47] → 7.08 [7.04–7.12] | 1.23 → 1.67 | 3.60 → 4.82 | 56.05 → 44.44 | 28 → 26 |
| 5000 | Status notch shown | 15.11 [14.37–15.51] → 7.20 [7.16–7.23] | 2.58 → 2.21 | 7.93 → 7.52 | 56.05 → 44.44 | 27 → 26 |
| 5000 | Status notch gone | 15.04 [14.29–15.44] → 7.12 [7.04–9.93] | 1.19 → 0.99 | 3.63 → 3.35 | 56.05 → 44.44 | 27 → 25 |

### Timing

Milliseconds, median [min–max] across fresh agents. The frame p50/p95 and
warm-open percentiles are calculated within each run before aggregating.

| Metric | 0 items | 500 items | 5,000 items |
| --- | ---: | ---: | ---: |
| First hover reveal to frame | 4.03 [3.93–6.31] → 4.02 [3.86–4.26] | 18.55 [8.78–19.29] → 4.79 [4.62–4.91] | 139.03 [43.84–144.99] → 6.68 [6.41–6.91] |
| Warm hover reveal to frame, p50 | 2.50 [1.88–2.68] → 2.69 [2.05–2.88] | 5.08 [4.94–6.34] → 2.43 [2.33–2.66] | 23.93 [23.80–39.31] → 3.71 [3.54–5.65] |
| Warm hover reveal to frame, p95 | 4.63 [3.84–5.87] → 5.54 [5.17–5.89] | 6.81 [5.12–9.44] → 3.79 [2.47–7.45] | 27.54 [26.01–46.66] → 7.77 [6.23–8.57] |
| Open animation frame, p50 | 1.04 [0.99–1.87] → 0.61 [0.53–1.53] | 1.50 [1.45–1.88] → 1.15 [0.75–1.18] | 2.17 [1.54–3.10] → 1.21 [0.84–2.15] |
| Open animation frame, p95 | 3.66 [2.17–4.05] → 1.87 [1.72–2.24] | 2.00 [1.91–4.08] → 2.58 [1.36–3.47] | 3.06 [1.91–6.30] → 2.64 [1.23–3.53] |
| Scroll frame, p50 | 1.10 [0.38–1.28] → 0.72 [0.62–0.80] | 1.19 [1.11–3.34] → 2.37 [0.76–2.58] | 1.35 [1.26–2.74] → 1.32 [0.90–1.69] |
| Scroll frame, p95 | 1.10 [0.38–1.28] → 0.72 [0.62–0.80] | 1.79 [1.73–5.22] → 3.26 [1.02–3.36] | 3.25 [1.94–4.65] → 1.78 [1.67–2.88] |
| Search key to frame, p50 | 11.09 [6.52–16.04] → 3.93 [3.34–5.12] | 14.43 [6.64–15.71] → 10.03 [5.64–10.74] | 32.49 [27.90–33.69] → 7.39 [5.10–9.06] |
| First search key to frame | 9.91 [6.21–12.23] → 4.67 [3.17–6.93] | 14.98 [6.64–20.45] → 5.75 [2.25–11.54] | 34.83 [28.82–69.12] → 6.61 [4.43–27.46] |
| Click to first preview frame | — | 12.81 [5.50–13.37] → 10.55 [5.63–11.92] | 8.46 [5.95–10.79] → 9.98 [6.41–11.29] |
| Click to first image frame | — | 49.64 [48.30–83.86] → 23.26 [20.02–27.60] | 54.61 [42.95–96.08] → 24.91 [19.88–28.59] |
| Status notch to first frame | 0.86 [0.73–1.05] → 0.95 [0.86–1.04] | 0.94 [0.89–1.18] → 0.98 [0.80–0.99] | 0.89 [0.84–0.93] → 1.11 [0.94–2.24] |

### Idle

Context switches per second, submitted frames, and process CPU milliseconds
over each idle sample. Cells show median [min–max].

| Items | State | Context switches/s | Frames | CPU ms |
| ---: | --- | ---: | ---: | ---: |
| 0 | Never opened | 17.02 [13.38–20.27] → 16.84 [15.46–24.34] | 0 [0–0] → 0 [0–0] | 0.0 [0.0–15.6] → 0.0 [0.0–15.6] |
| 0 | Open and focused | 123.26 [94.98–163.63] → 148.26 [104.42–187.80] | 14 [13–15] → 14 [14–14] | 15.6 [0.0–31.2] → 15.6 [0.0–31.2] |
| 0 | Idle after 20 cycles | 25.73 [22.32–27.32] → 25.51 [21.53–33.04] | 0 [0–0] → 0 [0–0] | 0.0 [0.0–31.2] → 0.0 [0.0–15.6] |
| 500 | Never opened | 14.08 [13.50–19.39] → 13.15 [12.01–17.30] | 0 [0–0] → 0 [0–0] | 0.0 [0.0–15.6] → 0.0 [0.0–15.6] |
| 500 | Open and focused | 102.18 [96.75–109.41] → 106.75 [105.60–114.47] | 14 [14–14] → 14 [14–15] | 15.6 [0.0–62.5] → 15.6 [0.0–46.9] |
| 500 | Idle after 20 cycles | 23.48 [22.66–27.10] → 25.31 [23.09–26.51] | 0 [0–0] → 0 [0–0] | 0.0 [0.0–0.0] → 0.0 [0.0–31.2] |
| 5000 | Never opened | 19.00 [16.41–21.89] → 20.70 [16.63–21.65] | 0 [0–0] → 0 [0–0] | 0.0 [0.0–31.2] → 0.0 [0.0–31.2] |
| 5000 | Open and focused | 127.12 [118.88–156.56] → 114.11 [110.93–166.20] | 14 [14–14] → 15 [14–16] | 15.6 [0.0–93.8] → 31.2 [0.0–62.5] |
| 5000 | Idle after 20 cycles | 25.33 [22.32–30.54] → 21.58 [17.54–29.26] | 0 [0–0] → 0 [0–0] | 15.6 [0.0–15.6] → 15.6 [0.0–46.9] |

### Changes by session

- A enabled the segment heap, decommitted unused heap pages, and released the SQLite page cache on hide. [Process memory](perf/A-process-memory.md)
- B added a bit-identical opaque-pixel blend path and pipelined compositor tick requests. [Rendering](perf/B-render-pipeline.md)
- C bounded the card model and artwork cache, moved artwork decode off the UI thread, and made updates and search cheaper. [Data path](perf/C-data-path.md)
- D made overlays lazy, reduced notch path size, and skipped redundant timed card updates. [Slint UI tree](perf/D-slint-ui-tree.md)
- E parked the runtime when there is no phone activity or pending retention deadline, and capped hover waits at the dwell and exit deadlines. [Input and idle](perf/E-input-latency.md)
- F verified that keyboard focus loads Windows text services and measured the cost of replacing the edge poll. Both existing paths were kept. [Text services and edge detection](perf/F-tsf-edge.md)
- G cached the capture insert and moved common preview formats to a bounded, colour-managed decoder. [Capture and preview](perf/G-capture-preview.md)
- H reused that decoder for capture thumbnails, with a Shell fallback for other formats, and measured the merged phase. [Capture thumbnails and combined measurement](perf/H-thumbs-and-summary.md)

---

Last measured: **2026-12-04** (milestone: Shelf + shared-category phone sync + native `cloudwind-desktop` + clipboard-first Android app).
Host: Windows 11 x64, Rust 1.96.0 MSVC, Slint 1.19.1, Android Gradle Plugin 8.7.3 (`minSdk = 30`, `compileSdk = 35`).

---

## 1. Windows Release Binary & Package Sizes

Previous milestones are taken from [SPIKE_RESULTS.md](SPIKE_RESULTS.md) (WP-M2a, WP-V1–V4) and commit `89200c5` (WP-S1 native Win32 platform & dep trim).

| Artifact | Previous (WP-M2a / pre-S1) | Previous (post-S1 `89200c5`) | Milestone baseline (`opt-level="s"`, `lto="thin"`) | After trims (`opt-level="z"`, `lto="fat"`) | Trim delta |
| --- | ---: | ---: | ---: | ---: | ---: |
| `cloudwind.exe` (`--features shelf`) | 18,425,344 B (17.57 MiB) / 18,547,200 B | ~14.9 MB (-3.62 MB) | 14,454,272 B (13.78 MiB) | **13,130,752 B (12.52 MiB)** | -1,323,520 B (-9.2%) |
| `cloudwind-app.exe` (`--features shelf`) | 17,986,048 B (17.15 MiB) | — | 14,066,176 B (13.41 MiB) | **12,815,872 B (12.22 MiB)** | -1,250,304 B (-8.9%) |
| `cloudwind-desktop.exe` | *(new this milestone)* | — | 14,276,608 B (13.62 MiB) | **12,529,664 B (11.95 MiB)** | -1,746,944 B (-12.2%) |
| `cloudwind.exe` (`--no-default-features`) | 4,378,624 B (4.18 MiB) | — | 3,572,224 B (3.41 MiB) | **3,214,848 B (3.07 MiB)** | -357,376 B (-10.0%) |
| `cloudwind-app.exe` (`--no-default-features`) | 3,936,256 B (3.75 MiB) | — | 3,181,568 B (3.03 MiB) | **2,882,560 B (2.75 MiB)** | -299,008 B (-9.4%) |
| `dist/cloudwind-v0.1.1-windows-x86_64.zip` (`-Shelf`) | — | — | 19,979,070 B (19.05 MiB) | **18,656,326 B (17.79 MiB)** | -1,322,744 B (-6.6%) |

### Notes on Windows binary changes since WP-M2a / S1
- Replacing `tiny_http` + `rustls 0.20` with the workspace's `rustls 0.23` keep-alive server (WP-T1) cut ~806 KB from `--no-default-features` and ~470 KB from `--features shelf`, even after adding shared-category sync (WP-S2/S2b), the `/api/shelf/*` Library API (WP-D1), and the desktop launcher (WP-D2).
- `cargo bloat --release --crates` breakdown at baseline:
  - `cloudwind.exe` (13.8 MiB file, 7.6 MiB `.text`, 6.2 MiB `.rdata`/`.data`): `cloudwind_shelf_ui` (1007 KiB), `cloudwind_agent` (821 KiB), `std` (593 KiB), `i_slint_core` (588 KiB), `rustls` (488 KiB), `skrifa` (350 KiB), `cloudwind_shelf_core` (349 KiB), `i_slint_renderer_software` (322 KiB), `harfrust` (315 KiB), `swash` (229 KiB), `clap_builder` (181 KiB), `image` (153 KiB). Remaining `.rdata` is mainly Slint's ICU4X/Parley data tables, bundled SQLite (with FTS5), `webpki-roots`, and embedded `ui.html` (146 KB).
  - `cloudwind-desktop.exe` (13.6 MiB file, 7.6 MiB `.text`, 6.0 MiB `.rdata`/`.data`): `i_slint_core` (1.8 MiB — 3× larger than the Shelf because `backend-winit` enables `i-slint-core/default` + `std-widgets.slint`), `cloudwind_desktop` (1.4 MiB), `std` (908 KiB), `i_slint_renderer_software` (405 KiB), `tiny_skia` (359 KiB), `skrifa` (351 KiB), `harfrust` (316 KiB), `i_slint_backend_winit` (292 KiB), `image` (238 KiB), `swash` (231 KiB), `resvg` (192 KiB), `ureq` (117 KiB), `winit` (111 KiB).

---

## 2. Background Agent (`cloudwind.exe --features shelf`) Memory & Idle Cost

Goals from [SHELF_PLAN.md](SHELF_PLAN.md): **< 30 MB** private working set hidden; **< 90 MB** visible.
Previous baseline from [SPIKE_RESULTS.md](SPIKE_RESULTS.md) (WP-V5b native platform, 50 items): Cold Private WS **1.27 MiB**, Visible Private WS **2.80–5.97 MiB**, Hidden trimmed Private WS **0.35–0.50 MiB**; idle wakeups in [HOVER_TRIGGER.md](HOVER_TRIGGER.md): **47.4–57.3 ctx/s**, `0.00 ms` CPU over 7–9 s.

Measurements below use `GetProcessMemoryInfo` (`PrivateUsage` = Private Bytes, `WorkingSetSize` = Total WS), `Win32_PerfRawData_PerfProc_Process.WorkingSetPrivate` (Private WS, matching Task Manager), and 5 s windows of `GetProcessTimes` + `Win32_PerfRawData_PerfProc_Thread.ContextSwitchesPersec`. Scratch config on loopback ports `48115`/`48116`, clipboard and link previews off.

| Scenario | Private Bytes (MiB) | Private WS (MiB) | Total WS (MiB) | Threads | Idle CPU (5 s) | Context switches/s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 0 items, cold idle (`hot_zone=false, hover=false`, baseline) | 2.78 | 0.42 | 1.39 | 12 | 15.6 ms (0.31%) | 79.6 |
| 0 items, cold idle (`hot_zone=false, hover=false`, after trim) | 2.90 | 0.40 | 1.36 | 12 | 62.5 ms* | 86.8 |
| 0 items, cold idle (`hot_zone=true, hover=true` defaults) | 3.19 | 1.22 | 7.45 | 16 | 0.0 ms (0.00%) | 240.2 |
| 0 items, after Shelf `DesktopWindow::create` (1st / 4th trigger) | 3.48 / 3.43 | 1.70 / 1.69 | 11.63 / 11.64 | 16 / 14 | 62.5 ms* | 292.5 |
| **500 items**, cold idle (`hot_zone=true, hover=true`, shelf never opened) | 3.68 | 1.82 | 9.42 | 17 | 0.0–62.5 ms* | 242.9–291.1 |
| **500 items** (100×256px PNG thumbs, 250 text, 100 links, 50 colors), after Shelf window + model load (1st / 4th) | 7.14 / 7.07 | 4.89 / 4.88 | 15.62 / 15.64 | 17 / 15 | 0.0–93.8 ms* | 269.0–310.5 |

\* `GetProcessTimes` on Windows has 15.625 ms quantum resolution; 0–62.5 ms over 5 s represents 0–4 scheduler ticks (~0.0–1.2% of one core, mostly from `hot_zone` and poll timers).

### Caveats & Findings on Agent Memory / Wakeups
1. **Locked workstation caveat:** During this automated run the Windows desktop session was locked (`GetCursorPos` returned `ERROR_ACCESS_DENIED / 0x5` inside `place_notch_top_center(MonitorChoice::UnderCursor)`). Posting `WM_HOTKEY` created the `CloudwindShelfWindowClass` HWND, attached `NotchSurface` + `ShelfController`, and loaded the 500-item model and thumbnails (+3.07 MiB Private WS, well within the 90 MB budget), then returned before `ShowWindow` — so `finish_hide()` + `trim_memory()` did not run on close in this locked session. On an unlocked desktop, [SPIKE_RESULTS.md](SPIKE_RESULTS.md) verified post-hide trim drops Private WS to **0.35–0.50 MiB**.
2. **Idle wakeups (regression vs `HOVER_TRIGGER.md`):** With `hot_zone_enabled = true`, idle context switches rose to **~240–310/s** (vs **79.6/s** with `hot_zone_enabled = false`, and **47–57/s** in `HOVER_TRIGGER.md`). The extra ~165–220 ctx/s comes from `crates/cloudwind-platform/src/windows/hot_zone.rs` running a `32 ms` `SetTimer` (`REFRESH_MS = 32`, ~31 Hz) on the main UI thread even when idle. Secondary idle wakeups (~80/s total) come from `shelf_runtime.rs` (`recv_timeout(32 ms)` ≈ 32/s), `shelf_services.rs` (`TICK = 50 ms` ≈ 24/s), and `tray.rs` / `shelf_ui.rs` (250 ms / 200 ms timers ≈ 24/s). **Fixed 2026-12-04, see [Idle wakeups after WP-W1](#idle-wakeups-after-wp-w1).**
3. **Locked-session placement:** `place_notch_top_center` / `place_top_center` with `MonitorChoice::UnderCursor` now fall back to the primary monitor when `GetCursorPos` fails (locked session, secure desktop), instead of returning an error.

### Idle wakeups after WP-W1

Same scratch-config method (section 7, ports `48315`/`48316`, defaults `hot_zone = true`, `hover = true`,
0 items, shelf never opened), release `cloudwind.exe --features shelf`, 10 s windows of
`Win32_PerfRawData_PerfProc_Thread.ContextSwitchesPersec`. The PC was in use during every after-run
(`GetLastInputInfo` showed input in each window), so the "user active" rows are the fair comparison;
threads are identified by start order (#0 = main/UI thread, last = hover zone).

| Build | Condition | Total ctx/s | Main/UI thread | Shelf runtime | Shelf services | Hover zone | Private Bytes |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Before | user idle (1 run) | 141.1 | 92.3 | 22.7 | 16.7 | 9.5 | 3.1 MiB |
| Before | user active (8 runs) | 154–354 | 100–218 | 22–25 | 16–19 | 11–78 | 3.1–3.9 MiB |
| After | user active (3 runs, final build) | **22–43** | **7–21** | **2.0–2.5** | **0.4–0.6** | 12–20 | 3.1–3.2 MiB |
| After, hover off | user active (earlier build) | 18.2 | 15.9 | 2.1 | 0.1 | — | 3.1 MiB |
| After, hover + hot zone off | user active (earlier build) | **2.7** | ~0 | 2.2 | 0.5 | — | 2.8 MiB |

An earlier build that kept the capture hook installed while a button was held measured 18–40 ctx/s in
seven runs and 86 ctx/s in one (main thread 67/s during heavy mouse use); the final build removes the hook
while a button is held, which caps the main thread at the 32 ms poll during a press.

With no input at all, the expected steady state is ~11–12 ctx/s: hover zone ~6.6/s (unchanged, 150 ms idle
poll), hot zone ~2.4/s (500 ms fallback timer plus the occasional capture event, measured in isolation),
shelf runtime 2/s, services and tray ~0. While the user works, the main thread rises with mouse presses
(the hot zone polls at 32 ms only while a button is held) and the hover thread with mouse movement.

| Source | Before | After | How |
| --- | --- | --- | --- |
| `hot_zone.rs` strip timer | 32 ms always (~31 timer msgs/s, ~165–220 ctx/s) | 500 ms idle, 32 ms only while a mouse button is held | `EVENT_SYSTEM_CAPTURESTART` out-of-context WinEvent hook refreshes the strip the moment any window captures the mouse (drag sources and `DoDragDrop` do), so the strip still arms within a few ms of a drag starting. The hook is removed while a button is held (some apps re-capture on every move) and re-added when idle. |
| `shelf_runtime.rs` worker | `recv_timeout(32 ms)` | wakes on store events, settings changes, shutdown; 500 ms poll for phone availability | `SqliteStore::subscribe_with_wake` + `Runtime::watch_settings` feed a `wake::Wake` (condvar). |
| `shelf_services.rs` worker | `TICK = 50 ms` | wakes on store events, settings changes, the pause hotkey's messages, shutdown; 50 ms only while thumbnail jobs wait for queue room; 5 s safety net | Same `Wake`; on Windows it waits in `MsgWaitForMultipleObjectsEx` and wakes by `PostThreadMessageW`. |
| `shelf_ui.rs` settings timer | 200 ms | none | Settings watcher posts `refresh_inputs` to the UI loop; one refresh on start and one when the shelf window is created. |
| `tray.rs` shutdown timer | 250 ms | none | Settings watcher (also run on `request_shutdown`) quits the Slint loop. |

---

### Instant receive listener (2026-12-04)

Release Shelf agent on Windows 11 x64 (Core i5-14600KF), with a scratch config on loopback ports
`48615` (LAN) and `48616` (local API). Tray, hot zone, hover, clipboard capture and link previews
were off. A Java 17 client pinned the agent certificate and authenticated with the scratch library's legacy
LAN token. Each of three agent runs first fetched a cursor and closed that warm-up connection. Five samples
per state used Windows `PrivateMemorySize64` and process thread count, with the active samples taken during
one held event request on a reused TLS socket. The table reports sample medians.

| Idle event listeners | Private bytes | Threads |
| ---: | ---: | ---: |
| 0 | 2,703,360 (2.58 MiB) | 11 |
| 1 | 2,760,704 (2.63 MiB) | 12 |
| Delta | +57,344 (+56 KiB) | +1 |

The delta was identical in all three runs. The event request sleeps on the outbox condition variable. It uses
the existing connection worker with a 256 KiB stack reservation. Private bytes measure committed memory.
This is a PC loopback measurement. Phone RAM, battery use, and delivery latency need device measurements.


## 3. Native Desktop App (`cloudwind-desktop.exe`) Memory & Exit Check

Measured against the 500-item scratch agent (`http://127.0.0.1:48116`, 100 interleaved images with real 256×256 PNG thumbnails so the initial Library viewport decodes and caches real thumbnails). Pages switched via single-instance activation (`cloudwind-desktop --api ... --page <page>`).

| Stage | Baseline (`opt-level="s"`, `lto="thin"`) Priv Bytes / Priv WS / WS (MiB) | After trim (`opt-level="z"`, `lto="fat"`) Priv Bytes / Priv WS / WS (MiB) |
| --- | ---: | ---: |
| Library (initial load, 500 items + thumbs) | 14.53 / 12.71 / 41.85 | **14.70 / 12.75 / 41.62** |
| Send page | 14.28 / 12.43 / 41.89 | **14.45 / 12.50 / 41.61** |
| Devices page | 14.33 / 12.49 / 42.36 | **14.50 / 12.52 / 41.94** |
| Settings page | 14.96 / 13.11 / 43.58 | **14.92 / 13.11 / 42.97** |
| Back to Library | 15.28 / 13.41 / 43.91 | **15.25 / 13.50 / 43.38** |
| Idle on Library (5 s) | 0.00 ms CPU (0.0000%), 12.8 ctx/s | **0.00 ms CPU (0.0000%), 16.8 ctx/s** |
| After `WM_CLOSE` | **Exited cleanly (`exit_code = 0`), 0 processes remaining** | **Exited cleanly (`exit_code = 0`), 0 processes remaining** |

*(When the initial Library viewport contains only text/link/color cards with no visible image thumbnails, Private Bytes / Private WS / WS is ~10.91 / 9.14 / 38.24 MiB; decoded card thumbnails add ~3.6 MiB and are bounded by `THUMB_CACHE = 160` and grid virtualization.)*

---

## 4. Android APK Size & Breakdown

Built with `./gradlew :app:assembleDebug :app:assembleRelease` (`minSdk = 30`, `compileSdk = 35`, AGP 8.7.3). Release builds cleanly without signing secrets as `app-release-unsigned.apk`.

### Why `app-debug.apk` was ~28.5 MB (and baseline `app-release-unsigned.apk` was ~23.1 MB)
- **97.5% of both APKs was uncompressed, unminified `.dex`** (`minSdk = 30` sets `useLegacyPackaging = false`, storing `.dex` uncompressed so ART can `mmap` it directly).
- Baseline `release` had `isMinifyEnabled = false` and no resource shrinking, dumping **17,274 classes** across `classes.dex` + `classes2.dex` (**22.39 MB**): `androidx.compose.*` (~8,100 classes), `com.google.android.*` / ML Kit / Firebase from `play-services-code-scanner` (~2,536 classes), `androidx.work` (384), `kotlinx.coroutines` (~565), `kotlinx.serialization` (~281), while `dev.cloudwind.*` was only 1,008 classes (~5.8%).
- **Native libraries were NOT the cause:** all 4 ABIs combined (`libandroidx.graphics.path.so` for `arm64-v8a`, `armeabi-v7a`, `x86`, `x86_64`) total only **37.4 KB** (0.16% of the APK).
- `resources.arsc` was **550 KB** due to ~80 unused non-English locale tables pulled in by AndroidX / Play Services (Cloudwind's own strings are English-only).

### APK Size Comparison (Before → After)

| APK / Component | Debug APK | Release baseline (no R8) | After R8 + `isShrinkResources` | After + `resourceConfigurations += ["en"]` | Total Release Delta |
| --- | ---: | ---: | ---: | ---: | ---: |
| **Total APK** | **28,527,995 B (27.21 MiB)** | **23,107,032 B (22.04 MiB)** | 3,552,065 B (3.39 MiB) | **3,307,589 B (3.15 MiB)** | **-19,799,443 B (-85.7%)** |
| `.dex` (uncompressed) | 27,816,644 B (6 dex) | 22,391,840 B (2 dex) | 3,133,136 B (1 dex) | **3,133,136 B (1 dex)** | -19,258,704 B (-86.0%) |
| `resources.arsc` | 553,244 B | 549,740 B | 267,840 B | **23,364 B** | -526,376 B (-95.8%) |
| `res/` | 40,699 B | 40,699 B | 36,453 B | **36,453 B** | -4,246 B (-10.4%) |
| `lib/` (all 4 ABIs) | 37,392 B | 37,392 B | 37,392 B | **37,392 B** | 0 B |
| `kotlin/` metadata | 10,468 B | 10,468 B | 10,468 B | **10,468 B** | 0 B |
| `assets/` + manifest + other | 69,548 B | 68,893 B | 66,776 B | **66,776 B** | -2,117 B |

*(We intentionally did **not** add an ABI filter because all 4 ABIs combined are only 37.4 KB; dropping `x86`/`x86_64` would save ~20 KB while breaking Android emulators.)*

---

## 5. Low-Risk Trims Applied

| # | Trim | Files changed | Measured impact | Risk / notes |
| --- | --- | --- | --- | --- |
| 1 | **Android R8 minification & resource shrinking** (`isMinifyEnabled = true`, `isShrinkResources = true`, `proguard-android-optimize.txt` + minimal keep rules for `ListenableWorker` constructors & `dev.cloudwind.core` `@Serializable` companions) | `android/app/build.gradle.kts`, `android/app/proguard-rules.pro` | Release APK **23.11 MB → 3.55 MB (-19.55 MB / -84.6%)**; DEX **22.39 MB → 3.13 MB** (single `classes.dex`) | Very low: standard Android release config; verified `mapping.txt` retains entrypoints, workers, and serializers. |
| 2 | **Android English-only resource filter** (`resourceConfigurations += listOf("en")`) | `android/app/build.gradle.kts` | Release APK **3.55 MB → 3.31 MB (-244.5 KB)**; `resources.arsc` **267.8 KB → 23.4 KB** | Very low: app has no non-English string resources yet (remove/expand when localizing). |
| 3 | **Rust release `lto = "fat"`** (from `"thin"`) | `Cargo.toml` | `cloudwind.exe` -661.5 KiB, `cloudwind-app.exe` -650.5 KiB, `cloudwind-desktop.exe` -679.0 KiB, zip -376.4 KiB | Zero behavior risk; adds ~1–1.5 min to clean release builds. |
| 4 | **Rust release `opt-level = "z"`** (keeping crypto crates `cloudwind-core`, `chacha20poly1305`, `sha2` at `opt-level = 3` and `i-slint-renderer-software` at `opt-level = "s"`) | `Cargo.toml` | Additional cut: `cloudwind.exe` -631.0 KiB (total **-1.26 MiB / -9.2%**), `cloudwind-app.exe` -570.5 KiB (total **-1.19 MiB / -8.9%**), `cloudwind-desktop.exe` -1.00 MiB (total **-1.67 MiB / -12.2%**), zip **-1.26 MiB (-6.6%)** | Low risk: preserves `-O3` crypto hot loops and `-Os` software renderer; desktop WS also dipped ~0.5 MiB. |

*(Not applied: `panic = "abort"` in `[profile.release]` — skipped because `crates/cloudwind-shelf-core/src/thumbs.rs` uses `catch_unwind` to isolate malformed-image decoder panics from crashing the agent.)*

---

## 6. Recommendations (Bigger Opportunities for Future Milestones)

**Priority order for every trade-off: runtime memory first, then speed, then binary/download size.** Disk size
is cheap; RAM and responsiveness are what users feel. A change that only shrinks the binary is not worth a
speed risk or much testing.

Decision 2026-12-04: the `opt-level = "z"` trim (row 4 above) was **reverted** to `opt-level = "s"`. It saved
~1.3 MiB of disk but risks slower UI/runtime code for no meaningful memory gain. Fat LTO (row 3) and the
Android R8/resource shrinking (rows 1–2, which also cut loaded classes and so RAM) are kept.

Worth doing (memory or CPU wins):

1. ~~**Cut idle agent wakeups from ~240–310 ctx/s to < 30 ctx/s.**~~ Done (WP-W1): ~11–12 ctx/s expected with no
   input, 18–43 ctx/s measured while the PC was in use; see [Idle wakeups after WP-W1](#idle-wakeups-after-wp-w1).
   What is left is the hover zone's own adaptive polling (6.6/s idle), kept as is for its feel.
2. ~~**Fallback to primary monitor in `place_notch_top_center(MonitorChoice::UnderCursor)` when `GetCursorPos` returns `ERROR_ACCESS_DENIED`.**~~
   Done (WP-W1).

Deferred decision (later):

3. **Port `cloudwind-desktop` to the native Win32 Slint platform the Shelf uses and drop `std-widgets.slint`.**
   `backend-winit` pulls in `winit`, `softbuffer`, `resvg`/`usvg`/`tiny-skia`, `fontdb`, `muda`, `arboard`, `webbrowser`, and `i-slint-core/default` (~2.5–3.5 MB of code). Mainly a size win; do it only if it also lowers the desktop window's RAM.

Rejected (wrong direction for memory):

- **Merging the desktop UI into `cloudwind.exe` (`--desktop`) or turning `cloudwind-desktop.exe` into a stub of it.** The separate exe exists so the always-running agent never maps the desktop UI's code and the window's memory is fully returned when it closes. Shipping Slint twice costs disk only.
- **Rewriting `cloudwind-app.exe` as a tiny launcher stub** just to shrink the zip. Disk-only win; not worth a new component now.

Note: the Android `debug` APK (28.5 MB) is expected for unminified Compose debug builds; release is **3.31 MB**.

---

## 7. Repeatable Measurement Method

### Windows binary & zip sizes
Build `cloudwind-agent` and `cloudwind-desktop` in **separate** `cargo build` commands (matching `packaging/package-windows.ps1`). Combining `-p cloudwind-agent --features shelf -p cloudwind-desktop` in one invocation causes Cargo feature unification to leak `slint/backend-winit` into `cloudwind.exe` (+1.28 MB) and `ureq/tls` + `sqlite` into `cloudwind-desktop.exe` (+1.08 MB).

```powershell
cargo build --release -p cloudwind-agent --features shelf
cargo build --release -p cloudwind-desktop
Get-Item target\release\cloudwind.exe, target\release\cloudwind-app.exe, target\release\cloudwind-desktop.exe | Select-Object Name, Length

# Packaged zip (requires cargo-about)
.\packaging\package-windows.ps1 -Shelf
Get-Item dist\slipstream-v*-windows-x86_64.zip | Select-Object Name, Length

# No-shelf comparison
cargo build --release -p cloudwind-agent --no-default-features
Get-Item target\release\cloudwind.exe, target\release\cloudwind-app.exe | Select-Object Name, Length
```

### Windows memory & idle wakeups (disposable config on ports 48115 / 48116)
1. Initialize a scratch config in `$env:TEMP`:
   ```powershell
   $temp = Join-Path $env:TEMP ("cloudwind-mem-" + [guid]::NewGuid())
   .\target\release\cloudwind.exe --config "$temp\config.json" init
   ```
2. Set `files_dir`, `receive_dir`, and `shelf` (`hotkey: "Ctrl+Alt+Shift+M"`, `clipboard_capture: false`, `link_previews: false`, `auto_reveal: false`) in `$temp\config.json`.
3. Start the agent with `--bind 127.0.0.1 --port 48115 --ui-port 48116` (or any free pair; WP-W1 used
   `48315`/`48316`) and sample. For wakeups, diff `ContextSwitchesPersec` per thread (order threads by
   `StartTime` to tell the main thread from the hover thread) and record whether `GetLastInputInfo` saw input
   during the window: mouse use raises the hover and hot-zone threads.
   - Private Bytes & Total WS via Win32 `GetProcessMemoryInfo` (`PROCESS_MEMORY_COUNTERS_EX.PrivateUsage` and `WorkingSetSize`).
   - Private WS via `Win32_PerfRawData_PerfProc_Process.WorkingSetPrivate`.
   - Idle CPU & context switches/s over 5 s via `GetProcessTimes` and `Win32_PerfRawData_PerfProc_Thread.ContextSwitchesPersec`.
4. Seed 500 items into `$temp\state\shelf.db` (4 categories + 100 images with 256×256 PNG files/thumbs interleaved every 5th item + 250 text + 100 links + 50 colors), restart the agent, mark 3 categories shared via `POST /api/shelf/categories/<id>/shared`, and re-sample idle + shelf open/close cycles.
5. Launch `target\release\cloudwind-desktop.exe --api http://127.0.0.1:48116 --page library`, wait 3–4 s, sample, switch pages via `--page send`, `devices`, `settings`, `library` (2.5 s settle each), send `WM_CLOSE`, and verify `ExitCode == 0` with zero remaining `cloudwind-desktop` processes.
6. Stop the disposable agent and delete `$temp`.

### Android APK sizes & breakdown
```powershell
Set-Location android
.\gradlew.bat :app:assembleDebug :app:assembleRelease --no-daemon
Get-Item app\build\outputs\apk\debug\app-debug.apk, app\build\outputs\apk\release\app-release-unsigned.apk | Select-Object Name, Length
```
Inspect zip entries (`dex`, `resources.arsc`, `res/`, `lib/<abi>/`, `kotlin/`, `assets/`, `META-INF/`) with Python `zipfile`.
