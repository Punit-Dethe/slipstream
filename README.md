<p align="center">
  <img src="assets/brand/slipstream-banner.png" width="400" alt="Slipstream">
</p>

<h1 align="center">Slipstream</h1>

<p align="center">
  <strong>Your clipboard, collections, and devices — one gesture away.</strong><br>
  A native screen-edge Shelf with local Wi-Fi sync & instant sharing for <strong>Windows, macOS, Linux, Android, and iPhone</strong>.
</p>

<p align="center">
  <a href="https://github.com/Punit-Dethe/slipstream/releases/latest"><strong>Download Latest →</strong></a>
  &nbsp;·&nbsp;
  <a href="docs/FEATURES.md"><strong>Full Feature Guide</strong></a>
  &nbsp;·&nbsp;
  <a href="docs/DEVELOPMENT.md"><strong>Build from Source</strong></a>
</p>

<p align="center">
  <img src="docs/screenshots/readme/01_hero_shelf.png" width="100%" alt="Slipstream top-docked Shelf showing NASA's Cosmic Cliffs nebula photo, a coral colour swatch, a Linear link, a masked API key, a Coldplay Spotify link preview, and a JSON file">
</p>

Use Slipstream without an account or subscription — **native speed, polished UI, and a tiny RAM footprint**, with optional Google Drive backup.

---

## Built to Be Tiny

Most modern clipboard apps eat huge amounts of RAM just sitting quietly in your tray — and grow heavier the more you copy. Slipstream is built natively in Rust + Slint so it stays as light as, or lighter than, your OS's built-in clipboard, even when you save thousands of clips.

On Windows with every feature enabled (tested with ~2,000 items): **~1 MB** when closed, **~5–6 MB** during normal use, and **under 10 MB** even at peak during rapid scrolling.

<details>
  <summary>See the 2,000-item Windows memory breakdown</summary>

Measured on **Windows x64** with every feature enabled on a **2,000-item library** *(40% images — 20% 2K/4K, 50% ~1080p, 30% ≤720p — plus 60% links, files, and text)*:

| State | Memory (Private Working Set) |
| --- | --- |
| **Idle (Shelf closed)** | **~1 MB** (~700 KB) |
| **Shelf open** | **4–5 MB** |
| **Normal scrolling** | **5–6 MB** |
| **Extreme fast scrolling (2,000 items)** | **< 10 MB** *(peaks ~9–9.6 MB)* |

Heavy tasks like file thumbnails and inline video playback run in short-lived helper processes that exit as soon as you're done, so the tray agent stays flat all day.

</details>

---

## What It Does

### Screen-Edge Shelf & Instant Preview
Rest your cursor at any screen edge, press `Ctrl+Shift+V`, or drag a file straight to the edge. Click a card to select it, or press `Space` (or the eye icon) to zoom images, play videos inline, edit text, or copy colour formats without opening another app.

<p align="center">
  <img src="docs/screenshots/readme/02_shelf_preview.png" width="820" alt="Slipstream top-docked Shelf with the Instant Preview panel open below showing a full-resolution image">
</p>

### Any Edge, Docked or Floating, Dark or Light
Mount the Shelf to the **top, bottom, left, or right** edge of any monitor, switch between **Docked** and **Floating**, pick **Dark**, **Light**, or **Match system**, and choose from **5 sizes**.

<p align="center">
  <img src="docs/screenshots/readme/06_layouts.png" width="820" alt="Slipstream showing all four layouts on one screen: Top Docked Dark, Left Docked Light, Bottom Floating Light, and Right Floating Dark">
</p>

### Automatic Secrets Protection
Copy an API key, password, auth token, private key, or credit card and Slipstream automatically hides it behind its name and encrypts it. Protect any other note, picture or file the same way, or lock a whole collection. They sync encrypted, and every device opens them with its own unlock: **Windows Hello**, **Touch ID**, or the phone's fingerprint, face or code.

<p align="center">
  <img src="docs/screenshots/readme/04_secrets.png" width="820" alt="Slipstream top-docked Shelf showing masked API key, password, and auth token cards">
