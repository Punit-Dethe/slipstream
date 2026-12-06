# K: the closed state (attribution and fixes)

Session K of the 1.1 optimisation phase ([PLAN.md](PLAN.md)). Method and harness:
[HARNESS.md](HARNESS.md), [STRESS_BENCH.md](STRESS_BENCH.md), and
[CROSS_PLATFORM.md](CROSS_PLATFORM.md).

Host: Windows 11 Pro x64, Intel Core i5-14600KF, Rust 1.96.0 MSVC release builds (`--features shelf`).
All measurements use scratch profiles under `%TEMP%`, random 49xxx loopback ports, and a private
Windows desktop so the user's real config, desktop, mouse, and focus are untouched.

---

## Executive summary

1. **Why never-opened was much higher than closed-after-use (e.g. `5.39 MiB` vs `1.00 MiB` private WS on `library-2000`):**
   - Startup called `trim_memory()` prematurely (once inside `tray::run` before `refresh_inputs` and
     once at `t = 0` of the `maintenance` thread) while `shelf-runtime`'s initial `store.sweep()` /
     `store.maintain_idle()` and `shelf-services`'s `pending_thumbnail_jobs` were still running.
   - Neither `shelf-runtime` nor `shelf-services` ever called `SqliteStore::release_memory()` or
     `trim_memory()` after startup or after background bursts, leaving SQLite's up-to-2 MiB page cache
     (`2.18 MiB` in 503 × ~4.4 KiB heap blocks on `library-2000`) and all startup DLL/heap working-set
     pages resident until the shelf was opened and hidden.
   - On `library-2000` (`Ready`), the 36 non-image `Kind::File` items with `thumb IS NULL` fall back
     to Windows Shell thumbnails during startup recovery, loading 24 extra Shell/COM/imaging DLLs,
     3 OS threads, and `2.38 MiB` of permanent Shell private allocations (`+4.2 MiB` committed even
     before the shelf is ever opened).
2. **Fix 1 — Settled-startup and post-burst closed-state release (`02062f8`):**
   - Coordinated idle release (`store.release_memory()` + `trim_memory()`) in shared `Runtime` via
     RAII `BackgroundWorkGuard`s across startup, `shelf-runtime` sweeps, `shelf-services` captures,
     thumbnail backlog/jobs, link previews, LAN transfers, and the status notch. Runs once all work
     is quiet for `2.5 s` while the shelf is closed; cancelled immediately if the shelf opens.
   - **Never-opened (`idle_closed_5s`) Private WS dropped to `0.27–0.40 MiB`** across all tested
     libraries (`1.24 → 0.40 MiB` at 60 items, `1.90 → 0.40 MiB` at 500 items, **`5.39 → 0.27 MiB`**
     on `library-2000` `Ready`, with Total WS `24.70 → 0.55 MiB` and Private bytes `9.53 → 7.32 MiB`).
   - **First hover-open stayed instant:** `5.35 → 5.47 ms` (60 items), `5.08 → 6.24 ms` (500 items),
     `6.84 → 7.67 ms` (`library-2000` `Ready`).
   - **Closed capture burst (20 items: 5 images + 5 links + 10 texts) settles cleanly back to idle:**
     `2.34 → 0.80 MiB` private WS (60 items) and `3.87 → 0.70 MiB` (`library-2000` `Ready`).
3. **Why Task Manager "Memory" (Private WS) moves between `<1 MB` and `~2 MB` at idle:**
   - A 70-second 1 Hz idle trace on 60 items (`hover_open_enabled = true`) reproduced the exact
     `0.80 ↔ 2.07 MiB` sawtooth: every 60 s (`RETENTION_INTERVAL`), `shelf-runtime` unconditionally
     runs `store.sweep()` and `store.maintain_idle()` (6 SQLite queries + WAL checkpoint + orphan blob
     scan) even when zero items changed, faulting `+0.60–0.90 MiB` Private WS (`+1.6–2.1 MiB` Total
     WS). Seconds later, `trim_memory()` drops Private WS back to `~0.10 MiB`, and idle wakeups
     (`hover-zone` 150 ms, `hot-zone` 500 ms, `shelf-services` 5 s, plus Windows threadpool worker
     exits running `DLL_THREAD_DETACH`) fault back `0.80–1.47 MiB` where it stays flat until the next
     60 s tick.
