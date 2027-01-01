# Shelf preview panel

A panel attached to the Shelf that shows a bigger look at a card: images, video posters, links, colours,
SVG and text. It costs nothing while closed and a few MB while open.

Code: `crates/cloudwind-shelf-ui/src/preview.rs` (pure logic: classification, colour formats,
geometry, motion, loading), `src/preview_view.rs` (the controller glue and the loader),
`ui/preview.slint` (the panel), with a small hook-up in `ui/app.slint` and `src/lib.rs`. Tests:
`src/preview.rs` unit tests, `tests/preview_panel.rs` and `tests/preview_video.rs` (video player lifecycle). Screenshots: `docs/screenshots/shelf/5*_preview_*.png`.

## Interaction

| Input | Before | Now |
| --- | --- | --- |
| Click a card | Select (focus) | Select that card only (replaces the selection). **Never opens the preview**; an open preview follows the clicked card, as it follows the arrows |
| Eye icon on card hover | — | Show that card's preview; another card's eye switches it; the previewed card's eye closes it. A rapid second click is ignored. Keeps the selection |
| Click empty space in the card row | — | Clear the selection |
| Double-click | Open file/link, or copy text/colour, then hide | Removed: no double-click action |
| Enter | Copy and paste back the focused card | Unchanged |
| Ctrl+1..9 | Copy the Nth card | Unchanged |
| Space (cards focused, not typing in search) | — | Toggle the focused (selected) card's preview. On an open **video** preview: play / pause |
| Arrows, Home, End | Move focus | Move focus and the single selection; an open preview follows |
| Esc | Close menus, filter mode, then the Shelf | With focus, close menus and the add-category field first, then the **preview**, then a multi-selection (2+), then the Shelf. Without focus, close the Shelf and preview together |
| Header buttons | — | **Copy** (same copy/paste-back path as Enter), **Show in folder** and **Open with default app** (files), **Open in browser** (links), **Close** |
| Video **Play** | — | Plays inline at panel size (docs/perf/VIDEO_PLAYBACK.md). Control bar on hover or pause: play/pause, elapsed, seek bar (click or drag to scrub), total, mute. Sound on by default. Formats Windows can't decode show **Open in player** (the default app) |
| Drag a zoomed image | — | Pans the image within the panel. Drag cards from the shelf grid to start a native drag. |
| Wheel over an image | — | Zooms between 1× and 4× around the pointer |

Ctrl+click (Cmd on macOS) and Shift+click keep their multi-select meaning and never open the preview.

The preview closes and frees everything when: the Shelf hides, it switches to drag mode, its edge
changes, **Show previews** is turned off, or the previewed card is deleted or filtered out.

Previewable: images (`image/*` files, SVG files as SVG), videos (`video/*` files), colours (hex),
SVG markup copied as text, links, and any other text. Other files get keyboard focus; their
card already shows what there is (type icon, name); right-click → Open opens them.

## What each kind shows

- **Image**: decoded at the panel's body size. Header: type, pixel size, file size. File name below.
- **Video**: the Shell poster frame at panel size, frame size and duration from the Shell property
  store (`System.Video.FrameWidth/Height`, `System.Media.Duration`), file size, and a Play button. The video plays inline in the panel; its player starts (paused, first frame
  decoded) when a click opens the preview, so Play starts at once. See [VIDEO_PLAYBACK](perf/VIDEO_PLAYBACK.md).
- **Colour**: swatch, then HEX, RGB, CMYK and HSL (RGBA/HSLA when the hex has alpha).
- **SVG**: render on a light plate (most icons draw in `currentColor` = black), then the markup,
  scrollable. Rendered with `resvg` without text support (no system font scan); SVG over 2 MiB is not
  rendered.
- **Text**: plain text, scrollable, line and character counts. Up to 20,000 characters are shown
  with a note; **Copy** still copies all of it.
- **Link**: with a page preview image (`og:image`, a video thumbnail): the image at panel width
  (bounded decode, like images), then the title, up to two lines of description (clamped) and the
  URL; header chips type and host; **Copy** and **Open in browser**. With only a favicon: the 32 px
  logo (no tile, flush with the text) beside the title and host, then the description and URL; never a big image.
  Without fetched metadata (link previews off): a light-grey line globe, the host and the URL.
  The kind of image and the description come from shelf-core's `LinkMeta.image_kind`
  (`preview` | `favicon`) and `LinkMeta.description`, read by name through its serde form, so the
  view works before and after those fields land: a missing or unknown kind is treated as a
  preview (shown big), a missing description shows none. Until then tests and screenshots set
  them through `preview::override_link_extras`, which can go once the fields exist.

## Size and position

The panel is as wide as the notch (side mounts: 240–440 px) and opens on the inner side of the Shelf:

| Mount | Panel |
| --- | --- |
| Top | Below the notch |
| Bottom | Above the notch |
| Left / Right | Beside the column, toward the screen centre, centred on the column |

Height follows the content: images and posters by aspect ratio, clamped to 120 px body minimum,
620 px panel maximum and the work area (16 px margin). Colours, SVG and text use fixed compact
heights (text grows with its line count up to a cap and then scrolls; links grow with their
description lines, and a link preview image follows its aspect ratio like an image).

### One window, grown

The panel lives in the Shelf's own layered window: the canvas grows along the depth axis by the
panel's reserve while it is open and shrinks back when it closes. A second window was rejected:

- The hover keep-open, inside/outside click tests, focus, Esc and z-order all already treat "the
  Shelf window" as the Shelf. With one window the preview is automatically part of it; the
  hover rectangle (`hover-width/height`) now covers notch ∪ panel.
- A second layered window would need its own surface, its own z-order and activation dance,
  a second software-renderer buffer and cross-window hit testing.
- Transparent pixels of a layered window are click-through, so the bigger canvas does not block the
  desktop around the panel.

For bottom and right mounts growing the canvas moves the window origin. The move, the resize and
the new frame happen in one `UpdateLayeredWindowIndirect` call (`pptDst` + `psize`), so the notch
does not jump for a frame. Opening raises the Shelf; Ctrl+Shift+V still takes focus as before.

## Motion

Driven from Rust (`PreviewMotion`) by a 16 ms timer that runs only while something animates or a
decode is in flight.

- Open: 200 ms slide from the Shelf edge (14 px), scale 0.88 → 1 and fade, ease-out.
- Close the panel alone: 150 ms back; the body stays until it has slid away, then everything is freed.
- Hide the Shelf with a panel open: both fade over 120 ms. The canvas stays anchored at its full
  size until the window hides, then the panel and its raster are freed.
- Switch: the old body fades out (90 ms), the new one fades in (140 ms) once it has loaded, while
  the panel height animates (200 ms). This "fade through" keeps only one raster installed.
- Reduced motion (Windows "Animation effects" off): every change snaps.

## Memory

- One installed raster (image, poster, SVG render, link image or favicon), initially at the body's pixel size.
  A 3840×2160 PNG becomes ≈ 1.7 MiB at 1.5× scale instead of 31.6 MiB.
  The first zoom-in can replace it with a raster at up to four times the body's pixel dimensions,
  limited to source resolution and 2560 px on the long side. A square RGBA8 raster at the cap
  holds 25 MiB, excluding the canvas and temporary decoder buffers. The preview releases it on close.
- Decoding goes through `preview::decode_bounded(path, side)`: the Windows Shell thumbnail
  (scaled WIC decode for images, the thumbnail provider for video posters), falling back to
  `cloudwind_shelf_core::thumbs::decode_thumbnail`. When the bounded-decode work in
  `t3/shelf-memory-storage-audit-fixes-1` lands this is the one place to point at it.
- One worker thread per decode (512 KiB stack), one in flight; a newer request replaces a queued one
  and a generation counter drops stale results. The old raster is released before the new one is
  installed.
- Text is capped at 20,000 characters for display; SVG input at 2 MiB.
- No video decoder runs in the agent: posters come from the Shell; inline playback runs in a helper
  process that exists only while a video preview is open and exits when it closes
  ([VIDEO_PLAYBACK](perf/VIDEO_PLAYBACK.md)).
- Close, Shelf hide, drag mode, edge change and turning previews off free the raster and shrink the
  canvas (and with it the layered window's DIB) back to the Shelf alone.

### Measured

`cargo run --release -p cloudwind-shelf-ui --example preview_memory -- <scale> <video>`: Private
Bytes of a process rendering the Shelf with Slint's software renderer into a canvas-sized frame
buffer (as the layered window does), after a warm-up open/close of each kind. 1920×1080 display,
default cards, synthetic 1080p H.264 clip for the video.

| Preview | 1.0× open | 1.5× open | 2.0× open | Raster held (1.5×) | After close |
| --- | --- | --- | --- | --- | --- |
| 4K image (3840×2160 PNG) | +2.4 MiB | +5.2 MiB | +3.6 MiB | 1.72 MiB | back to baseline (±0.8 MiB noise) |
| Long text (190 KB, shows 20k chars) | +2.1 MiB | +4.4 MiB | +4.8 MiB | — | baseline |
| SVG (400 shapes) | +2.3 MiB | +4.4 MiB | +5.8 MiB | 0.18 MiB | baseline |
| Video poster (1080p) | +2.1 MiB | +5.6 MiB | +5.5 MiB | 1.72 MiB | baseline |

Most of the cost is the bigger frame buffer while the panel is on screen (canvas × scale² × 4 bytes);
the raster is the rest. 2.0× is cheaper for images than 1.5× because the 1032 px work area caps the
panel lower. Closed, the preview holds nothing and runs no timer or thread.

The running agent could not be measured with the panel open without injecting input (clicks need
the mouse), which this work must not do; the agent uses the same controller, renderer and buffers.

## Video playback

Superseded (round 4, V1): the earlier estimate of 30–80 MiB for an in-process Media Foundation
player was right (measured: +92 MiB commit and 43 DLLs left loaded after stopping), so playback runs
in a separate helper process instead, which returns all of it to the system when the preview closes.
Design, measurements and lifecycle: [docs/perf/VIDEO_PLAYBACK.md](perf/VIDEO_PLAYBACK.md).
Screenshots: `55_preview_video.png` (pre-rolled, Play), `55b` playing with the control bar, `55c`
paused, `55d` unsupported.

## Settings

**Settings → Shelf & clipboard → Show previews** (`shelf.show_previews`, default on). Old configs
without the key load with previews on. With previews off, the eye icon and Space
does nothing, and an open preview closes at once. Settings API: `POST /api/settings` with
`{"shelf":{"show_previews":false}}`.

**Settings → Shelf → Cards → Card details** (`shelf.show_card_details`, default on) is the line at the
bottom of each card: app icon, type and age. Without it titles move down, icons sit in the middle of
the space above and pictures have no dark fade. Shortcut hints, stack numbers and the download button stay.
