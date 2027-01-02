# Perch Features & Power-User Guide

A complete reference for everything included in **Perch** — keyboard shortcuts, Paste Stack, rich formats, secrets protection, Grain integration, phone sync, and performance details.

For a quick overview and downloads, see the main **[README](../README.md)**.

---

## Performance & Footprint (Windows)

Perch is built in Rust with native OS hooks and Slint — no Electron, and no bundled browser engine.

Measured on **Windows 11 x64** on a **2,000-item library** *(40% images — 20% 2K/4K, 50% ~1080p, 30% ≤720p — plus 60% links, files, and text)*:

| State | Private Working Set |
| --- | --- |
| **Shelf closed** | **about 1 MB** |
| **Shelf open** | **about 9 MB** |
| **Scrolling** | **9–11 MB** |
| **Large image preview** | **about 11 MB** |
| **Desktop window (Library / Send / Settings) when closed** | **0 MB** *(exits completely; tray agent stays ready)* |

- **On-demand helpers:** Windows Shell file thumbnails and inline video playback run in short-lived helper processes that exit when done. Their memory is not included in the table.
- **Short peaks:** Loading several new pictures at once can add up to about 15 MB for a moment.
- **Smart idle trimming:** Memory is released automatically after the Shelf settles and after push-wake requests.
- **Zero idle hooks for Paste Stack:** Keyboard/foreground hooks for Paste Stack exist only while a stack is actively armed and tear down immediately when finished.

---

## Screen-Edge Shelf

- **Edges & Styles:** Mount to the **Top, Bottom, Left, or Right** edge of any monitor (opens on the monitor under your cursor). Choose **Docked** (flush with the screen edge) or **Floating** (detached with rounded corners).
- **Card details:** In Shelf settings under **Cards**, hide the app, type and time at the bottom of cards.
- **Themes & Sizes:** **Dark**, **Light**, or **Match system** theme for the Shelf; **5 Shelf size tiers** (`XS`, `S`, `M`, `L`, `XL`), **4 card sizes** (`Small`, `Medium`, `Default`, `Large`), and live **text size** & **weight** controls.
- **Multi-monitor & mixed DPI:** Full per-monitor DPI scaling and high-refresh-rate animation pacing across Windows, macOS, and Linux.
- **Collections:** Built-in **Favorites**, **Quick Send**, **All**, and **Grain** lanes plus unlimited custom collections. Drag pills to reorder, right-click to pick from 6 muted or vivid colours, choose for each one whether it syncs with your devices and is backed up, lock it, or assign dedicated shortcuts.
- **Search & type filters:** Start typing as soon as the Shelf opens to search across text, titles, links, and filenames. Filter by **Text, Code, Links, Images, Videos, Files, and Colours**.
- **Multi-select & drag anywhere:** Single-click selects a card; `Ctrl+click` or `Shift+click` selects multiple cards to copy or drag out together in on-screen order (images, videos, and files drop as real files; text, links, and colours drop as text).

---

## Desktop App: Your Library

Open it from the tray icon (**Open Perch**). It closes completely when you close the window; the Shelf keeps working.

- **First setup:** the very first start of Perch opens a short setup: which side the Shelf lives on, docked or floating, light or dark, its width, and your other devices. The real Shelf is open beside the window and follows every choice, with a few example cards while it is still empty; on a small screen it looks in after each one. At the end you try the shortcut, or choose your own. Skip it if you like. Open it again in **Settings > About > Run again**.
- **Everything in one grid:** All, Starred, Quick Send and your collections are in the sidebar. The cards all have the same size.
- **Narrow it down:** filter by text, code, links, images, videos, files or colours, by what is on this computer or only in the cloud, or search with `Ctrl+F`.
- **Full-window preview:** double-click a card or press `Space`. The arrow keys go to the next one. Pictures, text, code and links are shown whole, next to where they came from and what can be done with them.
- **Choose several:** `Ctrl+click`, `Shift+click` or `Ctrl+A`, then copy, add to a collection, send to a device or delete. A delete can be undone for 5 seconds.
- **Drag:** onto a collection in the sidebar, or out of the window into another app. Drop files on the **Devices** page to send them.
- **Devices in one place:** your computers and phones in rows, what each collection syncs and backs up, Google Drive, and received files are all on the **Devices** page. Drag files onto a device to send them to it.
- **Room for the cards:** the button next to the name shrinks the sidebar to its icons. Rename collections there, and find settings at the bottom.

