# Session C — Shelf data path

## Measurement

Windows release builds, a 1.5× headless Slint software window, and disposable SQLite fixtures under %TEMP%. The fixtures mix images, text, code, links, swatches, collections, and four shared source icons. The benchmark counts Rust allocations and samples process memory and CPU with Win32 APIs. It uses the same fixtures and operation order at 500 and 5,000 items.

```powershell
cargo run --release -p cloudwind-shelf-ui --example data_path_perf -- all 5
cargo run --release -p cloudwind-shelf-ui --example data_path_perf -- idle 3
cargo test --workspace --features cloudwind-agent/shelf --no-fail-fast
cargo run -p cloudwind-shelf-ui --example screenshots
```

For the 9cef7dd baseline, copy the benchmark and its dev-only manifest entries from d7c0b9e to a scratch checkout and replace each benchmark event dispatch with the original controller's refresh call. The data benchmark builds and renders the shelf offscreen with deterministic image decoding. It excludes native window presentation and desktop input. Open, search, and preview use five samples. Scroll, keyboard, and Ctrl-click use 20 steps each. With the harness percentile calculation, p95 is the observed maximum for samples of five or 20. Working-set snapshots are sequential. The private working set can exceed the earlier total sample immediately after a trim because collecting the statistics faults pages in.

## Data path results

The comparison is 9cef7dd → final Session C with D/E integrated. Frame-backed results also include the integrated Slint tree and renderer changes. Windows thread and peak snapshots include runtime and image-provider activity in the benchmark process. Open CPU is sampled in roughly 15.6 ms ticks.

| Memory and CPU | 500 items | 5,000 items |
|---|---:|---:|
| Open private bytes | 10.33 → 9.11 MiB | 22.23 → 12.84 MiB |
| Open private working set | 7.32 → 4.90 MiB | 14.12 → 5.60 MiB |
| Open total working set | 10.67 → 8.33 MiB | 17.67 → 9.00 MiB |
| Process peak working set at open | 22.18 → 20.02 MiB | 23.86 → 20.02 MiB |
| Open live Rust heap | 3.82 → 3.24 MiB | 10.73 → 3.48 MiB |
| Open thread count | 3 → 4 | 3 → 4 |
| Open CPU median | 15.625 ms → below one tick | 78.125 → 15.625 ms |
| Initially closed and trimmed private bytes | 9.00 → 7.75 MiB | 14.98 → 13.18 MiB |
| Private bytes after 20 cycles | 9.71 → 9.87 MiB | 16.37 → 13.30 MiB |
| Private working set after 20 cycles | 0.36 → 0.32 MiB | 0.32 → 0.30 MiB |
| Total working set after 20 cycles | 0.15 → 0.16 MiB | 0.15 → 0.16 MiB |
| Peak working set after 20 cycles | 22.18 → 20.02 MiB | 32.90 → 20.02 MiB |
| Threads after 20 cycles | 3 → 4 | 1 → 4 |

| Operation (median / p95, ms) | 500 items | 5,000 items |
|---|---:|---:|
| Resume and render | 21.55 / 26.45 → 4.32 / 4.48 | 82.15 / 98.19 → 4.95 / 5.16 |
| Scroll step, cold artwork | 6.54 / 8.95 → 1.60 / 2.34 | 5.01 / 7.34 → 1.54 / 2.28 |
| Scroll step, warm artwork | 5.04 / 12.12 → 1.11 / 1.81 | 4.53 / 4.85 → 1.11 / 1.59 |
| Keyboard step | 5.33 / 8.91 → 0.59 / 0.68 | 5.54 / 7.62 → 0.59 / 0.64 |
| Ctrl-click | 7.44 / 12.91 → 1.22 / 2.50 | 6.98 / 20.28 → 1.23 / 1.85 |
| New capture, model and render | 15.53 / 16.27 → 1.72 / 1.93 | 205.33 / 332.21 → 2.12 / 2.26 |
| Thumbnail update, offscreen | 15.24 / 19.31 → 0.16 / 0.62 | 140.52 / 144.21 → 0.40 / 1.17 |
| Thumbnail update, visible | 16.17 / 18.59 → 0.38 / 1.02 | 167.83 / 228.94 → 0.38 / 1.03 |
| Search a | 19.37 / 20.06 → 0.56 / 1.01 | 145.90 / 274.26 → 1.18 / 2.68 |
| Search al | 18.42 / 23.08 → 1.15 / 1.38 | 124.29 / 138.18 → 8.77 / 9.06 |
| Search alg | 10.10 / 14.06 → 2.59 / 3.04 | 26.24 / 31.10 → 2.94 / 3.85 |
| Search algorithm | 12.51 / 14.45 → 2.65 / 2.76 | 26.72 / 29.08 → 4.22 / 4.29 |
| Clear search | 17.71 / 31.47 → 1.87 / 1.97 | 99.44 / 99.61 → 1.81 / 2.20 |
| Switch tabs | 14.55 / 18.14 → 1.88 / 3.55 | 42.57 / 45.71 → 2.00 / 3.76 |
| Switch type filters | 18.47 / 21.81 → 2.17 / 3.20 | 45.50 / 47.81 → 2.32 / 3.59 |
| 200 captures while closed (one batch) | 248.5 → 208.6 | 227.7 → 364.2 |
| 20 open/close cycles (one batch) | 433.3 → 61.1 | 1,826.1 → 67.6 |