4. **Where the closed-state memory lives:**
   - **Live Rust heap is tiny:** only **`172 KiB`** never-opened (of which `64 KiB` is `outbox-stage`'s
     permanent staging buffer) and **`459 KiB`** closed-after-use (`6.3%` of the `7.11 MiB` private
     commit). Almost all remaining closed-after-use commit is Windows OS state loaded by TSF/DirectWrite
     on first open (`~1.83 MiB` non-Rust heap, `~1.07 MiB` segment-heap overhead, `~1.23 MiB` DLL
     RW/WRITECOPY pages across 66 modules, `~0.78 MiB` thread stacks across 28 threads, `~0.32 MiB`
     other private `VirtualAlloc`, and `~1.44 MiB` OS COW/relocation commit charge).

---

## Measurement tooling additions

To attribute both **Private Bytes (commit)** and **Private Working Set** accurately without
measurement distortion, `crates/cloudwind-agent/src/perf_probe.rs` and
`crates/cloudwind-agent/examples/shelf_perf.rs` (diagnostic-only; inactive unless
`CLOUDWIND_PERF_PROBE` is set) were extended with:

- **Pre-`HeapWalk` `K32QueryWorkingSetEx` snapshot** in `write_memdump`: queries per-page `Valid`
  and `Shared` flags across every `MEM_COMMIT` region *before* `HeapWalk` touches heap pages,
  giving exact Private WS and Total WS per category, per thread stack, and per module. Self-check
  against `PROCESS_MEMORY_COUNTERS_EX2.PrivateWorkingSetSize` matches within `4–60 KiB` (the dump's
  own scratch vector).
- **`PAGE_WRITECOPY` accounting (`image_wc_kib`)** alongside written `PAGE_READWRITE` (`image_rw_kib`).
- **`CAPTURE_BURST` (`--capture-burst`)**: injects 20 captures (5 × 640×400 images, 5 links, 10 texts)
  through `execute_owned_capture` while closed, sampling immediately (`capture_burst_raw`) and after
  settling (`capture_burst_settled`).
- **`--idle-watch <secs>`**: records 1 Hz `idle_timeline.csv` (`PrivateUsage`, `PrivateWorkingSetSize`,
  `WorkingSetSize`, threads, handles, CPU) while closed and idle.
- **`--skip scroll`**: allows fast closed-state + cold-open measurement on `D:\SlipstreamBench\library-2000`
  without running the 15-minute 2,676-page scroll stress pass.

---

## Attribution: where every MiB lives

### 1. Whole-process breakdown (Private Bytes and Private WS)

All memory figures in KiB (and MiB in parentheses). Measured on release `cloudwind-app.exe` (60 items)
and `cloudwind.exe` (`library-2000` `Ready`) after Fix 1 (`02062f8`), using pre-`HeapWalk`
`QueryWorkingSetEx` + `VirtualQuery` + `HeapWalk` + `exp-alloc-trace` (live Rust heap measured in a
separate `exp-alloc-trace` run with the `write_memdump` buffer subtracted).

