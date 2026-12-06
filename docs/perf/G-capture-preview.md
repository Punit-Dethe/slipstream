# Session G — capture writes and preview decoding

Started by GPT (capture benchmark, index/trigger ablations, cached insert, a first preview decoder
diff), finished by Claude (verification, the preview decoder, all native and preview numbers).
Windows 11 Pro, Core i5-14600KF, release builds, idle machine, runs interleaved before/after.

## Summary

| What | Before → after |
| --- | --- |
| Capture, one clipboard write at 5,000 items, median (24 runs) | 772 → 618 µs (−20%) |
| Capture, 200-write batch at 5,000 items, median (24 runs) | 198.5 → 190.3 ms (ranges overlap: noise) |
| Indexes, triggers, FTS | All kept: each one pays for itself on a read path (below) |
| Preview open, total WS (harness, 500 / 5,000 items) | 34.3 → 25.7 / 35.9 → 27.2 MiB |
| After the preview closes, private bytes for the rest of the process | −1.1 MiB, −4 threads, −138 handles |
| Peak WS of the process (whole scenario) | 34.3 → 26.6 / 35.9 → 28.1 MiB |
| Preview command → first frame showing the image | 61 → 23 ms / 58 → 23 ms |
| Binary size | +470 KiB (jpeg-decoder, moxcms code paths) |


## Capture write benchmark

Run the isolated benchmark from this worktree. Each trial opens a fresh temporary copy of a SQLite fixture through the production store, then drops one explicitly created item index or trigger using a second connection. The baseline keeps the complete schema. Each trial checkpoints its WAL before timing. All 200 clipboard captures use the normal planning, dedupe, and insertion code with a separate transaction per capture. The mix includes notes, links, colours, and code, with a long note every tenth capture. The seeded library includes categorized rows and favorites. This isolates synchronous SQLite writes from the clipboard listener, shelf, thumbnailer, link fetcher, and maintenance.

```powershell
cargo build --release -p cloudwind-shelf-core --features sqlite --example capture_write_perf
target/release/examples/capture_write_perf.exe 5000 9
target/release/examples/capture_write_perf.exe 500 9
```

Each CSV row records a trial's median and p95 individual capture, whole batch, badge counts, and the first 24 projected shelf cards for History, a type filter, the seeded collection, Favorites, a two-character query, and a trigram query. Reads release the SQLite page cache before timing and use the warm OS file cache. The optional third argument selects a comma-separated subset of ablations alongside the baseline. `scan_instead_of_fts` measures captures without FTS insertion and forces the store's full search fallback, so newly captured rows still appear in search. The single-trigger `items_fts_ai` ablation leaves those rows unindexed and measures write cost only.

### Index and trigger ablations

Windows 11 Pro, Core i5-14600KF, release, nine runs per variant. Batch time is in ms, median [min–max]. With the full schema, individual capture median / p95 was 0.742 / 1.210 ms at 500 items and 0.760 / 1.280 ms at 5,000. These are medians of each trial's percentiles.

