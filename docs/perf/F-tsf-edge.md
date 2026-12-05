# Session F — Text services and edge detection

## Baseline

Windows 11, MSVC release, production code at `63ace0f` plus the measurement probe changes.
Three fresh processes each at 0 and 500 items, two warm hover opens, preview skipped.
The harness uses the same daemon as the tray executable through the CLI so both
listeners bind to loopback. It sends the hover reveal directly on a private desktop
and checks that the native window receives all five posted UTF-16 search characters.
The private desktop cannot test physical input, foreground transfer, or compositor scan-out.

```powershell
cargo build --release -p cloudwind-agent --features shelf --bin cloudwind --example shelf_perf
$port = Get-Random -Minimum 49000 -Maximum 49970
.\target\release\examples\shelf_perf.exe --exe .\target\release\cloudwind.exe --loopback-cli --hover-open --items 0,500 --runs 3 --cycles 2 --skip preview --label eager --out target/f-eager --port-base $port
```

Memory in MiB, CPU in ms since the previous sample. Values are median [min–max].

| Items | State | Private bytes | Private WS | Total WS | Peak WS | Peak commit | Threads | CPU |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | Never opened | 3.16 [3.15–3.16] | 1.21 [1.20–1.22] | 7.74 [7.74–7.78] | 13.48 [13.46–13.50] | 3.48 [3.48–3.48] | 16 [16–16] | 0 [0–0] |
| 0 | First hover open | 7.37 [7.37–7.41] | 4.99 [4.99–5.02] | 30.86 [30.86–30.89] | 30.97 [30.96–31.02] | 7.51 [7.50–7.56] | 25 [24–26] | 94 [47–125] |
| 0 | Closed after two cycles | 6.36 [6.34–6.39] | 0.91 [0.91–0.91] | 3.02 [3.02–3.03] | 31.35 [31.34–31.39] | 7.51 [7.50–7.56] | 25 [24–26] | 78 [31–250] |
| 500 | Never opened | 3.69 [3.69–3.70] | 1.88 [1.85–1.89] | 9.19 [9.19–9.24] | 14.27 [14.27–14.30] | 4.31 [4.29–4.31] | 16 [16–16] | 0 [0–0] |
| 500 | First hover open | 9.09 [9.04–9.10] | 6.66 [6.65–6.68] | 33.54 [33.52–33.55] | 33.54 [33.52–33.55] | 9.09 [9.04–9.10] | 26 [26–27] | 109 [47–156] |
| 500 | Closed after two cycles | 7.05 [7.02–7.05] | 1.10 [1.06–1.18] | 3.23 [3.19–3.35] | 35.25 [35.24–35.28] | 10.36 [10.34–10.39] | 25 [25–26] | 156 [94–172] |

| Items | Reveal to first frame | Cold frame p50 | Cold frame p95 | Warm frame p99 | First posted character to frame |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | 4.87 [4.40–7.12] | 0.64 [0.52–0.64] | 1.69 [1.66–1.78] | 2.50 [2.21–2.65] | 10.87 [10.85–10.99] |
| 500 | 6.82 [6.45–11.60] | 0.76 [0.69–1.17] | 2.52 [1.38–3.27] | 5.11 [1.24–5.19] | 11.81 [11.47–12.37] |

Timing is in milliseconds. Percentiles within one run use the frame samples. The
range across three process runs is shown in brackets.
