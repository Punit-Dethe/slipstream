# Slipstream macOS handoff

Start here on a real Mac (macOS 12+ Apple Silicon or Intel). The macOS backend, shelf-only launch behavior, OS-integration readiness fixes, quick memory wins, and ad-hoc-signed universal `.dmg` are built and tested in GitHub Actions (`macos-15` arm64 + `x86_64` cross-build, smoke run with `screencapture`, Grain dictation test, and `vmmap`/footprint benchmark). The checks below cover real hardware, notched displays, Gatekeeper, TCC permissions, sleep/wake, Finder, and phone-LAN behavior.

## What is in the tree

| File | Responsibility |
| --- | --- |
| `crates/cloudwind-agent/src/macos_paths.rs` | Native `~/Library/Application Support/Slipstream/config.json` for new installs, automatic preservation of existing `~/.config/cloudwind/config.json`, plain `~/Downloads` default receive folder, and per-user `0o700` runtime dir (`$TMPDIR/slipstream`) |
| `crates/cloudwind-agent/src/lib.rs`, `drops.rs`, `runtime.rs`, `lan_http.rs`, `autostart.rs`, `tray.rs`, `desktop_launch.rs` | Shelf-only launch (no `--open`, silent second-instance exit), `0o700`/`0o600` config persistence, `flock` single-instance lock, `.local`-stripped computer name (`"My PC"` fallback), sleep/wake wall-clock jump detection + read-only Quick Send deletion, zombie-free `/usr/bin/open` & `open -R`, macOS `NSStatusItem` menu (`Open Slipstream`, `Open shelf`, `Send…`, `Quit`), `LaunchAgent` plist (`Aqua`, `Interactive`), TCP keepalive (`TCP_KEEPALIVE`), and macOS virtual NIC filtering (`utun`, `awdl`, `llw`, `bridge`, `anpi`, `ap`, `ipsec`, `feth`, `gif`, `stf`, `xhc`, `vmenet`) |
| `crates/cloudwind-agent/src/shelf_ui/macos.rs` | Software-rendered Slint shelf host over the menu bar (`NSPopUpMenuWindowLevel`, black notch cutout inset, narrow top-center hover band with menu/drag suppression), controller drop inside `autoreleasepool` before `malloc_zone_pressure_relief`, 2.5 s quiet settle after hide, and non-repeating Accessibility/hover hints |
| `crates/cloudwind-platform/src/macos/{mod,clipboard,paste,hotkey,drag}.rs` | `NSPasteboard` priority-ordered capture and copy-out (text, URL, PNG/TIFF, HTML fallback, Finder `file:///.file/id=...` resolution via `filePathURL`), Grain `app.grain.dictation.v1` + `org.nspasteboard.TransientType` skip, bounded source-app icon cache, Carbon `RegisterEventHotKey`, read-only `CGPreflightPostEventAccess` check + targeted `Cmd+V` paste-back, and AppKit drag/drop |
| `crates/cloudwind-platform/examples/grain_fake_dictation.rs` | Cross-OS Grain dictation helper (`--transient` and `--id` flags) writing `app.grain.dictation.v1` / `org.nspasteboard.TransientType` to `NSPasteboard` |
| `crates/cloudwind-desktop/src/{main,single_instance,titlebar,settings,send,devices}.rs` | `ActivationPolicy::Regular` so the desktop app shows in the Dock only while open, native dark transparent full-size titlebar with traffic lights, Unix `flock` + socket single-instance activation raising the existing window, Mac wording (`Show in Finder`, `Open in Finder`, `Launch at login`), Accessibility status + **Open Settings** button, `osascript` file picker, and UTF-8 `pbpaste` |
| `packaging/package-macos.sh` | Builds `Slipstream.app` (single-arch or `MACOS_UNIVERSAL=1` arm64+x86_64 via `lipo`) with `Slipstream.icns`, full `Info.plist` (`LSUIElement`, `NSLocalNetworkUsageDescription`, `LSMinimumSystemVersion` 12.0), ad-hoc codesign, and compressed `.dmg` |

The [cross-OS overview](CROSS_OS.md) describes the shared contracts. The macOS memory measurements and attribution live in [docs/perf/M-macos-memory.md](perf/M-macos-memory.md).

## Opening an unsigned / ad-hoc-signed app (Gatekeeper)

CI builds an ad-hoc-signed universal `.dmg` (`slipstream-<version>-macos-universal.dmg`). Until a Developer ID Application certificate and Apple notarization are configured, macOS Gatekeeper blocks the first launch of a downloaded app:

- **macOS 15 Sequoia:** Drag `Slipstream.app` to **Applications**, double-click it once (Gatekeeper shows a warning — click **Done**), then open **System Settings → Privacy & Security**, scroll to **Security**, and click **Open Anyway** next to Slipstream.
- **macOS 12–14 (Monterey / Ventura / Sonoma):** Control-click (right-click) `Slipstream.app` in **Applications**, choose **Open**, and click **Open** in the confirmation dialog.
- **Quick tester override (Terminal):** `xattr -dr com.apple.quarantine /Applications/Slipstream.app` clears the download quarantine flag on a test machine.

## Permissions on macOS

Slipstream never shows unsolicited permission popups or nags repeatedly:

- **Local Network (macOS 15+):** Declared via `NSLocalNetworkUsageDescription` in `Info.plist`. macOS prompts once when Slipstream uses the LAN for phone sync; if denied, re-enable under **System Settings → Privacy & Security → Local Network**. If macOS Firewall is enabled, allow Slipstream in **System Settings → Network → Firewall**.
- **Accessibility (optional — automatic paste-back only):** Checked read-only via `CGPreflightPostEventAccess()` (never prompts). Without it, picking a shelf card still copies to the clipboard so manual `Cmd+V` works, and Slipstream records a single one-time note per session in Activity. **Settings → Clipboard → Privacy → Paste into other apps** shows live status (**Allowed** / **Not allowed**) and an **Open Settings** button jumping directly to Accessibility.
- **Global hotkey & Input Monitoring:** The global shelf shortcut uses Carbon `RegisterEventHotKey`, which does **not** require Accessibility or Input Monitoring. Edge hover uses `NSEvent` global mouse-moved monitors; if a restricted environment blocks it, Slipstream logs one non-repeating hint in Settings → About → Advanced → Recent activity.

## Build, run with a scratch profile, and package

With Xcode Command Line Tools and Rust 1.96.0 installed:

```sh
cargo test --workspace --features cloudwind-agent/shelf --no-fail-fast
sh packaging/package-macos.sh target/Slipstream.app
```

To build a universal (`arm64` + `x86_64`) `.app` and `.dmg` (matching CI):

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
MACOS_UNIVERSAL=1 MACOS_DMG_OUT="dist/slipstream-0.1.2-macos-universal.dmg" \
  sh packaging/package-macos.sh target/Slipstream.app
```

Always test with a disposable scratch profile and non-default ports so you never touch real `~/Library/Application Support/Slipstream` or `~/.config/cloudwind` data:

```sh
scratch=$(mktemp -d "${TMPDIR:-/tmp}/slipstream-macos.XXXXXXXX")
cfg="$scratch/config.json"
mkdir -p "$scratch/receive"
cargo build --release -p cloudwind-agent --features shelf --bin cloudwind
target/release/cloudwind --config "$cfg" init
python3 - "$cfg" "$scratch/receive" <<'PY'
import json, pathlib, sys
p = pathlib.Path(sys.argv[1])
d = json.loads(p.read_text())
d.update(receive_dir=sys.argv[2], lan_port=49886, ui_port=49887)
p.write_text(json.dumps(d, indent=2))
PY
target/Slipstream.app/Contents/MacOS/cloudwind-app --config "$cfg" >"$scratch/agent.log" 2>&1 &
agent_pid=$!
```

Stop only the scratch instance with `kill "$agent_pid"; wait "$agent_pid"`.

## Manual checklist (real Mac)

### Launch behavior, menu bar, Dock, and single instance

- [ ] **Shelf-only launch:** Install `Slipstream.app` from the universal `.dmg` into `/Applications`, clear Gatekeeper, and launch it from Finder / Launchpad. Confirm ONLY the menu-bar icon and background shelf start — **no Dock icon** (`LSUIElement`) and **no desktop app window**.
- [ ] **Second launch is silent:** With Slipstream already running, double-click `Slipstream.app` in Applications/Launchpad again (and try running `cloudwind-app` again from Terminal). Confirm nothing visible happens: no desktop window opens and no second `cloudwind-app` process remains (`pgrep -fl cloudwind-app`).
- [ ] **Menu-bar item & Dock-while-open desktop app:** Click the Slipstream menu-bar icon and verify all items match Windows: **Open Slipstream**, **Open shelf**, **Send…**, separator, **Quit**. Click **Open Slipstream** and confirm `cloudwind-desktop` opens with a **Dock icon** (showing `Slipstream.icns`), standard macOS app menu, dark transparent title bar, and native traffic lights. Close the window and confirm `cloudwind-desktop` exits and its Dock icon disappears while the agent stays in the menu bar.
- [ ] **Desktop single-instance raise:** While Library is open (even behind other apps or minimized), click **Send…** in the menu bar (or run `cloudwind-desktop --page send`). Confirm the existing window un-minimizes, comes to the front across Spaces, and switches to **Send** without opening a second window.
- [ ] **Quit:** Click **Quit** from the menu bar and confirm `cloudwind-app` exits cleanly.

### Top shelf over menu bar, notched MacBooks, and hover guards

- [ ] **Notched MacBook & external display:** Open the top shelf via hotkey (`⌃⇧V`) and via menu bar **Open shelf**. Confirm it opens **over** the macOS menu bar anchored to the physical screen top, with a solid `#000` black hardware-notch cutout strip on a notched MacBook so search, category pills, cards, toasts, and About sit completely below the cutout. Type a long search query and confirm zero collision with the notch.
- [ ] **All four edges & multi-monitor:** Switch Position in Settings between Top, Bottom, Left, and Right; verify Bottom/Left/Right respect `visibleFrame` (clearing Dock and menu bar). Test on an external non-notched monitor with different scale factors, arrangement origins, Spaces, and alongside a fullscreen macOS app.
- [ ] **Menu-bar mis-open guards:** With hover-open enabled on Top, hover and click left-side app menus and right-side menu-bar status icons — the shelf must NEVER open. Swipe quickly across the top center / notch without dwelling — must stay closed. Open a menu-bar dropdown and move through the top center — must stay closed. Drag a file/window across the top edge with the mouse button held — must stay closed. Dwell deliberately in the top-center band — opens after the configured delay and auto-closes after moving away (unless engaged with search/menu/drag).
- [ ] **Focus & keyboard:** Check that revealing via hover or hotkey preserves the prior foreground app until you click Search or press `⌘F`. Press `Esc` to close preview and then the shelf.