| Category | 60 items: Never opened (settled) | 60 items: Closed after use | 60 items: After capture burst (settled) | `library-2000` Ready: Startup (untrimmed) | `library-2000` Ready: Never opened (settled) | `library-2000` Ready: Closed after use |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| **Total Private Bytes (`PrivateUsage`)** | **3,215 (3.14 MiB)** | **7,281 (7.11 MiB)** | **7,301 (7.13 MiB)** | **10,076 (9.84 MiB)** | **7,537 (7.36 MiB)** | **10,762 (10.51 MiB)** |
| — Heap committed (`heap 0..5`) | 1,200 (1.17 MiB) | 3,420 (3.34 MiB) | 3,456 (3.38 MiB) | 4,520 (4.41 MiB) | 1,972 (1.93 MiB) | 3,884 (3.79 MiB) |
| &nbsp;&nbsp;• *Live Rust heap (`exp-alloc-trace`)* | *172 (0.17 MiB)* | *459 (0.45 MiB)* | *465 (0.45 MiB)* | *n/a* | *n/a* | *n/a* |
| &nbsp;&nbsp;• *Live C / OS / SQLite heap* | *755 (0.74 MiB)* | *1,870 (1.83 MiB)* | *1,945 (1.90 MiB)* | *3,507 total busy* | *1,451 total busy* | *2,760 total busy* |
| &nbsp;&nbsp;• *Segment heap metadata / slack* | *273 (0.27 MiB)* | *1,091 (1.07 MiB)* | *1,046 (1.02 MiB)* | *1,013 (0.99 MiB)* | *521 (0.51 MiB)* | *1,124 (1.10 MiB)* |
| — Thread stacks committed | 484 (0.47 MiB) | 800 (0.78 MiB) | 796 (0.78 MiB) | 584 (0.57 MiB) | 584 (0.57 MiB) | 840 (0.82 MiB) |
| — DLL / exe data pages (RW + WC) | 732 (0.71 MiB) | 1,260 (1.23 MiB) | 1,260 (1.23 MiB) | ~1,020 (1.00 MiB) | ~1,020 (1.00 MiB) | ~1,460 (1.43 MiB) |
| — Other private `VirtualAlloc` | 192 (0.19 MiB) | 324 (0.32 MiB) | 316 (0.31 MiB) | 2,652 (2.59 MiB) | 2,652 (2.59 MiB) | 2,744 (2.68 MiB) |
| — Unclassified OS commit (COW relocs / shared-section private views) | ~607 (0.59 MiB) | ~1,477 (1.44 MiB) | ~1,473 (1.44 MiB) | ~1,300 (1.27 MiB) | ~1,309 (1.28 MiB) | ~1,834 (1.79 MiB) |
| **Total Private WS (`GetProcessMemoryInfo`)** | **307 (0.30 MiB)** | **1,024 (1.00 MiB)** | **829 (0.81 MiB)** | **6,236 (6.09 MiB)** | **276 (0.27 MiB)** | **952 (0.93 MiB)** |
| — Heap Private WS | 172 | 812 | 616 | 4,056 | 252 | 772 |
| — DLL / exe Private WS | 112 | 184 | 168 | 1,476 | 80 | 164 |
| — Other private `VirtualAlloc` Private WS | 32 | 52 | 56 | 468 | 40 | 40 |
| — Thread stacks Private WS | 20 | 40 | 44 | 232 | 24 | 40 |
| — Mapped files (`MEM_MAPPED`) Private WS | 0 | 0 | 0 | 0 | 0 | 0 |
| **Total WS (Private + Shareable)** | **952 (0.93 MiB)** | **3,297 (3.22 MiB)** | **2,611 (2.55 MiB)** | **32,225 (31.47 MiB)** | **563 (0.55 MiB)** | **3,164 (3.09 MiB)** |
| **Mapped files (`MEM_MAPPED` committed)** | 8,556 (8.36 MiB) | 59,712 (58.31 MiB) | 59,712 (58.31 MiB) | 10,256 (10.02 MiB) | 10,256 (10.02 MiB) | 60,288 (58.88 MiB) |
| **Loaded modules / Threads** | 39 DLLs / 17 thr | 66 DLLs / 28 thr | 66 DLLs / 27 thr | 63 DLLs / 19 thr | 63 DLLs / 19 thr | 88 DLLs / 27 thr |

Notes:
- Mapped files (`MEM_MAPPED`, `8.4 MiB` never-opened → `58.3 MiB` after open) are read-only shared
  OS mappings (DirectWrite system font files mapped after first open, NLS tables, SQLite `-shm`).
  They contribute **`0 KiB`** to Private Bytes and **`0 KiB`** to Private WS, and only `24–80 KiB`
  to Total WS after trim.
- On `library-2000` (`Ready`), the `2,652 KiB` in `Other private VirtualAlloc` is dominated by a
  single **`2,048 KiB`** block (`0x4cc0000`) plus `384 KiB` of `144/36/24 KiB` blocks allocated by
  the Windows Shell thumbnail stack (`thumbcache` / `WindowsCodecs` / `gdiplus`) when the 36
  non-image `Kind::File` items fall back to `shell_thumbnail` during startup recovery. After the
  settled trim, all `2,432 KiB` of those blocks have **`0 KiB` Private WS**, but they stay
  committed for the life of the process.
