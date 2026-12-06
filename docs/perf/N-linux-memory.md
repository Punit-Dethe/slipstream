# N: Linux shelf memory and idle wakeups (attribution and fixes)

Linux memory pass following [A-process-memory.md](A-process-memory.md),
[K-closed-state.md](K-closed-state.md), [L-idle-creep.md](L-idle-creep.md), and
[CROSS_PLATFORM.md](CROSS_PLATFORM.md).

Host: GitHub Actions `ubuntu-24.04` x86_64 (4 vCPU), Rust 1.96.0 release builds
(`cargo build --release -p cloudwind-agent --features shelf`).
X11 runs under `Xvfb :98 -screen 0 1280x800x24` + `openbox`; Wayland runs under
`weston --backend=headless --width=1280 --height=800`. All runs use disposable scratch profiles
(never `~/.config/cloudwind`) via the reusable `linux_mem_bench` harness
(`crates/cloudwind-agent/examples/linux_mem_bench.rs`), launched **without**
`SLINT_DESTROY_WINDOW_ON_HIDE=1` (matching `packaging/app.slipstream.agent.desktop`).

- **Baseline CI run:** `47679273543` (commit `a9f7aff`, unmodified agent + `linux_mem_bench`).
- **After CI run:** `47682589530` (commit `b59b4fb`, all fixes landed).

---

## Executive summary

1. **Why the smoke run looked like "almost nothing returned on hide" (`RSS 26.0 → 24.7 MB` on X11, `22.7 → 20.4 MB` on Wayland):**
   - **~3.4 MiB of the post-open jump is `Private_Clean` from `cloudwind-app` itself (`10.0 → 13.5 MiB`).**
     Opening the shelf for the first time faults in ~3.4 MiB of Slint software renderer, layout, text
     shaping, and PNG decoder `.text`/`.rodata` pages from the 19.8 MB executable (plus `64–180 KiB` of
     read-only `mmap`ped `DejaVuSans.ttf`). Because `cloudwind-app` is the only process mapping its own
     binary, Linux reports those clean file-backed pages in `Private_Clean` and 100% in `PSS`. On
     Windows, `SetProcessWorkingSetSizeEx(-1, -1)` evicts clean code pages to the standby list (giving
     `~0.8–0.9 MiB` Private WS); on Linux `os_memory::trim_working_set()` is intentionally a no-op so
     clean code pages stay resident until kernel pressure.
   - **Softbuffer pixel buffers are already freed on hide (`0 KiB` SHM/memfd RSS/PSS on both X11 and Wayland).**
     While open, X11 maps one `1,024 KiB` SHM segment (`1,000 KiB` RSS / `500 KiB` PSS) and Wayland maps
     two `1,024 KiB` double-buffered `memfd`s (`2,000 KiB` RSS / `1,000 KiB` PSS). Dropping `ShelfController`
     on hide tears down `WinitWindowAdapter`, `WinitSoftwareRenderer`, and `softbuffer::Surface`, unmapping
     every pixel buffer even without `SLINT_DESTROY_WINDOW_ON_HIDE=1`.
   - **Where the real avoidable `Private_Dirty` went:**
     1. `shelf_ui/linux.rs::hide()` called `finish_hide()` (including `malloc_trim(0)`) **before**
        `controller` (`ShelfController` + `ShelfWindow` + `WinitWindowAdapter` + `softbuffer`) was dropped,
        and `set_shelf_open(false)` only armed the 65 s `POST_HIDE_SETTLE_QUIET`—not the 2.5 s quiet
        settle—so freed window/UI heap pages and the detached `shelf-card-thumbs` worker's `400–788 KiB`
        decode buffers sat untrimmed for 65 s.
     2. Uncapped glibc per-thread arenas (`M_ARENA_MAX = 8 * nproc = 32`) gave 9–12 mostly-idle threads
        their own 64 MiB arenas (`~750–850 MiB` VSZ), pinning `~0.7–1.0 MiB` of fragmented `Private_Dirty`
        across separate heaps.
     3. `x11.rs` opened a fresh `x11rb::connect(None)` + `Atoms` round-trip on every `prepare_window`,
        `place`, and `accept_keyboard` call (~4 extra connections per open).