### Paths, device name, Quick Send sleep/wake, and Finder actions

- [ ] **Config, state, receive folder, and permissions:** On a fresh macOS account (or temporary `HOME` test), verify default config lands at `~/Library/Application Support/Slipstream/config.json` (mode `0600`, dir `0700`), state lands alongside it, and default received folder is plain `~/Downloads`. If a legacy `~/.config/cloudwind/config.json` already exists, verify Slipstream keeps using it with zero data loss. Verify default device name uses the computer name without `.local` (never a personal full name; falls back to `"My PC"`).
- [ ] **Open, Open in player, and Show in Finder (no zombies):** From Shelf and Desktop Library/Send, click **Open** (file and URL), **Open in player** (video), and **Show in Finder**. Confirm Finder opens and highlights the exact file (`open -R`), UI never freezes, and `ps -ef | grep defunct` shows zero zombie processes.
- [ ] **Quick Send sleep/wake expiry:** Receive a Quick Send file with a short TTL (or scratch test), open it in Preview/QuickTime and `chmod 444` another Quick Send file, put the Mac to sleep past the expiry time, wake it, and confirm expired files are swept promptly after wake without waiting an hour.

### Clipboard, Finder files, Grain, drag/drop, and Accessibility paste-back

- [ ] **Clipboard capture & Finder file URLs:** Enable clipboard capture. Copy plain Unicode/multiline text, a URL, an HTML-only selection, a screenshot (`Cmd+Ctrl+Shift+4`), and single/multiple files in Finder (including spaces, Unicode, `#`, and `%` in filenames). Confirm Finder's `file:///.file/id=...` file-reference URLs resolve to real file paths and thumbnails/previews render properly. Check pause/resume (`DEFAULT_PAUSE_HOTKEY`), concealed password-manager skip (`org.nspasteboard.ConcealedType`), and source-app icons.
- [ ] **Copy-out & drag-and-drop:** Copy text, a single file, and multi-selected items from the shelf, then paste (`⌘V`) into Finder and a text editor; confirm Slipstream does not recapture its own writes. Drag cards out to Finder and a text editor; drop files, text, and images from Finder/browser onto History, a category, and Quick Send.
- [ ] **Grain integration:** Run `cargo run -p cloudwind-platform --example grain_fake_dictation -- "macOS dictation check"` and `--transient "should be skipped"`. Confirm the dictation lands in the **Grain** collection (hidden from All by default, found by search), duplicate `--id` is deduplicated, and the `--transient` restore is skipped.
- [ ] **Accessibility paste-back (no nagging):** With Accessibility permission **off**, open **Settings → Clipboard → Privacy** and confirm **Paste into other apps** shows **Not allowed** with **Open Settings**. Pick a card in the shelf: confirm clipboard copy works, no OS popup nags you, and Activity logs a single one-time hint. Click **Open Settings**, grant Accessibility to Slipstream, refresh Settings to see **Allowed**, and confirm picking a card restores the prior app and pastes automatically (and cancels paste if focus or clipboard changed during the 150 ms delay).

### Fast capture and retrieval shortcuts (FAST_CAPTURE_RETRIEVE.md § As built)

- [ ] **Capture to All (`⌃⌥C`):**
  - With Accessibility **on**, select text in Safari, Notes and TextEdit, then press `⌃⌥C`.
  - Expect one item in All, the notch saying "Saved to All", and your previous clipboard back (paste to check). The restore must not appear as a new item.
  - Repeat with clipboard capture on and off: never a duplicate in All.
  - Select files in Finder and capture.
  - With Accessibility **off**: capture files what is already on the clipboard (no ⌘C is sent).
