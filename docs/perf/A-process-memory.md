# A: process-level memory (shelf agent)

Session A of the 1.1 optimisation phase ([PLAN.md](PLAN.md)). Method and tooling:
[HARNESS.md](HARNESS.md). Raw results: [results/](results/).

## Baseline (commit `16777f2` plus the harness hooks)

Release `cloudwind-app.exe --features shelf`, Windows 11, i5-14600KF, 3 runs per item count, 20
warm cycles. Median [min–max] in MiB. Full tables, timings and CSVs:
[results/baseline/summary.md](results/baseline/summary.md).

| State | Items | Private bytes | Private WS | Total WS | Peak WS | Threads |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| idle, never opened | 0 | 3.27 [3.27–3.32] | 1.24 | 7.72 | 13.11 | 17 |
| idle, never opened | 500 | 4.32 [4.19–4.55] | 2.27 | 9.57 | 14.23 | 17 |
| idle, never opened | 5,000 | 5.74 [5.64–5.84] | 3.61 | 10.84 | 15.47 | 17 |
| first open | 500 | 8.41 [8.12–8.46] | 6.38 | 19.64 | 19.64 | 17 |
| first open | 5,000 | 15.14 [14.95–15.28] | 11.56 | 24.86 | 26.53 | 17 |
| after search focus + typing | 500 | 12.52 [12.26–12.52] | 9.67 | 36.73 | 37.06 | 26 |
| preview open | 500 | 17.48 [16.67–17.79] | 14.88 | 51.11 | 51.11 | 28 |
| closed after 20 cycles | 0 | 7.33 [7.09–7.39] | 0.78 | 2.78 | 31.99 | 26 |
| closed after 20 cycles | 500 | 12.85 [12.67–12.90] | 0.87 | 2.86 | 51.25 | 28 |
| closed after 20 cycles | 5,000 | 15.14 [14.12–16.06] | 0.90 | 2.91 | 56.52 | 28 |

| Timing (ms) | 0 items | 500 items | 5,000 items |
| --- | ---: | ---: | ---: |
| cold open → first frame | 4.8 | 10.3 | 53.5 |
| warm open → first frame (p50) | 1.7 | 5.4 | 26.7 |
| open animation settled (warm p50) | 285 | 285 | 306 |
| hide → window hidden (warm p50) | 219 | 223 | 224 |
| frame time during warm cycles p50 / p99 | 0.67 / 2.03 | 0.72 / 2.42 | 0.68 / 2.43 |
| scroll frame p50 / p95 | – | 1.25 / 1.92 | 1.26 / 1.94 |
| search key → frame (p50) | 9.7 | 8.4 | 34.2 |
| idle frames while open (3 s) / closed (5 s) | 0 / 0 | 0 / 0 | 0 / 0 |

### What the baseline already says

- **Committed memory after close is 2–2.5× the never-opened state** (500 items: 4.3 → 12.9 MiB)
  while the trimmed working set is under 1 MiB. A heap walk (`--memdump`) of the closed state
  shows the process heap with 8.8 MiB committed: **4.9 MiB live allocations** (1.7 MiB at startup)
  and **3.2 MiB of free blocks the NT heap keeps committed**, plus 0.9 MiB of thread stacks and
  1.2 MiB of written image pages.
- **Focusing the search field loads Windows text services into the UI thread** (MSCTF,
  TextInputFramework, CoreUIComponents, InputSwitch, D3D11 + WARP, `windows.storage`, …): +9 to
  +11 threads, +200 handles, +37 GDI objects, about +3 MiB private and +16 MiB total working set,
  and they stay for the life of the process. A hover open does this on the first open, because it
  focuses search.
- **The first preview loads the shell imaging stack** (`windowscodecs`, `thumbcache`, `urlmon`,
  `PROPSYS`, …) and leaves private bytes about 5 MiB higher until the shelf hides.
- Idle is clean: no frames while open-idle or closed, ~0 CPU.