| Removed object or variant | 500 items | 5,000 items |
| --- | ---: | ---: |
| `baseline` | 194.4 [189.1–230.9] | 215.9 [196.4–254.3] |
| `items_app_key` | 192.1 [186.5–202.6] | 203.5 [191.3–222.1] |
| `items_cat_newest` | 194.6 [185.3–203.7] | 199.0 [188.5–219.0] |
| `items_category` | 186.5 [181.5–208.5] | 189.8 [181.2–209.4] |
| `items_code` | 193.5 [182.6–249.8] | 205.5 [189.7–248.4] |
| `items_code_pending` | 192.7 [187.2–200.1] | 204.2 [186.2–290.9] |
| `items_counts_cover` | 185.4 [181.7–239.0] | 191.9 [174.2–232.9] |
| `items_dedupe` | 195.3 [189.8–203.0] | 210.6 [190.5–309.3] |
| `items_expiring` | 208.2 [186.8–300.1] | 201.1 [182.3–253.3] |
| `items_external` | 188.7 [183.7–203.2] | 208.9 [182.2–259.1] |
| `items_fav_newest` | 189.2 [183.3–214.3] | 212.0 [191.0–289.3] |
| `items_file_path` | 192.1 [186.1–210.6] | 211.1 [190.0–258.5] |
| `items_fts_ad` | 194.0 [180.5–263.0] | 215.2 [191.3–313.9] |
| `items_fts_ai` | 159.2 [149.0–174.6] | 162.2 [154.5–174.3] |
| `items_fts_au` | 195.4 [183.0–208.6] | 211.9 [194.6–233.1] |
| `items_history_bytes` | 187.9 [173.6–211.7] | 196.5 [177.3–240.0] |
| `items_history_retention` | 183.9 [180.3–246.2] | 199.1 [179.8–253.8] |
| `items_lane` | 191.9 [181.1–231.7] | 199.7 [185.7–226.9] |
| `items_lane_kind_newest` | 181.8 [180.4–192.2] | 193.7 [180.5–218.4] |
| `items_lane_newest` | 186.9 [175.9–193.3] | 193.6 [180.6–226.1] |
| `items_link_image_path` | 194.4 [189.1–283.7] | 210.7 [192.0–221.9] |
| `items_newest` | 189.2 [180.7–193.5] | 197.4 [177.3–209.1] |
| `items_preview_budget` | 195.0 [187.8–257.5] | 212.2 [186.8–253.0] |
| `items_preview_pending` | 193.9 [185.7–201.9] | 223.6 [191.2–285.7] |
| `items_rev` | 187.7 [179.7–209.8] | 203.4 [178.4–232.0] |
| `items_search_prefix` | 179.8 [171.4–188.5] | 201.8 [173.8–244.3] |
| `items_source_icon` | 193.7 [184.6–200.0] | 208.6 [186.4–290.6] |
| `items_thumb_path` | 189.8 [182.4–233.4] | 212.6 [186.6–246.6] |
| `items_thumb_sources` | 188.8 [183.8–202.5] | 207.8 [195.4–252.1] |
| `legacy_lane_and_category` | 170.9 [167.3–177.7] | 181.5 [163.5–285.2] |
| `scan_instead_of_fts` | 163.7 [151.3–212.2] | 163.0 [150.5–255.6] |
| `source_icon_delete` | 190.9 [182.6–246.3] | 206.8 [185.4–234.9] |
| `source_icon_update` | 190.6 [185.8–198.6] | 192.5 [184.2–254.8] |
| `sync_items_ad` | 192.8 [188.9–221.4] | 194.3 [184.8–231.9] |
| `sync_items_ai` | 170.3 [163.5–240.2] | 176.2 [166.3–202.4] |
| `sync_items_au` | 180.8 [170.9–186.4] | 191.4 [173.4–211.0] |

Several batch ranges overlap. Removing a trigger can also shrink the bytecode SQLite compiles for an insert, even if the trigger would skip the row. For example, a History capture has no shared collection, so the sync insert trigger's action never runs. An ablation of that trigger measures preparation and its guard as well as any writes. These deltas cannot be added together.

At 5,000 items the covering counts index cut badge counts from 4.09 to 1.17 ms. The ordered collection and favorites indexes cut their first pages from 11.80 to 0.39 ms and 2.31 to 0.37 ms. The ordered lane/type index cut the typed page from 0.59 to 0.26 ms. The ordered lane index cut the trigram query from 2.23 to 1.70 ms. The prefix index cut the two-character query from 17.83 to 14.13 ms. Switching off FTS writes and querying the full body cost 13.93 ms for the same longer query. Installed sync and cleanup triggers also preserve production invariants that the insert-only fixture cannot exercise.

### Verification (Claude)

The rerun used the same benchmark with the baseline and the ablations that decide whether to keep
an object. There were 10 runs per variant at each size, split over two interleaved rounds, comparing
`657e5d1` (uncached insert) with `50f69b5` (cached). The values are medians in µs.