Open latency ranges were 20.70–26.45 → 4.12–4.48 ms at 500 items and 77.21–98.19 → 4.92–5.16 ms at 5,000. At 5,000, the median open went from 51,276 allocations and 12,496 KiB of churn to 5,637 and 1,381 KiB. Replaying the 5,000-item closed capture batch on the earlier corrected checkpoint and the integrated branch gave 541.4 and 323.2 ms, respectively. The closed capture results have wide spread and warrant an isolated write benchmark. The extra 4,500 items raised the whole live Rust heap by 6.91 MiB before and 0.24 MiB after. This is about 1.57 KiB versus 56 bytes per added library item, including overhead outside the card rows. Background activity varied across builds, so process thread counts are snapshots. The separate idle dispatch test below measures the change directly.

### Preview (1.5×)

| Scenario | 9cef7dd → final |
|---|---:|
| 4K PNG open, median / p95 | 25.42 / 27.24 → 15.29 / 20.51 ms |
| 4K PNG open, retained raster | 1.52 → 1.52 MiB |
| 4K PNG open, private bytes above closed | +5.06 → +5.06 MiB |
| 1080p poster open, median / p95 | 48.75 / 53.64 → 29.31 / 40.21 ms |
| Zoom flow, retained raster at 1× → sharpened → closed | 1.52 → 14.06 → 0 MiB in both builds |
| Zoom flow, private bytes after close | +0.00 → +0.39 MiB |
| PNG, long-text, SVG and poster standalone close, live Rust-heap delta | +0.0 KiB in all four scenarios in both builds |

The direct 4K decode benchmark used the same dimensions and 6.61 MiB allocation high-water mark in both builds. The elapsed preview differences include machine and renderer effects. SQLite-backed long text and inline SVG still use the original projected text, which can truncate the markup. The benchmark therefore observed no SVG raster in that fixture.

## Open idle and update dispatch

Same release harness on the polling controller and the event-driven controller. An in-memory store and fake devices publish from a worker thread. The headless event loop waits for a timer or callback and records when the bound count or device alias updates. Three idle samples of 10 seconds, followed by 20 updates with varied delay. These times measure dispatch through the UI model. The SQLite update and software-render measurements are in the data table.

| Measurement | 120 ms poll | Event-driven |
|---|---:|---:|
| UI-loop wakes per 10 s | 79, 79, 79 | 0, 0, 0 |
| Capture to model, median / p95 (range) | 74.830 / 127.335 ms (16.150–127.335) | 0.283 / 0.376 ms (0.092–0.376) |
| Device change to model, median / p95 (range) | 74.770 / 127.269 ms (16.108–127.269) | 0.220 / 0.295 ms (0.002–0.295) |

Store and device publishers wake the Slint event loop after enqueueing. A shared wake flag coalesces bursts and rejects callbacks from a previous open session. The open controller checks visible timestamps once per minute. The transfer progress timer still runs while a send is active. Hide detaches the subscriptions and frees the card and pill models.

## Implementation and verification

- The old UI already virtualized Slint components. This session bounds the Rust and SQLite card window too. Viewport, focus, and Ctrl+1–9 share the list's absolute indices. Cross-window selection and drag payloads use the store's display ordering. A lookup for an offscreen item leaves the current viewport's cards available to async artwork updates.
- Store updates patch a card directly when SQLite confirms the card's position and membership. Structural updates reload the bounded page, preserving unchanged Slint rows and using the store's ordering, filters, and Grain visibility. This covers same-second recopies, deletion and Undo, star/unstar, moving between collections, and search membership changes after link metadata arrives.
- Short search uses an indexed 128-byte prefix and byte length. Any longer unmatched row is checked against the complete stored body. The regression fixture covers suffix-only hits, a match spanning the prefix boundary, an embedded NUL, and a combined Code filter. Longer FTS queries use the existing query semantics.
- Artwork and source icons decode on the live shelf worker. The bounded card artwork LRU retains up to 4 MiB and uses the previous raster sizes. The worker drops queued offscreen jobs and the controller checks the current key before installing a result. Hide drops the cache, pending results, and queued jobs. A decode already inside a codec can finish after hide. An uncached card can briefly show its existing fallback while artwork loads.
- The checkpoint's smaller card artwork accounted for 30b and all 30c differences. The preview decode changed the native Windows sampling on the 50, 51, 56, 58, and 58b frames and on the link favicon in 59b. Both sizing changes were reverted. Preview decoding and the existing 4× zoom path remain on the live preview worker. The zoom raster stays available until the preview closes. The checkpoint's full-text reload would also have changed existing SQLite preview content and increased live memory, so the prior card projection is preserved.
- Reproduction before integrating D/E matched the committed shelf references after restoring the timed drag-fade image. With D/E integrated, the large drag screenshot also exposed a toast inherited from the previous shot. The screenshot example now starts that toast explicitly. The final run reproduced all committed frames byte-for-byte except the known timing-dependent 15h2 drag-fade frame, which was restored.

## Remaining work

The 5,000-item closed capture batch took longer in the measured after runs. The indexes add write work. Isolate the cost of each index and measure the native capture-to-present path before changing index coverage. The largest remaining preview allocations are the canvas and the sharpened raster. A future decoder would need to preserve the Windows thumbnail provider's pixels to reduce that memory without changing visuals.

For a native Windows smoke test, open a large shelf and scroll quickly through uncached artwork. Use Ctrl+1–9 after scrolling, Shift-select across the row, and drag the selection both out of the shelf and to Quick Send. Zoom a preview to 4×, close the shelf, and reopen to check that the pills and artwork return. Verify device presence with a connected phone.