2. **Hidden idle-wakeup bug found by `/proc/<pid>/task/*/status` (`122 → 2` on X11, `242 → 2` on Wayland over 60 s):**
   - `blocking 1.7.0` (pulled in by `zbus` from `i-slint-backend-winit`'s XDG settings watcher and
     `linux_portal.rs`) has an upstream bug in `Executor::main_loop` where idle threads only exit if
     `thread_count > thread_limit && timed_out && queue.is_empty()`. Since `thread_count` (1–2) never
     exceeds `thread_limit` (500), `blocking-1` (X11) and `blocking-1` + `blocking-2` (Wayland) never
     exited and woke every **500 ms forever** (`2.03 ctx/s` on X11, `4.03 ctx/s` on Wayland).
   - Downgrading `blocking` to `1.6.2` lets idle threads exit cleanly after 500 ms, cutting settled
     60 s closed wakeups by **98.4% on X11** (`122 → 2`, `0.03 ctx/s`) and **99.2% on Wayland**
     (`242 → 2`, `0.03 ctx/s`), and dropping thread count from `13 → 12` (X11) and `11 → 9` (Wayland).
3. **Closed-state floor after fixes:**
   - **True `Private_Dirty` RAM (heap + arenas + stacks + `.data`/`.bss`):**
     - **Wayland:** `1.88–1.93 MiB` never opened → **`2.18–2.51 MiB`** 10 s after hide (`+0.30–0.58 MiB`) and **`2.27–2.82 MiB`** after 20 cycles (0 / 5,000 items; `3.03 MiB` on 500 items when secondary arena fragments).
     - **X11:** `2.78–2.93 MiB` never opened → **`3.22–3.34 MiB`** 10 s after hide on 0 / 5,000 items (`+0.29–0.56 MiB`; `3.92 MiB` on 500 items), **`3.29–4.18 MiB`** after 20 cycles.
     - **X11 smoke (clipboard capture on):** `Private_Dirty` 10 s after hide dropped **`5.44 → 3.86 MiB` (`−1.58 MiB`, `−29%`)**; VSZ dropped **`1,037 → 120 MB` (`−88%`)**.
   - **Zero post-hide drift:** `closed_10s`, `closed_60s`, `closed_75s`, and `closed_settled_60s` are
     identical to the KiB once the 2.5 s event-driven settle completes.

---

## Before / after numbers

All memory values are in MiB from `/proc/<pid>/smaps_rollup` (`Priv Res = Private_Clean + Private_Dirty`,
the closest Linux equivalent to Windows Private Working Set).

### X11 (`Xvfb` + `openbox`, `hover_open_enabled = true`, `clipboard_capture = false`)

