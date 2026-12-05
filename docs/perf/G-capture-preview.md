# Session G — capture writes and preview decoding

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

### Prepared insert

The production insert now reuses the store's existing SQLite statement cache. This keeps one compiled statement in the bounded cache. rusqlite clears the bound values when it returns a statement to the cache, so clipboard contents are released. Transaction boundaries, indexes, and trigger behavior are unchanged by this step.

Nine paired runs per library size against the same schema. Individual latency is median / p95 in ms. Batch latency is median [min–max] in ms.

| Items | Individual, before → cached | Batch, before → cached |
| ---: | ---: | ---: |
| 500 | 0.735 / 1.190 → 0.627 / 1.101 | 174.0 [167.3–207.8] → 165.4 [144.3–199.4] |
| 5,000 | 0.759 / 1.239 → 0.666 / 1.166 | 197.9 [189.1–291.0] → 178.5 [174.6–249.8] |

The 5,000-item conditional sync insert trigger ablation saved 22.2 ms per batch before caching and 11.2 ms with caching. The FTS insert trigger still cost about 48 ms per batch with caching, which reflects actual indexing work.

## Native preview benchmark

Use [the native harness](HARNESS.md) with release builds at the same scale, fresh agents, and identical scratch profiles. The initial image card points to a 640 × 400 PNG. Its stored card thumbnail is already present. Skipping search isolates preview from TSF. The native first-frame metric includes the initial panel frame, which can precede raster installation. The headless 4K comparison separately measures synchronous decoding and reports the allocator's Rust heap peak, which excludes Shell and other Windows allocations.

```powershell
cargo build --release -p cloudwind-agent --features shelf --bins --example shelf_perf
target/release/examples/shelf_perf.exe --items 500,5000 --runs 5 --cycles 3 --skip search --out <out>
target/release/examples/shelf_perf.exe --compare <before> <after>
cargo run --release -p cloudwind-shelf-ui --example data_path_perf -- preview 9
```
