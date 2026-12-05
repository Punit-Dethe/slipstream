# Session D: Slint UI Tree Optimisation (`docs/perf/D-slint-ui-tree.md`)

Date: 2026-12-06  
Branch: `t3/perf-session-d-slint-ui-tree`  
Scope: `crates/cloudwind-shelf-ui/ui/*.slint` and minimal UI property-setting glue in `crates/cloudwind-shelf-ui/src/lib.rs` (staying clear of Session C's card model/data path and Session B's `windows.rs`/`adapter.rs`).

---

## 1. Measurement Method

All numbers are from **release builds** (`cargo build --release -p cloudwind-shelf-ui --example ui_tree_perf`) on Windows 11 x64, Slint 1.19.1, software renderer (`MinimalSoftwareWindow` with `RepaintBufferType::ReusedBuffer`, matching the production layered window), scale factor `1.5×`, seeded in `%TEMP%` with a realistic 500-item `FakeStore` (images with 256×256 PNG thumbs, videos, files across 8 families, links with metadata, text, colours, 8 categories, 2 devices). Never touches `%USERPROFILE%\.config\cloudwind`, never moves the mouse, never steals focus.

Metrics collected in-process by `crates/cloudwind-shelf-ui/examples/ui_tree_perf.rs`:
- **Heap (exact)**: custom `#[global_allocator]` wrapping `std::alloc::System` tracking `app_live` (live heap bytes minus the harness frame buffer `fb`), live allocation count, peak heap bytes, and per-operation allocation counts & bytes.
- **Process memory & CPU**: Win32 `GetProcessMemoryInfo` (`PROCESS_MEMORY_COUNTERS_EX2` for Private Bytes, Private Working Set, Total WS, Peak WS) and `GetProcessTimes`. Thread count in headless mode is 1 (no worker threads spawned during idle).
- **Idle cost**: 10 s open-idle and 10 s closed-idle loops using `slint::platform::duration_until_next_timer_update()` with `subscribe_live = true` (`ShelfController::attach`), counting timer wakeups, redraws (`draw_if_needed` returning `true`), allocations, and CPU time.
- **Speed**: 15–100 iterations per interaction (after 3 warm-up iterations), reporting median, p95, p99 wall time (µs), plus allocations/op and KiB/op.
- **Static Slint tree**: parsed from Slint's generated `target/debug/build/cloudwind-shelf-ui-*/out/app.rs`.

---

## 2. Baseline (3 runs, `--idle-secs 10`)