</p>

### Synced Across Your Devices & Quick Send (Android & iPhone)
Pair once with a QR scan to keep your clipboard, saved clips, and collections synced across your desktop, Android, and iPhone on the local network. To back up and sync your shared library between networks, you can sign in and use your own Google Drive. **Private** collections stay on your device.

<p align="center">
  <img src="docs/screenshots/readme/05_phone_companion.png" width="820" alt="Slipstream Phone Companion showing Home and All Clips synced with the exact same collections and cards from the desktop Shelf">
</p>

Need to send something over right away? Drag any file, photo, link, or note to the edge of your screen and drop it onto **Quick Send** — it lands on your phone in seconds over Wi-Fi, or share straight from Android or iPhone back to your computer just as fast. On Android, a lightweight push wake delivers items even when the app is closed — with **no always-on background service** draining your battery.

<p align="center">
  <img src="docs/screenshots/readme/07_quick_send.png" width="820" alt="Slipstream Shelf in drag mode showing the dashed Drop files here zone and the glowing Quick Send drop target for paired phones">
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
- **Instant keyboard flow & auto-paste:** Start typing on open to search, hit `Ctrl+1..9` for one-key paste, `Shift+Enter` to paste while keeping the Shelf open, `Tab` / `Shift+Tab` across collections, and auto-paste straight into your previous app.
- **Fast global capture shortcuts:** Capture any selection (`Alt+Shift+C`), grab an OS screenshot straight to the Shelf (`Alt+Shift+S`), paste your last capture (`Alt+Shift+V`), or bind per-collection hotkeys — with optional automatic clipboard restore.
- **Rich formats, plain-text paste & quick transforms:** Keeps HTML & RTF formatting lazily on disk, strips formatting with `Alt+Enter`, and transforms text (case, trim, join lines), strips URL tracking parameters, or converts colours right from the card menu.
- **Multi-select & batch drag-and-drop:** `Ctrl+click` or `Shift+click` multiple cards to copy or drag them out together in on-screen order as real files or text.
- **Inline editing, custom titles & manual clips:** Edit text clips right inside the Preview panel, rename any card for easy searching, or jot a new clip with `+` / `Ctrl+N`.
- **Excluded apps, private collections & one-key pause:** Skips password managers automatically, lets you exclude any app you choose, keeps **Private** collections strictly on your PC, and pauses capture anytime with `Ctrl+Shift+Alt+P`.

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

**Pair your phone in 10 seconds:** Put both devices on the **same Wi-Fi**, open **Settings** in the desktop app, and scan the QR code from your phone.

---

## Privacy

- **Local-first:** Clipboard, collections, and file transfers work without an account over an encrypted local connection (pinned TLS). A small relay helps paired devices find each other and carries no clips or files for people without Google sign-in. With Drive backup enabled, it also passes encrypted library changes, which can include clip text, and tells devices when to check Drive. File contents for cloud sync go through your Drive.
- **Battery-friendly Android wake:** When your PC sends to a closed Android phone, only a tiny anonymous wake ping passes through Firebase to wake the app — the actual transfer still happens directly over your Wi-Fi.
- **Opt-in & respectful:** Clipboard history and link previews are off by default, password managers are skipped automatically, and mobile apps never read your phone's clipboard in the background.

---

## License & Acknowledgments

Dual-licensed under **MIT OR Apache-2.0**. Desktop releases include `THIRD_PARTY_LICENSES.md`.

**Shelf and Desktop UI built with [Slint](https://slint.dev).**

<a href="https://slint.dev"><img src="https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png" alt="Made with Slint" height="60"></a>

Slint is used under the [Slint Royalty-free Desktop, Mobile, and Web Applications License 2.0](https://github.com/slint-ui/slint/blob/master/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md).

---

*More docs:* **[`docs/FEATURES.md`](docs/FEATURES.md)** (shortcuts, security, Grain, FAQ) · **[`docs/DEVELOPMENT.md`](docs/DEVELOPMENT.md)** (building from source & architecture)
