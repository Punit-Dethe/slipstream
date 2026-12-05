# Session C — Data Path Performance Report

Branch: `t3/slipstream-session-c-data-path`
Scope: Shelf data path — card model & SQLite paging, incremental store→model updates, thumbnail/icon decode & caching, search & filter switching, and preview panel memory & latency.

## 1. Measurement Method

- **Hardware / OS**: Windows 11, release build (`cargo run --release -p cloudwind-shelf-ui --example data_path_perf -- all 5`, `MinimalSoftwareWindow` with `RepaintBufferType::ReusedBuffer`, scale factor `1.5`, default card size).
- **Harness**: [`crates/cloudwind-shelf-ui/examples/data_path_perf.rs`](../../crates/cloudwind-shelf-ui/examples/data_path_perf.rs) — runs against a real `SqliteStore` in `%TEMP%` (never touching `%USERPROFILE%\.config\cloudwind`) with a counting `#[global_allocator]` + Win32 `GetProcessMemoryInfo` (`PrivateUsage`, `WorkingSetSize`, `PeakWorkingSetSize`), `QueryWorkingSet` (Private Working Set), `GetProcessTimes`, and `CreateToolhelp32Snapshot` (thread count).
- **Realistic fixtures**:
  - **500 items** and **5,000 items** (`SqliteStore` on disk): 20% images with 256×256 PNG thumbs, 50% ~16 KiB text/code items (25% prose, 25% Rust code), 20% links with metadata, 10% colour swatches, 4 shared 32×32 PNG source app icons, 4 categories, favorites & Quick Send items.
  - **Preview suite** (scale `1.5`): 4K PNG (`3840×2160`), 4K zoom-in + zoom-out back to `1.0×`, 190 KB text, 400-shape SVG (`<svg>` text), and 1080p video poster fallback.
- **Metrics**: Median and p95 latency (`µs`), heap allocations & bytes churned, Rust live heap (`MiB`), Windows Private Bytes (`Priv`), Private Working Set (`PrivWS`), Total Working Set (`WS`), Peak Working Set (`PeakWS`), and thread count.

---

## 2. Clean Release Baseline (`data_path_perf -- all 5`, pre-Session C)

### 2.1 Card Model, Updates & Search (Baseline)

| Operation | 500 items (Baseline) | 5,000 items (Baseline) |
|---|---:|---:|
| Closed (trimmed) memory | Priv `8.94 MiB` \| PrivWS `0.25 MiB` \| WS `0.12 MiB` \| RustLive `3.30 MiB` \| 4 threads | Priv `13.92 MiB` \| PrivWS `0.29 MiB` \| WS `0.12 MiB` \| RustLive `4.34 MiB` \| 4 threads |
| Open (resume + render) | med `11,225 µs` (p95 `11,569`) \| `10,355` allocs \| `3,111 KiB` churn | med `66,422 µs` (p95 `69,274`) \| `51,276` allocs \| `12,571 KiB` churn |
| Open memory | Priv `9.93 MiB` \| PrivWS `7.39 MiB` \| WS `10.73 MiB` \| RustLive `3.83 MiB` | Priv `21.58 MiB` \| PrivWS `13.64 MiB` \| WS `17.21 MiB` \| RustLive `10.80 MiB` |
| Scroll 20 steps (cold thumbs) | med `3,451 µs` (p95 `4,253`) \| `32,660 KiB` churn | med `3,385 µs` (p95 `4,104`) \| `103,088` allocs \| `32,480 KiB` churn |
| Scroll 20 steps (warm thumbs) | med `2,591 µs` (p95 `2,953`) \| `102,343` allocs \| `22,282 KiB` churn | med `2,505 µs` (p95 `3,030`) \| `102,360` allocs \| `22,284 KiB` churn |
| Key navigate ×20 | med `2,754 µs` \| `1,583.2 KiB`/step | med `5,061 µs` \| `696,802` allocs \| `6,324.3 KiB`/step |
| Ctrl+click ×20 | med `3,595 µs` \| `1,616.6 KiB`/click | med `5,935 µs` \| `704,626` allocs \| `6,354.3 KiB`/click |
| Store `Added` (open) | med `8,305 µs` \| `~10,300` allocs | med `60,740 µs` \| `~51,220` allocs \| `11.8 MiB` churn |
| Store `set_thumb` offscreen (open) | med `8,369 µs` \| `~10,300` allocs | med `60,480 µs` \| `~51,220` allocs \| `11.3 MiB` churn |
| Store `set_thumb` visible (open) | med `8,471 µs` \| `~10,300` allocs | med `62,144 µs` \| `~51,220` allocs \| `11.5 MiB` churn |
| Search 1-char `'a'` | med `10,225 µs` | med `80,527 µs` |
| Search 2-char `'al'` | med `10,177 µs` | med `77,052 µs` |
| Search 3-char `'alg'` (FTS) | med `5,792 µs` | med `16,632 µs` |
| Search 9-char `'algorithm'` (FTS) | med `6,025 µs` | med `17,493 µs` |
| Search clear `''` | med `8,461 µs` | med `62,866 µs` |
| Tab switch (avg of 3 tabs) | med `5,796 µs` | med `29,258 µs` |
| Type-filter click (avg of 3) | med `6,238 µs` | med `33,742 µs` |
| 200 captures while closed | — | `155.0 ms` |
| 20 open/close cycles | `194.9 ms` \| Priv `10.88 MiB` | `1,443.4 ms` \| Priv `17.34 MiB` \| PeakWS `33.89 MiB` |

