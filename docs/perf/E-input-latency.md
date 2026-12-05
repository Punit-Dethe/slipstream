# Session E — Shelf input latency and closed-agent idle cost

## Results

- Cap the final hover poll wait at the configured dwell or exit-grace deadline. Across two 32-sample Windows timing runs per build, p95 fell by **6.9–15.6 ms** for hover-open and **12.1–12.8 ms** for auto-close. These are synthetic pointer transitions near the shelf. Dwell is 220 ms and auto-close grace is 400 ms.
- Let the Shelf runtime sleep until a store event, settings change, authenticated LAN activity or a retention deadline when the phone registry is empty. The runtime went from **1.99 to 0.00 context switches/s** across three closed-agent samples. The agent median went from **17.83 to 13.68 context switches/s**. Main-thread variation accounts for part of the process-wide difference.
- Add opt-in QPC timestamps for hotkey dispatch, sampled hover entry and exit, drag arming, key and text dispatch, search refresh, clipboard notification and storage, hide start, and successful layered-window submissions. With tracing disabled, the instrumentation checks a cached flag and takes no timestamps, does no file I/O and allocates no per-event state.

## Method

Windows 11 x64, local MSVC release builds. Baseline was `9cef7dd`. The CLI binary runs the same Shelf daemon with an explicit loopback bind. Each run initialized a fresh empty profile under `%TEMP%`, used two random ports in 49xxx and launched on a new private Win32 desktop without switching to it. Clipboard capture, link previews and arrival reveal were off. Hover and the OLE hot zone were on. The probe terminates only the process it starts.

```powershell
cargo build --release -p cloudwind-agent --features shelf --bin cloudwind
powershell -NoProfile -File tools/perf/shelf-input-idle.ps1
powershell -NoProfile -File tools/perf/shelf-input-idle.ps1 -InputTrace
rustc --edition 2021 -O tools/perf/hover-timing.rs -o target/hover-timing.exe
.\target\hover-timing.exe
.\target\hover-timing.exe --deadline
```

The idle probe diffs raw WMI thread counters and reports per-thread context switches and CPU. It samples OS process CPU counters and memory. The two WMI snapshots were roughly 12 s apart with a 10 s nominal sleep. The timing probe sweeps 32 uniformly spaced transition phases across the preceding poll interval and uses Windows Rust `Condvar::wait_timeout` and QPC-backed `Instant`. It models poll scheduling in isolation. The reported input-to-submit timings come from the actual agent's HWND, with posted per-window messages and a successful `UpdateLayeredWindowIndirect` submission as the endpoint. They exclude compositor scan-out and hardware input dispatch.

Set `CLOUDWIND_SHELF_INPUT_TRACE` to a writable CSV path for a single agent process. The columns are absolute QPC ticks, event and a numeric detail such as the HWND. Divide tick differences by `QueryPerformanceFrequency`. For the first frame after an event, filter successful submissions to the responding HWND. Sampled hover events begin when the polling thread detects the transition. A compositor submission can precede visually detectable pixels during the reveal. Trace overhead is present in the instrumented samples.

## Closed-agent measurements

Median (minimum–maximum), three different processes per build. Memory is in MiB.

| Metric | Baseline | Session E |
|---|---:|---:|
| Context switches/s, whole agent | 17.83 (17.43–18.21) | 13.68 (12.42–15.55) |
| Context switches/s, Shelf runtime | 1.99 (1.91–2.05) | 0.00 (0.00–0.00) |
| Context switches/s, hover watcher | 7.44 (7.22–7.96) | 7.44 (7.37–7.65) |
| Context switches/s, main thread | 7.80 (7.71–8.46) | 5.52 (4.64–7.52) |
| Context switches/s, Shelf services | 0.26 (0.25–0.42) | 0.51 (0.41–0.59) |
| CPU time across the sample | 0 ms | 0 ms |
| Private bytes | 3.824 (3.824–3.848) | 3.906 (3.836–3.910) |
| Private working set | 1.680 (1.672–1.680) | 1.656 (1.563–1.660) |
| Total working set | 9.359 (9.309–9.363) | 9.316 (9.063–9.344) |
| Peak working set | 13.738 (13.738–13.770) | 13.734 (13.723–13.750) |
| Peak commit | 3.824 (3.824–3.848) | 3.906 (3.836–3.922) |
| Threads | 17 | 17 |

All other sampled threads recorded zero context switches and all threads recorded zero CPU in these sample windows, at the counters' resolution. The observed 0.082 MiB median commit increase warrants more samples to distinguish it from run-to-run variation. The idle change keeps the 500 ms availability check for known phones and calculates the next retention deadline directly. The pinned HTTPS integration test covers a first phone contacting a parked Shelf runtime and an online phone subsequently aging out.

