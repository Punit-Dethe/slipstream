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
  `default` keeps A's original seeding. Q added `links-preview`, `links-favicon`, `links-plain`,
  `audio` (.mp3 files), `text-short`, `rich` (HTML formats) and `secret` (concealed API keys).
- Q also added, per scroll run: `open_idle_3s`, `idle_10s` and `idle_30s` rows (shelf still
  open after the passes), and `cards,card_rows,rasters,raster_kib,icons` columns from the
  `CARD_COUNTERS` probe (materialised cards, Rust rows in the window, artwork rasters and bytes,
  cached icons).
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

## The stress library (`D:\SlipstreamBench\library-2000`)

The owner-reported numbers come from the stress bench ([STRESS_BENCH.md](STRESS_BENCH.md): 2,000
items, ~40% images, ~20% of those 12–48 MP). Two more culprits there:

8. **Cold thumbnails: the card fallback full-decoded originals.** With `--cold-thumbs` (thumbnails
   not generated yet) a card with no `preview` fell back to `decode_bounded_image` on the original
   file: a full RGBA decode, then a downscale to card size. One job at a time (the single
   `shelf-card-thumbs` worker), so not parallelism, and nothing was kept afterwards: it is the
   transient size of one decode. Measured in isolation: 12 MP original 37.8 MiB peak commit, 24 MP
   77.5 MiB, 48 MP allocated and then failed the bound. That is the bench's **peak commit 99 MiB /
   peak WS 121 MiB**, and the segment heap keeps part of it afterwards (scroll private bytes
   17.3–18.6 MiB; 12.5 MiB still 20 s after close).
9. **"+5 MiB with ready thumbnails"** (open idle 12.5 → 16.7–17.9 MiB while scrolling) is culprits
   1, 3 and 4 together in that library: the artwork LRU filling to 32 rasters / 4 MiB (+3–3.5 MiB
   live), the SQLite page cache walking deeper `OFFSET`s (up to +1.3 MiB of C heap), shaping and
   glyph caches for the text/code cards (~+0.5–0.9 MiB), and 1–3 MiB allocator gap on top that
   comes and goes. Culprit 6 hides it in the private WS (the band runs down to 2.4 MiB when the
   60 s trim fires mid-scroll, then faults back in).

## Part 2: the fixes

Each step was measured on its own and committed separately.

1. **Artwork only for the slice on screen** (`d30357d`). The artwork cache keeps exactly the
   cards Slint has instantiated (visible + 2 overscan) plus `ARTWORK_MARGIN` = 2 cards each side;
   everything else is dropped as the window moves (`ThumbnailCache::retain_window`). The margin
   cards are decoded ahead at low priority (`prefetch`: the worker pops urgent jobs first), so a
   card scrolled into view usually has its artwork ready, as before. Source icons follow the same
   window. Opaque rasters (every generated thumbnail and every JPEG) are kept as RGB8 instead of
   RGBA8: 25% smaller, and Slint's software renderer draws RGB8 and opaque RGBA8 through the same
   path, so the pixels are identical (the screenshots were byte-identical for this step).
2. **No working-set trim while the shelf is open** (`b4dfe08`). The 60 s maintenance trim skips
   its `trim_memory()` while the shelf is mapped (`shelf_ui::shelf_mapped()`); closing still
   trims as before. One line in `lib.rs`, kept small because session I owns the trim path.
3. **SQLite cache released when scrolling rests** (`7d181fc`). One second after the last
   visible-range change, the shelf calls `ItemStore::release_memory()` (the same call A added for
   hide). Costs one cold page fetch afterwards (28 → 42 µs, once per rest).
4. **Bounded decode for cold cards** (`b2eeff8`). When an image item has no thumbnail yet, the card
   fallback uses `decode_preview_image` (reduced-size JPEG IDCT, streaming PNG rows) instead of a
   full decode. Peak for a 48 MP JPEG: ~5.7 MiB instead of failing at >150 MiB. Cards with a
   thumbnail are unchanged.

Rejected: releasing SQLite's cache after **every** page fetch (heap peak 5.81 → 5.59 MiB on the
stress mix, within noise; costs a cold fetch on every page). Not done: a smaller artwork margin
(2 is what keeps artwork appearing with the card at 6 notches per wheel event).

## Results

### Stress library, before/after (the owner's bench)

`tools/bench/run-bench.ps1` settings via `shelf_perf --stress-profile D:\SlipstreamBench\library-2000
--runs 1 --cycles 20`, base = `0dabe31` (the bench commit, all earlier rounds), fix = this branch.
MiB. "Scroll band" = private bytes over every page sample of rounds 2–3 (round 1 includes the
open).

| | Base cold | Fix cold | Base ready | Fix ready |
| --- | ---: | ---: | ---: | ---: |
| Open, idle 10 s | 16.93 | 17.26 | 12.47 | 10.32 |
| Scroll band, private bytes | 17.09–19.86 | 13.28–16.27 | 16.57–19.02 | 13.02–15.97 |
| Scroll band, private WS | 0.36–12.68 | 9.20–12.10 | 2.43–12.58 | 8.96–11.73 |
| Scroll round 1 max, private bytes | 23.84 | 20.63 | 19.12 | 15.67 |
| **Peak commit** | **99.03** | **25.22** | 19.25 | 16.10 |
| **Peak WS** | **120.91** | **47.16** | 41.10 | 39.47 |
| Closed, after 20 s | 12.52 | 9.31 | 9.19 | 11.27 |
| Scroll frame p95 / max, ms | 2.49 / 5.50 | 2.71 / 10.88 | 2.54 / 69.00 | 2.39 / 4.78 |

