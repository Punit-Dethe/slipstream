# J: memory that grows while scrolling

Session J of the 1.1 optimisation phase ([PLAN.md](PLAN.md), "Round 3"). The owner sees RAM rise
the further the shelf is scrolled. Goal: a constant ceiling while open, whatever the content.

## Method

A's whole-process harness ([HARNESS.md](HARNESS.md)) gained a scroll scenario. Release
`cloudwind-app.exe --features shelf` on the harness's private desktop, scratch profile under
`%TEMP%`, nothing on the owner's screen.

```powershell
target\release\examples\shelf_perf.exe --items 500 --runs 1 --mix images --scroll 1 --out $env:TEMP\j-images
```

- `--scroll <passes>`: open the shelf, then scroll the card row to the end and back `passes`
  times, one real `WM_MOUSEWHEEL` per page (`--scroll-notches`, default 6 notches, about 6 cards),
  waiting after each page until no frame was presented for 150 ms (animation and artwork
  installed). `--scroll-pages N` caps pages per direction; `--scroll-keys` adds a keyboard pass
  (`key-navigate` ±1 per step, sampled every 5 steps). Output: `scroll.csv`, one row per page.
- Per page: private bytes (commit), private working set (Task Manager "Memory"), total WS, and two
  new probe queries: `SCROLL_INFO` (first card index, total) and `HEAP_STAT` (a `HeapWalk` over
  every process heap: busy = live bytes of Rust **and** C allocations such as SQLite's, and
  committed region bytes). Gap = committed − busy (allocator retention).
- `--mix` seeds homogeneous libraries, all items in History (retention limit raised in the scratch
  config): `images` (256×160 thumbnails), `images-nothumb` (fallback decode of the original),
  `images-large` (4K originals), `video`, `links` (half preview image, half favicon), `text`
  (short/long, CJK, Arabic, Devanagari, Thai, Hebrew, emoji), `code`, `colors`, `files` (96
  distinct source-app icons, more than the 64-entry icon cache), `mixed` (all of these), and
  `stress` (the owner's target: 40% images, a fifth of them 12–48 MP, the rest text/code/links).
  `default` keeps A's original seeding.
- Attribution: the `exp-alloc-trace` build (live Rust allocations by call site, `--memdump`) at
  open, after the forward pass, after the return pass and after close.

One run per configuration (each is ~85–1,700 samples, so the curve itself shows the spread);
memory numbers only, the machine was building in parallel.

## What grows (baseline, `237ac18`)

500 items, MiB. "Open" = 0.5 s after opening; "max" = highest sample while scrolling; "band" =
private bytes after the first 60 cards.

| Library | Private open → max | Private band | Private WS open → max | Heap busy open → max | Gap max | Closed |
| --- | --- | --- | --- | --- | --- | --- |
| mixed | 10.48 → 16.34 | 14.67–16.34 | 6.55 → 12.36 | 3.26 → 7.54 | 2.59 | 8.27 |
| images | 6.96 → 10.79 | 9.68–10.79 | 5.11 → 8.87 | 3.08 → 5.79 | 1.68 | 3.81 |
| images, no thumbnail | 7.15 → 11.13 | 9.85–11.13 | 5.49 → 9.48 | 3.23 → 5.94 | 1.94 | 3.84 |
| images, 4K originals | 6.96 → 10.97 | 9.73–10.97 | 5.21 → 8.96 | 3.11 → 5.83 | 1.93 | 3.85 |
| video | 6.95 → 10.68 | 9.70–10.68 | 5.19 → 8.95 | 3.09 → 5.80 | 1.54 | 3.82 |
| links | 6.42 → 9.52 | 8.57–9.52 | 4.26 → 7.76 | 2.58 → 4.64 | 1.65 | 3.90 |
| code | 7.30 → 9.81 | 8.47–9.81 | 4.22 → 7.80 | 3.30 → 4.89 | 1.90 | 3.91 |
| text | 5.71 → 8.11 | 6.95–8.11 | 3.50 → 5.85 | 1.89 → 3.00 | 1.45 | 4.93 |
| colors | 5.31 → 6.14 | 5.48–6.14 | 3.40 → 4.15 | 1.54 → 1.77 | 1.17 | 3.87 |
| files | 11.29 → 11.88 | 10.25–11.27 | 7.37 → 8.07 | 2.98 → 3.22 | 2.45 | 8.05 |
| mixed + keyboard | 10.48 → 16.15 | 14.73–16.15 | 6.57 → 12.11 | 3.31 → 7.48 | 2.67 | 8.29 |
| images, 5,000 items | 8.60 → 14.12 | 11.36–14.12 | 6.37 → 10.84 | 4.62 → 8.50 | 2.33 | 3.81 |

Shape of the curve (mixed, 500): live heap 3.26 → 4.18 (12 cards) → 5.21 (24) → 6.73 (48) →
7.04 (59) → 7.32 (119) → 7.40 (475). So about **+7 MiB of live heap per 100 cards for the first
~55 cards, then flat**; private bytes follow (+5 MiB) and then wobble ±0.8 MiB. Images: +2.6 MiB
in the first 24 cards, then flat. Text: slow, +1 MiB over the whole 500.

### Culprits, with evidence

1. **The card artwork LRU filling to its bound (the main one).** Traced mixed run, live Rust heap
   1,429 KiB at open → 5,476 KiB after 30 pages: `SharedPixelBuffer` card rasters 644 KiB (5) →
   **4,025 KiB (31)**, i.e. +3.38 MiB of the +4.0 MiB. That is `ThumbnailCache` holding up to 32
   rasters / 4 MiB, while the Slint model only shows visible + 2 overscan (~11 cards, of which
   ~4 have artwork in the mixed library). After the forward pass the return pass adds +12 KiB:
   bounded, but the bound is ~3 MiB above what the open shelf needs, and it is reached within the
   first ~50 cards, which is what "RAM grows as I scroll" looks like.
   - Slint keeps **no second copy**: no premultiplied or scaled copy and no texture cache for
     `Image::from_rgba8` buffers in the software renderer (the trace shows exactly one buffer per
     cached raster; `scene.rs` reads the shared buffer directly).
2. **Source icons**: +200 KiB (59 icons × 4 KiB) in the mixed run; capped at 64, and the cache
   is cleared wholesale when full (`files` mix churns it). Small.
3. **SQLite's page cache at 5,000 items (suspected, being confirmed).** The images-5000 run has a
   second, slow climb: heap busy 7.2 → 8.5 MiB over 5,000 cards, in steps, with no matching Rust
   growth in the 500-item runs. Card pages are fetched with `LIMIT … OFFSET n`; deeper offsets
   walk more index/table pages, which stay in the connection's page cache (default 2 MiB, C heap,
   counted by `HEAP_STAT` but not by the Rust trace). A's change releases it only on hide.
   Bounded at ~2 MiB, but it grows with scroll distance.
