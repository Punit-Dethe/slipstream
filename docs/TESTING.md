# Testing Cloudwind at home (first run)

You need: the Windows PC on your home Wi-Fi (or wired), and the Android phone (Android 11+).

## LAN-only pairing and transfer

- [ ] Create a disposable config with `cloudwind --config <test-folder>\config.json init`. Start the agent and open
  **Devices → Pair phone / QR**, or generate the code with `cloudwind --config <test-folder>\config.json pair --svg pair.svg`.
- [ ] With the PC and phone on the same Wi-Fi and internet disconnected, scan the QR or paste the code.
  Confirm that the phone appears under **Paired Cloudwind phones**. Test Quick Send, a shared-category edit,
  and a PC-to-phone send.
- [ ] Upgrade an already-paired Android installation and confirm its existing LAN credentials still work.

## Developer checks (run before merging any change)
From the repository root:

| Command | What it proves |
| --- | --- |
| `cargo test --workspace --features cloudwind-agent/shelf` | All unit tests, including the shelf crates (`cloudwind-shelf-core`, `cloudwind-platform`, `cloudwind-shelf-ui`). |
| `cargo build -p cloudwind-agent --no-default-features` | The agent still builds without the shelf. |
| `cargo build -p cloudwind-agent --features shelf` | The agent builds with the Shelf backend. |
| `cargo build --release -p cloudwind-desktop` | The on-demand native desktop UI builds cleanly. |
| `cargo test -p cloudwind-agent --features shelf` | Shelf wiring: bridge, API, clipboard capture policy, thumbnails, link previews (loopback server only). |
| `cargo test -p cloudwind-shelf-core --all-features` | SQLite store, thumbnail cache and link-preview fetcher (loopback, no internet). |
| `cargo test -p cloudwind-platform -- --ignored --test-threads=1` and `cargo test -p cloudwind-agent --features shelf live_ -- --ignored` | Windows only. Live clipboard tests (watcher formats, privacy exclusion, self-copy suppression) and live top-center hover tests (idle CPU/wakeup sampling and cursor dwell trigger). Clipboard tests overwrite and restore clipboard text; hover cursor test moves and restores the pointer. |
| `cargo clippy --workspace --all-targets` | No new lints (the older agent code has some known warnings). |
| `cargo check --target x86_64-unknown-linux-gnu -p cloudwind-shelf-core -p cloudwind-platform` | The OS-free core and the non-Windows platform stubs compile for Linux (needs `rustup target add x86_64-unknown-linux-gnu`). |

Notes:
- `cloudwind-shelf-ui` cannot be cross-checked for Linux from Windows: Slint's font stack needs the Linux `fontconfig`
  headers (`yeslogic-fontconfig-sys` build script fails). Check it on a Linux machine with `libfontconfig1-dev` instead.
- The shelf fakes (`FakeStore`, `FakeShelfApi`) live behind the `fake` feature of `cloudwind-shelf-core`:
  `cargo test -p cloudwind-shelf-core` enables them automatically.

### Windows release zip and third-party licenses
- `.\packaging\package-windows.ps1` (add `-Shelf` for the Shelf preview) builds the release, regenerates
  `THIRD_PARTY_LICENSES.md` and writes `dist\slipstream-v<version>-windows-x86_64.zip` with `cloudwind.exe`,
  `cloudwind-app.exe`, `cloudwind-desktop.exe`, `README.md` and the license file. It needs `cargo install cargo-about --locked --features cli` once.
- `.\packaging\third-party-licenses.ps1` only regenerates the root `THIRD_PARTY_LICENSES.md`. Run it after any
  dependency change and commit the result. It fails if a crate has a license that `packaging\about.toml` doesn't accept
  (only permissive licenses are; Slint is used under its Royalty-free License 2.0).
- For a release that includes the Shelf, also put the **Made with Slint** badge from `README.md` in the GitHub release
  notes (the Slint Royalty-free License asks for it on the download page).