| Shortcut | Action |
| --- | --- |
| `Arrow keys`, `Home`, `End`, `Page Up` / `Page Down` | Move between cards (with `Shift`: choose several) |
| `Space` / double-click | Preview |
| `Enter` / `Ctrl+C` | Copy |
| `Ctrl+F` or `/` | Search |
| `Ctrl+N` | New note |
| `Ctrl+E` | Edit or rename |
| `Delete` | Delete, with Undo |

---

## Keyboard Shortcuts & Fast Capture

All global shortcuts can be recorded or cleared under **Desktop Settings → Shortcuts** (conflicts and reserved macOS chords are rejected before saving).

### Global Shortcuts (work from any app)

| Action | Windows / Linux | macOS | Notes |
| --- | --- | --- | --- |
| **Open / close Shelf** | `Ctrl+Shift+V` (Linux: `Alt+Shift+V`) | `Ctrl+Shift+V` | Customizable; or hover screen edge |
| **Capture selection to All** | `Alt+Shift+C` | `Ctrl+Option+C` | Saves selected text/files/image even if passive clipboard capture is off |
| **Screenshot to All** | `Alt+Shift+S` | `Ctrl+Option+S` | Uses the native OS screenshot tool (`ms-screenclip` / `screencapture` / portal) |
| **Start / stop Paste Stack** | `Alt+Shift+P` | `Cmd+Shift+C` | Copy several things in a row, then paste them in order |
| **Paste as plain text, paste the newest item from this or another computer** | Off | Off | Record a shortcut to turn them on |
| **Pause / resume clipboard capture** | `Ctrl+Shift+Alt+P` | `Ctrl+Shift+Alt+P` | Stops the clipboard watcher completely while paused |
| **Per-collection shortcuts** | Custom | Custom | Assign **Open**, **Capture**, or **Screenshot** hotkeys to any collection |

- **Top-centre status notch:** Compact, non-focus-stealing confirmation (*Saved to All*, *Sent*, *Received*, batch progress ring) — click a saved notch to jump straight to that collection.

### Inside the Shelf

| Shortcut | Action |
| --- | --- |
| **Type anything** | Instant search across clips, titles, and URLs |
| `Tab` / `Shift+Tab` | Cycle across collections |
| `Arrow keys` | Move card selection |
| `Enter` / Double-click | Copy & auto-paste into your previous app (copy-only in terminals/elevated apps) |
| `Alt+Enter` | Paste and **keep the Shelf open** |
| `Shift+Enter` | Paste as **plain text** (strips HTML/RTF formatting) |
| `Ctrl+1` … `Ctrl+9` | Instant paste for the first 9 visible cards |
| `Space` (or hover eye icon) | Toggle the **Preview panel** (and play/pause inline video when previewing video) |
| `Alt+S` | Add/remove selected card in **Paste Stack** |
| `Ctrl+N` (or `+` button) | Create a **new text clip** directly |
| `Esc` | Close preview/menu first, then close the Shelf |

---

## Paste Stack

Paste Stack lets you queue multiple clips and paste them back one by one using your normal `Ctrl+V` / `Cmd+V`.

- **Collect mode:** Start Paste Stack via its shortcut or header pill, copy several items in a row across apps, and watch them queue live inside the Shelf (`#1`, `#2`, `#3`…).
- **Pick from the Shelf:** Press `Alt+S` (or right-click → **Add to paste stack**) on existing cards — including concealed secrets.
- **Sequential pasting:** While armed, every normal `Ctrl+V` / `Cmd+V` pastes the next item and automatically advances the queue. Pause, close, switch apps, or press `Esc` to disarm immediately.

---

## Rich Formats, Quick Transforms & Inline Editing

- **Lazy HTML & RTF preservation:** Copied rich text keeps its **HTML** and **RTF** formatting (up to 2 MiB per clip) in a separate table that is never read during card browsing or scrolling — only when you paste.
- **Paste as plain text:** Press `Shift+Enter` or choose **Copy as plain text** from the card menu to strip formatting.
- **Quick transforms (right-click → Transform & copy):**
  - **Text:** `UPPERCASE`, `lowercase`, `Title Case`, `Trim whitespace`, `Join lines`
  - **Links:** `Strip tracking parameters` (removes `utm_*`, `fbclid`, `gclid`, X/Twitter tracking params, etc., while preserving functional query params like YouTube `v=`/`t=` and search `q=`)
  - **Colours:** Copy directly as `HEX`, `RGB`, or `HSL`