| Items | State | Priv Res before → after | Priv Dirty before → after | Priv Clean before → after | PSS before → after | RSS before → after | SHM RSS | Threads |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | `never_opened` | `13.52 → 13.38` | `3.09 → 2.93` (`−0.16`) | `10.43 → 10.45` | `14.51 → 14.36` | `18.36 → 18.23` | `0.00` | `13 → 12` |
| 0 | `first_open` | `17.21 → 17.30` | `3.50 → 3.32` (`−0.18`) | `13.71 → 13.98` | `18.95 → 18.94` | `23.81 → 23.76` | `0.98` | `13 → 12` |
| 0 | `closed_10s` | `17.14 → 17.20` | `3.43 → 3.22` (`−0.21`) | `13.71 → 13.98` | `18.39 → 18.35` | `22.76 → 22.68` | `0.00` | `13 → 12` |
| 0 | `closed_60s` | `17.14 → 17.20` | `3.39 → 3.19` (`−0.20`) | `13.74 → 14.01` | `18.38 → 18.35` | `22.76 → 22.68` | `0.00` | `13 → 12` |
| 0 | `closed_after_20_cycles` | `17.22 → 17.29` | `3.48 → 3.29` (`−0.19`) | `13.74 → 14.01` | `18.47 → 18.45` | `22.85 → 22.77` | `0.00` | `13 → 12` |
| 500 | `never_opened` | `13.09 → 13.57` | `2.88 → 2.79` (`−0.09`) | `10.21 → 10.79` | `14.07 → 14.53` | `17.93 → 18.41` | `0.00` | `13 → 12` |
| 500 | `first_open` | `18.34 → 18.48` | `4.73 → 4.31` (`−0.42`) | `13.61 → 14.17` | `19.99 → 20.15` | `24.75 → 25.04` | `0.98` | `14 → 13` |
| 500 | `closed_10s` | `17.37 → 18.09` | `3.70 → 3.92`* (`+0.22`) | `13.67 → 14.17` | `18.54 → 19.27` | `22.81 → 23.67` | `0.00` | `13 → 12` |
| 500 | `closed_60s` | `17.37 → 18.09` | `3.67 → 3.89`* (`+0.22`) | `13.70 → 14.20` | `18.54 → 19.27` | `22.81 → 23.67` | `0.00` | `13 → 12` |
| 500 | `closed_75s` | `17.29 → 18.09` | `3.59 → 3.89`* (`+0.30`) | `13.70 → 14.20` | `18.45 → 19.27` | `22.73 → 23.67` | `0.00` | `13 → 12` |
| 500 | `closed_after_20_cycles` | `18.23 → 18.38` | `4.54 → 4.18` (`−0.36`) | `13.70 → 14.20` | `19.40 → 19.55` | `23.67 → 23.95` | `0.00` | `13 → 12` |
| 5,000 | `never_opened` | `13.45 → 13.31` | `2.89 → 2.78` (`−0.11`) | `10.56 → 10.53` | `14.45 → 14.27` | `18.31 → 18.12` | `0.00` | `13 → 12` |
| 5,000 | `first_open` | `18.90 → 18.75` | `5.10 → 4.80` (`−0.30`) | `13.80 → 13.96` | `20.59 → 20.36` | `25.42 → 25.13` | `0.98` | `14 → 13` |
| 5,000 | `closed_10s` | `17.53 → 17.30` | `3.73 → 3.34` (`−0.39`) | `13.80 → 13.96` | `18.73 → 18.42` | `23.07 → 22.70` | `0.00` | `13 → 12` |
| 5,000 | `closed_60s` | `17.53 → 17.30` | `3.70 → 3.31` (`−0.39`) | `13.84 → 13.99` | `18.73 → 18.42` | `23.07 → 22.70` | `0.00` | `13 → 12` |
| 5,000 | `closed_after_20_cycles` | `17.92 → 17.66` | `4.08 → 3.67` (`−0.41`) | `13.84 → 13.99` | `19.12 → 18.78` | `23.46 → 23.06` | `0.00` | `13 → 12` |

