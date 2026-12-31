# Retiring the web dashboard

Last updated: 2026-12-05.

The HTML dashboard (`crates/cloudwind-agent/src/ui.html`, ~3.5k lines, served on the agent's local UI port) is gone.
The on-demand desktop app (`crates/cloudwind-desktop`, Slint, dark only) is the only Cloudwind UI besides the Shelf.
The agent's port `127.0.0.1:47616` now serves only the JSON API the desktop app uses; `GET /` returns a one-line
plain-text note and everything else that isn't an API route is `404`.

## Inventory

Status: **ported** = new in the desktop app with this change; **in app** = the desktop app already had it;
**dropped** = intentionally not carried over; **skipped** = LocalSend, removed separately (2026-12-05).

### Sidebar and page chrome

| Dashboard item | Status | Where / why |
| --- | --- | --- |
| Agent status chip (Connecting / Online / Syncing) | in app | Every page shows a load error bar when the agent is unreachable; **Sync now** shows "Syncing…". |
| Overview / Received / Settings tabs | in app | Library, Devices (with sending) and Settings pages. |
| Received badge (temporary item count) | in app | Library **Quick Send** tab count and the Send page's Received list. |
| Sidebar summary: LAN address | in app | Devices → This PC (addresses and port). |
| Pair Phone dialog (QR, copy code) | in app | Devices → Pair phone (QR rendered natively, copy code, new QR). |
| Version label | in app | Settings header pill. |
| Light / dark theme toggle | dropped | Owner: dark only. The desktop app's own Pure Black / Dark / System switch was removed too; the window is always black. |
| Toast messages | in app | Per-page feedback bar. |
| Visibility-aware 3 s polling | in app | The desktop app polls only the visible page every 2 s (Library uses the long-poll events endpoint). |
| LocalSend incoming-transfer banner (Accept / Reject / Always trust) | skipped | LocalSend interop is removed. |

### Overview

| Dashboard item | Status | Where / why |
| --- | --- | --- |
| Uptime ("Running for …") | dropped | Not useful to the user; the tray icon already shows the agent is running. |
| Pipeline hero: % synced ring, "Left to sync" title and pill | in app (simplified) | **Left to sync** tile (count and bytes). The ring/percent repeated the same number. |
| Route chip ("Listening on Wi-Fi") and session transfer count | dropped | Redundant with the Session direct / cloud tile. |
| Phone stage: sent this session, direct vs cloud split | in app | **Session direct / cloud** tile. |
| PC stage: files stored, % verified, retrying | in app | **Stored on PC** and **Retrying** tiles. "% verified" was always 100% minus retrying, so it is dropped. |
| PC stage: items on the Quick Send shelf | in app | Library Quick Send tab. |
| Throughput legend split Direct / Cloud / Shelf and live readout | dropped | Too detailed for an add-on status view; totals stay. |
| Destinations: Direct address | in app | Devices → This PC. |
| Destinations: Retrying count | in app | Retrying tile. |
| Quick Send & Shelf list (All / Temporary / Saved filters, Open folder, Manage all) | in app | Send page → Received (Temporary / Saved, Save / Open / Show in folder / Delete, Open folder) and Library. |
| Sending to your phone (outbox, Cancel) | in app | Send page outgoing queue with Cancel. |
| Recent activity (direct / cloud / shelf / error / info events) | ported | Settings → **Recent activity**: newest 8 events with a colored kind dot and "x min ago"; long names wrap. |
| Recent activity filters and "Show all N events" | dropped | The agent keeps a short session log; 8 newest rows cover it without filter UI. |

### Received

| Dashboard item | Status | Where / why |
| --- | --- | --- |
| Temporary list with time left, Save / Open / Reveal / Delete | in app | Send page → Received. |
| Saved list | in app | Send page → Received. |
| Auto-delete timer shortcut | in app | Settings → Received files & Quick Send → Keep Quick Send files. |
| Open Received folder | in app | Send page and Settings (Open). |

### Settings

| Dashboard item | Status | Where / why |
| --- | --- | --- |
| Start with Windows | in app | Settings → Startup & system. |
| Dashboard port | in app | Startup & system → Local API port. |
| Received folder | in app | Received files & Quick Send. |
| Keep temporary files (1 h – 7 d) | in app | Received files & Quick Send. |
| Shelf: enable, hotkey, hot zone + edge, hover-open + delay, auto-reveal, clipboard capture, retention, link previews | in app | Shelf & clipboard (all apply live, as before). |
| Receive with LocalSend, LocalSend PIN, trusted LocalSend devices | skipped | LocalSend interop is removed. |
| Windows App install / update | in app | Startup & system → Windows Start Menu app. |
| System details: LAN port, config file, running binary, version | in app | Startup & system (long paths are middle-elided with a tooltip). |
| System details: certificate fingerprint | ported | Startup & system → LAN certificate (it was fetched but not shown). |
| "?" info accordions | dropped | Each desktop row has a subtitle with the same explanation. |

## Agent changes

- Deleted `ui.html` and the code that served it. `GET /` returns a short `text/plain` note; `/index.html` is `404`.
- `GET /api/pair` no longer returns the `svg` QR (only the dashboard drew it; the desktop app renders the QR from
  `code`). The `qrcode` SVG renderer stays for `cloudwind pair --svg`.
- No other `/api/*` endpoint was dashboard-only: everything left is used by the desktop app, the tests, or
  `crates/cloudwind-agent/tests/shelf_drag_live.ps1` (`/api/settings`, `POST /api/shelf/categories`). The
  `/api/localsend/*` routes went with the LocalSend removal.
- Protection: still bound to `127.0.0.1` only. The old checks allowed an `Origin` from any `localhost` /
  `127.0.0.1` port (for the dashboard page) and checked the `Host` header only on Shelf routes. With no page left,
  every request now needs a loopback `Host` (blocks DNS rebinding) and **no** `Origin` header (browsers send one on
  every cross-origin request and every POST, so other local web pages can't drive the API). There was never a
  token, so the desktop app (which sends no `Origin`) needed no change.
- Tray **Open Cloudwind** / **Send…**, tray click, and `cloudwind run --open` (including a second start with `--open`)
  launch `cloudwind-desktop.exe`. The browser fallback is gone: if the exe is missing or fails to start, a Cloudwind
  message box says so (on its own short-lived thread).

## Follow-up (2026-12-05)

- The unused `theme` setting is gone from `Config`, `cloudwind init` and `/api/settings`. An old `config.json`
  that still has `"theme"` loads normally and the key is dropped on the next save; a `theme` field sent to
  `POST /api/settings` is ignored.