- Comparing `library-2000` `Ready` `startup` vs `idle_closed_5s` shows the exact effect of SQLite's
  page cache: `heap 0` `<=16K` allocations drop from `503 / 2,229.7 KiB` to `41 / 259.0 KiB`
  (**`−1,971 KiB`** live, **`−2,504 KiB`** heap commit) once `SqliteStore::release_memory()` runs.

### 2. Live Rust heap breakdown (`exp-alloc-trace`, 60 items)

Measured with `--features shelf,exp-alloc-trace` (`write_memdump`'s own `140–168 KiB` diagnostic
buffer excluded).

| Crate / subsystem | Never opened (KiB) | Closed after use (KiB) | After capture burst, settled (KiB) | What it holds |
| --- | ---: | ---: | ---: | --- |
| `i_slint_renderer_software` + `clru` | 0.0 | 82.2 | 82.2 | Slint vector glyph cache (`clru` table 52.0 KiB + 412 cached glyphs 30.2 KiB; bounded, no public clear API) |
| `i_slint_core` | 0.2 | 70.6 | 70.7 | Hidden `ShelfWindow` item tree, property bindings, `PartialRendererCache` (20.0 KiB) |
| `harfrust` | 0.0 | 67.2 | 67.2 | Cached OpenType shaping tables (loaded on first open) |
| `outbox-stage` (`BaseThreadInitThunk`) | 64.4 | 64.4 | 64.4 | Permanent `STAGE_BUF_SIZE` (`64 KiB`) streaming buffer allocated on startup by `outbox-stage` thread |
| `cloudwind_agent` | 35.8 | 52.5 | 55.8 | `ShelfServices` channels/state (14.3 KiB), `ShelfSync` (11.1 KiB), `Runtime`, `Lan`, `PairedDevices`, `DropStore` |
| `fontique` | 32.1 | 38.2 | 38.2 | DirectWrite `FamilyNameMap` (30.0 KiB) + `Collection` |
| `rustls` | 31.4 | 31.4 | 31.4 | TLS `ServerConfig` + ECDSA signing key + compression cache |
| `parley` + `parley_engine` | 0.0 | 24.9 | 24.9 | Text layout engine state |
| `cloudwind_shelf_ui` | 2.6 | 13.2 | 13.3 | `Win32Platform` + `ShelfController` shell (models & artwork LRU are empty while suspended) |
| `muda` + `tray_icon` | 3.1 | 3.1 | 3.1 | System tray icon & native popup menu |
| `cloudwind_shelf_core` + `rusqlite` | 0.6 | 4.2 | 5.8 | `SqliteStore` wrapper & subscriber channel |
| Other (`swash`, `read_fonts`, `pem`, `zeno`, `slint`, `cloudwind_platform`, `serde`) | 2.0 | 7.5 | 7.5 | Misc small structs |
| **Total live Rust heap** | **172.2 KiB** | **459.4 KiB** | **464.5 KiB** | **Only 5.4% (never-opened) / 6.3% (closed-after-use) of process commit** |

### 3. Per-thread stack breakdown (60 items)

| Thread | Owner / start module | Purpose | Reserve (KiB) | Commit: never-opened (KiB) | Commit: closed-after-use (KiB) | PWS: closed-after-use (KiB) |
| --- | --- | --- | ---: | ---: | ---: | ---: |
| `main` | `cloudwind-app.exe` | Win32 UI loop, tray, hotkey, hot zone, Slint | 1,024 | 48 | 120 | 12 |
| `shelf-runtime` | `cloudwind-app.exe` | Retention sweep, idle DB maintenance, phone presence | 2,048 | 44 | 44 | 0 |
| `shelf-services` | `cloudwind-app.exe` | Clipboard watcher, thumbnail backlog, link previews | 2,048 | 36 | 36 | 0 |
| `shelf-thumbnails` | `cloudwind-app.exe` | Background thumbnail decode/encode worker | 2,048 | 36 | 36 | 0 |
| `shelf-compositor` | `cloudwind-app.exe` | DWM compositor frame clock (`DwmFlush`) | 2,048 | 32 | 36 | 4 |
| `shelf-sync-wake` | `cloudwind-app.exe` | Store event → shared-category sync wakeup | 64 | 28 | 28 | 0 |
| `outbox-stage` | `cloudwind-app.exe` | PC→phone file staging & SHA-256 worker | 256 | 28 | 28 | 0 |
| `lan-srv` | `cloudwind-app.exe` | Direct LAN TLS `accept()` loop | 256 | 28 | 28 | 0 |
| `web-ui` | `cloudwind-app.exe` | Localhost API `accept()` loop for desktop app | 256 | 28 | 28 | 0 |
| `maintenance` | `cloudwind-app.exe` | Periodic drop/outbox expiry & settled idle release | 256 | 28 | 28 | 0 |
| `shelf-hover-zone` | `cloudwind-app.exe` | Adaptive edge-hover cursor poller (150 ms idle) | 128 | 28 | 28 | 4 |
| *Subtotal: 11 Slipstream threads* | | | *10,432* | **364** | **440** | **20** |
| Windows threadpool (5 → 12 threads) | `ntdll.dll` | OS async I/O, timer & COM/TSF pool workers | 1,024 ea | 100 | 240 | 4 |
| COM MTA/STA host (1 thread) | `combase.dll` | OLE drag-drop / COM runtime | 1,024 | 20 | 20 | 0 |
| Text Services / Shell (4 threads, after open) | `msctfmonitor`, `MSCTF`, `msvcrt`, `shcore` | Loaded by Windows TSF on first keyboard focus | 1,024 ea | — | 100 | 16 |
| *Subtotal: Windows OS threads* | | | | **120** | **360** | **20** |
| **Total threads** | | | | **17 thr / 484 KiB** | **28 thr / 800 KiB** | **40 KiB** |