- [ ] **Screenshot to All (`⌃⌥S`):**
  - Without Screen Recording access, expect one "Couldn’t capture" notch pointing to System Settings, and no system prompt at idle.
  - Grant access and drag a region: expect one image item.
  - Press Esc in the crosshair: expect "Nothing to capture".
- [ ] **Notch:**
  - Captures with the shelf closed show the notch at the shelf edge, also over full-screen apps and on a second display.
  - Three quick captures to one collection read "Saved 3 items to …".
  - Clicking the notch opens the shelf on that collection.
  - After it retracts, `vmmap`/Activity Monitor show no lingering notch window.
- [ ] **Shelf keys:**
  - `⌃0` opens All and `⌃1..9` open collections; holding `⌃` shows the digits.
  - `⌘1..9` still picks cards (badges read `⌘N`).
  - `Tab` / `⇧Tab` cycle the lanes.
  - Typing `ins` then `Tab` enters "Inspiration".
- [ ] **Settings → Shortcuts:**
  - Record a per-collection Open, Capture and Screenshot chord, and check each works from another app.
  - Try `⌘Space` and expect "reserved by macOS".
  - Try a chord used twice and expect "used by both".
  - Right-click a collection pill → **Shortcut…** opens Settings with that row first and highlighted.

### Desktop app, Launch at login, and LAN

- [ ] **Desktop app polish:** Verify Windows-only rows (**Start menu shortcut**, **Drag hot zone**) are hidden, Mac labels appear (**Open in Finder**, **Show in Finder**, **Launch at login**, `⌃⇧V` / `⌘` glyphs), **Send → Choose files** opens the native `osascript` file picker with multi-select and cancel handling, and **Send → Paste & send** pastes UTF-8/emoji text cleanly even when launched from Finder/Applications.
- [ ] **Launch at login:** Toggle **Launch at login** on in **Settings → General**, verify `~/Library/LaunchAgents/app.slipstream.agent.plist` exists with `RunAtLoad`, `LimitLoadToSessionType = Aqua`, `ProcessType = Interactive`, and no `--open`. Log out and log back in, confirm Slipstream starts quietly in the menu bar with no desktop window. Toggle off and verify the plist is removed.
- [ ] **LAN & Android phone:** Accept the macOS 15 Local Network prompt. Open **Settings → General → Pair phone** and verify virtual interfaces (`utun*`, `awdl0`, `llw0`, `bridge*`, `anpi*`, `ap*`, `vmenet*`) are excluded from the advertised LAN addresses. Pair an Android phone and send/receive text, links, images, and files both ways; toggle phone Wi-Fi briefly and verify TCP keepalive cleans up stalled transfers cleanly.

### Memory and responsiveness

- [ ] Run `tools/macos-shelf-memory.sh` on a real Mac desktop session (see [docs/perf/M-macos-memory.md](perf/M-macos-memory.md)) and check open/close responsiveness on 60 Hz and 120 Hz ProMotion displays, macOS 12/13 fallback frame clock, and footprint after focusing Search and previewing images.

### Displays, Retina scaling, multi-monitor, and ProMotion

See [docs/perf/O-dpi-refresh-monitors.md](perf/O-dpi-refresh-monitors.md) for the full audit matrix and memory/CPU budgets.

- [ ] **Retina 2× vs non-Retina 1×:** Compare text sharpness, flare seams, card thumbnails, and preview windows on the built-in Retina display (`backingScaleFactor = 2.0`) and an external 1080p/1440p non-Retina monitor (`1.0`). Drag `cloudwind-desktop` between Retina and non-Retina displays and verify thumbnails sharpen when moving 1× → 2×.
- [ ] **Mixed-DPI multi-monitor & arrangement:** Test external monitors placed to the left (negative X), above (negative Y), rotated vertically (portrait), and with the Dock moved to a non-primary display or left/right edge. Verify Top/Bottom/Left/Right hover zones work right up to the physical bottom pixel on every monitor and the shelf always opens on the monitor with the cursor.
- [ ] **Display hotplug & scaling change while open:** While the shelf is open (and again while closed), plug/unplug an external monitor, toggle Display Scaling in System Settings, or switch Spaces/fullscreen. Confirm the shelf re-lays out cleanly within the screen bounds and never strands off-screen.
- [ ] **ProMotion 120 Hz, mixed Hz, and memory after preview:** Test shelf open/close, card hover, and preview expand/collapse on a 120 Hz ProMotion MacBook alongside a 60 Hz external display. Confirm identical wall-clock animation speed, zero renders when idle, and that closing an image/text preview on Retina shrinks the software CG buffer back down promptly (check via `vmmap -summary` / Activity Monitor).