### 2.2 Preview Panel (Baseline, scale `1.5`)

| Scenario | Baseline |
|---|---|
| 4K PNG (`3840×2160`) open | med `21,425 µs` \| peakHeap `+5,647.8 KiB` \| liveOpen `+5,223.0 KiB` \| raster `1.52 MiB` \| privOpen `+5.06 MiB` |
| Long text (190 KB) open | med `5,956 µs` *(note: was truncated to 1 KiB due to card-projection bug, fixed in Step 2)* |
| SVG (400 shapes) open | med `5,043 µs` \| raster `0.00 MiB` *(broken by 1 KiB card-projection truncation, fixed in Step 2)* |
| Video poster (1080p PNG fallback) | med `31,614 µs` \| peakHeap `+11,467.6 KiB` \| raster `3.00 MiB` \| privOpen `+6.54 MiB` |
| 4K PNG zoom flow | 1× `1.52 MiB` → zoomIn (`72,680 µs`, peakHeap `+28.13 MiB`) `14.06 MiB` (Priv `+17.64 MiB`) → zoomOut1× STILL `14.06 MiB` (Priv `+17.64 MiB`) → closed `Priv +0.00 MiB` |
| `decode_bounded(4K, 1200)` | `18,004 µs` \| `1200×675` \| peakHeap `+6.61 MiB` \| churn `6.61 MiB` |

---

## 3. Optimisations Implemented (Before → After)

### Step 2 — Windowed Card Model, Persistent `VecModel<CardData>`, and SQLite Indexes
- **Files**: `crates/cloudwind-shelf-core/src/{store.rs,sqlite/schema.rs,sqlite/mod.rs,sqlite/library.rs}`, `crates/cloudwind-shelf-ui/src/{lib.rs,adapter.rs,preview_view.rs}`.
- **Changes**:
  - Added paged/windowed store APIs (`try_list_cards_page`, `try_list_cards_window`, `try_get_card`, `try_list_card_ids`, `try_card_index`) with `exclude_ids` support for exact Undo-window counts.
  - Added idempotent additive SQLite indexes (`ensure_shelf_indexes`, no `SCHEMA_VERSION` bump): `items_lane_newest`, `items_lane_kind_newest`, `items_cat_newest`, `items_fav_newest`, `items_counts_cover`.
  - Replaced `ControllerState.items: Vec<Item>` (previously holding all 5,000 items in memory) with a sliding 48-card window (`CARD_WINDOW_SIZE = 48`, `CARD_WINDOW_MARGIN = 16`).
  - Replaced `window.set_visible_cards(ModelRc::new(...))` with a persistent `visible_model: Rc<VecModel<CardData>>` using Fast Path A (in-place focus/selection/order mutation) and Fast Path B (sliding-window overlap `remove`/`insert`/`push` during scrolling).
  - Eliminated all `s.items.clone()` on clicks, keyboard nav, Home/End, and Ctrl+1..9.
  - Added `item_for_preview` to fetch full text from the store for `Kind::Text` items (fixing the 1 KiB preview truncation bug on long text and SVG markup).