Note: Four Slipstream threads (`shelf-runtime`, `shelf-services`, `shelf-thumbnails`,
`shelf-compositor`) use the default `2,048 KiB` stack reserve, but reserve does not count against
Private Bytes or Private WS; Windows only commits the `32–44 KiB` actually touched.

### 4. Loaded DLLs / image data pages

- **Never-opened (60 items, 39 modules):** `568 KiB` written RW + `164 KiB` WRITECOPY = `732 KiB`
  commit; only **`112 KiB` Private WS** resident after settled trim (`ntdll` 28K, `user32` 24K,
  `KERNELBASE` 20K, `cloudwind-app.exe` 16K, `comctl32` 12K, `KERNEL32` 12K — every other DLL is
  `0 KiB` Private WS!).
- **Closed after use (60 items, 66 modules):** `992 KiB` written RW + `268 KiB` WRITECOPY =
  `1,260 KiB` commit; only **`184 KiB` Private WS** resident after trim (`user32` 28K, `ntdll` 28K,
  `KERNELBASE` 20K, `cloudwind-app.exe` 16K, `CoreMessaging` 16K, `DUser` 12K, `comctl32` 12K,
  `ucrtbase` 12K, `KERNEL32` 12K, `CoreUIComponents` 8K, `msvcrt` 8K, `Windows.UI.Core.TextInput` 4K,
  `MSCTF` 4K, `msctfmonitor` 4K). The 27 DLLs added on first open are almost entirely Windows TSF /
  TextInput / CoreUI / D3D11 + WARP (`D3D10Warp.dll` alone adds `96 KiB` RW commit, `0 KiB` PWS).
- **`library-2000` (`Ready`, never-opened, 63 modules):** adds 24 Shell/imaging DLLs (`Windows.Storage`,
  `iertutil`, `urlmon`, `WindowsCodecs`, `MrmCoreR`, `gdiplus`, `Windows.UI`, `PROPSYS`,
  `thumbcache`, `policymanager`, `StateRepository*`, etc.) from the 36 file-reference thumbnails.

### 5. Why Task Manager "Memory" (Private WS) moves between `<1 MB` and `~2 MB` at idle

A clean (non-memdump) 70-second 1 Hz idle trace on 60 items (`--hover-open --activate --idle-context
--capture-burst --idle-watch 70`, with the real hover watcher enabled) captured the exact cycle:

| Elapsed (s) | Private bytes (MiB) | Private WS (MiB) | Total WS (MiB) | Threads | What happened |
| ---: | ---: | ---: | ---: | ---: | --- |
| `0–14` | `7.07–7.08` | `0.80 → 0.86` | `2.53 → 2.59` | 26 | Steady after settle; `hover-zone` (150 ms) & `hot-zone` (500 ms) touch ~60 KiB |
| `15` | `7.15` | **`1.76` (+0.90)** | **`4.65` (+2.06)** | `26 → 24` | `shelf-runtime`'s 60 s `idle_sweep` runs `store.sweep()` + `store.maintain_idle()` (even with 0 changes) + 2 OS threadpool threads exit |
| `17` | `7.04` | **`0.10` (−1.66)** | **`0.23` (−4.42)** | 24 | Idle release / 60 s `maintenance` trim drops cold WS |
| `18–21` | `7.04` | `0.81 → 0.87` | `2.60 → 2.68` | 24 | Normal idle wakeups (`hover-zone`, `hot-zone`, `shelf-services`, `msctfmonitor`) re-fault core pages |
| `22` | `7.00` | **`1.41` (+0.55)** | **`3.89` (+1.21)** | `24 → 23` | Another OS threadpool worker exits (`DLL_THREAD_DETACH` touches DLL data/heap pages) |
| `23–70` | `7.00–7.01` | **`1.41 → 1.48`** | **`3.89 → 3.96`** | 23 | Completely flat for 48 seconds until the next 60 s `idle_sweep` (which in the longer trace pushed Private WS to **`2.07 MiB`** at sec 68 before trimming back to **`0.86 MiB`** at sec 70) |

Root causes of the `<1 MB ↔ 2 MB` movement:
1. **`shelf-runtime`'s unconditional 60 s `idle_sweep`** (`RETENTION_INTERVAL`): wakes every 60 s
   and runs 6 SQLite queries + `PRAGMA wal_checkpoint(PASSIVE)` + orphan-blob directory scan even
   when the library has not changed and no item is due to expire, faulting `+0.6–0.9 MiB` Private WS
   (`+1.6–2.1 MiB` Total WS).
2. **`maintenance`'s unconditional 60 s `trim_memory()`** (and the idle release triggered by #1):
   periodically clears the working set down to `~0.1 MiB`, after which idle timers immediately fault
   back `~0.8 MiB`.
3. **One-time Windows threadpool worker exits** (`~15–30 s` after shelf hide) fault `+0.4–0.55 MiB`
   once via `DLL_THREAD_DETACH`, settling at `~1.45 MiB`.

---

## Fixes measured

### Fix 1: Settled-startup and post-burst closed-state release (`02062f8`)

**Change:** Replaced premature startup trims (`tray.rs`, `t = 0` of `maintenance`) with a shared,
platform-agnostic `Runtime` idle-release coordinator (`BackgroundWorkGuard` + `shelf_open` flag +
`2.5 s` quiet debounce serviced by the existing `maintenance` thread, so zero extra threads). When
startup or any background burst (clipboard capture, thumbnail backlog, link previews, LAN transfers,
retention sweeps, status notch) finishes and stays quiet for `2.5 s` while the shelf is closed, it
runs the same release step as hide (`SqliteStore::release_memory()` + `trim_memory()`). Opening the
shelf cancels any pending release immediately.

**Before → After** (release builds, 3 fresh processes each, `--hover-open --activate`, median [min–max]):

| Library | State | Private bytes (MiB) | Private WS (MiB) | Total WS (MiB) | First hover-open → frame (ms) |
| --- | --- | ---: | ---: | ---: | ---: |
| 60 items | `startup` (3 s) | `3.51 → 3.11` (`−0.40`) | `1.23 → 0.27` (`−0.96`) | `7.50 → 0.84` (`−6.66`) | — |
| 60 items | `idle_closed_5s` (8 s) | `3.19 → 3.11` (`−0.08`) | `1.24 → 0.40` (`−0.84`) | `7.53 → 1.13` (`−6.40`) | `5.35 [5.29–5.89] → 5.47 [5.42–6.47]` |
| 60 items | `notch_gone` | `6.99 → 6.94` (`−0.05`) | `1.10 → 0.75` (`−0.35`) | `3.46 → 2.44` (`−1.02`) | — |
| 500 items | `startup` (3 s) | `3.99 → 3.10` (`−0.89`) | `1.90 → 0.27` (`−1.63`) | `8.99 → 0.82` (`−8.17`) | — |
| 500 items | `idle_closed_5s` (8 s) | `3.68 → 3.10` (`−0.58`) | `1.90 → 0.40` (`−1.49`) | `8.99 → 1.13` (`−7.86`) | `5.08 [4.91–5.17] → 6.24 [5.66–6.39]` |
| 500 items | `open_cold` | `9.07 → 8.56` (`−0.51`) | `6.68 → 6.11` (`−0.57`) | `33.22 → 31.44` (`−1.77`) | — |
| `library-2000` `Ready` | `idle_closed_5s` (8 s) | **`9.53 → 7.32` (`−2.21`)** | **`5.39 → 0.27` (`−5.12`)** | **`24.70 → 0.55` (`−24.15`)** | `6.84 [6.81–7.24] → 7.67 [7.63–7.70]` |
| `library-2000` `Ready` | `open_cold` | `15.09 → 12.99` (`−2.10`) | `10.61 → 7.33` (`−3.28`) | `46.85 → 32.22` (`−14.64`) | — |
| `library-2000` `Ready` | `notch_gone` | `10.51 → 10.56` (`+0.05`) | `1.14 → 0.60` (`−0.54`) | `3.49 → 2.12` (`−1.38`) | — |

