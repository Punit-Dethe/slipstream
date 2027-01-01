<p align="center">
  <img src="assets/brand/slipstream-banner.png" width="400" alt="Slipstream">
</p>

<p align="center">
  <strong>Your clipboard, collections, and devices — one gesture away.</strong><br>
  A native screen-edge Shelf that stays in sync on <strong>Windows, macOS, Linux, Android, and iPhone</strong>.
</p>

<p align="center">
  <a href="https://github.com/Punit-Dethe/slipstream/releases/latest"><strong>Download Latest →</strong></a>
  &nbsp;·&nbsp;
  <a href="docs/FEATURES.md"><strong>Full Feature Guide</strong></a>
  &nbsp;·&nbsp;
  <a href="docs/DEVELOPMENT.md"><strong>Build from Source</strong></a>
</p>

<p align="center">
  <img src="docs/screenshots/readme/01_hero_shelf.png" width="100%" alt="Slipstream top-docked Shelf showing NASA's Cosmic Cliffs nebula photo, a coral colour swatch, a Linear link, a masked API key, a Coldplay link preview, and a JSON file">
</p>

Save anything you copy, find it in a second, and have it on all your devices. **No account, no subscription, and almost no RAM.**

---

## Built to Be Tiny

Most modern clipboard apps eat huge amounts of RAM just sitting quietly in your tray — and grow heavier the more you copy. Slipstream is built natively in Rust + Slint so it stays light, even when you save thousands of clips.

On Windows with 2,000 saved items, 800 of them pictures: **about 1 MB** while the Shelf is closed and **about 9 MB** while it is open.

<details>
  <summary>See the 2,000-item Windows memory breakdown</summary>

Measured on **Windows 11 x64** on a **2,000-item library** *(40% images — 20% 2K/4K, 50% ~1080p, 30% ≤720p — plus 60% links, files, and text)*. This is the private working set, the number Task Manager shows:

| State | Memory |
| --- | --- |
| **Shelf closed** | **about 1 MB** |
| **Shelf open** | **about 9 MB** |
| **Scrolling** | **9–11 MB** |
| **Large image preview** | **about 11 MB** |

With a small library of about 60 items the open Shelf takes about 8 MB. Loading several new pictures at once can add up to about 15 MB for a moment.

File thumbnails and video playback run in separate helper processes that exit as soon as you're done; their memory is not included here.

</details>

---

## What It Does

### Desktop Library
Open Slipstream to browse your saved items in a grid, search, and manage collections in the sidebar.

### Screen-Edge Shelf & Instant Preview
Rest your cursor at any screen edge, press `Ctrl+Shift+V` (`Alt+Shift+V` on Linux), or drag a file straight to the edge. Click a card to select it, or press `Space` (or the eye icon) to zoom images, play videos inline, edit text, or copy colour formats without opening another app.

<p align="center">
  <img src="docs/screenshots/readme/02_shelf_preview.png" width="820" alt="Slipstream top-docked Shelf with the Instant Preview panel open below showing a full-resolution image">
</p>

### The Same Collections on Every Device
Connect your computers and phones once. After that, a clip you save, edit, move or delete on one of them changes on all of them.

<p align="center">
  <img src="docs/screenshots/readme/05_sync.png" width="820" alt="The desktop Shelf above two phone screens, showing the same collections and clips on the computer and the phone">
</p>

- **On your Wi-Fi:** devices talk to each other directly. No account needed.
- **Away from home:** sign in with Google, and your collections are backed up to your own Drive and sync from any network.
- **Offline:** keep working. Changes catch up when your devices meet again.
- **Your choice:** switch sync or backup off for any collection.

### Quick Send
Need one file on your phone right now? Drag it to the edge of the screen and drop it on **Quick Send**. It arrives in seconds at full quality, whatever its size.

<p align="center">
  <img src="docs/screenshots/readme/07_quick_send.png" width="820" alt="A file being dropped on Quick Send in the desktop Shelf, with a phone below showing the video, link, note and PDF it received">
</p>

- **Works both ways:** on the phone, where Quick Send is called **Drop**, tap **Share → Slipstream** to send to your computer.
- **Doesn't pile up:** what arrives on the Shelf clears itself after a day, unless you save it.
- **Phone out of reach?** It's sent when the phone is back on your Wi-Fi. Android receives even with the app closed; on iPhone, open the app.

### Passwords and Private Things Stay Locked
Copy a password, API key or card number and Slipstream hides and encrypts it by itself. You can also protect any note, picture or file, or **lock a whole collection**, which keeps it out of All and out of search.

<p align="center">
  <img src="docs/screenshots/readme/04_secrets.png" width="820" alt="The Shelf with hidden API key, password and token cards, and two collections with a lock on them">
</p>

They open with **Windows Hello**, **Touch ID**, or your phone's fingerprint, face or code. They sync too, always encrypted.

### Any Edge, Docked or Floating, Dark or Light
Mount the Shelf to the **top, bottom, left, or right** edge of any monitor, switch between **Docked** and **Floating**, pick **Dark**, **Light**, or **Match system**, and choose from **5 sizes**.

<p align="center">
  <img src="docs/screenshots/readme/06_layouts.png" width="820" alt="Slipstream showing all four layouts on one screen: Top Docked Dark, Left Docked Light, Bottom Floating Light, and Right Floating Dark">