- The ceiling is now **constant**: rounds 2 and 3 have the same band (fix ready 13.02–15.80 and
  13.14–15.97), and the private WS no longer collapses and refills mid-scroll.
- Ready: the +5 MiB plateau becomes +3.5 MiB above open idle, 3 MiB lower in absolute terms. What
  is left is the 15-card artwork window (~1 MiB), shaping/glyph caches, and allocator gap.
- Cold: the remaining peak commit (23–25 MiB) is reached **before scrolling**, at open, in both
  base and fix (`open_cold` peak commit 26.6 base / 23.0 fix), together with ~5.4 s of CPU in the
  first 5 s idle: that is the agent's startup thumbnail generation, not the card path.
- "Closed after 20 s" depends on whether the 60 s maintenance trim has fired yet in that run
  (single run each; base-cold and fix-ready caught it before, the other two after). Closed right
  after hide is 9.0–9.6 MiB in all four.
- Frame times are the same within noise (one run, the machine ran other sessions' benches). The
  fix runs' higher warm-open first frame (p95 5.1/7.7 vs 3.0/3.7 ms) did not reproduce in a
  dedicated check (500 items, 20 cycles, base/fix alternated twice: 6.69/6.52 and 2.51/2.73 ms).

### Per content type, 500 items (my harness, one scroll pass each way)

| Library | Private max, base → fix | Heap busy max, base → fix | Private at idle after |
| --- | --- | --- | --- |
| mixed | 16.34 → 12.91 | 7.54 → 4.21 | 14.89 → 11.29 |
| images | 10.79 → 8.52 | 5.79 → 3.63 | 9.63 → 7.02 |
| images, no thumbnail | 11.13 → 8.79 | 5.94 → 3.79 | 9.83 → 7.07 |
| video | 10.68 → 8.50 | 5.80 → 3.65 | 9.65 → 7.02 |
| links | 9.52 → 7.91 | 4.64 → 3.01 | 8.52 → 6.49 |
| code | 9.81 → 9.72 | 4.89 → 4.89 | 8.68 → 8.59 |
| text | 8.11 → 7.80 | 3.00 → 3.00 | 7.30 → 6.99 |
| colors | 6.14 → 6.12 | 1.77 → 1.77 | 5.41 → 5.39 |
| files | 11.88 → 11.70 | 3.22 → 3.06 | 10.27 → 10.06 |

Live heap in the image libraries is now flat after the first page (3.5 ± 0.1 MiB from card 12 to
card 495). Code and text are unchanged by design: their growth is Slint's text layout cache and
glyph cache (bounded, see below).

### Long scrolls

- Images, 5,000 items, with a 1.2 s rest every 10 pages: heap busy at rest 5.1–5.6 → 3.2–3.8 MiB,
  private bytes at idle after the scroll 11.57 → 6.62 MiB, max 13.24 → 10.56.
- My own `stress` mix (2,000 items, same proportions as the bench, generated): private max
  15.23 → 11.60, idle after 12.28 → 7.24, heap max 8.91 → 5.81, closed 4.73 → 4.72.

## Remaining (not fixed here)

- **Slint's `TextLayoutCache`** keeps shaped paragraphs per item until it passes 1,024 entries
  (~+0.9 MiB in the code library) and the glyph cache (`clru`) grows with distinct glyphs. Both
  bounded, no public API to cap or flush them: upstream issue/patch.
- **harfrust shaper data per fallback font** (+262 KiB for CJK/Arabic/Devanagari/Thai/Hebrew/emoji)
  is kept after close. Small; would need the font stack to drop shapers on hide.
- **Allocator gap** 0.5–3 MiB oscillates with raster churn (segment heap keeps freed 120–160 KiB
  blocks). Not a ratchet. A per-size pooled buffer for card rasters could remove most of it.
- **Startup thumbnail generation** is the cold-start peak commit (23–27 MiB) and, for libraries with
  file items, the Shell thumbnail stack (+4 MiB for the life of the process). Sessions H/I's area.

## Screenshots

`b2eeff8` changes 50 fixture PNGs in `docs/screenshots/shelf/`: the fixture image items point at
originals without thumbnails, so their cards now go through the reduced-size decoder instead of a
full decode + resize. The difference is resampling only (sub-pixel smoothing in card artwork), and
matches what the card shows once the capture thumbnail exists. Layout, text and colours are
unchanged. Steps 1–3 produced byte-identical screenshots.

## What to test by hand

- Scroll a long History quickly with the wheel and with arrow keys: artwork should still be there
  when a card arrives (prefetch), and never flash a placeholder for cards already seen nearby.
- Copy a large photo (12 MP+) and open the shelf straight away, before its thumbnail exists:
  the card shows the image, no RAM spike in Task Manager.
- Leave the shelf open for over a minute while scrolling: Task Manager "Memory" should stay level
  instead of dropping and climbing back.
