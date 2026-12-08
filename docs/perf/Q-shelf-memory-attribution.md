# Q: Shelf memory attribution (open, scrolling, hidden) at `d398f52`

Session Q looks at the owner's report on the running release (`d398f52`): Task Manager "Memory"
(private working set) at about 1.0–1.2 MiB while the shelf is hidden, and over 10 MiB while
scrolling about 61 items. Method: [HARNESS.md](HARNESS.md), [J-scroll-memory.md](J-scroll-memory.md),
[K-closed-state.md](K-closed-state.md), [L-idle-creep.md](L-idle-creep.md).

Host: Windows 11 Pro x64, i5-14600KF, the owner's monitors and DPI (the harness's private desktop
uses the same displays). Release builds `cargo build --release -p cloudwind-agent --features shelf`,
target dirs on `D:\slip-mem-pass\`, scratch `%TEMP%` profiles, `--loopback-cli` (the installed
app holds the single-instance lock), random 49xxx loopback ports, never the owner's profile,
clipboard, desktop or running app. Metrics: **private WS** (Task Manager "Memory"), **private
bytes** (commit), **total WS**.

## 1. No regression from the feature wave

The harness drives 415a787 (before the card-layout / Paste Stack / protected-items wave) and
`d398f52` the same way. Alternated runs, `--hover-open --activate`:

| Scenario | 415a787 | d398f52 |
| --- | ---: | ---: |
| 61 items, Medium, default mix: scroll peak private WS (4 runs) | 7.35 / 7.35 / 7.45 / 7.35 | 7.57 / 7.51 / 7.44 / 7.25 |
| 61 items, Medium: closed 1 s after hide, private WS | 0.88–0.91 | 0.88–0.90 |
| 500 items, Medium: scroll peak private WS (2 runs) | 8.57 / 8.55 | 8.61 / 8.76 |
| **61 items, Extra large, mixed content: scroll peak private WS (2 runs)** | **10.89 / 10.93** | **10.78 / 10.77** |
| 61 items, XL mixed: open (0.5 s), private WS | 8.72 / 8.74 | 8.89 / 8.85 |
| 61 items, Medium: hidden, 80 s watch, mean private WS after the 65 s settle | 0.78–1.45 | 0.79–0.94 |

The >10 MiB scroll peak reproduces with the Extra large size tier and mixed content (files,
images, links, text, colours), and it is the same on both builds. The harness probe, scroll and
frame-trace code are identical between the two commits, so the same `shelf_perf.exe` drives both.

## 2. Hidden shelf: late thread-pool churn re-faults ~1 MiB after the settle trim (fixed)

A 300 s watch after hiding (`--idle-watch 300`) shows the shape behind the owner's 1.0–1.4 MiB:

```
d398f52, 61 items:  sec:privateWS/threads
0:1.70/23 20:1.87/21 27:1.96/20 | 58:0.76/20 (65 s settle trim) 66:0.85 79:0.97
81:1.44/19 92:1.73/14 (7 thread-pool workers exit) | 255:2.08/16 (new workers start)
```

Memdump attribution (`md-watch300`, settled vs after the churn): heap 520 → 1,276 KiB, DLL image
private pages 164 → 716 KiB, stacks 44 → 80 KiB. The exiting/starting threads all start in
`ntdll.dll` (`TppWorkerThread`): each start or exit runs `DLL_THREAD_ATTACH`/`DETACH` in every
loaded DLL (≈80 after TSF) and touches per-thread heap state, faulting ~1.3 MiB back into an
otherwise idle process. L's 65 s settle assumed the workers exit within 30–60 s; on this machine
they exit at 95–105 s after the hide, and a new batch starts ~4.5 min later.

**Fix** (`os_memory.rs`, `lib.rs`): a PE TLS callback (`.CRT$XLY`) sets an atomic flag on every
thread start/exit in the process (no lock: it runs under the loader lock). The existing 60 s
maintenance tick takes the flag and runs the usual closed-state release
(`release_closed_memory`: shelf closed and no background work, else a no-op). No new timer,
thread or wakeup; Linux/macOS return `false` (no working-set trim there).

| 61 items, Medium, 300 s hidden watch | d398f52 run 1 / 2 | fix run 1 / 2 |
| --- | ---: | ---: |
| Mean private WS from 120 s to 300 s | 1.82 / 1.78 MiB | **1.00 / 1.08 MiB** |
| Max private WS from 120 s | 2.08 / 2.12 | 1.61 / 1.59 |
| Private WS at 300 s | 2.08 / 2.12 | 1.19 / 1.47 |
| Cold open first frame (ms) | 6.68 / 9.05 | 7.05 / 8.58 |
| Warm open first frame p50 / p95 (ms) | 3.25 / 6.48, 2.91 / 4.25 | 2.72 / 6.90, 2.92 / 5.00 |
| Scroll frame p95 (ms) | 3.34 / 2.49 | 2.42 / 2.11 |

Timings are the same within run-to-run noise: every hide already trims, so warm opens already
start from a trimmed working set. What is left between a churn and the next tick (up to 60 s) is
the remaining spread; waking the maintenance thread from the callback would close it but needs a
lock under the loader lock, so it is not done.

## 3. Open shelf: what the 10.7 MiB is made of

Scenario: 61 items, Extra large, `--mix mixed`, `--hover-open --activate` (keyboard focus on, so
TSF is loaded, as on the owner's PC), 96 DPI 1920×1080. States from `scroll.csv`: **just opened**
(0.5 s), **open idle** (3 s), **mid-scroll** (median of the pass samples), **peak**, **after
settle** (30 s after the scroll stops, still open), **hidden** (1 s after hide). Private WS, MiB,
build `3df40de` (= `d398f52` + the hidden-idle fix), 2 runs:

| State | Just opened | Open idle | Mid-scroll | Peak | After settle | Hidden |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `3df40de` | 8.77 / 8.91 | 8.68 / 8.84 | 9.88 / 10.23 | 10.70 / 10.69 | 9.49 / 9.49 | 1.10 / 0.93 |
| **this branch (Shell helper)** | **7.56 / 7.69** | **7.43 / 7.58** | **8.90 / 8.66** | **9.49 / 9.38** | **8.45 / 8.35** | 0.93 / 0.92 |

### Ranked attribution (peak 10.0–10.7 MiB, `3df40de`)

Methods: **A** = ablation (build or option with the consumer removed, A/B private WS);
**D** = `--memdump` (heap walk + `QueryWorkingSetEx` per region kind and per module);
**T** = `exp-alloc-trace` (live Rust allocations by call site); **C** = the new card counters
probe (cards, raster count/bytes). The memdump at the peak read 10,008 KiB; open idle 9,044 KiB.

| # | Consumer | Open idle | Peak | % of peak | Method / confidence | Reclaimable? | Action, saving, smoothness risk |
| ---: | --- | ---: | ---: | ---: | --- | --- | --- |
| 1 | **Shell thumbnail stack** (`IShellItemImageFactory` for File items: Windows.Storage, thumbcache, WindowsCodecs, PROPSYS, urlmon, iertutil, … 15 DLLs, their heap and 2 threads, kept for the life of the process) | ~1.9 MiB | ~1.8 MiB | 17 % | A (no-shell build: open 8.76 → 6.87, peak 10.70 → 8.87) + D (81 → 66 modules) / high | **yes** | **Done: out-of-process helper. −1.25 open, −1.26 peak, −1.1 after settle**, closed commit 10.7 → 7.4. No render-path change: scroll p95 unchanged |
| 2 | TSF / keyboard focus (MSCTF, text services, input-method heap) | ~2.2 MiB | ~1.7 MiB (576 image + ~1,100 heap) | 16 % | A (hover-open without focus: open 6.86, peak 8.88) + D / high | no (owner decision, hover-focus) | none: kept on purpose |
| 3 | Layered-window DIB (the shelf surface, MEM_PRIVATE, fully resident) | 1,536 KiB | 1,536 KiB | 15 % | D (one 1,536 KiB region; 1,000 at Medium) / exact | no while open (released on hide) | none: it is the frame buffer. A preview raises it to 4,952 KiB |
| 4 | Native heap not attributed to Rust (Slint/skia-free renderer, DirectWrite, COM, ucrt) | ~1.0 MiB | ~1.3 MiB | 13 % | D minus T / medium | no | none found |
| 5 | Heap gap: committed but free/overhead after scroll (allocator retention) | ~0.5 MiB | ~1.2 MiB | 12 % | D / high | partly | Tried `HeapCompact`/decommit at scroll rest: **0 gain** (rejected, after-30 s 9.35–9.55 vs 9.29–9.64) |
| 6 | Card artwork rasters (RGB8, 256×160, 120 KiB each; visible + 2 overscan + 2 margin) | 606 KiB (7) | 966 KiB (10) | 9 % | C + T / exact | small | Rasters already windowed. Direct-to-RGB decode −0.2 MiB images-only, 0 on mixed (rejected); smaller window would cost smoothness (rejected) |
| 7 | Text shaping + layout caches (parley/harfrust, Slint `TextLayoutCache`) | ~0.3 MiB | 444 KiB | 4 % | T / high | no API | Per item, freed when the card is destroyed; shaper data has no release API |
| 8 | Slint item tree + properties + small model strings | ~0.35 MiB | ~420 KiB | 4 % | T / medium | no | none: scales with the materialised slice (11 at open, 13 mid-scroll) |
| 9 | Unknown private VirtualAlloc regions | ~0.5 MiB | ~536 KiB | 5 % | D / low | unknown | none |
| 10 | Thread stacks (25 threads) | ~370 KiB | 396 KiB | 4 % | D / high | no | none |
| 11 | Glyph cache (clru) | ~120 KiB | 162 KiB | 2 % | T / high | — | below threshold |
| 12 | SQLite row window, setup, fontique | ~180 KiB | ~180 KiB | 2 % | T / medium | — | below threshold |
| — | Perf probe (harness only, not in the shipped app) | 144 KiB | 144 KiB | — | T / exact | — | — |

Rows 2–12 are measured at `3df40de` with the Shell stack loaded; the DLL image row in the raw
dump (1,964 KiB) splits into TSF (576), the Shell stack (~550) and everything else.

### Per card type (XL, 61 items of one kind, `3df40de`)

Empty shelf open idle: 5.76 MiB private WS, 2.11 MiB heap busy. "Per card" = (open idle − empty) / 61.

| Mix | Δ per card (KiB) | Scroll peak (MiB) | Notes |
| --- | ---: | ---: | --- |
| colours | 33 | 6.51 | |
| short text | 34 | 6.55 | |
| link, no preview | 35 | 6.54 | |
| secret (concealed) | 36 | 6.60 | |
| rich text (HTML) | 39 | 6.67 | |
| link + favicon | 43 | 6.73 | |
| text (long) | 46 | 7.34 | after scroll +0.85 MiB retained (shaping) |
| code | 101 | 9.17 | after scroll +1.3 MiB retained (shaping, monospace runs) |
| video (poster) | 172 | 9.00 | rasters 13 → 17, 1,560 → 2,040 KiB |
| image | 173 | 9.10 | same rasters |
| link + preview image | 189 | 9.21 | same rasters |
| file (PDF) | 235 | 8.91 → **7.86** with the helper | Shell stack, row 1 |
| audio (.mp3 file) | 243 | 9.03 | Shell stack, row 1 |
| mixed | 274 | 10.74 → **9.49** with the helper | |

The text-only kinds cost about the same per card. Images, video and link previews pay for
rasters (windowed). Files and audio were paying for the Shell stack, now out of process.

### Preview panel

Opening the preview adds ~5.1 MiB: the DIB grows 1,536 → 4,952 KiB, plus a 1,000 KiB RGBA preview
image and ~0.7 MiB heap. It is released when the preview closes. The preview still extracts File
thumbnails in-process (`shelf-ui/src/preview.rs`), so a user action never waits on a helper spawn;
opening a file preview therefore still loads the Shell stack into the agent.

### The Shell thumbnail helper (`shell_thumbs.rs`)

Background thumbnailing for File items (the `shelf-thumbnails` worker, after the in-process
image decoders decline) now goes to `cloudwind.exe --shell-thumbnail-helper` (the same exe,
`CREATE_NO_WINDOW`), over stdin/stdout pipes: request `max, len, UTF-16 path`, reply
`ok, w, h, RGBA` (sides capped at 4,096). The helper exits after 3 s without requests, so the
Shell DLLs, their heap and threads live in a short-lived process instead of the agent. An IO
error retries once with a fresh helper. If the helper can't be used, the in-process path is the
fallback. Linux and macOS are unchanged.

- Verified: 6/6 PDF items got stored thumbnails in the scratch profile. The agent module count
  is 66 with files on the shelf (81 before), the same as a colours-only shelf, and no helper
  remains after the runs.
- Cost: the first request in a burst pays the spawn + COM init (~370 ms measured from a
  driver, vs ~250–300 ms first-call DLL load in-process). Later requests in the burst take a few ms.
  It runs on the background worker, never on the UI thread.
- Visible: while file thumbnails are being made, Task Manager shows a second `cloudwind.exe` for
  ~3 s.
- Tests: the full workspace suite passes except one timing-flaky agent lib test per run, a
  different one each time (`shelf_sync::…promoted_quick_send…returns_204`, which races the
  background thumbnailer; `lan::outbox_tests::instant_receive_events…`;
  `web_shelf::…long_polls`). Each passes alone, and `shelf_sync` fails the same way on
  `3df40de` (2 of 4 runs). Tests use the in-process path: only the shipped binaries enable the
  helper.

| XL, 61 items, 2 runs | `3df40de` | helper | Δ |
| --- | ---: | ---: | ---: |
| mixed: open | 8.77 / 8.91 | 7.56 / 7.69 | −1.2 |
| mixed: scroll peak | 10.70 / 10.69 | 9.49 / 9.38 | −1.26 |
| mixed: after settle (30 s) | 9.49 / 9.49 | 8.45 / 8.35 | −1.1 |
| mixed: hidden, private bytes (commit) | 10.74 / 10.73 | 7.38 / 7.38 | −3.4 |
| files: open | 8.43 / 8.41 | 7.20 / 7.16 | −1.2 |
| files: scroll peak | 9.00 / 9.00 | 7.86 / 7.86 | −1.14 |
| mixed: scroll frame p95 (ms) | 3.27 / 2.59 | 2.94 / 2.93 | noise |

Final verification after the idle-timer fix, run alternately on the same machine:

| Run | `3df40de` | helper |
| --- | ---: | ---: |
| 61 XL mixed, open / open idle (2 runs) | 8.78 / 8.93, 8.68 / 8.83 | 7.38 / 7.46, 7.39 / 7.46 |
| 61 XL mixed, mid-scroll / peak | 10.20 / 9.96, 11.10 / 10.78 | 9.11 / 8.62, 9.72 / 9.46 |
| 61 XL mixed, after settle 30 s / hidden | 9.57 / 9.67, 0.91 / 0.93 | 8.47 / 8.29, 0.92 / 0.93 |
| 61 XL mixed, scroll frame p95 (ms) | 2.81 / 2.48 | 2.45 / 2.51 |
| 2,000-item stress library, XL: open / mid / peak / settle 30 s | 7.95 / 11.75 / 13.86 / 9.16 | 7.97 / 11.69 / 13.64 / 9.05 |
| 2,000 items: scroll frame p95 / p99 (ms, 1 run) | 3.13 / 3.87 | 3.75 / 4.32 |
| Cycles (61 XL mixed, 4 runs): cold open first frame (ms) | 27.2, 6.3, 6.3, 7.5 | 7.3, 6.6, 6.0, 10.5 |
| Cycles: warm open first frame p50 (ms) | 3.5, 4.3, 2.7, 4.4 | 4.0, 4.4, 4.8, 4.5 |
| Cycles: cold open settled (ms) | 299, 286, 285, 294 | 586, 285, 585, 290 |
| Cycles: search key-to-frame p50 (ms) | 6.1, 2.3, 6.8, 8.0 | 9.9, 7.4, 5.7, 11.8 |
| Cycles: private bytes when hidden | 10.85 | 7.33 |
| Cycles: preview open, private WS | 14.21 | 11.97 |

The stress library holds no File items (images, text, code, links), so the helper never runs
there; its numbers are the same within noise. "Cold open settled" is when the last frame after a
cold open ends: in two of four helper runs the first file thumbnails land ~300 ms later (the
helper start) and repaint their cards. Nothing waits on them; the first frame is unchanged.
Search key-to-frame is noisy run to run (2–12 ms on both builds).

### Rejected (measured, under the bar or worse for smoothness)

- Heap decommit when the scroll rests: 0 MiB.
- Direct-to-RGB thumbnail decode (skip the RGBA intermediate): −0.2 MiB on image-only, 0 on mixed.
- Downscaling card rasters: no gain at XL / 96 DPI (rasters already at display size).
- Tighter materialisation / artwork window: saves ~120 KiB per card but shows placeholders during
  fast scrolls.

### What is left

After the helper, the open shelf at XL is ~7.5 MiB: TSF ~2 MiB (kept), DIB 1.5 MiB (frame
buffer), ~2.3 MiB native heap + retention, ~1–1.4 MiB of visible-card content (rasters, text,
Slint tree), stacks and small caches. No other row is reclaimable above 200 KiB without
touching smoothness or the focus decision.

## Reproduce

```powershell
$env:CARGO_TARGET_DIR="D:\slip-mem-pass\t-head"
cargo build --release -p cloudwind-agent --features shelf --bins
cargo build --release -p cloudwind-agent --features shelf --example shelf_perf
$t="D:\slip-mem-pass\t-head\release"
# scroll peak (XL + mixed), 3 passes
& "$t\examples\shelf_perf.exe" --exe "$t\cloudwind.exe" --init-exe "$t\cloudwind.exe" --loopback-cli `
  --items 61 --mix mixed --shelf-size extra_large --scroll 3 --runs 2 --hover-open --activate --out D:\slip-mem-pass\out\xl
# one card type (colors, text-short, text, rich, code, links-plain, links-favicon, links-preview,
# images, video, audio, files, secret), with a heap/module dump per state
& "$t\examples\shelf_perf.exe" --exe "$t\cloudwind.exe" --init-exe "$t\cloudwind.exe" --loopback-cli `
  --items 61 --mix files --shelf-size extra_large --scroll 1 --runs 1 --hover-open --activate --memdump --out D:\slip-mem-pass\out\files
# 2,000-item library (copied per run, never written in place)
& "$t\examples\shelf_perf.exe" --exe "$t\cloudwind.exe" --loopback-cli --stress-profile D:\SlipstreamBench\library-2000 `
  --ready-thumbs --scroll 1 --runs 1 --shelf-size extra_large --hover-open --activate --out D:\slip-mem-pass\out\s2000
# hidden idle, 300 s
& "$t\examples\shelf_perf.exe" --exe "$t\cloudwind.exe" --init-exe "$t\cloudwind.exe" --loopback-cli `
  --items 61 --runs 1 --cycles 20 --idle-watch 300 --hover-open --activate --out D:\slip-mem-pass\out\w300
```

`--features shelf,exp-alloc-trace` now also installs the tracking allocator in `cloudwind.exe`,
so allocation traces work in `--loopback-cli` mode while the installed app is running.