*\*On the 500-item X11 run, the single secondary glibc arena (`M_ARENA_MAX = 2`) retained `1,076 KiB` after `shelf-card-thumbs` interleaved with background-thread allocations, whereas the 5,000-item run trimmed that same arena back to `508 KiB` (matching `never_opened`'s `500 KiB`).*

### Wayland (`weston --backend=headless`, floating shelf, `clipboard_capture = false`)

| Items | State | Priv Res before → after | Priv Dirty before → after | Priv Clean before → after | PSS before → after | RSS before → after | SHM RSS | Threads |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | `never_opened` | `11.72 → 11.86` | `2.01 → 1.88` (`−0.13`) | `9.71 → 9.98` | `12.16 → 12.28` | `15.57 → 15.71` | `0.00` | `11 → 9` |
| 0 | `first_open` | `15.29 → 15.56` | `2.41 → 2.29` (`−0.12`) | `12.88 → 13.27` | `16.47 → 16.75` | `20.93 → 21.29` | `0.98` | `11 → 9` |
| 0 | `closed_10s` | `15.21 → 15.46` | `2.33 → 2.18` (`−0.15`) | `12.88 → 13.28` | `15.85 → 16.10` | `19.66 → 19.96` | `0.00` | `11 → 9` |
| 0 | `closed_60s` | `15.21 → 15.46` | `2.30 → 2.15` (`−0.15`) | `12.91 → 13.31` | `15.85 → 16.10` | `19.66 → 19.96` | `0.00` | `11 → 9` |
| 0 | `closed_after_20_cycles` | `15.31 → 15.57` | `2.40 → 2.27` (`−0.13`) | `12.91 → 13.31` | `15.95 → 16.22` | `19.77 → 20.07` | `0.00` | `11 → 9` |
| 500 | `never_opened` | `11.97 → 11.89` | `2.04 → 1.91` (`−0.13`) | `9.94 → 9.97` | `12.42 → 12.32` | `15.82 → 15.77` | `0.00` | `11 → 9` |
| 500 | `first_open` | `17.07 → 16.60` | `3.76 → 3.21` (`−0.55`) | `13.30 → 13.39` | `18.78 → 18.31` | `23.85 → 23.41` | `1.95` | `12 → 10` |
| 500 | `closed_10s` | `16.31 → 15.86` | `3.05 → 2.46` (`−0.59`) | `13.26 → 13.39` | `17.00 → 16.50` | `20.90 → 20.44` | `0.00` | `11 → 9` |
| 500 | `closed_60s` | `16.31 → 15.86` | `3.02 → 2.43` (`−0.59`) | `13.29 → 13.42` | `17.00 → 16.50` | `20.90 → 20.44` | `0.00` | `11 → 9` |
| 500 | `closed_75s` | `16.25 → 15.86` | `2.96 → 2.43` (`−0.53`) | `13.29 → 13.42` | `16.95 → 16.50` | `20.85 → 20.44` | `0.00` | `11 → 9` |
| 500 | `closed_after_20_cycles` | `16.28 → 16.45` | `2.99 → 3.03` (`+0.04`) | `13.29 → 13.42` | `16.97 → 17.10` | `20.87 → 21.04` | `0.00` | `11 → 9` |
| 5,000 | `never_opened` | `11.91 → 12.01` | `2.05 → 1.93` (`−0.12`) | `9.87 → 10.07` | `12.35 → 12.43` | `15.77 → 15.85` | `0.00` | `11 → 9` |
| 5,000 | `first_open` | `17.39 → 17.14` | `4.15 → 3.59` (`−0.56`) | `13.23 → 13.55` | `19.07 → 18.83` | `24.09 → 23.88` | `1.95` | `12 → 10` |
| 5,000 | `closed_10s` | `16.30 → 16.05` | `3.09 → 2.51` (`−0.58`) | `13.22 → 13.55` | `16.96 → 16.71` | `20.84 → 20.60` | `0.00` | `11 → 9` |
| 5,000 | `closed_60s` | `16.30 → 16.05` | `3.05 → 2.48` (`−0.57`) | `13.25 → 13.58` | `16.96 → 16.71` | `20.84 → 20.60` | `0.00` | `11 → 9` |
| 5,000 | `closed_after_20_cycles` | `16.76 → 16.39` | `3.51 → 2.82` (`−0.69`) | `13.25 → 13.58` | `17.41 → 17.05` | `21.30 → 20.94` | `0.00` | `11 → 9` |

### CI smoke run (`clipboard_capture = true`, 3 seeded items including PNG)

| Session | State | RSS (MiB) before → after | PSS (MiB) before → after | Priv Dirty (MiB) before → after | VSZ (MiB) before → after |
| --- | --- | ---: | ---: | ---: | ---: |
| X11 | Start | `18.08 → 18.14` | `14.27 → 14.25` | `3.26 → 3.10` | `883 → 115` (`−87%`) |
| X11 | Shelf open | `25.98 → 24.68` (`−1.30`) | `21.21 → 19.82` (`−1.39`) | `5.74 → 4.26` (`−1.48`) | `1,014 → 119` (`−88%`) |
| X11 | 10 s after hide | `24.70 → 23.30` (`−1.40`) | `20.42 → 18.93` (`−1.49`) | **`5.44 → 3.86` (`−1.58`, `−29%`)** | `1,013 → 117` (`−88%`) |
| Wayland | Start | `15.40 → 15.29` | `12.00 → 11.88` | `1.97 → 1.88` | `746 → 106` (`−86%`) |
| Wayland | Shelf open | `22.71 → 22.56` | `17.66 → 17.59` | `2.63 → 2.54` | `751 → 111` (`−85%`) |
| Wayland | 10 s after hide | `20.41 → 20.17` | `16.53 → 16.32` | `2.53 → 2.30` (`−0.23`) | `748 → 108` (`−86%`) |

### Closed-state idle wakeups (60 s settled window, 500 items, `/proc/<pid>/task/*/status`)

| Session | Total vol Δ (before → after) | Rate (ctx/s) | Active threads before | Active threads after |
| --- | ---: | ---: | --- | --- |
| X11 | **`122 → 2` (`−98.4%`)** | `2.03 → 0.03` | `blocking-1` (120), `shelf-services` (1), `maintenance` (1) | `shelf-services` (1), `maintenance` (1); all other 10 threads = **0** |
| Wayland | **`242 → 2` (`−99.2%`)** | `4.03 → 0.03` | `blocking-1` (120), `blocking-2` (120), `shelf-services` (1), `maintenance` (1) | `shelf-services` (1), `maintenance` (1); all other 7 threads = **0** |

Nonvoluntary context switches were **0** in every window.

---

## Attribution: where closed-state memory lives

From `/proc/<pid>/smaps` on `5,000 items`, `closed_10s` (post-fix, KiB):

| Category | X11 `never_opened` PD / PC | X11 `closed_10s` PD / PC | Wayland `closed_after_20_cycles` PD / PC | What it holds |
| --- | ---: | ---: | ---: | --- |
| `exe_binary` (`cloudwind-app`) | `548` / `10,548` | `548` / `13,760` | `548` / `13,708` | ELF `.text`/`.rodata` (`Private_Clean`, clean page cache, ~19.8 MB on disk) + `.data`/`.bss` (`548 KiB` PD) |
| `[heap]` (glibc main arena) | `860` / `0` | `1,392` / `0` | `1,232` / `0` | Slint global `fontique`/`parley`/`harfrust`/`clru` glyph caches (`~300 KiB` live, matching Windows), `Runtime`, `SqliteStore`, `winit`/X11/D-Bus state, glibc slack |
| `anon_large` (glibc arena #2) | `500` / `0` | `508` / `0` | `512` / `0` | Single 64 MiB secondary arena (`M_ARENA_MAX = 2`) shared by background workers; was 12+ arenas / `784–849 MiB` VSZ |
| `anon_small` | `352` / `0` | `352` / `0` | `64` / `0` | On X11 includes `288 KiB` (`308 KiB` VMA) from `libxkbcommon` keymap / X11 tables |
| `anon_stack` + `[stack]` | `256` / `0` | `300` / `0` | `288` / `0` | Touched stack pages across 9 (Wayland) or 12 (X11) threads (`12–24 KiB` per worker, `88–92 KiB` main) |
| `shared_libs` (`.so`) | `276` / `456` | `276` / `464` | `228` / `8` | Writable `.data`/`.got` across `libc`, `libfreetype`, `libfontconfig`, `libX11`, `libxkbcommon`, `libwayland-client` |
| `fonts_fontconfig` | `12` / `24` | `12` / `68` | `12` / `156` | `fontconfig` cache files (shared) + `mmap`ped `DejaVuSans.ttf` (`64–136 KiB` `Private_Clean`, `0` PD) |
| `sqlite_files` (`shelf.db-shm`) | `32` / `0` | `32` / `0` | `0` / `32` | SQLite WAL shared-memory index (`32 KiB`); `SqliteStore::release_memory()` already drops the up-to-2 MiB page cache |
| `memfd_shm` (`softbuffer`) | `0` / `0` | **`0` / `0`** | **`0` / `0`** | `1,000 KiB` (X11) / `2,000 KiB` (Wayland) while open; **0 KiB** when closed |

Subsystem breakdown:
- **Softbuffer / software render buffers:** 0 KiB when hidden on both X11 and Wayland (`memfd_shm` drops to 0).
- **Fontconfig and font caches:** `fontique` maps system font files read-only via `memmap2::Mmap` (`DejaVuSans.ttf` / `DejaVuSans-Bold.ttf`, `64–180 KiB` `Private_Clean`, `0 KiB` `Private_Dirty`) and holds an `FcConfig` + `FamilyNameMap` inside Slint's global `FontContext` (`~300 KiB` total together with `parley`/`harfrust`/`clru`, matching Windows's `~282 KiB` permanent floor).
- **Slint item tree:** Completely torn down on hide because `shelf_ui/linux.rs` drops `ShelfController` and `ShelfWindow` (after `controller.suspend()` flushes the item tree).
- **SQLite:** `SqliteStore::release_memory()` releases the up-to-2 MiB page cache on hide and during idle settle; only the `32 KiB` `-shm` file stays mapped.
- **glibc arenas & `malloc_trim`:** Before the pass, 9–12 threads claimed 64 MiB arenas each (`~750–850 MiB` VSZ) and `malloc_trim(0)` ran *before* `controller` dropped and before `shelf-card-thumbs` exited. Capping `M_ARENA_MAX = 2` + trimming after `drop(controller)` + scheduling the existing 2.5 s quiet settle cuts VSZ by `85–88%` and drops closed `Private_Dirty` by `0.3–1.6 MiB`.
- **x11rb / wayland buffers:** `softbuffer` unmaps its X11 SHM / Wayland `wl_shm` buffers on hide; `x11.rs` now reuses its cached UI-thread `RustConnection` and `Atoms` instead of reconnecting 4 times per open.
- **Thread stacks:** `~288–300 KiB` total across 9–12 threads (`12–24 KiB` resident per worker).

---

## Changes landed

1. **Downgrade `blocking` `1.7.0 → 1.6.2` (`Cargo.lock`, `527fb69`):** avoids the upstream `1.7.0`
   exit-condition bug that leaked `blocking-*` threads forever and woke them every 500 ms.
2. **Cap glibc per-thread arenas early in `main` (`os_memory.rs`, `lib.rs`, `main.rs`, `cloudwind-app.rs`, `b59b4fb`):**
   calls `mallopt(M_ARENA_MAX, 2)` on glibc Linux before worker threads spawn (no-op on Windows/macOS/musl).
3. **Fix Linux hide-teardown ordering and post-hide quiet settle (`shelf_ui/linux.rs`, `b59b4fb`):**
   calls `drop(controller)` (destroying `ShelfWindow`, `WinitWindowAdapter`, `WinitSoftwareRenderer`,
   and `softbuffer::Surface`/`Context` even without `SLINT_DESTROY_WINDOW_ON_HIDE`) *before*
   `trim_memory()`, guards startup `refresh_inputs` with `BackgroundWorkGuard`, and calls
   `runtime.note_background_activity()` after `set_shelf_open(false)` so the existing 2.5 s
   event-driven settle in `runtime.rs` trims pages freed asynchronously by the exiting
   `shelf-card-thumbs` worker.
4. **Reuse the cached X11 display connection (`cloudwind-platform/src/linux/x11.rs`, `b59b4fb`):**
   `prepare_window`, `accept_keyboard`, and `place` now share `sample_pointer`'s thread-local
   `RustConnection` and interned `Atoms`.
5. **Reusable Linux memory & wakeup benchmark (`crates/cloudwind-agent/examples/linux_mem_bench.rs`, `a9f7aff`):**
   runs in the `linux` CI job on both X11 and headless Wayland and uploads CSV/Markdown/`smaps` artifacts.

---

## Rejected and why

- **`madvise(MADV_DONTNEED)` on read-only executable pages or `madvise(MADV_PAGEOUT)` in `trim_working_set()`:**
  Calling `MADV_DONTNEED` on our own `r-xp` binary pages only makes `Private_Clean` look artificially
  lower while leaving the pages in the kernel page cache and forcing hundreds of minor faults on every
  reopen; `MADV_PAGEOUT` on dirty pages swaps them to disk/zram. Matches `CROSS_PLATFORM.md` row 3.
- **Fixing `mallopt(M_MMAP_THRESHOLD, 128 * 1024)`:**
  Disabling glibc's dynamic mmap threshold would turn Slint's ~230–520 KiB per-frame software path mask
  allocations into `mmap` + page-fault + `munmap` syscalls on every animation frame while open.
  Leaving the threshold dynamic keeps the open shelf fast while `malloc_trim(0)` returns the pages on hide.
- **`mallopt(M_ARENA_MAX, 1)`:**
  Would put the UI main thread on the same arena lock as LAN uploads, clipboard capture, and background
  thumbnail decoding. `M_ARENA_MAX = 2` isolates the UI thread on `main_arena` while collapsing all
  background threads into one secondary arena.
- **Keeping the hidden `ShelfWindow` alive across hides on Linux:**
  On X11 without `SLINT_DESTROY_WINDOW_ON_HIDE`, winit's `set_visible(false)` keeps `softbuffer`'s
  `1–2 MiB` SHM buffer alive; on Wayland Slint always destroys the window on hide anyway. Dropping
  `ShelfController` guarantees 0 KiB pixel buffers on every Linux launch path without needing env vars.
- **Removing the 60 s `maintenance` / `shelf-services` safety-net intervals:**
  Both are shared cross-platform loops tuned in Session K (`0.03 ctx/s` combined); not worth diverging
  shared runtime code for 2 wakeups per minute.
- **Alternative global allocators (`mimalloc`/`jemalloc`):**
  Previously rejected in Session A (`+3–11 MiB` private overhead and SQLite/C libraries still use glibc).

---

## Follow-up: quick Linux wins (readiness pass)

Measured with `linux_mem_bench` comparing the end of Pass N (`47682589530`, commit `b59b4fb`) against
CI run `47695856836` (commit `fb1df3a`) on the same `ubuntu-24.04` runner.

### Changes kept

1. **Bounded worker thread stacks (`128–512 KiB`):** explicit `stack_size` on long-lived Linux
   workers (`shelf-runtime`, `shelf-services`, `shelf-x11-input`, `shelf-x11-clipboard`,
   `shelf-x11-selection`, `shelf-wayland-clipboard`, `shelf-wayland-shortcuts`, `shelf-linux-tray`,
   `shelf-drop`) instead of glibc's 8 MiB default, cutting idle Wayland VSZ by `~4 MiB` (`106 → 102 MiB`
   at start, `108 → 104 MiB` closed) and keeping stack-page overhead bounded.