- **Measured at 5,000 items**:
  - Open latency: `66,422 µs → 6,570 µs` (**10.1× faster**); allocs `51,276 → 6,246` (**-88%**).
  - Open memory: Priv `21.58 → 9.71 MiB` (**-55%**), PrivWS `13.64 → 5.61 MiB` (**-59%**), RustLive `10.80 → 3.36 MiB` (**-69%**).
  - Key nav ×20: `5,061 → 970 µs` (**5.2× faster**); churn `6,324 → 728 KiB/step` (**-88.5%**).
  - 20 open/close cycles: `1,443.4 → 102.7 ms` (**14.1× faster**).

### Step 3 — Incremental Store → Model Updates & Persistent `tabs_model`
- **Files**: `crates/cloudwind-shelf-ui/src/lib.rs`.
- **Changes**:
  - Implemented `apply_store_events` handling `Changed(id)` (updates only the 1 affected visible row, or no-ops when offscreen) and small `Added(id)` batches (inserts at window index 0 via Fast Path B without rebuilding unchanged cards, devices, or tabs).
  - Added persistent `tabs_model: Rc<VecModel<TabChipData>>` + `cached_counts` so search/tab/filter reloads skip redundant `counts`, `categories`, and `devices` queries.
- **Measured at 5,000 items**:
  - `Store set_thumb offscreen`: `60,480 µs → 218 µs` (`128 µs` after Step 5 = **472× faster**); allocs `51,218 → 1,150`; churn `11,380 → 214 KiB`.
  - `Store set_thumb visible`: `62,144 µs → 883 µs` (**~60× faster**).
  - `Store Added (open)`: `60,740 µs → 3,638 µs` (**16.7× faster**); allocs `51,381 → 3,428`.

### Step 4 — Image Decode, True-LRU Byte-Budgeted Cache, DPI Sizing & Off-UI-Thread Decoding
- **Files**: `crates/cloudwind-shelf-ui/src/{placeholder.rs,lib.rs}`.
- **Changes**:
  - Stream-decode PNG thumbnails row-by-row from `BufReader<File>` directly into `SharedPixelBuffer<Rgba8Pixel>` with on-the-fly downscaling (eliminates whole-file `Vec<u8>`, full-frame decode buffer, and intermediate RGBA copy).
  - `generate_placeholder` writes directly into `SharedPixelBuffer` (pixel-identical `288×224`, zero copy).
  - DPI/card-size-aware `set_display_metrics(card_max_logical_px, scale_factor)` (caps at 256 px; favicons capped at `(24*scale).clamp(16, 64)`).
  - Separate pointer-keyed + content-hashed `icons` cache (zero hashing/formatting on hit).
  - True-LRU `thumbs` cache bounded to `32` entries and `4 MiB` total decoded pixel bytes (down from 64 FIFO entries / up to 16 MiB).
  - Lazy single background decoder thread (`"shelf-card-thumbs"`, 256 KiB stack, LIFO queue bounded to 32, generation skipping) active only while open in live mode and stopped/joined on `suspend()`.
- **Measured at 5,000 items**:
  - Open churn: `2,338 → 1,865 KiB` (**-20%**); Open PrivWS `5.64 → 5.12 MiB`, Total WS `9.01 → 8.50 MiB`.
  - Scroll cold churn: `25,127 → 20,460 KiB` (**-18.6%**).