### Static `InnerShelfWindow` struct (`out/app.rs`)
- **507 fields** directly in `InnerShelfWindow` (290 `Property`, 66 `Callback`, 36 `Conditional`, 15 `ChangeTracker`, 17 `BasicBorderRectangle`, 16 `Empty`, 16 `Clip`, 11 `TouchArea`, 11 `Opacity`, 3 `Repeater`, 3 `ComplexText`, 2 `TextInput`, 1 `BoxShadow`, 1 `Path`, plus embedded `InnerDragDropRow_root_1` containing `InnerDashedFrame_root_1`'s 4 repeaters).
- `InnerFluentPalette_6` global pulled in solely because `TextInput` omitted `selection-foreground-color`.

### Baseline Memory & Idle (median [min–max] across 3 runs)

| State | `app_live` (KiB) | Live Allocs | Peak Heap (KiB) | Private Bytes (MiB) | Private WS (MiB) | Total WS (MiB) |
|---|---:|---:|---:|---:|---:|---:|
| `0_before_window` (500-item store) | 339.5 [339.1–339.5] | 3,191 | 398.0 | 2.18 [1.97–2.18] | 1.56 [1.54–1.57] | 9.57 [9.55–9.58] |
| `1_window_new` (pure UI tree) | 502.7 [502.2–502.7] (+163.2) | 4,449 (+1,258) | 502.9 | 2.27 [2.25–2.27] | 1.78 [1.77–1.80] | 11.91 [11.91–11.93] |
| `2_open_500_rendered` | 2,142.4 [2,141.6–2,142.4] | 13,276 | 4,806.9 | 6.87 [6.38–7.13] | 6.34 [5.86–6.35] | 17.94 [17.46–17.95] |
| `3_drag_mode` | 2,205.7 [2,204.9–2,206.2] | 14,555 | 4,922.6 | 6.66 [6.64–6.66] | 5.93 [5.92–5.93] | 17.56 [17.55–17.56] |
| `4_back_normal` (after drag!) | **2,204.5** (+62.1 retained!) | **14,518** (+1,242!) | 4,949.8 | 7.13 [6.66–7.16] | 6.42 [5.94–6.43] | 18.06 [17.57–18.07] |
| `6_card_menu_open` (image slot 2) | 2,425.4 [2,425.3–2,425.8] | 15,965 | 6,644.0 | 9.13 [8.61–9.13] | 8.21 [7.70–8.58] | 20.01 [19.49–20.38] |
| `7_card_menu_closed` | 2,261.6 (`menu_card.thumb=256×256`!) | 14,396 | 6,644.0 | 6.67 [6.67–7.66] | 6.13 [6.13–7.11] | 17.93 [17.93–18.91] |
| `15_suspended_closed` | **2,251.9** [2,251.4–2,252.5] | **12,014** | 6,644.0 | **4.87** [4.86–5.10] | **4.21** [4.19–4.43] | 16.30 [16.28–16.52] |
| `16_closed_20_cycles` | **2,334.0** [2,333.9–2,334.9] | **12,689** | 6,644.5 | **5.58** [5.33–5.66] | **4.68** [4.61–4.81] | 16.96 [16.89–17.09] |

Baseline idle (10 s windows):
- **`open_idle` (10 s)**: **83 wakeups** (120 ms `refresh_timer`), 0 redraws (1 redraw + 4,750 allocs / 880 KiB whenever a minute boundary crossed in run 3), 249 allocs / 12.3 KiB on steady ticks, 0–15.6 ms CPU.
- **`closed_idle` (10 s)**: **0 wakeups**, **0 redraws**, **0 allocs**, 0.00 ms CPU, `next_timer = None`.

### Baseline Speed (median of 3 runs' medians; per-op allocs & bytes)

| Benchmark | Med (µs) | p95 (µs) | Allocs/op | KiB/op |
|---|---:|---:|---:|---:|
| `shelf_window_new` (create + 1st frame) | 1,950 [1,885–2,126] | 2,153 | 2,007 | 621.7 |
| `normal_full_frame` | 115 [115–116] | 140 | 1,272 | 42.7 |
| `scroll_step_frame` | 2,831 [2,652–2,834] | 4,733 | 3,428 | 783.7 |
| `hover_card_frame` | 2,159 [2,119–2,216] | 3,317 | 1,724 | 590.1 |
| `open_card_menu` (open + close) | 6,788 [6,579–6,838] | 8,590 | 5,022 | 1,353.8 |
| `open_pill_menu` (open + close) | 6,668 [6,602–6,751] | 10,926 | 4,320 | 1,263.7 |
| `enter_drag_mode` (enter + exit) | 5,652 [5,641–5,656] | 7,392 | 5,032 | 1,224.0 |
| `enter_card_send` (show + hide) | 5,714 [5,505–7,750] | 9,573 | 3,517 | 1,185.8 |
| `start_add_category` (open + cancel) | 586 [579–586] | 817 | 2,975 | 1,114.5 |
| `open_about` (open + close) | 5,848 [5,718–8,594] | 9,462 | 2,753 | 1,442.3 |
| `notch_open_anim_frame` | 556 [537–668] | 4,823 | 623 | 219.2 |
| `status_notch_anim_frame` | 82 [81–95] | 111 | 193 | 19.2 |

---

## 3. Changes & Measured Before → After Impact

### Change 1 (`990faec`): On-demand overlays, `menu-card` image release, `FluentPalette` removal, and Slint item-tree flush on `suspend()`

**Files**: `ui/app.slint`, `ui/toast.slint`, `src/lib.rs`

What changed:
1. **Flush Slint Repeaters/Conditionals on `ShelfController::suspend()` (`src/lib.rs`)**:
   - **Root cause found**: `suspend()` previously set `visible_cards` to `ModelRc::default()` after the window was hidden, but Slint `Repeater`s and `Conditional`s only reconcile their instantiated component vectors during `ensure_item_tree_instantiated` (normally triggered by paint). Because the hidden window stopped painting, **all ~8 visible `ShelfCard` Slint components and all their decoded 256×256 thumbnail & source-icon `SharedPixelBuffer`s (~1.2–1.6 MiB!) stayed alive in Slint's repeater cache the entire time the shelf was closed**.
   - **Fix**: Clear `tabs`, `categories`, `devices`, `menu_card`, and overlay flags in `suspend()`, then call `i_slint_core::item_tree::ensure_item_tree_instantiated(&root)` once (zero pixels rendered).
2. **Release `menu-card` when card menu closes (`ui/app.slint`)**:
   - `open-card-menu` copied `CardData` (including `thumbnail: image` and `source-icon: image`) into `root.menu-card`, which was never cleared on close or hide — retaining a 256×256 RGBA thumbnail (256 KiB) indefinitely. Cleared in `close-card-menu()` and `changed category-menu-open`.
3. **Convert always-mounted hidden subtrees from `visible:` to `if` (`ui/app.slint`, `ui/toast.slint`)**:
   - `DragDropRow` (contains `DashedFrame` with 4 repeaters = ~150 `Rectangle` instances = +63 KiB / +1,279 allocs that previously stayed alive forever after the first drag!) -> `if root.mode == UiShelfMode.drag`, with pure geometry hit-testing in `drop-target-at`.
   - `CardSendZone` (second `QuickSendBox` + `DeviceDot`s) -> `if root.card-send-reveal > 0.001 && root.mode == UiShelfMode.normal`, with pure geometry hit-testing in `card-send-target-at`.
   - `ShelfToast` (includes `BoxShadow`) -> `if root.toast-shown || root.toast-opacity > 0` (fade-in/fade-out animations preserved via parent properties).
   - `add-cat-overlay`'s new-category `TextInput` pill and `+` chip -> `if root.adding-category` (with `init => { self.focus(); }`) / `if !root.adding-category`.
   - `PillDropRing` -> `if root.drop-hover || root.pulse-op > 0` (eliminates 2 `BasicBorderRectangle`s + `Opacity` on every resting chip).
   - `menu-layer` (`main` vs `categories` `Flickable` pages) -> `if root.category-menu-page == ...`.
   - `pill-menu-layer` swatch drawer -> `if root.pill-swatch-drawer-h > 0px || root.pill-menu-color-expanded`.
4. **Eliminate `InnerFluentPalette_6` global (`ui/app.slint`)**:
   - Set explicit `selection-foreground-color: Theme.ink` on `search-input` and `new-cat-input`, dropping `FluentPalette` references from 19 → 0.

**Measured result (vs Baseline)**:
- `InnerShelfWindow` static fields: **507 → 426 (-81 fields, -16%)**; `BasicBorderRectangle`: 17 → 3; `Opacity`: 11 → 3; `TouchArea`: 11 → 6; `TextInput`: 2 → 1; `BoxShadow`: 1 → 0; embedded `InnerDragDropRow_root_1`: 1 → 0.
- `1_window_new` UI tree heap: **+163.2 KiB (+1,258 allocs) → +107.2 KiB (+740 allocs)** (-34% bytes, -41% allocs).
- `15_suspended_closed` `app_live`: **2,251.9 KiB (12,014 allocs) → 665.6 KiB (5,937 allocs)** (**-1,586 KiB / -70.4%**, **-6,077 allocs**); Private Bytes **4.87 → 3.34 MiB (-1.53 MiB)**; Private WS **4.21 → 2.70 MiB (-1.51 MiB)**.
- `16_closed_20_cycles` `app_live`: **2,334.0 KiB → 737.5 KiB (-1,596 KiB / -68.4%)**; Private Bytes **5.58 → 4.19 MiB (-1.39 MiB)**; Private WS **4.68 → 3.19 MiB (-1.49 MiB)**.
- `4_back_normal` (after drag mode): **2,204.5 KiB → 2,063.2 KiB** (the +63 KiB / +1,279 alloc `DashedFrame` leak is gone).
- `card_menu` main page delta: **+179.6 KiB → +59.0 KiB (-67%)**; retained thumbnail **256×256 → 0×0**.
- `pill_menu` main page delta: **+63.9 KiB → +42.8 KiB (-33%)**.
- Menu/drag/add-category creation latencies: **no regression** (slightly faster).

---

### Change 2 (`08994f2`): Replace `Notch` full-window `Path` with rounded `Rectangle` + two tiny `17×16` static flare `Path`s

**Files**: `ui/notch.slint`

**Root cause found**:
Inspecting `i-slint-renderer-software-1.19.1/path.rs` revealed that the software renderer **never caches `Path` masks**: on every frame where any dirty rectangle intersects a `Path`'s bounding box, it allocates `vec![0u8; path_width * path_height]` on the heap and rasterizes the entire path from scratch with `zeno::Mask`. Because `Notch` drew the entire `920×242` shelf background as one `Path` (`1380×363 = 489 KiB` at 1.5×, `870 KiB` at 2×), **every single hover, scroll, menu, search, and open-animation frame allocated ~489 KiB and zeno-rasterized the whole window silhouette**.

**Fix**:
Decomposed `Notch` into:
- One solid `#000` rounded `Rectangle` for the central body (zero heap allocation, zero zeno rasterization, instant scanline fill).
- Two tiny `flare × flare` (`16×16` logical px, `17×16` viewbox with a 1-unit inner overlap tab to prevent subpixel seams at fractional DPI/flare sizes) static compile-time `Path` elements for the two concave outer fillets at the screen edge (~624 bytes each, and **never touched by dirty regions** during scroll, hover, search, or pill interactions).

**Measured result (vs Change 1 / vs Baseline)**:
- Peak heap (`2_open_500_rendered`): **4,717.8 → 4,300.6 KiB** (**-506 KiB vs baseline**).
- Peak heap (`6_card_menu_open`): **6,443.2 → 5,983.2 KiB** (**-661 KiB vs baseline**).
- `shelf_window_new` (create + 1st frame): **1,789 µs (553 KiB/op) → 406 µs (106.9 KiB/op)** (**4.8× faster vs baseline, -83% alloc bytes**).
- `notch_open_anim_frame`: **651 µs (215.9 KiB/op) → 183 µs (27.2 KiB/op)** (**3.0× faster vs baseline, -88% alloc bytes**).
- `status_notch_anim_frame`: **82 µs (19.2 KiB/op) → 50 µs (7.8 KiB/op)** (**1.64× faster, -59% alloc bytes**).
- `open_pill_menu`: **6,099 µs (1,227 KiB/op) → 3,006 µs (214 KiB/op)** (**2.2× faster vs baseline, -83% alloc bytes**).
- `enter_drag_mode`: **5,580 µs (1,279 KiB/op) → 2,226 µs (260 KiB/op)** (**2.5× faster vs baseline, -79% alloc bytes**).
- `scroll_step_frame` allocs: **777.3 → 271.0 KiB/op (-65%)**.
- `hover_card_frame` allocs: **585.0 → 78.8 KiB/op (-87%)**.
- **Visual pixel verification** (at 2.0× scale against `docs/screenshots/shelf/*.png`):
  - `01_history_dark.png`: 144 pixels differ (**0.0127%**), max RGB delta **6/255**, `ge10 = 0`, exclusively on the two bottom circular corners (SDF circle vs zeno cubic approximation).
  - `58b_preview_hiding_60ms.png` (mid-fade): 234 pixels (**0.0065%**), max RGB delta **9/255**, `ge10 = 0` (no fade seam).
  - `60_notch_received.png`: 178 pixels (**0.1558%**), max RGB delta **16/255** (0.4 px integer rounding on `10.8px` StatusNotch flare).

---

### Change 3 (`f3fa353`): On-demand `ShelfCard` hover overlay/star, static compile-time `FileGlyph` paths, native `SendRing` `ArcTo`, and `StatusNotch` fallback animation gating

**Files**: `ui/card.slint`, `ui/icons.slint`, `ui/send_status.slint`, `ui/status_notch.slint`

What changed:
1. **`ShelfCard` (`ui/card.slint`)**: Moved `overlay-op` and `star-op` animations to `ShelfCard` and guarded `overlay` (`if root.show-actions || root.overlay-op > 0`) and `star` (`if root.show-actions || data.favorite || root.star-op > 0`). Resting non-favorited cards no longer instantiate 3–4 `OverlayButton`s, 3–4 `TouchArea`s, and 3–4 `Path` icons (`TrashIcon`, `CopyIcon`, `SaveIcon`, `StarIcon`), while keeping the exact 140 ms fade-in/fade-out hover animation.
2. **`FileGlyph` (`ui/icons.slint`)**: Replaced the single `Path` with a 12-way runtime `commands:` ternary (which forced Slint to emit `PathData::Commands(SharedString)` and invoke `lyon_extra::PathParser` at runtime on every file card render) with 12 mutually-exclusive conditional `Path`s using compile-time static string literals (`PathData::Events`).
3. **`SendRing` (`ui/send_status.slint`)**: Replaced runtime SVG string formatting (`"M 12 2 A 10 10 0 " + ...`) with native Slint `MoveTo` + `ArcTo` elements.
4. **`StatusNotch` (`ui/status_notch.slint`)**: Gated `fallback-progress` / `fallback-tick` on `!root.motion-driven` so toggling `shown` while DWM `StatusNotchMotion` drives the window never runs redundant parallel Slint animation timers.

**Measured result (vs Change 2 / vs Baseline)**:
- `2_open_500_rendered` `app_live`: **2,049.3 → 1,996.5 KiB (-52.8 KiB, -387 allocs; -145.9 KiB / -1,223 allocs vs baseline)**; Private WS **5.65 MiB** (vs 6.34 MiB baseline, **-0.69 MiB**).
- `scroll_step_frame`: **2,486 µs → 1,492 µs** (**1.9× faster vs 2,831 µs baseline**, 239 KiB/op vs 784 KiB/op).
- `hover_card_frame`: **2,275 µs → 1,233 µs** (**1.75× faster vs 2,159 µs baseline**, 86.8 KiB/op vs 590 KiB/op).
- `open_card_menu`: **5,915 µs → 3,132 µs** (**2.17× faster vs 6,788 µs baseline**).
- `enter_card_send`: **5,711 µs → 2,927 µs** (**1.95× faster vs 5,714 µs baseline**).
- `open_about`: **4,494 µs → 2,400 µs** (**2.44× faster vs 5,848 µs baseline**).
- `notch_open_anim_frame`: **183 µs → 61 µs** (**9.1× faster vs 556 µs baseline**).
- `start_add_category`: **416 µs → 360 µs** (**1.63× faster vs 586 µs baseline**).

---

### Change 4 (`e0ceb7e`): Skip minute-tick `sync_visible_cards` rebuild when no visible timestamp/TTL changed

**Files**: `src/lib.rs`

What changed:
- In `ShelfController::resume()`'s `refresh_timer`, crossing a minute boundary (`minute != last_minute`) previously called `sync_visible_cards(&window)` unconditionally, rebuilding all visible card rows and triggering a full redraw (~4,500 allocs / ~868 KiB) even when all visible cards were >1 h old or unchanged.
- Added `visible_timestamps_changed(&window)` to check only the visible window (typically ~8 cards) before rebuilding.

---

## 4. What We Tried and Rejected

1. **`SLINT_INLINING=true` (Slint compiler component inlining)**:
   - Tested with a forced release rebuild of `cloudwind-shelf-ui`.
   - `out/app.rs` grew from ~7.47 MiB → **8.48 MiB**; `ui_tree_perf.exe` grew by **+100.9 KiB** (`11,836,416 → 11,937,280 B`).
   - Heap savings were negligible: **-6.3 KiB** open (`1,996.5 → 1,990.2 KiB`), **-1.9 KiB** closed (`667.2 → 665.3 KiB`).
   - Process Private Bytes stayed flat/slightly higher (`3.38 → 3.41 MiB`) and menu/about frame times regressed slightly due to instruction cache footprint (`open_card_menu` 3.13 → 5.51 ms, `open_about` 2.40 → 3.90 ms).
   - **Decision**: Rejected; kept default `SLINT_INLINING=false`.
2. **`compat-1-18` feature in `Cargo.toml`**:
   - Verified in `slint-1.19.1/Cargo.toml` that `compat-1-18 = []` is an empty no-op marker with zero runtime or binary impact. Left as-is.
3. **Flushing Slint repeaters via `visit_items` (`item_tree.rs`)**:
   - Initially tried `visit_items` in `suspend()`, which only saved 1.2 KiB (28 allocs) because `visit_dynamic_children` does not call `Repeater::ensure_updated`. Replaced with `ensure_item_tree_instantiated(&root)`, which freed **1,586 KiB** and **6,077 allocs**.
4. **Zero-overlap `16×16` `Notch` flare `Path`s**:
   - Verified via pixel diff on `60_notch_received.png` that when `flare` is fractional (`10.8px` on `StatusNotch`), `path.rs` truncates `path_width as usize` while `Rectangle` rounds `x`, creating a 1-px vertical seam (`d=17/255`). Replaced with `17×16` overlap tab, eliminating the flare seam with `ge10 = 0` on mid-fade screenshots (`58b_preview_hiding_60ms.png`).

---

## 5. Remaining Opportunities (including other sessions' areas)

1. **Open-idle `refresh_timer` polling at 8.3 Hz (cross-session: Session A + C + D)**:
   - While open and idle, `ShelfController::resume()` runs a 120 ms `refresh_timer` (**83 wakeups / 10 s**, ~3 allocs/tick) solely because `ItemStore::subscribe()` and `ShelfApi::subscribe_devices()` return bare `Receiver`s without wake hooks.
   - Wiring `subscribe_with_wake` (which `SqliteStore` already has!) into `ItemStore` / `ShelfApi` to post `slint::invoke_from_event_loop` + a 60 s timer for timestamps would drop **open-idle wakeups from 83 / 10 s → 0 / 10 s**.
2. **Slint software renderer `Path` mask caching (Session B)**:
   - `i-slint-renderer-software` allocates and zeno-rasterizes every visible `Path` (`icons.slint`, `FileGlyph`, `AboutSlintBadge`) on every dirty frame with no caching. Fixing `Notch` eliminated the 489 KiB/frame gorilla; `AboutSlintBadge` (~89 KiB/frame while About is open) and `FileGlyph` (~14.4 KiB/file card/frame) remain smaller contributors.
3. **Closed-state font/glyph globals (~326 KiB in headless; larger in real agent) (Session A)**:
   - After `flush_item_tree` on `suspend()`, only ~326 KiB of live heap remains in headless mode (above the 339.5 KiB FakeStore), mostly Slint's global `fontique`/`parley` font collection and glyph cache + `ShelfWindow` (~27 KiB).

---

## 6. Status & Next Steps (in progress)

- [x] Baseline 3-run release measurements (`--idle-secs 10`) recorded.
- [x] Change 1 (`990faec`), Change 2 (`08994f2`), Change 3 (`f3fa353`), Change 4 (`e0ceb7e`) implemented, unit/integration tested (`cloudwind-shelf-ui`), and committed.
- [x] Slint compiler options (`SLINT_INLINING`, `compat-1-18`) evaluated and documented.
- [ ] Record final 3-run (`--idle-secs 10`) benchmark table from `task-262` into this doc.
- [ ] Run full workspace test suite: `cargo test --workspace --features cloudwind-agent/shelf --no-fail-fast`.
- [ ] Run full ~130-PNG screenshot diff sweep (`CLOUDWIND_SHOTS_DIR`) to confirm zero unexpected visual diffs across all states.