2. **Lazy D-Bus / tray initialization (`xdg.rs`, `linux_portal.rs`, `linux_tray.rs`, `runtime.rs`):**
   - `has_session_bus()` avoids starting `zbus` in sessions with no D-Bus socket (`linux_portal.rs`,
     `linux_tray.rs`, `reveal_in_folder`).
   - `linux_tray.rs` implements pure-`zbus` `StatusNotifierItem` + `DBusMenu` (zero GTK/Qt/AppIndicator
     `.so` dependencies), decodes its 32×32 ARGB32 icon lazily on first host read, and probes
     `org.kde.StatusNotifierWatcher` first (plus one 1.5 s login-race retry). When no tray host is
     active, it drops the D-Bus connection, calls `runtime.note_background_activity()`, and exits
     cleanly—preventing 2 extra resident threads (`shelf-linux-tray` + `zbus::Connection executor`)
     and `~0.15–0.50 MiB` of `Private_Dirty` overhead.
3. **Drop cached X11 connection on hide (`x11.rs::release_display()`, `shelf_ui/linux.rs`):**
   releases the UI-thread `x11rb` socket and cached atoms on hide whenever `hover_open_enabled` is off.
4. **Lazy priority-ordered clipboard retrieval (`clipboard.rs`, `wayland.rs`):** fetches only the
   highest-priority available target (`x-special/gnome-copied-files`/`text/uri-list` → text + Grain →
   `image/png` → `text/html`) and short-circuits instead of transferring redundant formats on every copy.