### Step 5 — Search & Filter Path
- **Files**: `crates/cloudwind-shelf-core/src/sqlite/{schema.rs,library.rs}`, `crates/cloudwind-shelf-ui/src/lib.rs`.
- **Changes**:
  - Added additive covering prefix index `items_search_prefix ON items(lane, created_at DESC, COALESCE(refreshed_order, seq) DESC, kind, is_code, substr(search_body, 1, 128), length(search_body))` and `short_lane_search_seqs`: 1–2 char searches in History/Quick Send evaluate `substr(search_body, 1, 128)` and `length(search_body)` straight from the covering index, touching the `items` table (and 16 KiB overflow pages) only when `length(search_body) > 128` and the prefix did not match. Exact semantics verified across boundary-spanning needles (chars 128..=129) and `TypeFilter::Code`.
  - Switched hot SQLite read queries in `library.rs` to `prepare_cached`.
  - Removed `&& refresh_metadata` from `known_total` in `reload_inner` so `Search clear ''` and `Tab switch` skip `SELECT COUNT(*)`.
  - Gated `self.visible_dirty = true` on `refresh_metadata` so `reload_items_only` (search/filter/tab) preserves surviving `ShelfCard` instances via Fast Path A/B.
- **Measured at 5,000 items**:
  - `Search 1-char 'a'`: `80,527 µs` (baseline) / `37,550 µs` (Step 4) → **`3,773 µs`** (**21.3× faster** than baseline, **10.0×** faster than Step 4); allocs `5,213 → 2,187` (**-58%**).
  - `Search 2-char 'al'`: `77,052 µs` (baseline) / `40,307 µs` (Step 4) → **`13,937 µs`** (**5.5× faster** than baseline, **2.9×** faster than Step 4); allocs `5,189 → 2,822` (**-46%**).
  - `Search 3-char 'alg'`: `16,632 µs` → **`4,793 µs`** (**3.5× faster**).
  - `Search 9-char 'algorithm'`: `17,493 µs` → **`5,800 µs`** (**3.0× faster**).
  - `Search clear ''`: `62,866 µs` → **`3,620 µs`** (**17.4× faster**).
  - `Tab switch`: `29,258 µs` → **`3,617 µs`** (**8.1× faster**).
  - `Type-filter click`: `33,742 µs` → **`5,206 µs`** (**6.5× faster**).

### Step 6 — Preview Memory & Latency
- **Files**: `crates/cloudwind-shelf-ui/src/{preview.rs,preview_view.rs,lib.rs}`, `crates/cloudwind-shelf-ui/ui/{preview.slint,app.slint}`, `crates/cloudwind-shelf-ui/tests/preview_panel.rs`.
- **Changes**:
  - Fixed `preview::decode_bounded` fallback to call `decode_bounded_image(path, side, side)` (`sample_png = true`) instead of `decode_thumbnail` (`sample_png = false`).
  - Added streaming box-filter PNG decode directly into `SharedPixelBuffer<Rgba8Pixel>` (`decode_png_to_buffer` / `decode_bounded_buffer`) and direct SVG rasterization into `SharedPixelBuffer` via `tiny_skia::PixmapMut::from_bytes` (`rasterize_svg_buffer`), eliminating the `Thumbnail` → `SharedPixelBuffer` double-copy (and avoiding copying `job.svg_text` to a `Vec<u8>`).
  - Changed zoom sharpening to tiered resolution (`2×` up to `2.0×` zoom, `4×` above `2.0×`, capped at `2560 px`) and added zoom-out release (`zoom <= 1.01` reloads the `1×` panel raster, dropping the zoomed raster before installing the smaller one).
  - Added immediate UI-thread wakeup via `slint::invoke_from_event_loop` when the preview worker finishes, eliminating the up to 16 ms `Timer` poll delay on first preview frame.
- **Measured (`data_path_perf -- preview 5`, scale `1.5`)**:
  - **4K PNG zoomIn**: latency `72,680 µs → 30,210 µs` (**2.4× faster**); peak heap **`+28.13 MiB → +6.53 MiB`** (**-76.8%**, `-21.6 MiB`); raster `14.06 → 6.09 MiB` (`Priv +17.64 → +9.65 MiB`).
  - **4K PNG zoomOut to 1×**: raster **`14.06 MiB → 1.52 MiB`** (**-89.2%**), `Priv +17.64 MiB → +5.08 MiB` (**-12.56 MiB freed immediately on zoom-out**).
  - **Video poster (1080p PNG fallback)**: open `31,614 µs → 19,980 µs` (**-37%**); peakHeap `+11,467.6 KiB → +7,163.3 KiB` (**-4.2 MiB**, transient decode overhead above live canvas dropped `-91%`).
  - **4K PNG open**: `privOpen +5.06 MiB → +4.33 MiB` (`-0.73 MiB` native Private Bytes; transient decode heap only `+435 KiB` above live open state).

