# Slipstream 1.1 backlog

The owner's list from 2026-12-05, right after the 0.1.0 draft release. This is a list of things to do, not a schedule: we pick items one by one and plan them in rounds. Keep each item to what was asked (see "no unrequested features").

Status key: `todo` · `research` · `decided` · `parked`

## Desktop: notifications and sending

| # | Item | Status |
|---|------|--------|
| D1 | **Receive notch.** When something arrives (e.g. from the phone), a small notch drops down at the top: "Received from <device name>", with an animated tick, then it slides away. It must **not take keyboard focus**. Clicking it expands to the full shelf. | todo |
| D2 | **Sent notch.** The same small notch for a finished send: "Sent to <device name>" with a tick. | todo |
| D3 | **Close while sending.** Once something is queued in Quick Send (right-click → send, drag-to-send, any path), the user can close the shelf and walk away. The send carries on in the background. When it finishes, the D2 notch shows and the item settles back flat. Check first whether the shelf really refuses to close today while a send is queued. | todo |
| D4 | **Send queue + failure/queue notches.** Today a second send is refused with "A transfer is already in progress". Instead, queue sends and run them in order, including when the device isn't reachable yet. Notch states: "Added to queue" (with how many are waiting), "Sent to <device>", and "Couldn't send to <device>" (click opens the shelf at the error). | todo |

## Desktop: shelf and preview

| # | Item | Status |
|---|------|--------|
| S1 | **Drag out of preview.** When an image (or any item) is dragged out of the preview panel, hide the preview as soon as the drag starts, so it doesn't cover the drop target. | todo |
| S2 | **Preview zoom.** Zoom in and out of an image with the scroll wheel or touchpad pinch, while the pointer is over the image. Watch memory: zooming needs a sharper decode than the panel-size raster, so cap it and free it when the preview closes. If it can't be done cheaply, say so. | todo |
| S3 | **"Save to device" hover button on received Quick Send items.** Show an icon on hover, only for items that came in, so saving doesn't need the right-click menu. Order: the new save icon in the middle, clipboard at the far right. | todo |
| S4 | **Bug: unstarring.** Star an item, then unstar it, and the right-click menu still treats it as starred: "Save to device" disappears. Unstarring must fully restore the item's normal state and menu. | todo |
| S5 | **Right-click menu can extend past the shelf window.** Keep the menu opening at the cursor. With many categories it may grow beyond the shelf (max height, then scroll) instead of being cramped inside it. Report the cost first. Slint's own popups stay inside their window, so this probably needs a separate small window or a temporarily larger canvas (the preview already uses the larger canvas). | research → todo |
| S6 | **"+" pinned at the right edge.** Once the category pills reach the right edge of the row, "+" stays fixed there. The other pills scroll underneath it, behind a black backing that fades smoothly to transparent on its left side. Pressing "+" grows that same black area into the new-category input, right there, with no scrolling to the end. (This replaces the earlier "auto-scroll on +" idea.) | todo |
| S7 | **Right-click menu on shelf category pills:** Delete category, and the Private toggle. | todo |
| S8 | **Category colours.** Each category can have a colour: 6 colours × 2 shades each. One shade is muted (like the reference screenshot: blue "Colors", red "Email templates", green "Assets"). The other is the Material You–style tone of the same hue. | todo |
| S9 | Ctrl+1/2/3 badges on cards: **keep as they are.** The owner decided they look fine and stay always visible. Ctrl stays the modifier, since the shelf has focus while open. | decided |
| S10 | **Desktop video type filter:** the desktop shelf draws video cards separately, but its type filter still groups video under Images. Give video its own type filter, matching the phone (P8). | todo |
| S11 | **Multi-select copy** (from R2): Ctrl+click / Shift+click to select several cards. Copy them all with Enter or Ctrl+C, or drag them all out at once. Text items are joined with line breaks; files and images go out as one file list. Order is on-screen order, shown by small 1/2/3 badges. A small "Copy N" button appears while 2+ cards are selected. | todo |
| S12 | **Drag-to-send zone for shelf cards:** while dragging a card (or a multi-selection) that is already in the shelf, from any view (All, Starred, a collection…), show the Quick Send box with the same look and behaviour as when dragging something in from outside: black backing, black-to-transparent fade on its inner edge. Dropping on it sends to the phone. It appears on whichever side (left or right) is farther from the dragged card; on an exact tie it goes right. | todo |
| S13 | **Rearrange collections by dragging** their pills in the shelf. The other pills smoothly slide aside to make room. The order is saved and used everywhere collections are listed. | todo |