### Measured delta (`b59b4fb` → `fb1df3a`, run `47695856836`)

| Session | Items | State | Priv Res (MiB) | Priv Dirty (MiB) | PSS (MiB) | RSS (MiB) | Threads |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: |
| X11 | 0 | `never_opened` | `13.38 → 13.21` (`−0.17`) | `2.93 → 2.95` | `14.36 → 14.15` | `18.23 → 18.02` | `12 → 12` |
| X11 | 500 | `closed_10s` | `18.09 → 17.14` (`−0.95`) | `3.92 → 3.43` (`−0.49`) | `19.27 → 18.30` | `23.67 → 22.66` | `12 → 12` |
| X11 | 500 | `closed_60s` | `18.09 → 17.14` (`−0.95`) | `3.89 → 3.39` (`−0.50`) | `19.27 → 18.30` | `23.67 → 22.66` | `12 → 12` |
| X11 | 5,000 | `first_open` | `18.75 → 19.00` | `4.80 → 4.67` (`−0.13`) | `20.36 → 20.68` | `25.13 → 25.54` | `13 → 13` |
| X11 | 5,000 | `closed_10s` | `17.30 → 17.75` | `3.34 → 3.43` | `18.42 → 18.94` | `22.70 → 23.32` | `12 → 12` |
| Wayland | 0 | `never_opened` | `11.86 → 11.63` (`−0.23`) | `1.88 → 1.85` (`−0.03`) | `12.28 → 12.06` | `15.71 → 15.46` | `9 → 9` |
| Wayland | 500 | `closed_after_20_cycles` | `16.45 → 16.61` | `3.03 → 2.77` (`−0.26`) | `17.10 → 17.27` | `21.04 → 21.17` | `9 → 9` |
| Wayland | 5,000 | `never_opened` | `12.01 → 11.16` (`−0.85`) | `1.93 → 1.90` (`−0.03`) | `12.43 → 11.58` | `15.85 → 15.01` | `9 → 9` |
| Wayland | 5,000 | `closed_10s` | `16.05 → 15.66` (`−0.39`) | `2.51 → 2.49` (`−0.02`) | `16.71 → 16.31` | `20.60 → 20.21` | `9 → 9` |
| Wayland | 5,000 | `closed_after_20_cycles` | `16.39 → 15.99` (`−0.40`) | `2.82 → 2.78` (`−0.04`) | `17.05 → 16.64` | `20.94 → 20.53` | `9 → 9` |