---

## 4. What Was Tried and Rejected / Left Alone

- **In-place `set_row_data` reuse across disjoint card IDs (tab switch)**: Rejected because `ShelfCard` animates `background` (`Theme.anim-fast`) — reusing a slot across different card IDs (e.g. a color swatch replaced by a text card) would animate the background between unrelated cards. Kept slot reuse strictly to matching `ItemId`s (Fast Path A and Fast Path B).
- **Caching matched `seq`s for growing queries (`'a' → 'al' → 'alg'`)**: Deferred — `items_search_prefix` already brought 1-char search down to `3.8 ms`, 2-char to `13.9 ms`, and FTS5 3–9 char to `4.8–5.8 ms` even from cold, without holding extra `Vec<i64>` state or cache-invalidation complexity across writes.
- **Bumping SQLite `SCHEMA_VERSION` / reordering `search_body` before `text`**: Rejected to keep backward compatibility with existing builds; additive idempotent `CREATE INDEX IF NOT EXISTS` in `ensure_shelf_indexes` delivers the win safely.

---

## 5. Status & Next Steps

- [x] Step 1: Release benchmark harness (`data_path_perf.rs`) + clean baseline (500, 5,000, preview).
- [x] Step 2: Windowed card model, persistent `VecModel<CardData>`, SQLite ordered/covering indexes.
- [x] Step 3: Incremental store→model updates (`apply_store_events`), persistent `tabs_model`.
- [x] Step 4: Streaming PNG decode, true-LRU 4 MiB byte-budgeted thumbnail cache, DPI sizing, pointer-keyed icon cache, lazy background card decoder thread.
- [x] Step 5: Covering prefix index for 1–2 char search, `prepare_cached`, skip redundant `COUNT(*)`, preserve cards across search/filter reloads.
- [x] Step 6: Preview `decode_bounded` fix, zero-copy PNG box-filter & SVG `PixmapMut` directly into `SharedPixelBuffer`, tiered zoom + zoom-out release, immediate UI-thread worker wakeup.
- [ ] **In progress**: Full workspace test suite (`cargo test --workspace --features cloudwind-agent/shelf --no-fail-fast`).
- [ ] **Next**: Run `cargo run -p cloudwind-shelf-ui --example screenshots` and verify zero unintended PNG diffs (restore `15h2_card_drag_send_fade_in.png` if timing wobbles).
- [ ] **Next**: Run final clean `cargo run --release -p cloudwind-shelf-ui --example data_path_perf -- all 5` and add the final consolidated before/after table to Section 6 below.

## 6. Remaining Opportunities (Including Other Sessions)

- **Software renderer frame allocation churn (Session B / D)**: Key navigation (`~728 KiB/step`) and offscreen store updates (`~214 KiB`) are now dominated by Slint's software renderer dirty-region repaint and `ShelfWindow` property/binding evaluation rather than the Rust data path.
- **Slint preview canvas buffer (~3.8–4.3 MiB when preview opens, Session B / D)**: Even a text-only preview allocates ~4.2 MiB of live heap in the software window surface when canvas height grows for the preview reserve.
- **Windows `shell_thumbnail` double copy for JPEG/WebP/Video (Session B / `cloudwind-platform`)**: For non-PNG formats (JPEG, WebP, MP4), `cloudwind_platform::shell_thumbnail` returns a `Vec<u8>` that is then copied into `SharedPixelBuffer`; a callback/writer-based API in `cloudwind-platform` could decode WIC/Media Foundation pixels straight into a caller-supplied `&mut [u8]` slice.
- **`search_body` ordering for rare 2-char misses on long texts**: In `items`, `search_body` stores `text` (up to 16 KiB) before `app_name`/`origin_device`, so 2-char queries matching only `app_name` on long text items still fall back to reading the full `search_body` overflow pages (~13.9 ms at 5,000 items). Putting short metadata (`app_name`, `origin_device`, `link_title`) first in `search_body` on a future schema migration would make even those hit the 128-char prefix index.