## Hover timing

Times in milliseconds. Each cell gives median / p95 / p99. Two sets of 32 samples per mode.

| Transition | Baseline, run 1 | Deadline, run 1 | Baseline, run 2 | Deadline, run 2 |
|---|---:|---:|---:|---:|
| Enter from stationary far poll | 79.47 / 147.52 / 155.82 | 80.17 / 150.00 / 152.87 | 81.60 / 150.96 / 152.25 | 79.91 / 147.95 / 152.04 |
| Enter from near-edge poll | 17.88 / 29.34 / 30.30 | 20.21 / 30.56 / 30.61 | 11.19 / 30.28 / 30.81 | 17.76 / 30.30 / 30.66 |
| Near-edge entry to open, including dwell | 256.04 / 278.63 / 278.70 | 251.94 / 263.05 / 264.26 | 249.01 / 269.14 / 278.43 | 245.72 / 262.24 / 266.00 |
| Leave to close, including grace | 431.91 / 448.33 / 451.56 | 428.26 / 435.51 / 439.33 | 426.84 / 448.43 / 449.62 | 425.17 / 436.34 / 440.43 |

A 16 ms timeout could take nearly two nominal scheduler ticks on this host. The deadline change shortens the final wait and keeps the click and fullscreen checks on the triggering sample. Open polling wakes were 315 → 321 and 345 → 341 across the two 32-sample runs. Close wakes were 552 → 525 and 578 → 571. The far and near-edge entry timers remain the dominant source of detection latency.

Replacing the probe's 16 ms active period with 15 ms brought near-edge entry p95 down to 15.31 ms and hover-open p95 to 241.45 ms. It also raised polling wakes to 483 across 32 opens and 853 across 32 closes. I kept the 16 ms period to avoid the extra wakes when the pointer waits near the edge or the hover-open shelf is visible.

## Posted keyboard input

Three fresh processes with the instrumented release agent, an empty library and a posted Ctrl+F to focus search. Durations are in milliseconds. With three samples, the nearest-rank p95 and p99 are both the maximum. The cold-open and Esc upper bounds include a run taken during concurrent build activity.

| Interval | Median | Min | p95 / p99 |
|---|---:|---:|---:|
| Posted cold hotkey to first submitted frame | 9.01 | 6.47 | 75.55 |
| Text dispatch through search callback | 1.02 | 0.44 | 2.12 |
| Posted search character to next submitted frame | 12.96 | 12.03 | 15.80 |
| Posted Right arrow to native dispatch | 0.10 | 0.07 | 0.90 |
| Posted Esc to hide start | 0.60 | 0.33 | 5.35 |

In the initial three traces, cold hotkey to first submission ranged 4.66–13.47 ms and Esc to hide start ranged 0.23–0.47 ms. Search focus was explicitly established for the table above. The search callback still queries SQLite and rebuilds its card results synchronously. The table covers the empty-library path.

## Remaining opportunities

- First entry can still wait for the 150 ms stationary poll. A global low-level hook adds callback deliveries for mouse motion anywhere on the desktop. Raw input adds messages even when motion stays far from the shelf. A near-edge-only hook needs a separate way to detect arrival near the edge, and a strip receiving mouse messages changes edge hit testing. Windows documents accessibility location-change notifications for caret and window objects, which gives no cursor-motion guarantee. Polling preserves current click-through and suppression behavior. [Windows event constants](https://learn.microsoft.com/en-us/windows/win32/winauto/event-constants)
- The drag strip is refreshed at capture-start callback delivery and has a 500 ms fallback. Drag arming and steady-state mouse motion elsewhere still need real interactive measurements. The isolated run never starts a real drag or moves the system pointer.
- Clipboard acquisition and persistence run on worker threads. The open Shelf reads queued store events from a 120 ms refresh timer and reloads the model on the UI thread. The wake-to-refresh delay and the shared SQLite connection are likely opportunities in Session C's data path. The probe leaves the system clipboard alone, so capture-to-card latency was unmeasured.
- Ctrl+1–9 and Enter synchronously copy the selected payload before hide and paste-back. Measuring clipboard contention and preserving copy-before-paste ordering matter before moving that path off-thread. The empty-library arrow probe measures delivery to the handler only.

On the active desktop, check a fast move from far away into the hover zone. After open, leave and re-enter before the close grace elapses, then leave for the full grace. The Shelf should open after dwell, stay open on brief re-entry, and close after the full grace. Ordinary clicks in maximized tabs should retain their existing behavior. Check a file drag started away from the Shelf and the first phone connection after the agent has been idle.

`cargo test --workspace --features cloudwind-agent/shelf --no-fail-fast` passed.