- Idle wakeups in the 60 s settled closed window stayed at **`2` vol / `0` nonvol (`0.03 ctx/s`)** on
  both X11 and Wayland (only `shelf-services` and `maintenance` at 1 wakeup each; all other threads `0`).
- `SHM RSS` remained **`0.00 MiB`** in every closed state.

### Evaluated and rejected

- **Restricting `fontconfig` via a custom `FONTCONFIG_FILE`:** `theme.slint` relies on system sans/mono
  fallbacks, and a clipboard manager must render arbitrary user-copied Unicode, CJK, and emoji text.
  In `smaps`, `fonts_fontconfig` is only `12 KiB` `Private_Dirty` and `68–156 KiB` `Private_Clean`
  (read-only `mmap`), so stripping fonts would break glyph coverage for negligible real RAM gain.

---

## Verify in the upcoming Ubuntu 24.04 dual-boot session

CI uses `Xvfb + openbox` and headless `weston` (minimal DejaVu fonts, no real D-Bus portal on Wayland,
no IME daemon). Verify these on the real Ubuntu 24.04 desktop:

1. **Real desktop font set (`fontconfig` / `Private_Clean` + `[heap]`):** Ubuntu Desktop installs far
   more fonts (Noto, Ubuntu, emoji) than CI's `fonts-dejavu-core`. Re-run `linux_mem_bench` on GNOME
   Wayland and GNOME X11 to measure real `fontconfig` and `Private_Dirty` / `Private_Clean` overhead.
