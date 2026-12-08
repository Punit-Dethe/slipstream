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

## Reproduce

```powershell
$env:CARGO_TARGET_DIR="D:\slip-mem-pass\t-head"
cargo build --release -p cloudwind-agent --features shelf --bins
cargo build --release -p cloudwind-agent --features shelf --example shelf_perf
$t="D:\slip-mem-pass\t-head\release"
# scroll peak (XL + mixed), 3 passes
& "$t\examples\shelf_perf.exe" --exe "$t\cloudwind.exe" --init-exe "$t\cloudwind.exe" --loopback-cli `
  --items 61 --mix mixed --shelf-size extra_large --scroll 3 --runs 2 --hover-open --activate --out D:\slip-mem-pass\out\xl
# hidden idle, 300 s
& "$t\examples\shelf_perf.exe" --exe "$t\cloudwind.exe" --init-exe "$t\cloudwind.exe" --loopback-cli `
  --items 61 --runs 1 --cycles 20 --idle-watch 300 --hover-open --activate --out D:\slip-mem-pass\out\w300
```

`--features shelf,exp-alloc-trace` now also installs the tracking allocator in `cloudwind.exe`,
so allocation traces work in `--loopback-cli` mode while the installed app is running.