- **Inline editing & custom titles:** Edit any text clip right inside the Preview panel (`Ctrl+S` / `Ctrl+Enter` to save), rename any card with a custom searchable title, or create a brand-new clip with `+` / `Ctrl+N`.

---

## Instant Preview Panel

Open with the hover **eye** icon or `Space` — slides out beside the Shelf without shifting the Shelf window:

- **Images & SVGs:** Smooth wheel/pinch zoom up to 4× and drag-to-pan; SVGs show both rendered preview and source markup.
- **Inline video playback:** Play/pause (`Space`), scrub bar, duration, and mute in an on-demand helper process.
- **Colour swatches:** One-click copy in **HEX, RGB, CMYK, and HSL**.
- **Link previews (opt-in, off by default):** Shows page thumbnail, title, description, and URL without sending cookies and never fetches localhost or private-network URLs.
- **Quick actions:** Copy, Open, Show in folder, Edit, Rename, and Protect/Unprotect.

---

## Security, Secrets Protection & Excluded Apps

Perch is designed to keep sensitive data safe without getting in your way:

- **Automatic secret detection:** Detects **API keys, auth tokens, passwords, private keys, credit cards (Luhn-validated), database connection strings, sign-in magic links, and license keys** as you copy them.
  - Sign-in links are stored as plain text so link previewers never fetch them.
- **Concealed & OS-sealed storage:**
  - Secret cards appear masked (`••••••••••••`) with their type badge and countdown timer — plaintext is stripped from the main SQLite table and FTS5 search index.
  - Payloads are sealed with OS-backed encryption (**Windows DPAPI**, **macOS Keychain + ChaCha20-Poly1305**, **Linux Secret Service / `0600` key + ChaCha20-Poly1305**).
- **OS unlock (Windows Hello / Touch ID):** Optionally require biometric/PIN unlock before revealing or copying a secret, with a convenient **60-second unlock session** so you aren't prompted repeatedly.
- **Auto-expiry & Keep:** Concealed secrets auto-delete on schedule (`15m`, `1h`, `24h`, or `Never`) unless you explicitly mark one **Keep**. You can also manually **Protect / Unprotect** any clip.
- **Protect anything:** Protect a note, picture or file the same way from its card menu.
- **Locked collections:** Choose **Lock** in a collection's menu to encrypt it and take it out of **All** and search. It opens with Windows Hello, Touch ID, or the phone's fingerprint, face or code, and locks again when the Shelf closes or you leave the phone app.
- **Synced only encrypted:** Protected items and locked collections reach your other devices and your Drive encrypted, and each device opens them with its own unlock. Copied secrets carry the OS hints that keep them out of other clipboard histories, and protected Quick Send items are kept off disk.
- **Excluded apps:** Built-in password managers (1Password, Bitwarden, KeePass, KeePassXC, LastPass, etc.) are skipped automatically, and you can add any additional apps under **Settings → Clipboard → Excluded apps**.

---

## Your Devices

Join a computer or phone **once** and it syncs with all your other devices. There is no main computer, and you don't need an account: on the same Wi-Fi, everything travels directly between your devices.

- **Joining:** A computer joins with a short code from any of your computers, a phone by scanning a computer's QR code. A new device first receives all shared collections and adds its own. Joining never deletes anything.
- **Collections everywhere:** Shared collections and their items stay the same on every computer and phone: adding, editing, renaming, moving, starring and deleting. Turn off **Sync with your devices** to keep a collection on one device.
- **Offline changes:** Changes made while devices are apart are merged when they next meet. The most recent action wins, whatever order the devices reconnect in. Delete an item on one device and edit it later on another, and the edit is kept.
- **Google Drive (optional):** Sign in with Google to back up your collections to your own Drive and sync them between different networks. Devices with the same Google account connect by themselves. Perch can only see the files it made there. Each collection has its own **Back up to Google Drive** switch; **All** is not backed up unless you turn it on.
- **Live clipboard between computers:** What you copy on one computer is added to the others' history and clipboard. Choose text, links, images and files separately, set a file size limit (default 512 MB), or turn it off. Phones don't take part.
- **Quick Send to any device:** Send to a chosen computer or phone.
- **Leaving and removing:** Remove a lost device from any other device, or leave from the device itself. It stops syncing and keeps its own copy of the items.