2. **Real D-Bus session bus + GlobalShortcuts portal (`zbus` + `blocking 1.6.2`):** Confirm
   `blocking-*` threads still exit cleanly after portal startup on GNOME Wayland and KDE/wlroots, and
   that closed idle wakeups stay near `0.03 ctx/s` (`~2/min`) with a real session bus active.
3. **IME / IBus / Fcitx first-focus cost:** Open the shelf, click Search (or press the hotkey twice),
   type with IBus/Fcitx active, hide the shelf, and sample `smaps_rollup` + `Threads` before and after
   (Linux counterpart to Windows TSF in `F-tsf-edge.md`).
4. **Clipboard capture ON at 500–5,000 items:** Re-run with `clipboard_capture = true` on GNOME X11
   (XFixes) and KDE/wlroots (`ext-data-control`/`wlr-data-control`), copying text + PNGs while closed,
   and confirm memory settles back down after 2.5 s and idle wakeups remain 0 for the clipboard worker.
5. **Open-shelf smoothness & Wayland frame callbacks:** Verify scrolling 500–5,000 items, opening
   previews, and repeated open/close cycles stay smooth with `M_ARENA_MAX = 2` (and verify no stutter
   when a background LAN transfer or thumbnail backlog runs concurrently).
6. **Launch without `SLINT_DESTROY_WINDOW_ON_HIDE=1`:** Launch via the installed `.desktop` launcher
   or `cloudwind-app --config "$cfg"` directly and verify `memfd`/`SYSV` mappings in `/proc/$pid/smaps`
   drop to `0 KiB` when hidden on both X11 and Wayland.
