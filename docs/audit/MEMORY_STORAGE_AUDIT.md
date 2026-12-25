# Slipstream memory and storage audit

Measured on Windows x64 with release builds of the Shelf agent. The baseline is
`cd6abe4`. Both builds ran the same measurement harness in disposable profiles.
Each cell lists **private bytes / private working set / total working set** in MiB.

## Process measurements

| State | Before | After |
| --- | ---: | ---: |
| 500 items, idle and closed | 3.08 / 1.00 / 2.44 | 3.12 / 1.02 / 2.45 |
| 5,000 items, idle and closed | 4.95 / 2.85 / 4.39 | 4.86 / 2.90 / 4.57 |
| 500 items, shelf open | 18.79 / 15.79 / 22.93 | 7.66 / 5.48 / 12.64 |
| 5,000 items, shelf open | 78.08 / 73.74 / 80.94 | 13.38 / 10.45 / 17.91 |
| 500 items, closed after 20 cycles | 13.96 / 0.25 / 0.68 | 7.61 / 0.26 / 0.68 |
| 5,000 items, closed after 20 cycles | 15.30 / 0.46 / 0.93 | 8.23 / 0.29 / 0.73 |
| 500-item profile, after 200 captures | 5.61 / 3.38 / 5.33 | 5.76 / 3.34 / 5.32 |
| 5,000-item profile, after 200 captures | 5.16 / 3.31 / 5.34 | 5.05 / 3.39 / 5.70 |
| Five-image profile, idle and closed | 2.64 / 0.44 / 1.45 | 2.60 / 0.61 / 2.01 |
| Five 4K PNG cards without thumbnails | 162.98 / 160.63 / 167.07 | 4.91 / 3.19 / 9.97 |

Private bytes and total working set came from the Windows process counters.
Private working set came from `Win32_PerfRawData_PerfProc_Process.WorkingSetPrivate`,
matched by PID. Each row is one snapshot after a 500 ms settle. The closed-cycle
snapshots include the production working-set trim, so their low resident values
can coexist with higher committed memory.

The agent used a new populated profile under `%TEMP%` for each build and item count,
with explicit scratch file and receive directories. The baseline used loopback
port pairs starting at 49821, 49823, and 49825. The after build used pairs starting
at 49831, 49833, and 49835. Tray and OS
clipboard monitoring were disabled. The shelf used the real controller and
software renderer in a headless Slint window. This exercised model load,
preview decode, one software paint per open, controller suspend and the
working-set trim. It excludes HWND, tray, and native compositor costs.

The 500- and 5,000-item profiles had a protected category and the same mix of
20% thumbnail-backed images, 50% text, 20% links, and 10% colors. Texts were
synthetic documents of about 16 KiB each. The shared 32 × 32 RGBA source icon
encoded to 4,196 bytes and was attached to every fixture row. Each capture
measurement came immediately after 200 distinct synthetic text captures through
`execute_capture` with the shelf closed. Those test rows were removed before
opening the shelf. The five-item profile used five image rows pointing to a
3840 × 2160 RGBA PNG. The harness held thumbnail generation back so every card
exercised the original-file fallback. All five cards fit in the viewport.

## Loaded model payloads

| Matching items | Text before | Text after | Icon bytes before | Icon bytes after |
| ---: | ---: | ---: | ---: | ---: |
| 500 | 4,160,945 B | 256,000 B | 2,098,000 B | 4,196 B |
| 5,000 | 41,611,945 B | 2,560,000 B | 20,980,000 B | 4,196 B |

Encoded icon bytes are summed by allocation identity. The table excludes
other row data, SQLite allocations, decoded icons, and Slint renderer memory.
The fixture represents a shelf with long clipboard text and a common source
icon. The payload savings depend on the size and mix of real captures.

## Findings and fixes, ranked by impact

1. **Original PNGs dominated shelf RAM.** The source-file fallback decoded
   and cached the full PNG through the preview fast path. A single 4K RGBA
   raster takes about 31.6 MiB. The fast path now requires a preview path and
   caps PNG data at 512 KiB and 256 pixels on either side. Originals use the
   bounded decoder, which accepts independent width and height limits. Large
   non-interlaced still PNGs are sampled row by row into a card-sized raster.
   Interlaced and animated PNGs use the allocation-limited
   image decoder and are downscaled before entering the cache. The thumbnail
   worker still emits a store change when it publishes a PNG, and the cache
   key follows the new preview path.
2. **The model retained full text and repeated icon data.** SQLite now
   projects a UTF-8-safe 1 KiB plain-text prefix for each card and shares an
   encoded icon allocation across rows with the same icon ID. SQL still
   matches searches against the full stored text. Copy, open, drag, and send
   resolve the stored item when they use its payload. The shelf still loads
   all matching card rows.
3. **Flat thumbnail files could survive orphan collection.** The bounded
   collector now recognizes flat thumbnail PNGs and worker staging files in
   the thumbs directory, with the existing one-hour grace period, reference
   checks, and storage-health guard. The collector checks a flat candidate's
   age again before unlinking it, since a worker may have replaced it.

## Storage map

| Area | Retention or behavior |
| --- | --- |
| `state/shelf.db` | SQLite WAL with passive checkpoint and bounded incremental vacuum on idle. SQLite defaults for page cache and mmap. |
| History | Unprotected clipboard rows are limited to 500 items, 15 days, and 512 MiB of payload. Categories, favorites, and kept items are protected. |
| `state/shelf/thumbs/` | 512 MiB retention budget across generated thumbnails and link images. Link images live per item and can duplicate bytes across rows. Aged orphan PNGs and thumbnail staging files are collected. |
| Owned shelf payloads under `state/shelf/` | Published into unique blob directories. Unreferenced directories are collected after a grace period. External file references stay at their original paths. |
| Source icons | SQLite deduplicates and refcounts shared icons. The shelf card model shares encoded bytes by icon ID. |
| Quick Send temporary files | Default expiry of 24 hours. |
| Desktop outbox | 200 items, 2 GiB, and 7 days per paired phone. |
| LAN receipt IDs | `quick_ids.json` retains up to 512 entries for 24 hours. |
| Android | 20 MiB thumbnail cache, 64 MiB file cache. The send queue is capped at 100 items, 2 GiB, and 7 days. |
| Corrupt database backups | Previously kept indefinitely. **Fixed separately** on `t3/prune-lan-partials-corrupt-backups`. |
| Abandoned LAN partials | Previously accumulated without a sweep. **Fixed separately** on `t3/prune-lan-partials-corrupt-backups`. |

## Open recommendations

- Measure a representative library with tens of thousands of protected rows
  before investing in a paged card model. Include search, selection, and
  scrolling latency in that measurement.
- Measure duplicate link-image bytes and churn. If the duplicates account for
  a meaningful share of the budget, consider content-addressed preview storage.
- Measure transient decode memory for large interlaced PNGs and other original
  formats. Use those results to decide where streaming downscaling matters next.

## Verification

- `cargo test --workspace --features cloudwind-agent/shelf` passed with 382
  tests and 10 ignored. Coverage includes the 4K fallback and thumbnail refresh,
  Unicode preview truncation and full-text search, shared icon allocation,
  and orphan cleanup with fresh, referenced, and unhealthy-storage cases.
- `cargo build --release -p cloudwind-agent --features shelf` passed.