## Shelf (Windows preview) manual checklist

Each item is *action → expected*. Tick it only after running it on Windows. Sources: `docs/SPIKE_RESULTS.md`,
`docs/SPIKE_RESULTS_DRAG.md` has the background and the standalone spike examples.

### Setup (disposable config)

Use a throwaway config and state folder, never your real one. Pick other ports if these are taken.

```powershell
$shelfTest = Join-Path $env:TEMP ("cloudwind-shelf-" + [guid]::NewGuid())
cargo run -p cloudwind-agent --features shelf --bin cloudwind -- --config "$shelfTest\config.json" init
```

In that config, set `receive_dir` to a folder inside `$shelfTest` (double backslashes in JSON). The agent
keeps its state (`shelf.db`, `shelf\`, `shelf\thumbs\`) next to the config. Leave the desktop app's Windows startup and
install settings alone during the test.

```powershell
cargo run -p cloudwind-agent --features shelf --bin cloudwind -- --config "$shelfTest\config.json" run --bind 127.0.0.1 --port 47715 --ui-port 47716 --open
```

If your build still uses the logging stand-in for the Shelf window, the window items below show up as **Shelf preview:
show / toggle / enter drag mode** entries in the desktop app's **About → Advanced** (Recent activity) instead.

### Desktop settings
- [ ] Open the desktop app's **Settings → Clipboard** → on a new install **Auto-capture clipboard** is on, and
  **Link previews** on the **Shelf** page are off. An existing config keeps its value.
- [ ] Enter an invalid hotkey → the desktop app shows an error. Save a valid one, change the hot-zone edge and the clipboard
  retention, restart with the same config → all settings persisted.

### Window, hotkey and tray (from SPIKE_RESULTS.md)
- [ ] With the caret in Notepad, press **Ctrl+Shift+V** and type → the Shelf opens and searches immediately.
  Pick a card → the Shelf closes and restores the Notepad caret for paste-back.
- [ ] Type in Notepad while passing over the hot zone → typing stays in Notepad. Press **Ctrl+F** while the Shelf
  is open → the search field takes focus. Press **Esc** → the Shelf closes and returns focus to Notepad.
- [ ] While open, check the taskbar and Alt+Tab → no Shelf button or Alt+Tab entry; it stays above normal windows.
- [ ] Tray → **Open shelf** twice → opens, then closes.
- [ ] Display scaling 125%, 150%, 200% and a second monitor → hotkey Shelf stays top center of the primary work area;
  drag mode opens on the monitor under the pointer.
- [ ] With the caret in Notepad and the Shelf closed, send a Quick Send item from the phone → a small notch drops from
  the Shelf's edge: "Received from <phone name>" with a tick drawing itself, then it slides away after about 2.5 s.
  Typing keeps going into Notepad the whole time. Rest the pointer on the notch → it stays until the pointer leaves.
  Click it → the full Shelf opens on Quick Send with the new card. Repeat during fullscreen video → no notch.
- [ ] With the Shelf open, send from the phone → no notch; the card slides into the open Shelf as before.
- [ ] Right-click a card → send to the phone, then close the Shelf at once (Esc, click outside, or move the pointer
  away from a hover-opened Shelf) → it closes. The phone still receives the item, and a "Sent to <phone name>" notch
  drops down when it finishes. Reopen the Shelf → no send status left over (or the error, if it failed).
- [ ] Drag a file onto Quick Send in drag mode → the box shows the progress while the pointer stays on the Shelf; move
  the pointer away → the Shelf closes, the send carries on and ends with the "Sent to" notch. With the Shelf left
  open until it finishes, the in-Shelf "Sent to" status is the only feedback (no notch).
- [ ] Quit from the tray and restart → the hotkey is released on quit and works again after restart.

### Drag out, drag in and hot zone (from SPIKE_RESULTS_DRAG.md)

From an interactive Windows desktop, run the cross-process OLE fixture after building
the release agent. It uses Windows PowerShell and Python 3, starts its own agent with
a disposable config and an alternate hotkey, and moves the pointer while it runs.

```powershell
powershell.exe -NoProfile -Sta -ExecutionPolicy Bypass -File crates/cloudwind-agent/tests/shelf_drag_live.ps1
```
- [ ] Drag an image, a video and a file card into an Explorer folder → real files are copied with their names.
- [ ] Drag a text, a link and a color card into a browser text box and into Notepad → plain text is inserted (URL and
  `#RRGGBB` as text, never a `.txt` file).
- [ ] Drag a file card and a text card into a WhatsApp or Telegram Desktop draft → attachment and inserted text.
- [ ] Drag a card onto a category pill in the Shelf's tab row → the pill shows a blue wash + hairline while hovered,
  dropping moves the card there (pill count bumps, pill pulses once, "Moved to …" toast). Drop on the star pill →
  starred (a second drop does not unstar). The card's current category, History, All and Quick Send never highlight
  and show the no-drop cursor. Dragging the same card on past the shelf edge still drops into Explorer/Notepad.
- [ ] Click a card → it alone is selected (ring + wash, no badge, no preview). Arrow keys move the selection;
  clicking empty space in the card row clears it.
- [ ] Ctrl+click three cards (text, an image, a file) out of order → each gets a 1/2/3 badge in left-to-right
  order and a "Copy 3" pill appears (only from 2 selected). Press Enter (or Ctrl+C, or click the pill) → the shelf
  closes; Ctrl+V in Explorer pastes both files, Ctrl+V in Notepad pastes the text. Esc first clears the selection,
  then closes; a plain click selects just that card; Ctrl+1..9 still copies one card.
- [ ] Right-click a card inside a multi-selection → Send / Delete / Move / Add to paste stack read "N items" and act
  on all of them; right-click a card outside it → acts on that card only.
- [ ] Paste Stack: select three cards, press **Alt+S** → the shelf hides and the stack arms; each Ctrl+V in Notepad
  pastes the next card in on-screen order. Alt+S with no multi-selection queues the focused card. Alt+S while typing in
  search arms too and types no "s". Reopen the shelf → the pill shows [Arm] (N selected) [×]; Arm re-arms, × clears.
  Check the pill in dark and light themes.
- [ ] Drag a card from the left half of the row → a Quick Send box appears on the right on a black backing
  with a soft fade; from the right half → on the left. Drop on it → sent to the phone like right-click → Send
  (a multi-selection sends all of it). Dragging on past the shelf still drops into other apps.
- [ ] Drag an Explorer file slowly to the top center → drag mode opens with the categories and the Quick Send box.
  Repeat with a fast sweep, a browser text selection and a link. Drop on a category → item saved there; drop on
  **History** → saved to the clipboard lane; Esc → cancelled.
- [ ] Drag a window by its caption to the top center until it snaps → the Shelf does not open. Click controls on the top
  pixel row of a maximized window → they work.
- [ ] Repeat the hot zone at 125/150/200% and across monitors (one to the left or above) → the strip follows the
  pointer's monitor. In fullscreen video or a game → inactive until you exit.

### Send to your phone (Cloudwind app)

Use the Android build with outbox support and a disposable PC config. Initialize it for LAN-only use with the
throwaway config path above. Open the pairing QR from the running agent or pass the same LAN
port to `cloudwind pair --port` and `cloudwind run --port`. Bind the test LAN listener to `0.0.0.0` so the
phone can reach it. If the real agent owns the Shelf hotkey, use a different hotkey in the test
config or open the test Shelf with its tray menu.

- [ ] Before pairing and the first LAN check-in, confirm **Your phone (Cloudwind)** is absent. Open the paired Android
  app on home Wi-Fi and confirm the device appears with an online indicator.
- [ ] With the phone app open, drop a photo on the phone chip. Confirm a **Saved to Downloads** notification within
  about two seconds, an entry under **Dropped to you**, and removal from the desktop app's **Send** page after delivery.
- [ ] Drop three files together. Confirm one grouped notification, original contents and names in **Downloads**, and
  a numbered suffix such as `name (1).ext` if a name is taken. **View** opens the file or the Downloads screen.
- [ ] Drop non-ASCII text and a link. Confirm **Copy** preserves the exact text and **Open** launches the link. Send
  more than 64 KiB of UTF-8 text and confirm it arrives in **Downloads** as `message.txt`.
- [ ] With Instant receive off, take the phone off Wi-Fi for 90 seconds. Confirm the chip is still selectable and
  shows **Delivers when your phone checks in**. Queue an item, dismiss the Shelf's waiting status, queue another,
  then restart the PC test agent.
  Reconnect the phone on home Wi-Fi with the app in the background and confirm pickup at its next background check
  (typically around 15 minutes, subject to Android scheduling). Sharing something to the PC from the phone can also
  trigger a check.
- [ ] Queue a file while offline, then cancel it from the desktop app's **Send** page before reconnecting.
  Confirm the row disappears and the phone never receives it.
- [ ] Start a large file download, briefly disconnect Wi-Fi, and reconnect. Confirm the file resumes and becomes
  visible in **Downloads** once complete.
- [ ] Cancel a large file from the desktop app's **Send** page while the phone is still downloading it. Confirm the row disappears
  on the PC and no completed file or success notification appears on the phone.
- [ ] Stop the PC agent after the phone publishes a file and before the acknowledgement reaches the PC. Restart the
  agent and confirm the queue clears on the next acknowledgement, with one saved copy and one notification.
- [ ] Turn Android notifications off and send text. Confirm it appears under **Dropped to you** with **Copy** and that
  **Turn On** opens the notification settings.
- [ ] With under about 64 MB free on the phone, send a large file. Confirm it stays queued, a failure notification
  appears after three tries, and freeing space allows delivery.

Run the PC-only pinned TLS check with `cargo test -p cloudwind-agent --features shelf phone_outbox_over_pinned_tls`.
On Android, `adb logcat -s CloudwindOutbox` shows counts without item names or text.

### Instant receive on a real phone

Use an agent with the outbox events endpoint. Run these checks on a Pixel and an OEM phone with aggressive
battery management. Record enqueue-to-notification latency and missed deliveries separately.

- [ ] Start with Instant receive off. Confirm there is no ongoing receive notification and the open app and
  periodic check both receive items. Enable the switch from Settings and allow notifications.
- [ ] Verify the ongoing notification is silent, stays collapsed, opens Cloudwind when tapped, and has **Turn off**.
  Check the status bar behavior on each OS. Deny notification permission and verify receipt in the app.
- [ ] Send a file, text, and a link after the app is backgrounded and the screen has been off for 10+ minutes.
  Verify Downloads and the **View**, **Copy**, and **Open** notification actions. Repeat after swiping away the app.
- [ ] Force deep Doze with `adb shell dumpsys deviceidle force-idle`. Repeat delivery with and without Cloudwind
  exempted in Android battery settings. Record delivery while idle and catch-up after
  `adb shell dumpsys deviceidle unforce`.
- [ ] Disable Wi-Fi, switch to another Wi-Fi network, then return to the paired PC's Wi-Fi. Confirm the phone
  connects again and picks up queued items once. Repeat on Wi-Fi without internet and during a large file download.
- [ ] Restart the PC agent while the phone is idle. Queue an item and verify the phone reconnects and receives it.
- [ ] Reboot and unlock the phone without opening Cloudwind. Verify the enabled service restarts and receives an
  item. Repeat after an app update. If Android defers the start, verify periodic receipt and recovery on app open.
- [ ] Turn the feature off from Settings and from the notification in separate runs. Confirm the notification
  clears and periodic receipt still works. Re-enable and repeat with local unpair and PC revocation.

### Shared categories ([SHELF_SYNC.md](SHELF_SYNC.md))

Same disposable setup as above (paired Android build with shelf sync).

- [ ] Open an existing `shelf.db` from before this version: the agent starts, existing categories show on the phone with
  their items, History items do not.
- [ ] Add a text, a link and a photo to a category on the PC; each appears on the phone within a couple of seconds while
  the app is open (long-poll), with a thumbnail for the photo once the PC made one.
- [ ] On the phone: add text and a file to a category, star an item, move one to another category, delete one. Each
  change shows on the PC shelf at once; phone items show the phone's name as their source, and the PC chip shows the
  phone's name.
- [ ] Create a category on the phone; it appears on the PC last in the category list. Rename/recolor it on the phone.
- [ ] Mark a category private (`curl -X POST -H "Content-Type: application/json" -d '{"shared":false}'
  http://127.0.0.1:<ui port>/api/shelf/categories/<id>/shared`, or the desktop toggle once it exists): it and its items
  vanish from the phone; marking it shared again brings them back.
- [ ] Delete a shared category on the phone: on the PC its items are still there, uncategorized.
- [ ] Turn the phone's Wi-Fi off, make edits on both sides, reconnect: both converge, the PC's state wins for edits the
  phone made to things the PC deleted.
- [ ] Download a large file from a shared category on the phone, interrupt Wi-Fi, reconnect: it resumes (Range).

Automated: `cargo test -p cloudwind-agent --features shelf shelf_sync` (pinned TLS, auth, Range, long-poll cap) and
`cargo test -p cloudwind-shelf-core --all-features sync_tests` (cursor, tombstones, private transitions, migration,
concurrent writers).

### Android clipboard-first shelf sync (WP-A1 + WP-S2)

- [ ] Open the paired Android app on home Wi-Fi → Home shows **Recent**, **Dropped to you**, **Collections** (All, Favorites and
  the shared ones with colors and counts), **Types** (one row each, with its count), and the round connection button left of Settings.
- [ ] Set a custom **Device Name** in **Settings** → confirm the PC shows the new phone name (`X-Cloudwind-Device-Name`).
- [ ] Make collections until there are more than six → Home keeps eight rows (All and Favorites count) and shows **View more** under them;
  it opens all of them, Back from a collection returns there, and **+** next to the title makes a new one on both pages.
  Press and hold a row → its settings. Without any collection the list ends with a **New Collection** row.
- [ ] Open All, a collection with a long name, a type and **Dropped to you** → the title stands right of the back button and ends before the
  buttons at the right. The button at the bottom of Home and the share sheet say **Drop** (the PC calls it Quick Send).
- [ ] Copy text in another app on the phone, return to Cloudwind, and tap **Paste** → pick a collection (or tap Paste
  inside a collection) → clip appears immediately and shows up on the PC shelf.
- [ ] Share a photo, file, link, or text via Android's Share sheet → choose **Add to Cloudwind** → pick a collection
  (recent collections first) → clip appears in the PC shelf; repeat while off Wi-Fi and confirm it queues and replays
  automatically on reconnect without duplicates.
- [ ] In Clips Grid, filter by type chips and search; open a clip detail sheet → star, move to another collection,
  delete, Copy, Open, Share → changes sync both ways with the PC.
- [ ] Verify an image card loads its thumbnail lazily when visible and a >64 KiB text or file clip downloads its full
  payload only when opened/copied/shared.
- [ ] Against an older PC without `/lan/v1/shelf/changes` (404), confirm shelf sync features hide quietly with the
  **"Update Cloudwind on your PC"** hint while **Dropped to you** keeps working.
- [ ] Run `cd android && ./gradlew :core:test :app:testDebugUnitTest :app:assembleDebug` (all tests and APK build pass).

### Thumbnails
Copy (or send) each file onto the Shelf and wait a moment.
- [ ] JPG photo → its thumbnail replaces the placeholder.
- [ ] Transparent PNG → the thumbnail keeps the transparency (no black background).
- [ ] HEIC photo with Microsoft's **HEIF Image Extensions** installed → thumbnail. Without the extension → generic icon.
- [ ] MP4 and MOV videos → a frame from the video.
- [ ] PDF → the first page (or the PDF reader's icon if it has no thumbnail handler).
- [ ] A file type with no thumbnail provider (e.g. `.xyz`) → its file-type icon, no error.
- [ ] Delete a card → its PNG in `<state>\shelf\thumbs\` is gone.

### Clipboard capture
Turn on **Clipboard capture** first. The History lane is the clipboard lane.
- [ ] Copy text in Notepad → a text card appears in History with Notepad as the source.
- [ ] Copy a link from the browser address bar → a link card. Copy `#0080ff` → a color card with a blue swatch.
- [ ] In a browser, right-click an image → **Copy image** → an image card (PNG in `<state>\shelf\`).
- [ ] Snipping Tool (Win+Shift+S) → an image card.
- [ ] In Explorer copy a file under 50 MB → a file card whose file is a copy in `<state>\shelf\`. Copy a file over 50 MB
  → a file card that points to the original (no copy made).
- [ ] Copy a password from a password manager (KeePassXC, Bitwarden, 1Password) → **nothing** is captured.
- [ ] Compare with **Win+V** clipboard history → items Windows hides from history are also missing from the Shelf.
- [ ] Click **Copy** on a Shelf card, then paste in Notepad → it pastes, and **no new card** appears in History.
- [ ] Press **Ctrl+Shift+Alt+P** → activity says capture is paused; copies are not captured. Press it again → resumed.
- [ ] Copy the same text twice within 2 seconds → one card.
- [ ] Turn **Clipboard capture** off → copies are no longer captured and the pause hotkey is released.

### Link previews
- [ ] With **Link previews** off (default), copy or send a link → the card shows only the URL and no request is made
  (optional: watch with Resource Monitor → Network).
- [ ] Turn **Link previews** on → recent link cards and new ones get the page title and a preview image.
- [ ] Copy `http://localhost:8080/` or a `192.168.x.x` link → never fetched; only the URL shows.
- [ ] Copy a few links and immediately turn **Link previews** off → pending previews stop; nothing new appears.
- [ ] Delete a link card with a preview → its `link-*.png`/`.jpg` image in `<state>\shelf\thumbs\` is gone.

### Preview panel
See `docs/SHELF_PREVIEW.md`. Automated: `cargo test -p cloudwind-shelf-ui` (`tests/preview_panel.rs` and the
`preview` unit tests). Run `cargo run -p cloudwind-shelf-ui --example screenshots -- 2.0` for
the preview screenshots alone (the argument is the display scale). Set
`CLOUDWIND_PREVIEW_VIDEO` to a video file for a real poster. RAM: `cargo run --release -p cloudwind-shelf-ui --example
preview_memory -- 1.5 <video>`.
- [ ] Click an image card → only selected, no panel. Its hover **eye** icon → the panel slides out under the Shelf
  with the image; another image's eye → it cross-fades and resizes; the same eye again → it slides away.
- [ ] Preview (eye or Space) a colour, an SVG copied as text, a long text and a video → swatch with HEX/RGB/CMYK/HSL;
  SVG render plus markup; scrollable text; poster with size, duration and Play (opens the default player).
- [ ] Click a PDF card → it is only selected; double-click does nothing extra; Enter, Ctrl+1..9 and the panel's
  **Copy** paste back as before.
- [ ] With **Link previews** on, preview a Dribbble or YouTube link → its image at panel width, title, up to two
  description lines and the URL; a site that only has a favicon → a small logo beside the title, never a big image;
  **Open in browser** opens the page.
- [ ] With cards focused press Space → the preview toggles (Space again closes it). Press Esc with the panel open →
  only the panel closes; Esc again → the Shelf closes.
- [ ] Move the pointer from the Shelf onto the panel and around it → the Shelf stays open; leave both → it auto-closes.
- [ ] Repeat at the bottom (panel above the Shelf) and the left/right edges (panel beside the column toward the centre);
  the Shelf does not jump while the panel opens or closes.
- [ ] Wheel over an image → zooms toward the pointer up to 4×. Drag while zoomed → pans within
  the panel. Drag any preview at 1× → no native drag. Drag its card → native drag starts.
- [ ] Open and close a preview with the eye, then Ctrl+click a different card → only the second card is selected
  (no badge and no Copy pill for one card). Shift+click a card, then Shift+click another → selects the range
  between the two.
- [ ] Settings → **Show previews** off → the eye icon and Space do nothing and an open panel closes.

### Top-center hover open and auto-close
See `docs/HOVER_TRIGGER.md` for the adaptive polling design, idle measurements, and state machines.
- [ ] Move the pointer to the top center of the monitor and rest for ~220 ms with no mouse button held → the Shelf opens
  in normal mode on that monitor with keyboard focus in search.
- [ ] Maximized browser with tabs at `y = 0`: sweep quickly across the top center, and click several tabs near the top
  center (leaving the pointer resting on the clicked tab) → clicks reach the tabs normally and the Shelf does **not**
  open. Move down into the page and back to the top center without clicking → opens cleanly.
- [ ] Fullscreen video (YouTube F11 / VLC), PowerPoint slideshow, or fullscreen game → hovering the top center stays
  inactive until you exit fullscreen.
- [ ] Lock the workstation (**Win+L**) and unlock → no phantom opens while locked; hovering works again after unlock.
- [ ] Drag a window by its title bar to the top center (Aero Snap) and release at the top edge → the Shelf does **not**
  open (neither drag mode nor hover mode).
- [ ] Drag an Explorer file to the top center with left button held → opens in **drag mode** (not normal hover mode),
  and dropping works as before.
- [ ] Multi-monitor and DPI scaling (125% / 150% / 200%, including monitors to the left or above): rest at the top center
  of each monitor → the Shelf opens on that monitor with properly scaled activation width and bounds.
- [ ] Hover-open the Shelf, move the pointer outside the Shelf + ~24 px margin → stays open if you move back inside
  within ~400 ms; stays outside >400 ms → closes automatically.
- [ ] Hover-open the Shelf, then engage it and move the pointer far outside for >2 s:
  - Type in search, then leave the Shelf and preview → hides after the pointer grace period
    and Windows hands off focus.
  - Open a card's **Move to category** menu, **+** add-category prompt, or **About** overlay → stays open while open;
    once dismissed, auto-closes ~400 ms after pointer is outside.
  - Drag a card out of the Shelf into Explorer → stays open during the OLE drag; auto-closes ~400 ms after drop.
  - Start a Quick Send transfer → stays open while active/needing attention.
- [ ] Open the Shelf via **Ctrl+Shift+V** or tray **Open shelf**, then move the pointer away for >2 s → stays open until
  Esc, hotkey, tray toggle, or clicking outside (does **not** hover auto-close).
- [ ] Desktop app **Settings → Shelf**: turn **Open on hover** off → hovering immediately
  stops working without restart. Turn it back on, change the delay (e.g. `120` ms and `600` ms) and click **Save** →
  takes effect live and persists across agent restarts.

### Shelf window integration (WP-M2a)
The integrated shelf opens at the top center of the monitor **under the pointer** for every reveal: hotkey, tray,
arrival and drag mode. Where an item above says "primary monitor", expect the pointer's monitor instead. See
`docs/SPIKE_RESULTS.md` → *Shelf integration* for the scripted checks already run.
- [ ] With a maximized browser (and, if you have one, an always-on-top window) in front, hover the hot zone → the Shelf
  appears **on top** with search focused. Type during the reveal and check the whole query appears.
  Move off the Shelf and panel → the Shelf hides and Windows hands off focus. Repeat with the Shelf hotkey
  and dismiss with Esc.
- [ ] While the Shelf is focused, activate a different app → the Shelf hides, that app keeps focus,
  and the previous app's taskbar button stays quiet.
- [ ] Open the Shelf with the hotkey while typing in Notepad, then click the search field → the search caret blinks. Press **Esc** → the Shelf hides and Notepad has focus again with the caret where it was.
- [ ] Open the Shelf, then press **Ctrl+F** → the search field takes focus. Press the Shelf hotkey again → it closes and
  Notepad gets focus back. With the Shelf closed, **Ctrl+F** in a browser still opens the browser's Find.
- [ ] Focus the Shelf (click the search field), open a card's **Move to category** menu and press **Esc** → only the
  menu closes. Press **Esc** again → the Shelf closes. Do the same with the **+** add-category prompt.
- [ ] Search, select a card with the arrow keys and press **Enter** → the card is copied, the Shelf hides, and
  **Ctrl+V** in Notepad pastes it.
- [ ] With no paired phone available, drag a file to the top edge → the Quick Send box says "Pair your phone to send".
- [ ] With a paired phone, drop a file on Quick Send → Shelf shows progress and offers **Cancel** while it sends.
- [ ] Receive a Quick Send item while the Shelf is closed → it slides in with the new card animating in. Leave the
  pointer outside → it hides after about 5 s. Hover it → it stays open.
- [ ] Drop a file over 50 MB on a category → the card points to the original file (nothing is copied into
  `<state>\shelf\`). A file under 50 MB → it is copied there.
- [ ] Quick Send card received from the phone → **Save** keeps it permanently (no countdown), and the file moves from
  Received\Temp to the Received folder. Delete a Quick Send card → its file in Received\Temp is gone.
- [ ] Task Manager → Details → **Memory (private working set)**. With the Shelf hidden after use, it is under 30 MB.
  With 50 image cards visible, it is under 90 MB.

### Native Desktop App (`cloudwind-desktop.exe`)
- [ ] Put `cloudwind-desktop.exe` next to `cloudwind.exe` / `cloudwind-app.exe` and click **Open Cloudwind** in the tray → opens the native desktop app pointing at `http://127.0.0.1:<ui_port>`.
- [ ] Click **Send…** in the tray while the desktop app is already open on another page → focuses the existing window and switches it to the **Send** page (no second window opens).
- [ ] Remove/rename `cloudwind-desktop.exe` and click **Open Cloudwind** → a Cloudwind message box says the desktop app is missing (no browser opens; the agent keeps running).
- [ ] Open `http://127.0.0.1:<ui_port>/` in a browser → a one-line plain-text note (no dashboard). A browser page calling `/api/*` with an `Origin` header gets `403`.
- [ ] **Devices page, devices:** open the row of this computer, change its name and leave the field → the phone shows the new name. **Send files…** on a row sends to that device; files dragged over the page go to the row under the pointer, and the queue below shows progress and **Cancel**. Open a device, **Remove…** it and confirm → it stops syncing and keeps its own copy. **Add a device** shows the QR code and the short code.
- [ ] **Devices page, sync and backup:** open **Sync with your devices** → All and every collection are listed with a switch. Open **Google Drive backup** → the same list with its own switches; what does not sync says **Not synced**. Turning a Drive switch off asks what happens to what is there. The switches agree with a right click on All or a collection in the library.
- [ ] **Shelf page:** the picture follows position, style, width, card size, theme, tones, text size and weight at once, and the real Shelf does too with **Keep Shelf open**.
- [ ] **Library:** right click a collection → **Rename**, type, Enter → the new name is kept; Esc leaves the old one.
