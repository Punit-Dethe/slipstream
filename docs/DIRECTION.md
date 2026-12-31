# Product direction

Last updated: 2026-12-05. Read this before making design decisions; prefer choices that keep these doors open.

## What Cloudwind is becoming

Cloudwind is turning into a **clipboard-first app with fast two-way phone ↔ PC transfer**:

1. **Clipboard and shelf first.** The shelf (History, Quick Send, categories, favorites) is the heart of the app.
2. **LocalSend-style transfer, both ways.** Phone → PC and PC → phone should be as fast and as simple as LocalSend:
   pair once (each device has a name you can set), then everything sent between paired devices is accepted
   automatically. On the phone, things from the PC arrive as a heads-up notification (Copy / Open / View).
3. **Shared categories (later).** A shelf category can be shared, so it shows up on the phone too and stays in sync both
   ways: adding to it on the phone adds it on the PC and vice versa. Sharing will likely be on by default for
   categories, with **private categories** that stay on the PC. History (the raw clipboard stream) probably stays
   PC-only or separate.

## Implications for current work

- Treat the paired phone ↔ PC link as a general **two-way channel** for items and category sync. New endpoints and on-disk formats should be versioned and extensible.
- Speed on the LAN matters as much as LocalSend's. Don't add per-item round trips or double encryption on the LAN
  path without a reason.
- Don't build features that assume categories are PC-only or that the phone is upload-only.
- Shelf items need stable ids that can later be synced (avoid ids that only make sense in one SQLite file).
- Keep the phone side tiny: no always-running service; background work stays cheap.

## Decisions (2026-12-04, from the owner)

- **No phone keyboard and no phone clipboard capture.** Don't build an IME or read the phone's clipboard to
  collect items. (Copy *to* the clipboard from a received item is fine.) Things get onto the phone side
  through the Android **share sheet**, with exactly two outcomes:
  1. **Quick Send** — sends straight to the PC.
  2. **Add to a category** — pick a category (shared categories sync to the PC).
  Keep this as simple as possible (e.g. separate share targets, or category direct-share targets), not a
  multi-step flow.
- **Quick Send on the PC** is a temporary inbox. Dropping a card on All or a collection, saving it, or
  starring it creates a permanent library copy. The original keeps its timer and shows Saved next to it.
  Favorites attach to the library copy and can be removed there without deleting the saved item.
- **PC → phone while the app is closed:** an opt-in **Instant receive** toggle on the phone (a small
  `connectedDevice` foreground service holding one LAN connection to the PC, like Sefirah / KDE Connect,
  with the quietest possible notification). Off by default; the 15-minute check stays as the fallback.
  Research: docs/research/BACKGROUND_DELIVERY.md. (Superseded 2026-12-07, see below.)
- **Runtime memory is the top priority**, then speed. Binary/download size comes last: never trade RAM or
  speed for a smaller binary, and don't spend testing effort on size-only wins that touch speed. If a trim's
  gain is small, keep the previous working version. The desktop app stays a separate on-demand exe so the
  always-running agent never carries its UI.

## Decisions (2026-12-05, from the owner)

- phone → PC photo/folder backup retired
- **Reliability before features.** The next phase hardens what exists: clipboard capture, storage,
  retention and history limits measured against established clipboard managers, and the LAN sync /
  Quick Send / pairing path (when to sync, bursts, size limits, offline). Audits:
  docs/audit/CLIPBOARD_AUDIT.md and docs/audit/SYNC_AUDIT.md. Security add-ons (password / API-key
  handling) are later.
- **LocalSend interop is removed.** Cloudwind's own phone app and LAN protocol replace it.
- **The desktop app is the only UI.** The HTML web dashboard is retired; its remaining useful settings
  move into the desktop app; settings that aren't useful are dropped. Its first page is the library
  (2027-01-01): every card in one grid of equal cards, collections in a sidebar that shrinks to icons,
  settings at the bottom of it. Light and dark.
  **Where settings live** (2027-01-01): everything about devices, what syncs, the Google Drive backup,
  the clipboard between computers and received files is on **Devices**; how the Shelf looks and opens
  (and that it starts with the computer) is on **Shelf**, below a picture of it that follows every
  change; **Clipboard**, **Shortcuts** and **About** (with diagnostics) are the rest. There is no
  General or Overview page. Devices are rows with a small picture that open for their details.
- **Hardening defaults** (from the audits): History keeps 500 items / 15 days / 512 MB of files
  that are stored only for History (favorites, categories and kept items are never auto-deleted); phone → category files are capped
  at 50 MB with a one-tap "Quick Send instead"; PC → phone sends auto-download up to 100 MB and ask above
  that; the outbox is per paired phone; data stays in `%USERPROFILE%\.config\cloudwind` for now.

Not decided yet: private-category UX details. Clipboard, shared categories and paired-device transfers use the LAN.

## Decisions (2026-12-07, from the owner)

- **Push wake replaces "no FCM".** PC → phone while the app is closed now wakes the phone with a free,
  content-free FCM data message through a stateless Cloudflare Worker relay (`relay/`, `slipstream-wake`),
  only when the phone isn't already connected. Items still move only over the LAN; no accounts. The relay
  URL is optional, and Instant receive and the 15-minute check stay as fallbacks. Setup: docs/PUSH_WAKE_SETUP.md.

## Decisions (2026-12-20, from the owner)

- **One group of devices, not pairs.** A device joins once and syncs with all the others, can come and go at any time, and first
  receives everything there is. No main PC. Contract: docs/DEVICE_GROUP.md.
- **Collections are the most important thing to sync**, across computers and phones. Contract: docs/COLLECTION_SYNC.md.
- **The most recent action wins**, as if every device had been online on one timeline, whatever order they reconnect in.
- **Live clipboard syncs between computers only**, not to phones.
- Behaviour is matched to CrossPaste, but its code (AGPL) is never copied.
- **Cloud backup and sync through Google Drive**, S3-compatible stores later. Collections by default, All optional. LAN on the same
  network, the cloud for other networks and switched-off devices. Keep the architecture simple. Design: docs/CLOUD.md.
- **Signing in with Google is the group (2026-12-22):** no codes, numbers or questions between devices of one account. A code or QR is only for people who don't sign in.
- **A small hub on Cloudflare (2026-12-22)** connects all open devices live: changes at once, who is online, later Quick Send and live clipboard away from home. It stores nothing and cannot
  read what passes through. The user's own Drive keeps the data, and everything works without the hub, only slower. Design: docs/HUB.md.