Post-capture-burst settle (20 captures while closed, clean non-memdump runs):
- **60 items:** `capture_burst_raw` `7.36 MiB` commit / `2.34 MiB` private WS → `capture_burst_settled` **`7.07 MiB` commit / `0.80 MiB` private WS**.
- **`library-2000` `Ready`:** `capture_burst_raw` `12.33 MiB` commit / `3.87 MiB` private WS → `capture_burst_settled` **`10.56 MiB` commit / `0.70 MiB` private WS**.

---

## Rejected / not pursued (and why)

Following the owner's guidance to keep changes low-risk and keep hover-open, hotkey, capture, and
phone receive instant:

- **Lazy / start-stop LAN TLS server (`rustls`):** `rustls` holds only **`31.4 KiB`** live Rust
  heap and `lan-srv` commits only `28 KiB` stack (`0 KiB` Private WS, `0 ctx/s` when idle). Stopping
  or delaying the listener risks missing instant phone receives for `~60 KiB` of commit.
- **Merging permanent agent threads (`lan-srv`, `web-ui`, `maintenance`, `shelf-runtime`,
  `shelf-services`, `shelf-sync-wake`, `shelf-compositor`):** each idle thread commits only
  `28–44 KiB` of stack and `0–4 KiB` of Private WS. Merging them adds architectural risk for
  `<0.15 MiB` commit and `~0 MiB` Private WS.
- **Delay-loading Windows DLLs:** `shell32`, `comctl32`, `user32`, `ole32` are needed at startup
  for the tray icon and OLE drag hot-zone; `dwrite` is needed on first open and sits at `0 KiB`
  Private WS while closed after trim. Delay-loading saves `0 KiB` Private WS and risks delaying
  first open.
- **Lazy `StatusNotchWindow` / `LinkPreviewer`:** already lazy (`StatusNotchWindow` is created on
  first notice and destroyed on retract; `LinkPreviewer` is only spawned when `link_preview_opt_in`
  is turned on).

## Remaining opportunities

1. **Skip unnecessary 60 s SQLite maintenance & no-op trims when clean (low-risk, next in Session K):**
   eliminates the `0.80 ↔ 2.07 MiB` 60-second Task Manager sawtooth when the shelf is closed and idle.
2. **Lazy `outbox-stage` worker & 64 KiB buffer (low-risk, next in Session K):** removes `64 KiB`
   live Rust heap (37% of never-opened Rust heap), `28 KiB` stack commit, and 1 permanent thread
   when no PC→phone send is in flight.
3. **File-item Shell thumbnail fallback at startup (Session J / thumbnailer area, out of scope here):**
   on libraries containing non-image `Kind::File` items with `thumb IS NULL` (like the 36 files in
   `library-2000`), startup recovery currently falls back to `cloudwind_platform::shell_thumbnail`,
   loading 24 Shell DLLs and `+4.2 MiB` permanent commit before the shelf is ever opened. Skipping
   eager Shell thumbnail recovery for non-image files (or deferring until those cards approach the
   viewport) would keep `library-2000` never-opened commit at `~3.1 MiB` instead of `7.3 MiB`.
4. **Windows TSF on first keyboard focus (~+3 MiB commit, +9–11 OS threads, +27 DLLs):** already
   investigated and documented in [F-tsf-edge.md](F-tsf-edge.md); Windows loads TSF on window
   activation and does not unload it.