| 5,000 items, after caching | Batch ms | Read it protects |
| --- | ---: | --- |
| baseline | 209.0 [165–372] | collection page 376, counts 1,186, `algorithm` search 1,869 |
| without `items_cat_newest` | 200.7 | collection page **11,904** |
| without `items_counts_cover` | 171.5 | badge counts **4,032** |
| without `items_fts_ai` (FTS write) | 137.0 | (rows unindexed; write cost only) |
| `scan_instead_of_fts` | 134.5 | `algorithm` search **12,952** |
| without `sync_items_ai` | 178.3 | sync invariant (can't be dropped) |

This confirms the previous agent's findings. Dropping the ordered collection index makes the
collection page 30× slower (0.38 → 11.9 ms). Scanning instead of FTS saves about 70 ms per 200
captures at 5,000 items (about 32 ms at 500), or 0.35 ms per capture, but makes a longer search 7×
slower (1.9 → 13.0 ms on every keystroke). The covering counts index costs about 0.2 ms per capture
and saves 2.8 ms on every badge refresh. **Decision: keep every index, trigger and FTS.** A capture
costs well under 1 ms. The shelf reads these paths on each open, tab switch and keystroke.

### Prepared insert

The production insert now reuses rusqlite's bounded statement cache (`prepare_cached`; the cache
is always built in, and the stale "no statement cache" comment in the manifest is fixed).
rusqlite clears the bound values when it returns a statement to the cache, so clipboard contents
aren't retained. Transaction boundaries, indexes and triggers are unchanged. The baseline alone
was measured at 5,000 items, with 24 runs per build in 4 interleaved rounds:

| Per capture / batch | Uncached `657e5d1` | Cached `50f69b5` |
| --- | ---: | ---: |
| Single capture median | 772 [728–803] µs | 618 [589–1,129] µs |
| Single capture p95 | 1,250 [1,189–2,263] µs | 1,214 [1,021–2,375] µs |
| 200-capture batch | 198.5 [187–257] ms | 190.3 [159–288] ms |

The median capture is 20% cheaper (also at 500 items: 724 → 586 µs). The p95 and the batch total
are within noise: WAL checkpoints and fsync dominate the tail. The memory cost is one cached
statement on the store connection.

## Preview decoding without the Shell thumbnail stack

### What changed

`preview::decode_bounded` (image and link previews, and the 4× zoom sharpen) now tries
`thumbs::decode_preview_image` first. It only falls back to `cloudwind_platform::shell_thumbnail`
for other formats (HEIC, TIFF, RAW, …), CMYK or 16-bit JPEGs, PNGs with CICP or a bare
gAMA/cHRM, unparseable ICC profiles, and files over 32 MiB. Video posters still use the Shell.

- **PNG**: rows are streamed through an area-averaging (box) scaler, and the full-size raster is never
  allocated. Colour is alpha-weighted, so transparent pixels don't bleed.
- **JPEG**: `jpeg-decoder` (no rayon) decodes with a reduced-size IDCT at the smallest of 1/8, 1/4
  or 1/2 that still covers the target, then the same scaler. A 24 MP photo shown at 1200 px
  decodes at 1500×1000. When no reduction applies (target more than half the source, e.g. zooming
  a 12 MP photo to 2560 px), image's zune-jpeg decodes instead. It writes one raster, where
  jpeg-decoder would also hold full-size component planes (peak 70 → 54 MiB in that case).
  `jpeg-decoder` uses up to 3 short-lived worker threads per decode over 128 px; they exit when
  the decode ends.
- **GIF (first frame), BMP, WebP, ICO, interlaced/animated PNG**: image's allocation-limited
  decoder, as before, then `thumbnail()`.
- **EXIF orientation** (all 8) is applied by the scaler while writing each row, so rotated photos
  need no second raster. A unit test checks the scaler against the image crate for every
  orientation. `image_dimensions` now swaps width/height for EXIF 5–8, so the panel layout matches
  the rotated pixels.
- **ICC profiles** are converted to sRGB with moxcms (already compiled for image) per output row.
  The Windows photo provider also colour-manages. sRGB-tagged PNGs skip it, and grey profiles are
  left alone.

### Native harness (whole agent)

`shelf_perf --items 500,5000 --runs 3 --cycles 3 --skip search`, twice per build, interleaved: 6
fresh agents per build and size. The preview opens a 640×400 PNG card. The before build is
`50f69b5` plus the same zero-cost `preview_pixels` trace mark. Medians, MiB:

| State (500 items) | Private bytes | Private WS | Total WS | Threads |
| --- | ---: | ---: | ---: | ---: |
| open_cold | 6.24 → 6.56 (ranges overlap) | 4.45 → 4.71 | 17.45 → 17.77 | 18 → 18 |
| preview_open | 12.19 → 11.60 | 10.34 → 9.77 | **34.26 → 25.72** | 22 → 18 |
| preview_closed | 8.80 → 6.82 | 6.95 → 5.09 | 28.48 → 18.68 | 22 → 18 |
| closed | **5.11 → 4.02** | 0.73 → 0.67 | 1.67 → 1.61 | 21 → 17 |
| closed_after_3 | 5.13 → 4.03 | 0.78 → 0.69 | 1.74 → 1.65 | 21 → 17 |
| notch_gone | 5.12 → 4.03 | 0.84 → 0.75 | 1.98 → 1.81 | 21 → 17 |

At 5,000 items the result is the same shape: preview_open total WS 35.85 → 27.23, closed private
bytes 5.16 → 4.03, threads 21 → 17. Peak WS over the run went 34.3 → 26.6 MiB and handles
364 → 226. `open_cold` happens before any preview, and its ranges overlap (6.18–6.69 vs
6.19–6.71), so that difference is noise.

| Timing, ms (500 / 5,000 items) | Before | After |
| --- | ---: | ---: |
| Preview command → first frame with the decoded image (`preview_pixels_first_frame`) | 61.1 [41–92] / 58.3 [47–96] | **23.2 [20–34] / 23.3 [22–27]** |
| Preview command → first panel frame | 12.0 / 7.3 (bimodal, 3–13 in both builds) | 12.9 / 12.9 |
| Preview open animation settled | 221.9 / 222.2 | 222.0 / 209.9 |
| Preview frame p95 | 6.9 / 8.1 | 7.3 / 6.0 |

The first panel frame comes before the decode in both builds, and it's bimodal (3 or 13 ms)
in both, so it isn't decoder-related. The new `preview_pixels` mark (`cloudwind_shelf_ui::perf::mark`,
one relaxed atomic load when off) times what the user sees: the image arrives 2.6× sooner,
because there's no COM/Shell item creation and no thumbnail-cache lookup.

### Decoder comparison per format

`cargo run --release -p cloudwind-shelf-ui --example preview_decode_compare -- <out> 7`. Peak
commit and leftovers are measured in a fresh child process per decode. "First" is that
fresh process; "warm" is the median of 7 in-process repeats (the Shell's warm number is a
thumbnail-cache hit). Full table: [results/G-preview-decode-compare.md](results/G-preview-decode-compare.md).

| Fixture → side | Shell first / warm ms | Ours first / warm ms | Shell peak, left after | Ours peak, left after |
| --- | ---: | ---: | ---: | ---: |
| JPEG 24 MP → 1200 | 144 / 17 | 131 / 110 | +13.8, +1.8 MiB, +24 DLLs | +9.4, +0.1 MiB |
| JPEG 12 MP EXIF 6 → 1200 | 105 / 20 | 76 / 64 | +15.8, +1.8 MiB | +18.3, +0.1 MiB |
| JPEG 12 MP P3 → 2560 (zoom) | 205 / 30 | 117 / 118 | +41.8, +1.8 MiB | **+54.1**, +0.3 MiB |
| PNG 4K → 1200 | 129 / 15 | 58 / 59 | +12.1, +1.9 MiB | +3.6, +0.0 MiB |
| PNG 4K → 2560 | 161 / 23 | 80 / 80 | +32.3, +1.8 MiB | +14.6, +0.0 MiB |
| PNG 2000² RGBA → 1200 | 123 / 29 | 37 / 36 | +20.5, +2.4 MiB | +6.0, +0.0 MiB |
| WebP 2000×1500 → 1200 | 162 / 19 | 54 / 55 | +15.8, +1.9 MiB, +27 DLLs | +20.1, +0.0 MiB |
| GIF 800×600 | 47 / 6 | 2.5 / 2.6 | +5.9, +1.8 MiB | +2.4, +0.0 MiB |

Every Shell decode leaves about 1.8 MiB committed and 24–27 DLLs loaded for the life of the
process. Ours leaves nothing. The first preview is faster in every case. A *repeat* preview of the
same large JPEG is slower than a Shell thumbnail-cache hit (110 vs 17 ms at 24 MP), but the
image still lands within the 220 ms open animation. **The one regression is the zoom peak for
a 12 MP JPEG** (+54 vs +42 MiB, transient, only after the user zooms). It's down from +70 MiB
with jpeg-decoder alone. With the segment heap, those large blocks are decommitted when freed.

### Pixels

