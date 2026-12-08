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

## Part 2: process-level memory

All numbers below are on top of sessions B–E (`claude/clever-noether-4ty5oc` merged into this
branch), which already cut the open state (C's bounded card model). Same harness, release
builds, `--ablate`. "Before" is the merged code without this session's changes
(`target-exp/base`), "after" is this branch; 5 runs each, back to back. Medians [min–max], MiB.
Raw: [results/final-before](results/final-before/summary.md),
[results/final-after](results/final-after/summary.md). Exploration runs (3 runs, one change at a
time): `results/m-*` (merged code) and `results/alloc-*`, `results/exp-optres` (pre-merge).

### Result

| State | Items | Private bytes before | Private bytes after | Δ |
| --- | ---: | ---: | ---: | ---: |
| idle, never opened | 0 | 3.32 [3.26–3.33] | 3.21 [3.19–3.22] | −0.11 |
| idle, never opened | 500 | 4.06 [3.97–4.13] | 3.73 [3.73–3.74] | −0.33 |
| idle, never opened | 5,000 | 5.83 [5.72–5.90] | 5.35 [5.34–5.37] | −0.48 |
| first open | 500 | 6.67 [6.65–7.01] | 6.23 [6.20–6.70] | −0.44 |
| first open | 5,000 | 8.31 [8.00–8.68] | 7.71 [7.69–8.12] | −0.60 |
| after search (TSF loaded) | 500 | 10.70 [10.60–10.98] | 10.26 [10.07–10.36] | −0.44 |
| preview open | 5,000 | 16.28 [15.79–17.76] | 15.13 [15.01–17.06] | −1.15 |
| **closed after 20 cycles** | 0 | 6.83 [6.78–6.91] | 6.44 [6.39–6.51] | −0.39 |
| **closed after 20 cycles** | 500 | 10.90 [10.54–11.43] | **7.95** [7.90–8.13] | **−2.96 (−27%)** |
| **closed after 20 cycles** | 5,000 | 11.83 [11.54–12.35] | **7.87** [7.82–8.21] | **−3.97 (−34%)** |
| closed, after the notch | 5,000 | 11.80 [11.51–12.32] | 7.83 [7.79–8.19] | −3.98 |

- Closed-state ranges don't overlap. After 20 cycles the closed shelf at 5,000 items now holds
  less committed memory than the old first open.
- Peak commit (500): 15.93 → 15.49. Threads after close: 29 → 27–28 (Windows thread-pool workers; they
  vary from run to run; none of our threads changed).
- Private and total working set after close are **0.1–0.25 MiB higher** (e.g. 5,000 items:
  private WS 0.95 → 1.21, total WS 3.02 → 3.36). The segment heap keeps a little more of its
  metadata resident after the working-set trim. It is the only metric that got worse, and it is
  small next to the −3 to −4 MiB commit.
- Timings: no change outside noise at 0/500/5,000. Warm open → first frame p50 3.83 → 3.72 ms
  (500) and 4.70 → 4.68 (5,000); open settled 286.7 → 286.3 / 287.0 → 288.7; scroll frame p95
  3.49 → 3.39 / 3.48 → 3.44; hide → hidden 129.6 → 130.3 / 128.7 → 129.7; idle frames 0 / 0.
  `search_key_to_frame` and `cold_open_first_frame` vary ±3 ms between runs of the same build
  (see min–max in the summaries); their medians moved both ways.

### The three changes

1. **Segment heap** (`crates/cloudwind-agent/build.rs`: the exe manifest now has
   `<heapType>SegmentHeap</heapType>`; the exe had no manifest before). Every heap in the process
   (ours, SQLite's, the system DLLs') becomes a segment heap, which decommits freed pages instead
   of keeping them committed like the NT heap's free lists, and serves medium/large blocks from
   reusable segments instead of `VirtualAlloc` per block. Measured alone (merged code, 3 runs):
   closed after 20 cycles −2.25 MiB (500), −1.91 MiB (5,000); first open −0.6 MiB; preview open
   −1.2 MiB (500).
   - **150% scale.** Session B found Slint's software renderer allocates and frees a ~520 KB
     path mask every frame that draws the notch at 150%, which the NT heap sends straight to
     `VirtualAlloc`/`VirtualFree` (above its large-block threshold). This display is 100%, and
     the shelf takes its scale from the monitor, so I measured it with B's headless
     `render_bench` at scale 1.5: the same binary with and without a side-by-side
     `render_bench.exe.manifest` asking for the segment heap, 4 interleaved pairs of 20 runs.
     Segment heap medians were lower in every pair: open spring 873–878 → 859–862 µs (−2%),
     hover 218–220 → 209–211 µs (−4%), idle redraw 201–225 → 188–200 µs (−8%), wheel scroll
     1132–1296 → 1141–1268 µs (noise). That fits "page faults per frame removed" and is a few
     percent, as B estimated.
2. **`HeapOptimizeResources` in `trim_memory`** (`runtime.rs`). `trim_memory` already called
   `HeapCompact` on the default heap only. `HeapSetInformation(NULL, HeapOptimizeResources)`
   asks every heap in the process to decommit its free memory. Alone on the NT heap: −1.17 MiB
   (500) / −1.06 MiB (5,000) after close, no timing change. It runs only where `trim_memory`
   already ran (hide, idle trims, maintenance).
3. **SQLite page cache released on hide** (`ItemStore::release_memory`, implemented by
   `SqliteStore` with `sqlite3_db_release_memory`; `finish_hide` calls it after
   `controller.suspend()`). The shelf's one connection keeps up to 2 MiB of pages in its cache.
   Alone: −1.69 MiB (500) / −2.32 MiB (5,000) after close. The next open reads the pages it
   needs from the OS file cache: warm open → first frame and the ablation reopen did not get
   slower (warm p50 4.17 → 4.24 ms at 500, 6.54 → 4.23 at 5,000).

Together they overlap (all three return the same freed heap pages in part), hence −3 to −4 MiB
rather than the sum.

### Rejected

- **mimalloc (v3, `libmimalloc-sys` 0.1.49)** as the global allocator (pre-merge, 3 runs). Default
  options: +11.5 MiB private at startup and +32 MiB after close (arenas reserve and commit
  eagerly, and it only serves Rust allocations, so SQLite and Windows still use the NT heap).
  Tuned (`purge_delay=0`, `arena_eager_commit=0`, `page_commit_on_demand=1`,
  `arena_reserve=4 MiB`): still +3.3 to +4.8 MiB, and cold open at 5,000 went 54 → 104 ms. The
  segment heap gets the per-frame reuse B wanted without either cost. The experiment feature and
  dependency were removed.
- **Dropping the hidden window and Slint tree on hide** (`--ablate`, probe `DROP_WINDOW`). With
  C/D's changes the hidden window holds almost nothing: dropping it saves 0.05–0.14 MiB, and the
  next open has to rebuild it (first frame 6.3–7.2 ms at 5,000 vs 4.7 ms for a warm open). Not worth
  it; the window stays.
- **Fewer threads.** 10 named agent threads commit 28–44 KiB of stack each (reserve doesn't
  count): ~0.35 MiB total. Merging them is a refactor of the runtime for ~0.1–0.2 MiB. The other
  threads after the first open belong to Windows (TSF/`MSCTF`, `combase`, `shcore`, ntdll
  thread-pool workers) and aren't ours to stop.
- **Fonts.** fontique's DirectWrite system collection maps font files (`mapped`, shared, not
  private) and keeps a family name map of ~30 KiB live. Nothing worth changing.