Without Google Drive, phones reach each other through a computer, so changes between two phones wait until one of your computers is on.

---

## Phone Transfer & Android Push Wake

The phone home screen shows Recent, Dropped to you and collections; Android also shows types. It opens in light mode by default, with dark mode available. On phones, Quick Send is called **Drop**.

- **Quick Send:** Drag any file, image, video, text, or link to the screen edge and drop onto **Quick Send** — or drag any existing Shelf card straight to the Quick Send box that slides in on the opposite side.
- **Batch transfers:** Sending many files shows a single calm progress notch on desktop and one grouped notification on Android.
- **Offline queueing & resume:** If your phone is offline or leaves Wi-Fi, items queue locally (up to 7 days) and resume automatically using HTTP Range when it reconnects.
- **Auto-expiring Quick Send arrivals:** Items received from your phone appear in the **Quick Send** tab with an expiry countdown (`1h`–`7d`, default `24h`). Click **Save** (or drag onto **All** / any collection) to keep permanently.
- **Android push wake (no always-on background service):** Sending from your PC sends a tiny stateless wake signal through Firebase Cloud Messaging to wake a closed Android app immediately into a short-lived transfer service, then exits — giving instant delivery without background battery drain. Only a wake ping passes through the relay; your files and clips always travel directly over your home Wi-Fi.
- **iPhone (iOS 17+):** Native SwiftUI companion app with QR pairing, two-way Wi-Fi transfer, collections shared with all your devices, and a Share-sheet extension (sideloaded via Sideloadly; standalone IPA included if your free Apple ID can't sign the Share extension).
- **Updates:** While the phone app is open it looks for a new version once a day and shows once what is new ([how](UPDATES.md)). Android downloads and installs it after you press **Update**; the iPhone opens the download page. **Settings → Updates** has the newest version, **Look now** and a switch to turn looking off.

---

## Grain Dictation Integration

If you use **[Grain](https://github.com/Punit-Dethe/grain)** for voice dictation:

- Dictations from Grain land automatically in a built-in **Grain** collection on the Shelf.
- Kept out of **All** by default so your clipboard stream stays tidy while every dictation remains instantly searchable (toggleable under **Settings → Clipboard**).
- Supports per-collection shortcuts (e.g., open the Grain collection with one hotkey).
- **Other dictation apps** put their text on the clipboard only to paste it, and then bring back what was there. On Windows such text is left out of your history by itself.

---

## Updates

Perch looks once a day whether a new version is out. A small notice tells you, and a card shows what is new. Press **Update** and Perch downloads it, puts it in place and comes back by itself. Nothing is downloaded before you say so. Turn the daily look off or look right away under **Settings → About**.

The portable version on Windows opens the download page instead.

---

## Data Storage, Backup & Troubleshooting

- **Where data lives (Windows):** Settings and Shelf database are in `%USERPROFILE%\.config\cloudwind\`. Received files save to `%USERPROFILE%\Downloads\Cloudwind` (configurable in Settings).
- **Uninstall safety:** Uninstalling removes the app and shortcuts only — it **never deletes your library, settings, or received files**.
- **Manual backup:** Quit Perch from the tray, then copy `state/shelf.db` and `state/shelf/` together.
- **Phone can't connect on Wi-Fi?**
  - Confirm both devices are on the same Wi-Fi (not Guest Wi-Fi / client isolation).
  - On Windows, set your home Wi-Fi profile to **Private** and make sure TCP port **47615** is allowed (the Windows installer offers a one-click Private firewall option).
  - On Linux with `ufw`: `sudo ufw allow 47615/tcp`.
  - On macOS, allow **Local Network** permission (and **Accessibility** if you want auto-paste).

---

## Coming Soon

Planned additions on the roadmap while keeping the same sub-megabyte idle footprint:

- **Image OCR:** Search and copy text straight out of screenshots and photos on your Shelf.
- **More workflow & cross-device enhancements:** Continued polish across macOS, Linux, and iOS alongside deeper productivity tools.

---

Want to build from source, run tests, or inspect the architecture? See **[`DEVELOPMENT.md`](DEVELOPMENT.md)**.
