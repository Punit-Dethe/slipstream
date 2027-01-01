# T. Two MiB with the Shelf closed

On `d3201d6f`, a scratch run held **2.36–2.40 MiB of private working set for about 58 seconds** six minutes after startup. It fell to **0.67 MiB** at the next maintenance tick. This happened with the Shelf closed and no Google account, desktop client, phone or hub connection.

The minute tick first raised memory from **1.48 to 1.85 MiB** with 19 threads throughout. Two Windows workers then appeared and memory reached **2.36 MiB**. That second step added 308 KiB of resident private allocations, 184 KiB of private DLL and executable pages, and 24 KiB of stacks. Commit rose only 76 KiB. This matches the Windows thread-pool behavior previously measured at `d398f52` in [Q](Q-shelf-memory-attribution.md). The cleanup added in `3df40de6` checks for worker changes on the existing minute tick, so a change just after the tick can leave pages resident for almost a minute.

The first step comes from a library sync check added in `314e00d8`, present since 0.2.0. Every minute it asked SQLite whether there was any work after turning a collection's sync back on. With no work queued, that still brought database and allocator pages back into RAM. At four minutes, a same-build comparison measured **0.97 → 1.42 MiB** with the check enabled and **1.12 → 1.20 MiB** with only the check skipped. In the clean build, 408 KiB of the increase fell in private allocations, 24 KiB in DLL and executable pages, and 16 KiB in stacks. The existing thread-pool cleanup accounts for the drop that follows some of these rises.

## Change and measurements

`503cbb40` remembers an empty re-share check until the SQLite connection records a write. Pending work still checks on the same schedule, including after reopening and restoring a library. The same maintenance loop runs the check.

Used checksummed 0.2.1, 0.2.2 and 0.2.3 Windows portable builds and local release builds with `--features shelf`. The [harness](HARNESS.md) ran the CLI entry point to the same daemon on a private desktop with scratch profiles, random loopback ports and 60 mixed items. Each quiet run opened, activated, previewed, closed and submitted the same text, link and image capture burst, followed by `--idle-watch 620`. Private working set was sampled about once a second. A separate diagnostic used the working-set page map and heap walk.

| Build | Fresh runs | Private WS just before the four-minute tick | Private WS 5–25 s after it |
| --- | ---: | ---: | ---: |
| 0.2.1 | 1 | 1.05 | 1.43 |
| 0.2.2 | 1 | 1.04 | 1.47 |
| 0.2.3 | 2 | 1.01–1.04 | 1.41–1.43 |
| `d3201d6f` | 1 | 1.07 | 1.49–1.62 |
| `503cbb40` | 2 | 0.99–1.02 | 1.07–1.11 |

From seconds 120–620 of the closed-watch samples, the current build had a median of 1.47 MiB and a range of 0.09–2.40 MiB. The two patched runs had medians of 1.07 and 1.05 MiB and ranges of 0.10–1.91 and 0.27–1.84 MiB. Median private commit was 7.62 MiB before and 7.65–7.66 MiB after. The fix saves resident pages. Windows worker changes can still raise the reading between maintenance ticks.

| Trigger and sample | `d3201d6f` | `503cbb40` |
| --- | ---: | ---: |
| Shelf hide, 2 s later | 1.20 | 1.15 |
| Text, link and image capture burst, after 5 s | 0.84 | 0.94–0.97 |
| Hover and monitor queries, 5 s later | 1.64 | 1.68 |
| LAN phone heartbeat, immediately / 5 s later | 2.32 / 0.96 | 2.32 / 1.02 |
| Four fresh TLS connections, immediately / 5 s later | 2.18 / 0.90 | 2.23 / 0.91 |
| Status notch, 70 s later | 0.92 | 0.91 |
| Desktop list and settings burst, 5–12 s later | 0.86–0.88 | 0.94–0.95 |
| Desktop item detail and thumbnails, 5–12 s later | 0.08–1.33 | 0.10–1.38 |
| Desktop's last long poll finished, 15–45 s later | 0.27–1.59 | 1.21–1.91 |

The TLS client simulated a phone disconnect and reconnect on loopback. Desktop samples include the troughs immediately after a trim. Closing the last desktop poll can leave pages resident until the next release. The LAN, thumbnail, monitor-query and notch scenarios all finished without a sustained rise to 2 MiB. These are individual trigger runs, so the small differences between builds are within run-to-run variation.

The real backup scheduler ran against an in-memory fake Drive in two scratch daemons, with the periodic re-share check enabled in one and skipped in the other. One file uploaded and one failed. The first pass peaked at 7.17 / 4.91 MiB, then settled to 0.88–0.95 MiB in both runs within 5–12 s. The failed file retried 300 s later, peaked at 3.74 / 3.73 MiB and settled to 0.95–1.00 / 0.96–0.99 MiB in the same interval. Its next attempt moved out by another 300 s. Drive's HTTP/TLS client and a live hub were outside the fake runs.

## Opening speed and tests

Three alternating pairs ran with no compiler active. Two other pairs overlapped a compiler and were discarded. First-frame latency from a cold hover reveal was 8.20 [6.11–10.20] ms before and 6.81 [6.41–10.69] ms after. The per-run warm median was 3.12 [2.89–3.16] ms before and 2.98 [2.91–4.86] ms after. The ranges overlap and the paired differences went in both directions.

The Windows release build passed. `cargo test --release --locked -j 5 -p cloudwind-shelf-core --features sqlite,thumbnails,linkmeta --lib -- --test-threads=4` passed 367 tests with three ignored, including the new test that exercises an empty check, a new re-share and a pending re-share after reopening. `git diff --check` passed.

## What to capture next time

The signed-in production profile and a real suspend or adapter switch were outside these tests. If the owner's trace stays high across several maintenance ticks, collect private working set, private commit, thread count and handles about once a second through the rise and for two minutes afterwards. Note when the Shelf hid, the desktop or phone disconnected, Drive retried or the hub reconnected. Low and high memory-map snapshots can help separate heap pages from DLL data and stacks. Share numeric summaries without account or file details.