- **Memory priority / EcoQoS.** `MemoryPriority` only changes which pages the OS evicts first
  under pressure (our working set is already trimmed to ~1 MiB when hidden), and EcoQoS on the
  UI thread risks the instant hover-open. Neither shows up in this harness, so not done.
- **SQLite `cache_size` / `mmap_size`.** Releasing the cache on hide gets the closed-state memory
  without making open-state queries slower; mmap is off (default) and would only move pages
  from private to mapped.

### Where the rest of the closed memory is (500 items, ~8 MiB private)

Allocation trace on the pre-merge code (`exp-alloc-trace`, see [HARNESS.md](HARNESS.md)):

- **Live Rust heap after close is ~1.4 MiB**; most of the rest is Windows DLL state loaded by the
  first open (TSF for the search field, the shell imaging stack for previews, DirectWrite),
  thread stacks (~0.85 MiB) and written image pages (~1.2 MiB).
- Rust, by crate: `i_slint_core` ~650 KiB (in the pre-merge code 330 KiB of that was 5 decoded
  card/icon images kept after hide; C's artwork LRU is now dropped on hide), parley/harfrust
  shaping ~320 KiB, Slint's glyph cache (`clru`, up to 1 MiB, never freed, no API) 52 KiB here,
  fontique 38 KiB, rustls server config 31 KiB.

## What to test by hand

- **Everything, lightly, with the segment heap.** It changes every heap in the process (ours,
  SQLite, Windows DLLs, Slint). No crashes or behaviour changes are expected, but run the usual
  flows once: hover-open (must stay instant), hotkey open, scroll, search with an IME, preview
  and zoom, drag out and drag to Quick Send, phone transfer, tray menu.
- **150% / 175% display scale**: open/close and hover should feel the same or slightly smoother.
- **Reopen after a long idle**: the SQLite cache is now released on hide, so the first open after
  a hide reads pages from the OS file cache (or disk, if Windows dropped them). Measured no
  slower here; worth a glance on a cold machine.

## What's left (all sessions)

1. **Search focus loads TSF for the life of the process** (+9–11 threads, ~+3 MiB private,
   +16 MiB total WS; 0 items: 4.71 → 7.45 MiB). Hover-open focuses search, so every user pays it
   on the first open. Deferring focus until the user types would avoid it for mouse-only users,
   but that is a behaviour change to the hover path (session E / owner). **Done 2026-12-08:**
   hover-open no longer takes focus (see `docs/HOVER_TRIGGER.md` → *Keyboard focus*).
2. **Preview decode via the Shell thumbnail stack** (`windowscodecs`, `thumbcache`, `urlmon`,
   `PROPSYS`) leaves ~+4 MiB private while the preview is open and its DLLs loaded afterwards
   (session C noted a pixel-identical replacement decoder is the blocker).
3. **Slint's glyph cache and per-open shaping caches** (Slint upstream; up to 1 MiB, no API to
   clear on hide).
4. **Slint path mask per frame** (session B's upstream patch): the segment heap removes the
   `VirtualAlloc` part, the allocation and re-raster remain.