4. **Text shaping and glyph caches.** Traced text run: live Rust 734 → 1,336 KiB. harfrust shaper
   data per fallback font (CJK, Arabic, Devanagari, Thai, Hebrew, emoji) +262 KiB and **kept after
   close**; Slint's glyph cache (`clru`) 26 → 104 KiB; parley +130 KiB. Bounded by the number of
   fonts/glyphs, plus DirectWrite's own (non-Rust) state: private bytes +2.4 MiB, closed 4.93 vs
   3.8 MiB for other mixes.
5. **Allocator retention** (segment heap): committed − busy oscillates 0.5–2.6 MiB while scrolling
   (freed 120–160 KiB raster blocks kept by the segment back end, reused on the next decode). Not
   a ratchet: it doesn't grow with distance.
6. **The 60 s maintenance trim runs while the shelf is open** (`lib.rs` maintenance loop calls
   `trim_memory()` regardless). Mid-scroll the private WS drops (e.g. 11.8 → 8.2 MiB) and total WS
   halves, then climbs back as every next frame faults its pages in. In Task Manager that is
   exactly "memory rises again as I scroll", and it costs page faults on the scroll path.
7. Not scroll-related, but visible in the table: libraries with **file items** (`files`, `mixed`)
   open ~4 MiB higher and stay ~4 MiB higher after close. The agent's startup thumbnail backfill
   asks the Windows Shell for PDF thumbnails, which loads the shell imaging stack for the life of
   the process (A/H measured the same stack for previews/images). Belongs to session H/I's area.

Ruled out: per-card model strings and the 48-row Rust window (flat; `decode_card_row` ~40 KiB
live), timers (no growth in idle samples), transient full-size decodes (images-nothumb and 4K
originals behave like thumbnail-backed images: the bounded decoders never hold an original),
keyboard navigation and Ctrl selection (same curve as wheel scrolling).

## Part 2

In progress: artwork kept only for the instantiated slice ± 2 cards (with low-priority prefetch),
opaque rasters as RGB8, SQLite page cache released when scrolling rests, and no working-set trim
while the shelf is open. Results follow below once measured.
