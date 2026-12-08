# Session F — Text services and edge detection

Round 2, 2026-12-06. Started by GPT, finished by Claude after GPT's usage limit.

**Result: no production change.** Both parts end with measured evidence that the current code is
already the right trade-off:

1. **TSF on first open can't be avoided while hover-open takes keyboard focus.** Windows loads
   `TextInputFramework.dll` and its threads into the UI thread as soon as the shelf is activated,
   even if no IME context is ever attached and even with focus set to NULL. Deferring our IME
   positioning calls (GPT's in-progress change) looked like a 2.9 MiB win in the harness. That
   was only because the private desktop never gave the shelf focus. With real focus the saving
   disappears within 3 s, and warm opens got slower. Reverted.
2. **The far-edge poll costs about 19 ms median and 30–43 ms p95 on real pointer movements, not
   80/150 ms.** A moving pointer is sampled in the 120 px approach band, where the watcher already
   polls every 16 ms. The 80/150 ms figures apply only when the pointer appears at the edge without
   crossing the band (touch, pen tap, `SetCursorPos`). A velocity-predictive poll would trim about
   5 ms off the median, at more wakes. That doesn't pay for itself next to the 220 ms dwell.

Kept: harness improvements (below) and `tools/perf/edge-trajectory.rs`.

## Method

Windows 11, MSVC release builds of `cloudwind.exe` (`--features shelf`), A's harness
(`shelf_perf`). Builds were run back to back on an idle machine, with three fresh processes per
item count, 20 warm cycles and preview skipped:

```powershell
shelf_perf.exe --exe <build>\cloudwind.exe --init-exe <build>\cloudwind.exe --loopback-cli `
  --hover-open [--activate] --items 0,500 --runs 3 --cycles 20 --skip preview --label <b> --out <dir>
```

Harness additions in this session (documented in `HARNESS.md`):

- `--loopback-cli` and `--hover-open` (GPT): open via `Reveal::Hover`, then check that every
  posted search character arrived (`QUERY_UNIT`).
- **`--activate`**: after each open, `SetActiveWindow` + `SetFocus` on the shelf, on its own UI
  thread. The private desktop refuses `SetForegroundWindow` (verified: the foreground bit is
  always 0), so **without this the shelf never has keyboard focus in the harness**. With it,
  WM_ACTIVATE, WM_SETFOCUS and WM_IME_SETCONTEXT run as they do after a successful hover-open on
  the input desktop.
- Probe `STATUS` bits for foreground, focus, `msctf.dll` loaded and `TextInputFramework.dll`
  loaded, recorded as `<state>_foreground/_focus/_msctf/_tif` after idle, cold open, search and the
  cycles.

## Part 1: Text Services Framework on first open

### What loads it

`msctf.dll` is already loaded before the first open (`idle_closed_msctf = 1`). It loads with the
first window on the UI thread, and it is cheap. The expensive part is `TextInputFramework.dll` (TIF)
plus the input-switch/CoreUI stack and its 8–10 threads, which A measured. The question is what
triggers TIF.

| Build (hover-open, 0 items) | Shelf focused | TIF after open | Private bytes after 3 s open | Threads |
| --- | :-: | :-: | ---: | ---: |
| Eager positioning (current code), no focus | no | yes | 7.46 [7.45–7.47] | 26 |
| Deferred positioning (GPT's change), no focus | no | **no** | 4.65 | 16 |
| Eager positioning, `--activate` | yes | yes | 8.25 [7.41–8.25] | 26 |
| Deferred positioning, `--activate` | yes | **yes** | 7.34 [7.31–7.37] | 26 |
| No IME context ever attached (experiment), `--activate` | yes | **yes** | 7.35 [7.28–7.35] | 26 |

MiB, median [min–max] over 3 runs (the experiment used 2 runs and 3 cycles).

- Without focus, the only TIF trigger is our `ImmSetCompositionWindow`/`ImmSetCandidateWindow`.
  That is why GPT saw 7.37 → 4.68 MiB.
- With focus, TIF loads in every build, including one that never calls `ImmAssociateContextEx`
  with a context at all. It loads asynchronously: the deferred build reads 4.92 MiB at the
  `open_cold` sample (taken right after the open settles) and 7.34 MiB 3 s later.
- A standalone probe on a private desktop (a plain window, nothing shown on the owner's desktop)
  confirmed it. TIF loads on `SetActiveWindow` + `SetFocus(hwnd)` with no input context. It also
  loads on `SetActiveWindow` + `SetFocus(NULL)`, the "active but no focus" state, where keys arrive
  as WM_SYSKEYDOWN. So activation alone is enough. No IMM-level trick can avoid it while hover-open
  activates the shelf, which the owner requires.

### Deferred positioning with real focus (`--activate`, eager → deferred)

| Items | State | Private bytes | Private WS | Peak commit |
| ---: | --- | ---: | ---: | ---: |
| 0 | open, 3 s | 8.25 [7.41–8.25] → 7.34 [7.31–7.37] | 5.76 → 5.00 | 8.38 → 7.46 |
| 0 | closed after 20 cycles | 7.25 [6.46–7.26] → 6.41 [6.36–6.43] | 0.92 → 0.97 | 8.38 → 7.51 |
| 500 | open, 3 s | 8.86 [8.83–9.04] → 8.81 [8.79–8.86] | 6.49 → 6.45 | 9.05 → 8.96 |
| 500 | searched | 10.27 [10.12–10.27] → 10.16 [10.04–10.25] | 7.85 → 7.83 | 10.37 → 10.29 |
| 500 | closed after 20 cycles | 7.11 [7.04–7.32] → 7.10 [7.04–7.13] | 1.15 → 1.10 | 10.37 → 10.32 |

| Items | Timing (ms) | Eager | Deferred |
| ---: | --- | ---: | ---: |
| 0 | warm open first frame p50 / p95 | 1.58 / 1.71 | 2.67 / 5.19 |
| 500 | warm open first frame p50 / p95 | 2.37 [2.35–2.42] / 2.52 | **4.67 [3.79–5.55]** / 7.23 |
| 500 | cold open first frame | 5.13 | 5.14 |
| 500 | first posted search key → frame | 7.01 | 7.68 |

The 0-item closed state differs by 0.84 MiB, but one eager run sits at 6.46, inside the deferred
range. At 500 items there is no difference. Warm opens at 500 items got about 2 ms slower, and the
ranges don't overlap. So the change doesn't measurably help memory and does cost speed: **reverted**
(commit `ac098b0`). It also carried a small IME risk: positioning only at
`WM_IME_STARTCOMPOSITION` / `IMN_OPENCANDIDATE`.

### Releasing TSF on hide

Not possible from our side. TIF is activated by Windows for the focused thread, not by an
`ITfThreadMgr::Activate` call of ours, so there is no matching `Deactivate`. `CoUninitialize`
only balances our own initialisations, and the UI thread also hosts OLE drag and drop.
`ImmDisableTextFrameService` / `ImmDisableIME` turn IME input off for the thread, which would
break Japanese/Chinese input. The threads stay (26 after close in every focused build).

### Typing, IME and keys

Production input code is unchanged from `63ace0f`, so there is no new risk to IME or keys. In
every hover-open run, all five posted search characters arrived, including the first one after
the open (`QUERY_UNIT` check). The first posted key reached a frame in 7–12 ms.

**Update 2026-12-08:** the owner took this option. Hover-open no longer activates the shelf; a
press inside, the search box, the hotkey or Ctrl+F does, and `/` then focuses search. See
`docs/HOVER_TRIGGER.md` → *Keyboard focus*. Not re-measured (owner's call).

### Option for the owner (implemented 2026-12-08, see above)

The only way to avoid TIF for mouse-only users is to not activate the shelf on hover-open, and to
activate it on the first key instead. That can't work: until the shelf is the foreground window,
keys go to the other app. Saving about 2.4 MiB private and 8–10 threads would mean giving up
"hover-open takes keyboard focus", so it is a product decision, not an optimisation.

## Part 2: far-from-edge hover poll

Watcher policy (unchanged from Session E): 150 ms while the pointer is still far from the edge,
80 ms for 2 s after it moves, and 16 ms inside the 120 logical-px approach band or while dwelling.
Session E measured 7.44 watcher context switches/s with the pointer still and no measurable CPU.

### What the 80/150 ms numbers measure

GPT's deadline probe (`tools/perf/hover-timing.rs --deadline`) gave a median of 80.7 ms and a
p95 of 150.4 ms from "stationary far" to sampled entry. That assumes the pointer appears in the
3 px activation strip without crossing the approach band. A mouse or touchpad never does that.

### Trajectory replay

`tools/perf/edge-trajectory.rs` replays minimum-jerk pointer movements in real time against
copies of the polling policy. It uses real `Condvar::wait_timeout` waits (so the host's timer
granularity is included) and no cursor APIs. The setup:

- Screen 1920×1080; activation strip 300×3 px at the top centre.
- Starts are random with y ≥ 300, and the watcher has been idle in its 150 ms state, with the
  motion starting at a random phase.
- Edge targets overshoot the edge, and movement time scales with distance. Speed classes:
  fast ≈ 0.12 + 0.22·d/1000 s (≈ 0.3 s for 800 px), normal ×1.6, slow ×2.6.
- "Elsewhere" moves never enter the approach band.
- 40 trajectories per row, the same trajectories for every policy.

```powershell
rustc --edition 2021 -O tools/perf/edge-trajectory.rs -o target/edge-trajectory.exe
.\target\edge-trajectory.exe 40
```

Delay is true strip entry → sampled entry, in ms (the 220 ms dwell starts at sampled entry). Wakes
are counted during the motion.

| Movement | Policy | Delay p50 | p95 | max | Wakes during motion /s |
| --- | --- | ---: | ---: | ---: | ---: |
| to edge, fast | **current** | 18.7 | 42.8 | 49.6 | 14.4 |
| to edge, fast | predict | 15.3 | 27.8 | 29.6 | 17.6 |
| to edge, fast | wake | 12.3 | 24.8 | 26.5 | 21.1 |
| to edge, normal | **current** | 19.9 | 29.9 | 31.8 | 14.4 |
| to edge, normal | predict | 13.6 | 29.1 | 29.7 | 17.4 |
| to edge, normal | wake | 11.8 | 28.8 | 29.8 | 18.6 |
| to edge, slow | **current** | 18.5 | 29.0 | 30.0 | 14.7 |
| to edge, slow | predict | 13.0 | 27.4 | 28.1 | 16.6 |
| to edge, slow | wake | 14.6 | 28.2 | 29.3 | 18.0 |
| elsewhere, fast / normal / slow | **current** | – | – | – | 10.0 / 10.0 / 10.2 |
| elsewhere, fast / normal / slow | predict | – | – | – | 10.1 / 10.1 / 10.4 |
| elsewhere, fast / normal / slow | wake | – | – | – | 11.6 / 11.3 / 11.1 |

- `predict` ends the far wait early when the last sampled speed toward the edge would reach the
  approach band sooner. The wait never drops below 16 ms and never exceeds the current interval.
- `wake` is `predict` plus an immediate wake at the first movement after stillness. That is the
  best case for arming raw input only while the pointer is still.

Reading:

- **Current:** about 19 ms median and 30 ms p95, up to 43 ms p95 for fast flicks. The floor is the
  16 ms active poll, whose waits take up to about 30 ms on this host's timer.
- **`predict`:** −3 to −6 ms median, and −15 ms p95 only for fast flicks. It costs +13–22% wakes
  while approaching the edge and +1–2% while moving elsewhere (moves toward the top that
  stop short).
- **`wake`:** adds +9–16% wakes elsewhere and +22–47% while approaching, for 0–3 ms
  more. It also needs a message window and raw-input registration on the watcher thread, and still
  needs the poll as a fallback for touch, pen and `SetCursorPos`, which produce no raw mouse
  packets.
- Idle wakes are the same for all three (150 ms), by construction.

**Decision: keep the current poll.** The gains are 5 ms at the median and about 15 ms p95 on fast
flicks, invisible next to the intentional 220 ms dwell, and every alternative costs wakes or code.
The only case that pays the full 80–150 ms is a pointer that jumps straight into the 3 px strip
(touch or pen tap at the edge, remote/scripted `SetCursorPos`). Other rejected options, from GPT's
notes:

- An edge strip window either passes the pointer through (layered with zero alpha, or
  `WS_EX_TRANSPARENT`: no mouse messages) or takes edge clicks from maximised apps.
- A global low-level mouse hook runs on every move system-wide.
- Accessibility location events don't cover the cursor.

Multi-monitor, fullscreen suppression and dwell are untouched.

## What the owner should test by hand

Nothing new: production code is unchanged. To see the TSF cost for yourself, open Task Manager →
Details → threads for `cloudwind-app.exe` before and after the first hover-open. Expect +8–10
threads and about +2.5–3 MiB private. Opening via the tray menu ("Open shelf") doesn't add them.

## Remaining opportunities

- Product decision: hover-open without keyboard focus would save about 2.4 MiB private and 8–10
  threads for mouse-only users (see above).
- The harness can't send real keystrokes (SendInput only reaches the input desktop). IME
  composition and the cost of a first real key still need hand testing or an interactive test
  machine.