## Phone (Android)

| # | Item | Status |
|---|------|--------|
| P1 | **Send button:** a large "+" or send button fixed bottom-right (like Google Drive) to pick any file(s) and send them. Files only, no text sending for now. | todo |
| P2 | **Add inside a category:** a "+" at the bottom of a category or collection screen adds a picked file to that category. | todo |
| P3 | **Theme setting:** rename "Dark OLED" to plain "Theme". Decided 2026-12-05: label only, the app stays dark. | todo |
| P5 | **Clip cards without subtext:** no link URL and no time under clips. Tapping is easy on a phone, so details can live behind the tap. | todo |
| P6 | **"Sent from your PC" uses the Clips layout:** the same cards as Clips (image, photo, video, link…) instead of the list rows. Copy and the other actions move behind a tap on the item. | todo |
| P7 | **Clip detail sheet layout:** Created / Source / Size currently sit on separate lines and waste space. Redesign the block to be compact (it doesn't have to be one line). | todo |
| P8 | **Video filter/category:** video is lumped in with images; it should be its own type. | todo |
| P4 | **Persistent notification:** use the Slipstream logo instead of the download icon. Change the text to something like "Slipstream is connected to <device>" instead of "Ready to receive from <device>". | todo |

## Research

| # | Item | Status |
|---|------|--------|
| R1 | **Receiving on Android without a constant notification.** All we need is a "ping" that wakes the app so it can receive. Survey how other apps do this (e.g. high-priority push messages, Bluetooth LE / companion-device presence, Nearby-style wake-ups, scheduled or exact work), with the trade-offs: battery, Google Play services dependency, reliability, and our "cloud is backup only" rule. | decided: hold |
| R2 | **Multiple copy / multiple paste.** Study how Supaste handles copying several items and pasting them in sequence (paste stack / queue), and propose the simplest version for Slipstream. | decided: build as S11 |
| R3 | **Image OCR.** Use the operating system's built-in OCR. Far future; don't plan it now. | parked |

## Round 1 (started 2026-12-05)

- Claude: D1 + D2 + D3 (background send, Received/Sent notches): merged
- GPT: S4, S1, S3, S2 (unstar bug, drag-out hides preview, save-on-hover, preview zoom): merged
- Gemini: S6, S7, S8 (pinned "+", category pill menu, category colours): merged
- GPT: P5-P8 (phone clip cards, From-PC layout, detail sheet, video type): merged
- Gemini: P1, P2, P4 (phone send button, "+" in category, notification)
- Claude: R1 + R2 research docs: merged (docs/research/ANDROID_WAKE.md, MULTI_PASTE.md)
- GPT: S5 (menu past the shelf edge) added to the shelf session: merged
- Gemini: P1, P2, P4: merged
- Claude: S11 + S12 + S10 (multi-select copy, drag-to-send zone, desktop video filter): merged
- R1 decided 2026-12-05: keep the always-on notification for now
- Waiting on the owner: P3 (theme)

## Grain (our speech-to-text app)

| # | Item | Status |
|---|------|--------|
| G1 | **Grain integration:** clips carrying Grain's clipboard marker go to a built-in **Grain** collection (default colour slate `#24323C`, editable). A setting "Keep Grain dictations out of All" is on by default. The contract is in docs/integrations/GRAIN.md. | todo |

## Round 2 (started 2026-12-05; no Claude, no Gemini)

- GPT: D4 + S13 (send queue and notches, collection reordering): merged
- GPT: G1 + P3 (Grain integration, phone Theme rename): merged

## Round 3: feedback from the first real use (2026-12-05)

| # | Item | Status |
|---|------|--------|
| F1 | **Drag-to-send box shows immediately:** it appears as soon as a card drag starts, with a quick fade-in, so the user knows which side to go to. Today it only shows near the edge. | todo |
| F2 | **Preview is not a drag source:** no drag-out from the preview for any type. Dragging pans the zoomed image instead. Allow more zoom than 2× if memory allows. | todo |
| F3 | **Selection semantics:** a single click only opens the preview and never anchors a selection. Ctrl+click selects that card (even the first one, showing the blue ring right away), and further Ctrl+clicks add cards. Shift+click selects the first card, then the range. Bug: after opening and closing a preview, the previewed card got counted in the next Ctrl+selection, and a first lone Ctrl+click looked like it did nothing. | todo |
| F4 | **Compact colour picker in the collection pill menu:** a single "Colour" row showing the current colour (or None) that expands into the swatches, instead of the large always-open grid. | todo |
| F5 | **Smoother notch animation:** the small Received/Sent/queue notches open and close jerkily. They should ease in and out smoothly. | todo |
| F6 | **Bug: the previous app's taskbar button sometimes flashes red/orange** after returning from the shelf. Probably a refused `SetForegroundWindow` during focus restore. | todo |

Round 3 sessions: GPT: F2 + F3 + F6 · Gemini: F1 + F4 + F5 · all merged 2026-12-06, plus larger card icons and white selected coloured pills

## Optimisation phase (2026-12-06): done

Sessions A–K are merged. They made the shelf and notches lighter and faster without changing how anything looks or behaves. The plan and per-session reports are in `docs/perf/`, and the combined numbers are at the top of `docs/SIZE_MEMORY.md`. Headlines:
- **Opening:** 5,000-item first open 17.2 → 10.5 MiB private, warm reveal 23.9 → 3.7 ms.
- **Scrolling:** memory holds a constant ceiling. Making thumbnails peaked at 99 → 25 MiB commit on the 2,000-item stress library.
- **Closed:** the idle closed shelf shows about 0.2–0.4 MiB in Task Manager (was 1.2–5.4), and it stays flat.
- **Preview:** click to preview 54.6 → 24.9 ms. The app no longer depends on the Windows Shell for image previews or thumbnails.
- **Measuring:** a stress library and bench at `D:\SlipstreamBench`, from `tools/bench/` (see `docs/perf/STRESS_BENCH.md`).
- **Decided:** hover-open keeps keyboard focus, which costs about 3 MiB of TSF.
- **Parked:** generating Shell thumbnails for non-image files (PDF/docx) only on demand, about 4 MiB commit, and the upstream Slint path-fill patch (session B).

## Round 4: back to user experience (2026-12-06)

| # | Item | Status |
|---|------|--------|
| U1 | **Bug: the star on cards moved to the middle.** It must sit in the card's top-right corner, as before. | done |
| U2 | **Text size and weight settings for the shelf.** Size: Small / Medium / Large. Weight: three tiers (e.g. Light / Regular / Bold). The default stays as it is today. About 30–35% of testers' complaints were about this. Keep it memory-conservative: don't load extra font files unless a non-default weight is chosen. | done |
| U3 | **Colour cards show only the hex value.** Remove the RGB line. | done |
| V1 | **Video playback in preview.** Play inline in the preview panel (play/pause, scrub, time, mute; Space plays). The player is a helper process that pre-rolls when a video preview opens and exits when it closes, so idle, closed and non-video memory don't change. Unsupported formats offer Open in player. [VIDEO_PLAYBACK](perf/VIDEO_PLAYBACK.md). | done |
| V1b | **Loading is not "can't play".** A slow load (big file, slow or cloud drive, cold start) stays loading, with pulsing dots once Play is pressed. Only a real decode failure says "This video can't play here". Audio-only files play; a crashed helper is retried once. | done |
| U4 | **Left/right shelves: two pill rows.** Upper row: type filters, Quick Send, Favorites (star third), with "+" at the right end. Lower row: All and the collections, the only part that scrolls, at a gentler wheel speed. Top/bottom shelves are unchanged. | done |

Released as **Slipstream 0.1.1** (draft, tag `slipstream-v0.1.1`).