</p>

### Built-In Grain (Speech-to-Text) Integration
Heavy voice dictation usually wrecks clipboard managers — hundreds of daily dictations quickly bury the links, images, and snippets you actually copied. Slipstream pairs natively with **[Grain](https://github.com/Punit-Dethe/grain)** (our equally tiny speech-to-text app) so every dictation routes straight into its own **Grain** collection and stays out of **All** by default. Your main clipboard stays clean, while every past dictation remains searchable, editable, and one `Tab` — or custom collection hotkey — away.

---

## Built for Power Users

Slipstream stays effortless on the surface without giving up any power-user workflows:

<p align="center">
  <img src="docs/screenshots/readme/03_paste_stack.png" width="820" alt="Slipstream top-docked live Paste Stack view showing a four-item sequence: an article title, NASA's Carina Nebula Cosmic Cliffs photo, the science.nasa.gov link, and a multi-line description numbered 1 to 4 with Add, Reverse, and Plain text controls">
</p>

- **Paste Stack:** Copy multiple items in a row and paste them back in order using normal `Ctrl+V` / `Cmd+V` — with a live Shelf queue and zero idle hooks.
- **Instant keyboard flow & auto-paste:** Start typing on open to search, hit `Ctrl+1..9` for one-key paste, `Alt+Enter` to paste while keeping the Shelf open, `Tab` / `Shift+Tab` across collections, and auto-paste straight into your previous app.
- **Fast global capture shortcuts:** Capture any selection (`Alt+Shift+C`), grab an OS screenshot straight to the Shelf (`Alt+Shift+S`), or bind per-collection hotkeys.
- **Rich formats, plain-text paste & quick transforms:** Keeps HTML & RTF formatting lazily on disk, strips formatting with `Shift+Enter`, and transforms text (case, trim, join lines), strips URL tracking parameters, or converts colours right from the card menu.
- **Multi-select & batch drag-and-drop:** `Ctrl+click` or `Shift+click` multiple cards to copy or drag them out together in on-screen order as real files or text.
- **Inline editing, custom titles & manual clips:** Edit text clips right inside the Preview panel, rename any card for easy searching, or jot a new clip with `+` / `Ctrl+N`.
- **Excluded apps & one-key pause:** Skips password managers automatically, lets you exclude any app you choose, and pauses capture anytime with `Ctrl+Shift+Alt+P`.
- **Live clipboard between computers:** Copy on one computer and paste on another on the same Wi-Fi.

👉 **Want every shortcut, security detail, and workflow?** See **[`docs/FEATURES.md`](docs/FEATURES.md)**.

---

## Download & Install

Grab the latest builds from **[GitHub Releases](https://github.com/Punit-Dethe/slipstream/releases/latest)**:

| Platform | How to install |
| --- | --- |
| **Windows 10/11 (x64)** | Run `slipstream-*-windows-x64-setup.exe` (per-user, no admin needed) or unzip the portable build. |
| **macOS 12+ (Apple Silicon & Intel)**\* | Open the `.dmg`, drag **Slipstream** to Applications, then allow it under **Privacy & Security**. |
| **Linux (x86_64)**\* | `sudo apt install ./slipstream-*-linux-x86_64.deb` on Ubuntu/Debian, or extract the `.tar.gz`. |
| **Android 11+** | Open `slipstream-*-android.apk` on your phone and allow **Install unknown apps** if prompted. |
| **iPhone (iOS 17+)**\* | Sideload `slipstream-*-ios-unsigned.ipa` with a free Apple ID and [Sideloadly](https://sideloadly.io). |

<sub>\* Windows and Android are tested daily; macOS, Linux, and iOS are early-access builds verified in CI and simulators — <a href="https://github.com/Punit-Dethe/slipstream/issues">issues welcome</a>.</sub>

**Connect your phone in 10 seconds:** Put both devices on the **same Wi-Fi**, open **Add a device** in the desktop app, and scan the QR code with your phone.

---

## Privacy

- **Local-first:** Everything works without an account, over an encrypted connection between your devices. A small relay helps them find each other and never sees your clips or files.
- **If you turn on Google Drive:** Your backup goes to your own Drive, and Slipstream can only see the files it made there. The relay then also passes encrypted library changes between your devices.
- **Battery-friendly Android wake:** When your PC sends to a closed Android phone, only a tiny anonymous wake ping passes through Firebase to wake the app — the actual transfer still happens directly over your Wi-Fi.
- **Respectful:** You can pause or turn off clipboard history at any time, link previews are off until you want them, password managers are skipped, and the phone apps never read your clipboard in the background.

---

## License & Acknowledgments

Dual-licensed under **MIT OR Apache-2.0**. Desktop releases include `THIRD_PARTY_LICENSES.md`.

**Shelf and Desktop UI built with [Slint](https://slint.dev).**

<a href="https://slint.dev"><img src="https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png" alt="Made with Slint" height="60"></a>

Slint is used under the [Slint Royalty-free Desktop, Mobile, and Web Applications License 2.0](https://github.com/slint-ui/slint/blob/master/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md).

---

*More docs:* **[`docs/FEATURES.md`](docs/FEATURES.md)** (shortcuts, security, Grain, FAQ) · **[`docs/DEVELOPMENT.md`](docs/DEVELOPMENT.md)** (building from source & architecture)