There are no byte-for-byte comparisons with the Shell. The Shell output is itself lossy: even
a 2000×1500 BMP shown 1:1 differs by up to 38 levels, from the thumbnail cache's re-encoding.
Ours is exact there. On downscaled photos, the mean difference is 3–8 levels per channel; the
max differences sit on aliasing-prone fine detail in the synthetic fixture, where box filters
with different phase pick different samples. The crops (1:1, Shell left, ours right) look the
same in sharpness and colour.

**The old path over-brightened semi-transparent images.** A pixel stored as (158, 154, 180,
α 166) came back as (243, 235, 255): the colour was divided by alpha again, because
`cloudwind_platform::shell_thumbnail` un-premultiplies bitmaps the PNG provider returns straight.
Ours returns the stored values. This is the visible change in `59b_preview_link_favicon.png`:
the old frame had bright teal fringes on the icon's anti-aliased corners, and the new one has
clean edges (108 px).

Screenshot diffs (all other frames byte-identical; the timed `15h2` frame was restored):

| Frame | Changed px | Mean / max diff | Cause |
| --- | ---: | ---: | --- |
| 50, 56, 58, 58b (landscape preview, incl. motion frames) | 0.6–1.6 M | 1.1–1.4 / 58–116 | box-filter vs Shell scaler on the 2056-px panel image; max on hill edges |
| 51 (portrait) | 246 k | 2.1 / 219 | as above, plus the image is 1 px wider (1344 vs 1343): round-to-nearest fitting; the 219 is that column |
| 59b (favicon) | 108 | 27.6 / 54 | the alpha fix above |

## Rejected

- **Dropping any index, trigger or FTS**: each one is measured above, and each costs a read path
  far more than the write it saves.
- **Full-size JPEG decode only (no reduced IDCT)**: a 24 MP photo would need a 72 MiB raster for
  a 1200 px preview. zune-jpeg's scaled decode exists only in a 0.5.16 release candidate.
- **jpeg-decoder for full-size decodes**: its component planes pushed the 12 MP zoom peak to
  +70 MiB, so zune-jpeg handles that case.
- **Separate orientation and colour passes**: no measurable peak change, but they cost an extra
  raster each. Folding them into the scaler costs nothing.
- **Refusing ICC-tagged images** (the first diff did that): most phone photos and Mac screenshots
  carry a profile, so they would all have gone back to the Shell.

## Left / other areas

- **The capture thumbnailer** (`shelf_services.rs`, `ServiceOptions::thumbnailer`) still uses
  `shell_thumbnail` for card thumbnails of captured image files. That loads the same Shell stack
  in the agent (+1.8 MiB and about 24 DLLs for the process lifetime) and has the same
  over-brightening bug for semi-transparent PNGs. Switching it to `decode_preview_image` at
  256 px would remove both. It changes stored thumbnail pixels slightly, so it needs an owner
  decision (agent/data area).
- `source_artwork` (source app icons) also uses the Shell, by design: an executable's icon has
  no portable decoder.
- `image_dimensions` reads a JPEG's whole file through zune to get its header. It's
  transient, but a header-only parse would avoid it.
- The zoom peak for large full-size JPEGs could drop further with a streaming (MCU-row) JPEG
  decoder.

## Manual test (real app)

Preview a phone photo (portrait, EXIF-rotated), a Mac/P3 screenshot, a transparent PNG
(logo), a GIF and a HEIC if available (Shell fallback). Each should look the same as in Photos:
upright, same colours, no bright fringes on transparent edges. Zoom one large photo to 4× and
pan: it should sharpen as before. The image should appear noticeably sooner after clicking a
card.

## Reproduce

```powershell
cargo build --release -p cloudwind-agent --features shelf --bins --example shelf_perf
target/release/examples/shelf_perf.exe --items 500,5000 --runs 3 --cycles 3 --skip search --out <dir>
target/release/examples/shelf_perf.exe --compare <before> <after>
cargo run --release -p cloudwind-shelf-ui --example preview_decode_compare -- <out> 7
cargo build --release -p cloudwind-shelf-core --features sqlite --example capture_write_perf
target/release/examples/capture_write_perf.exe 5000 6 none
```

Results: `docs/perf/results/G-preview-{before,after}/`, `docs/perf/results/G-preview-decode-compare.md`.
