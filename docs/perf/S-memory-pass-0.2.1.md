# S. Memory pass after 0.2.0

Trigger: the owner saw 4-4.6 MB with the Shelf closed and 7-9.4 MB open on 0.2.0.

All numbers are private working set in MiB on Windows 11, release builds, 2026-12-25. "Before" is 0.2.0 (`dd799c43`), "after" is `3469dd12`.

## What was wrong

The sync thread ran a full Drive pass every second, for ever. An item removed from a collection and later deleted is described by one device as
plainly deleted and by the other with the removed membership still listed. The computer's own, current copy did not count as backed up, so the
item stayed due. The constant work also kept the memory release from running. Any computer with a second device could get into this state.

## Changes (all shared by Windows, macOS and Linux unless noted)

- The device's own current copy counts as backed up; schema step 29 repairs stuck rows. Work that stays due after a good pass waits 1, 2, 4 ... 300 s.
- Sync passes, hub pings and changes release memory afterwards like other background work.
- The change-tracking triggers share their steps through views: the in-memory schema went from 657 to 362 KB and re-reads in 2 ms instead of 5.
- Card pictures are decoded and resized without one or two extra full copies.
- The 5-second network check looks at the main route only and lists all adapters at most once a minute.

## Installed app, signed in, closed

| | Before | After |
| --- | ---: | ---: |
| Memory | 3.95-4.63 | 0.37-1.53 |
| Commit | 9.1-9.7 | 6.8 |
| CPU | constant | 0.05 s in 80 s |

## 61 mixed items, Extra large

Ranges of three runs before and four after.

| | Before | After |
| --- | ---: | ---: |
| Open | 8.3-8.7 | 7.8-8.1 |
| 30 s after scrolling | 9.2-9.9 | 8.6-9.0 |
| Closed again | 1.0-1.1 | 1.0 |

Scroll frames in back-to-back runs: before p50 2.43, p95 4.00 ms; after p50 2.05-2.21, p95 2.91-3.69 ms.

## 2,000 items, 800 pictures (one run each)

| | Before | After |
| --- | ---: | ---: |
| Open | 11.4 | 9.5 |
| Open, 10 s idle | 10.6 | 9.2 |
| Scrolling, 2,460 pages: median / p95 | 10.7 / 12.9 | 9.3 / 10.6 |
| Preview | 11.4 | 11.0 |
| Closed | 1.1 | 0.9 |
| Commit, closed | 9.1 | 6.2 |

Scroll frames p50 1.64 -> 1.70, p95 3.46 -> 3.07 ms. First frame when opening warm 6.2 -> 7.0 ms (p95 10.0 -> 9.2), cold 15.3 -> 14.0 ms.
Single pages reach 15-25 for a moment while pictures are decoded, before and after.

## Tried and dropped

- Giving back the page cache and free heap pages one second after the open Shelf rests: no gain with 61 items and none beyond noise with 2,000.
- Dropping the parsed schema while closed: 2 ms on the next use for memory that is already paged out.

## What is left while open

About 4.3 MB heap (Slint 0.75, SQLite about 0.4, picture and text caches, the rest Windows components), 1.3-1.5 MB frame buffer, 0.4 MB thread
stacks, 1.7 MB writable library data. Text input support (TSF, about 2 MB in total) and the frame buffer stay: they are needed for typing and smooth drawing.
No Windows-only saving was found that does not cost speed or a feature.

## macOS and Linux (CI, `dd799c43` against `3469dd12`, text items only, one run each)

| 5,000 items | Before | After |
| --- | ---: | ---: |
| macOS footprint: never opened / open | 10.6 / 17.0 | 10.5 / 17.0 |
| Linux Wayland, heap written, never opened / closed after 20 openings | 1.80 / 2.12 | 1.50 / 1.82 |
| Linux X11, heap written, never opened / closed after 20 openings | 2.25 / 2.72 | 1.94 / 2.45 |
| Linux Wayland, private dirty, closed after 20 openings | 4.82 | 3.95 |
| Linux X11, private dirty, closed after 20 openings | 5.89 | 5.22 |
| Linux Wayland / X11, private dirty, open (single sample) | 6.03 / 7.25 | 6.35 / 8.03 |

Linux loses about 0.3 of heap everywhere and 0.7-0.9 of written memory once closed; the open sample is taken once, right after opening, and varies by
1-2. macOS shows no measurable change. These runs have no pictures and no second device, so neither the picture saving nor the end of the endless Drive
pass shows in them; that fix is in shared code and applies there too, but was only measured on Windows.
