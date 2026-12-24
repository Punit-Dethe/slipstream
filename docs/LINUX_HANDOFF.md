# Slipstream Linux handoff

Start here on Ubuntu 24.04. The Linux backend, OS-integration audit fixes, memory pass, and `.deb`/`.tar.gz` packaging are all built and tested in GitHub Actions (`ubuntu-24.04`, X11 `Xvfb` + `openbox` and headless `weston`). The checks below exercise real desktop compositor, shell, firewall, and phone-LAN behavior on dual-boot.

## What is in the tree

| File | Responsibility |
| --- | --- |
| `crates/cloudwind-agent/src/xdg.rs` | XDG base dirs (`$XDG_CONFIG_HOME`, `$XDG_DATA_HOME`, `$XDG_RUNTIME_DIR`), `user-dirs.dirs` `XDG_DOWNLOAD_DIR` parser, RFC 8089 `file://` URI encoding, and fast D-Bus session socket check |
| `crates/cloudwind-agent/src/linux_tray.rs` | Pure-`zbus` `org.kde.StatusNotifierItem` + `com.canonical.dbusmenu` status icon (zero GTK/Qt/AppIndicator `.so` deps), lazy 32×32 ARGB32 icon decode, graceful exit when no `StatusNotifierWatcher` exists |
| `crates/cloudwind-agent/src/shelf_ui/linux.rs` | Lazy software-rendered Slint host, X11 edge placement, floating Wayland shelf, shared hover dwell and close, file drops from winit on X11, X11 display release on hide, and shared cleanup on hide |
| `crates/cloudwind-agent/src/shelf_ui/linux_portal.rs` | GlobalShortcuts D-Bus session (skipped when no session bus exists), preferred bindings and portal activation tokens when provided |
| `crates/cloudwind-platform/src/linux/x11.rs` | RandR output at the pointer, EWMH work area, event-driven XInput2 motion and passive hotkey grabs with Caps Lock and Num Lock variants |
| `crates/cloudwind-platform/src/linux/clipboard.rs` | XFixes owner changes, lazy priority-ordered TARGETS/INCR reads and writes, Nautilus `x-special/gnome-copied-files` + `text/uri-list`, PNG, UTF-8, UTF-8/UTF-16 HTML, Grain markers and own-write exclusion |
| `crates/cloudwind-platform/src/linux/wayland.rs` | Data-control clipboard (`ext-data-control` then `wlr-data-control`), Nautilus file-URI support, lazy priority-ordered format reads, Grain markers, first advertised seat |
| `crates/cloudwind-platform/src/linux_logic.rs`, `src/grain.rs` in the platform crate | Testable geometry, URI / `gnome-copied-files` / HTML parsing, selection format preference, and the shared Grain marker validator |
| `crates/cloudwind-agent/src/shelf_services.rs`, `shelf_runtime.rs`, `shelf_api.rs`, `outbox.rs`, `web_shelf.rs` | Shared capture policy, suspend/resume wall-clock expiry wakeups, shelf events, in-shelf file drop, send pipeline and local toggle endpoint |
| `crates/cloudwind-agent/src/{lib,autostart,runtime,tray,lan_http,desktop_launch}.rs` | XDG default paths + `0o600` config saves, `flock` single-instance lock, XDG autostart, non-blocking `xdg-open` + `FileManager1.ShowItems`, Linux TCP keepalive + virtual NIC filtering, zombie-free desktop launch |
| `crates/cloudwind-desktop/src/{main,single_instance,settings,devices,send}.rs` | Linux `flock` + Unix-socket single-instance activation, `app.slipstream.agent` desktop/WM class, Linux Settings adaptations (hides Windows Start Menu row, shows Floating note on Wayland), `zenity`/`kdialog` file picker, clipboard copy/paste |
| `crates/cloudwind-agent/examples/stress_library.rs`, `linux_mem_bench.rs` | Synthetic benchmark corpus and `/proc/<pid>/smaps_rollup` + wakeup harness (requires explicit scratch root) |
| `packaging/package-linux.sh`, `packaging/app.slipstream.agent.desktop` | CI-validated `.tar.gz` and `.deb` packages with hicolor icons (`64`–`1024`), `desktop-file-validate`-clean launcher, and verified runtime `Depends:` |

The [cross-OS plan](CROSS_OS.md) describes the host contracts. The [cross-platform audit](perf/CROSS_PLATFORM.md) describes the measurement baselines and type-check recipe. Every new direct dependency uses a version already in the lockfile. Linux keeps the existing software Slint renderer and adds no GTK or Qt dependency.

- `x11rb` provides X11, RandR, XFixes and XInput2. `xkeysym` supplies the key symbols and `raw-window-handle` identifies the shelf's X11 window.
- `wayland-client`, `wayland-protocols` and `wayland-protocols-wlr` provide native data-control events and selection ownership. `libc` supplies file-descriptor polling and nonblocking writes.
- `zbus` runs the shortcut session, `futures-lite` waits on D-Bus signals, and `async-channel` cancels the worker when settings or shutdown end the session.
- `image` decodes bounded clipboard PNGs. `serde` and `serde_json` support the shared Grain validator. `tempfile` publishes the XDG autostart file atomically.

## Build, run and package

From the repo with Rust 1.96.0 and Ubuntu's build tools installed:

```sh
sudo apt-get update
sudo apt-get install -y build-essential pkg-config libfontconfig1-dev \
  libfreetype-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev \
  libx11-dev libxcursor-dev libxrandr-dev libxi-dev libxcb-shape0-dev \
  libxcb-xfixes0-dev libgl1-mesa-dev libegl1-mesa-dev libudev-dev \
  xdg-utils desktop-file-utils curl python3
cargo test --workspace --features cloudwind-agent/shelf --no-fail-fast
cargo build --release -p cloudwind-agent --features shelf
cargo build --release -p cloudwind-desktop
```

Use a disposable profile and separate ports in every session. Use the port values shown below unless another test instance uses them.

```sh
scratch=$(mktemp -d "${TMPDIR:-/tmp}/slipstream-x2.XXXXXXXX")
cfg="$scratch/config.json"
mkdir -p "$scratch/xdg" "$scratch/receive"
target/release/cloudwind --config "$cfg" init
python3 - "$cfg" "$scratch/receive" <<'PY'
import json
import pathlib
import sys

path = pathlib.Path(sys.argv[1])
data = json.loads(path.read_text())
data.update(receive_dir=sys.argv[2], lan_port=49886, ui_port=49887)
path.write_text(json.dumps(data))
PY
XDG_CONFIG_HOME="$scratch/xdg" SLINT_DESTROY_WINDOW_ON_HIDE=1 \
  target/release/cloudwind-app --config "$cfg" >"$scratch/agent.log" 2>&1 &
agent_pid=$!
```

Check the log for the listening ports. Keep the local API bound to loopback. Open the floating shelf on GNOME from a terminal or bind this command in GNOME Settings under Keyboard → View and Customize Shortcuts → Custom Shortcuts.

```sh
curl --fail --silent --show-error -X POST http://127.0.0.1:49887/api/shelf/toggle
```

Set a custom shortcut that differs from the portal binding when both exist. The command requires an enabled shelf and an agent started with its local API and native host. Stop only the scratch instance using `kill "$agent_pid"; wait "$agent_pid"`.

Build packages from the checkout. The tarball contains a relocatable `bin/` tree and the matching `share/` files. The optional Debian package is created when `dpkg-deb` is available.

```sh
sh packaging/package-linux.sh "$scratch/dist"
tar -tzf "$scratch"/dist/*.tar.gz
dpkg-deb --info "$scratch"/dist/*.deb
dpkg-deb --contents "$scratch"/dist/*.deb
desktop-file-validate packaging/app.slipstream.agent.desktop
```

Extract the tarball into scratch and run its `bin/cloudwind` with the explicit config. For the installed launcher and login test, use a throwaway account, install the Debian package with `sudo apt install /absolute/path/to/slipstream-….deb`, and start its agent with an explicit scratch config before using Settings. The package owns the application launcher and icons. The per-user autostart entry is owned by the agent.

## Manual checklist

### GNOME Wayland, GNOME X11, and KDE or wlroots Wayland

- [ ] Record Ubuntu version, compositor and `echo "$XDG_SESSION_TYPE"`. Use “Ubuntu on Xorg” at login for X11 if available. Repeat Wayland tests on KDE or wlroots if installed. On Wayland, use `wayland-info` from `wayland-utils` to record the available data-control and layer-shell globals.
- [ ] GNOME Wayland shows a floating shelf via the local command and exposes no docking choices. Check whether the portal backend supports GlobalShortcuts before judging that path. If capture is enabled and data-control is absent, look for the background-capture-unavailable activity message. Test XWayland-bridged copy into a native Wayland client and an X11 client.
- [ ] X11 shows each supported edge on the output under the pointer. Start with top, then bottom, left and right. With a panel reserving top, Settings omits top and a stored top preference falls back to bottom, then left, right or top as permitted. Restart or refresh Settings after changing monitor arrangement. Test panels on all sides, different scaling, workspaces, fullscreen, and disconnecting a display while open. When every edge is unavailable, verify the manually opened fallback remains usable.
- [ ] KDE or wlroots currently shows a floating shelf with empty edge choices. Check the portal callback and activation token with another app focused. Verify shortcut registration errors are visible if the portal backend is absent, disabled or denies permission. Bind without a conflict, then change the setting while the shelf is closed and repeat.
- [ ] X11 hotkey works with Caps Lock and Num Lock individually and together. Attempt one occupied binding and confirm the error, then restore the binding. Second press while open requests search. Repeat with a different layout and check the Escape path.
- [ ] X11 edge hover opens only after configured dwell. Leave before dwell and verify it stays closed. Try approaching with a mouse button held, moving away after opening, and entering search or a menu before moving away. Disable hover and verify the hotkey still opens the shelf. Wayland edge hover awaits a layer-shell host.

### Clipboard, library, desktop app, and LAN

- [ ] **System tray & single-instance:** On Ubuntu 24.04 GNOME Desktop (with Ubuntu AppIndicators enabled by default), confirm the Slipstream status icon appears in the top bar and its menu (**Open Slipstream**, **Open shelf**, **Send…**, **Quit**) works. Disable the Ubuntu AppIndicators extension temporarily and confirm `cloudwind-app` degrades gracefully without crashing or leaving idle D-Bus threads. Launch a second `cloudwind-app` (same config) and confirm it exits cleanly; launch a second `cloudwind-desktop --page send` while Library is open and confirm it focuses the existing window and switches to Send.
- [ ] **XDG paths & permissions:** With a fresh throwaway user (or overridden `XDG_CONFIG_HOME` / `XDG_DATA_HOME` / `XDG_RUNTIME_DIR`), verify config defaults to `$XDG_CONFIG_HOME/cloudwind/config.json` with mode `0600` (even after saving Settings), state/SQLite defaults to `$XDG_DATA_HOME/cloudwind/state`, the default receive folder follows `XDG_DOWNLOAD_DIR` (`~/Downloads/Slipstream`), and `default_device_name()` picks up the machine hostname from `/proc/sys/kernel/hostname`.
- [ ] **Open, Open in player, and Show in folder:** From History and Quick Send cards, click **Open**, **Open in player** (video), and **Show in folder**. Confirm Nautilus opens and selects the exact file via `org.freedesktop.FileManager1.ShowItems` (and falls back cleanly to `xdg-open` on the parent directory if no D-Bus file manager is available) without freezing the UI or leaving zombie processes (`ps -ef | grep defunct`).
- [ ] **Quick Send auto-delete & suspend/resume:** Receive a Quick Send file with a short TTL, test deleting while a viewer holds the file open and when `chmod 444`, suspend and resume the laptop past the expiry deadline, and confirm `maintenance` + `shelf-runtime` sweep it promptly on resume (and after restarting the agent).
- [ ] **Nautilus clipboard & HTML/PNG capture:** Enable capture. Copy synthetic Unicode and multiline text, a web link, an HTML selection (from Firefox/Chromium), a screenshot exposing `image/png`, and single/multiple files from Nautilus (`x-special/gnome-copied-files` + `text/uri-list`) including spaces, Unicode, `#` and `%` in their names. Repeat while hidden and open. Verify History type filters, file previews, thumbnail generation and **Open in player** for video. Compare Sources from X11 clients with and without a selection-owner WM_CLASS.
- [ ] **Pause & INCR transfers:** Pause using the configured pause binding or UI. Copy while paused and confirm the clip is absent. Resume and copy a different item. Turn capture off, repeat, then turn it on and confirm only the next write becomes a clip. Try a slow X11 owner and a transfer larger than one INCR chunk, then replace its offer before it completes.
- [ ] **Copy-out to Nautilus & editors:** Use Copy on a text and file card, then paste manually into an editor and into Nautilus (`Ctrl+V` should copy the file via `x-special/gnome-copied-files` + `text/uri-list`). Repeat with multi-selection, and check that the shelf does not recapture its own writes. Repeat from an XWayland and native Wayland producer. Card pick currently writes and dismisses the shelf. Automatic paste-back is pending.
- [ ] **Desktop app on Linux:** Verify `cloudwind-desktop` shows the Slipstream icon in the Ubuntu dock (`StartupWMClass=app.slipstream.agent`), hides the Windows-only Start Menu shortcut row in Settings, displays **Floating** (with explanatory note) under Position on GNOME Wayland, lets you pick files in **Send** (`zenity`/`kdialog`), and copies/pastes text in **Devices** and **Send**.
- [ ] **Drop onto shelf:** Drag one and multiple local files to the center of the configured X11 shelf edge while the shelf is closed. Repeat with **Open on hover** off and **Drag to open** on. Confirm that dragging a window or selecting text with the mouse leaves the shelf closed. Test History, a category and Quick Send, then move away or cancel an in-progress drop. Wayland drops and arbitrary X11 text/image drops onto the Shelf remain pending.
- [ ] **Dismiss the shelf:** On X11, click another app after both a hover reveal and a keyboard-focused open. On Wayland, click another app after focusing the floating shelf. Confirm that a click in the shelf stays open and that **Keep Shelf open** prevents click-away dismissal.
- [ ] **Categories & search:** Add, rename and delete a category, move an item into it, favorite and unfavorite it, and restart with the scratch config. Search for an older item from a different category and verify the filters and favorites.
- [ ] **LAN, `ufw` firewall, and Avahi coexistence:** Slipstream does **not** run an mDNS daemon on UDP 5353 (pairing encodes RFC 1918 LAN IPv4 addresses in the QR code and talks directly over pinned-TLS HTTPS on TCP `47615`), so it coexists cleanly with `avahi-daemon`. If `ufw` is enabled (`sudo ufw status`), allow the LAN port (`sudo ufw allow 47615/tcp` or your scratch port) before pairing. Verify virtual Linux NICs (`docker0`, `br-*`, `virbr0`, `lxcbr0`, `tailscale0`, `p2p-*`) are skipped in the QR address list. Pair the Android phone, send text, a link, an image, and files (including long names and Windows-illegal chars) both ways, and check Quick Send expiry, Save, and category promotion.
- [ ] **Grain integration:** Follow the [Grain contract](integrations/GRAIN.md). Use a Grain build that writes the Linux MIME marker, or run `cargo run -p cloudwind-platform --example grain_fake_dictation` (and `--transient`) on X11. Repeat one dictation UUID and expect one item. Copy a restore with the transient MIME and expect zero new items. Check the Grain category, the “Keep Grain dictations out of All” setting, search and send. Expect no background capture where data-control is absent.
- [ ] **Autostart & `.deb` package:** Download the `linux-packages` CI artifact (`slipstream-0.1.2-linux-x86_64.deb` and `.tar.gz`), install the `.deb` with `sudo apt install ./slipstream-0.1.2-linux-x86_64.deb`, verify the app launcher appears in GNOME Overview with its icon, and test toggling **Launch at login** in scratch Settings (`$scratch/xdg/autostart/app.slipstream.agent.desktop` created with `X-GNOME-Autostart-enabled=true` and removed when disabled).

- [ ] **Drag within the Shelf:** Drag a card onto Favorites and then try Quick Send. With a paired phone, releasing over Quick Send queues or starts the transfer. With no paired phones, the target explains that pairing is required. Check both a side and horizontal shelf.
- [ ] **Drag out of the Shelf:** On X11, drag files and saved images into a file manager, and text clips into an editor. Confirm that drops copy data. Press Escape to cancel, then try again. On Wayland, use Copy and Paste.

### Displays, DPI, multi-monitor, and refresh rates

See [docs/perf/O-dpi-refresh-monitors.md](perf/O-dpi-refresh-monitors.md) for the full audit matrix and memory/CPU budgets.

- [ ] **X11 scaling (`Xft.dpi` and `GDK_SCALE`):** Test 100%, 125% (`Xft.dpi: 120`), 150% (`Xft.dpi: 144`), and 200% (`Xft.dpi: 192` and `GDK_SCALE=2` without `Xft.dpi`). Confirm crisp text, zero 1 px seams at notch flares, accurate hover-band hit width/depth when closed, and properly clamped shelf + preview bounds.
- [ ] **Wayland integer and fractional scaling:** On GNOME Wayland (with `scale-monitor-framebuffer` experimental feature enabled) or KDE Plasma Wayland, test 100%, 125%, 150%, and 200% scaling. Move the floating shelf and desktop app between monitors of different scales (`wp_fractional_scale_v1`) and verify both resize/re-clamp cleanly without blurry text or cropped cards.
- [ ] **Mixed-DPI multi-monitor & hotplug:** Arrange a secondary monitor at a negative origin (left or above primary), a vertical portrait monitor, and a top/bottom panel on a non-primary output. Open the shelf on each monitor, move the cursor across monitors, and unplug/replug an external monitor while the shelf is open and while closed.
- [ ] **High refresh rate (120/144/240 Hz) & idle:** Open/close the shelf, expand a preview, and hover cards on a 120 Hz+ display (and mixed 60 Hz + 144 Hz monitors). Confirm slide/settle animations match 60 Hz wall-clock timing with smooth pacing, and verify idle wakeups remain at zero renders while open and idle.

### Fast capture and retrieval shortcuts (FAST_CAPTURE_RETRIEVE.md § As built)

- [ ] **X11 capture (`Alt+Shift+C`):**
  - Select text in Firefox, gedit and LibreOffice, then capture.
  - Expect one item, a notch at the top centre, and the previous text or file clipboard restored. The restore must not appear as an item.
  - In GNOME Terminal and Konsole, select text and capture: no `Ctrl+C` may reach the shell (a running `sleep 100` must survive), and the PRIMARY selection is filed instead.
  - Check Caps Lock and Num Lock variants.
- [ ] **Wayland capture:** select text and press the portal `capture` binding. PRIMARY is filed (then CLIPBOARD), nothing is injected, and the result is listed in Settings → About → Recent activity (no notch on Wayland).
- [ ] **Screenshot (`Alt+Shift+S` or the portal `screenshot` binding):**
  - The GNOME/KDE screenshot UI opens.
  - Taking a shot files one image, and the source file in `~/Pictures` stays.
  - Cancelling reports "Nothing to capture".
- [ ] **Wayland portal slots:**
  - Settings → Shortcuts shows three capture-slot pickers.
  - Point slot 1 at a collection, bind `capture-1` in the desktop's shortcut settings, and confirm it files there.
  - Deleting that collection resets the slot to All.
- [ ] **X11 notch:**
  - Captures with the shelf closed show the notch at top centre on the pointer's output, and rapid captures add up.
  - Clicking opens the shelf on the collection.
  - The window is gone after it retracts (`xwininfo -root -tree | grep -i slipstream`).
- [ ] **Shelf keys:**
  - `Tab` / `Shift+Tab` cycle the lanes.
  - A prefix then `Tab` enters the collection.
- [ ] **Settings → Shortcuts (X11):**
  - Record per-collection chords.
  - A chord grabbed by another client is refused with "already used by another app".
  - Right-click pill → **Shortcut…** opens the row.

## Memory and speed

Build release and use the same synthetic workload on each session. The image-rich 5,000-item corpus takes substantial time and disk. Generate in a large scratch directory. Keep link previews and capture off for baseline runs, then run an additional capture-on sample to isolate watcher cost.

```sh
bench=$(mktemp -d "${TMPDIR:-/tmp}/slipstream-bench.XXXXXXXX")
for items in 0 500 5000; do
  cargo run --release -p cloudwind-agent --features shelf --example stress_library -- \
    --root "$bench" --items "$items" --pregen-thumbs
done
```

Launch one generated `"$bench/library-N/config.json"` at a time and record unlike states separately. The generator sets its own ports and profile paths. Use its hotkey (`Ctrl+Alt+Shift+F11`) or the local toggle endpoint on port 49987.

1. Sample the agent PID never-opened after 5, 15 and 60 seconds. Sample with the shelf open at 0, 500 and 5,000 items after thumbnails settle. Cycle open and close 20 times, then sample closed at 5 and 60 seconds. Separate first open and warm runs. Record stage, session, item count, display scale, machine and revision.
2. At each stage, collect memory and thread count from the agent. Track the separate desktop process independently if it is open.

   ```sh
   awk '/^(Rss|Pss|Private_Clean|Private_Dirty|Swap):/ {print}' "/proc/$agent_pid/smaps_rollup"
   awk '/^Threads:/ {print}' "/proc/$agent_pid/status"
   ```
3. Use a high-frame-rate recording with the trigger and output visible to estimate hotkey-to-first-visible-frame and hover-dwell-end-to-first-visible-frame. For finer timing, instrument the Linux software present path with monotonic timestamps at the host trigger and the return from buffer presentation. Report the measurement method and median/p95 from at least 20 warm opens plus several cold launches. Time from end of hover dwell to first present separately from the configured dwell itself.
4. Compare RSS to Windows total working set and private resident (`Private_Clean + Private_Dirty`) to Windows private working set. Keep PSS as its own metric. Windows private bytes track committed memory and cannot be inferred from Linux PSS. Use the [closed-state Windows measurements](perf/K-closed-state.md), [scroll-memory results](perf/J-scroll-memory.md) and [timing definitions](perf/HARNESS.md).
5. The CI memory pass and attribution live in [docs/perf/N-linux-memory.md](perf/N-linux-memory.md), using the reusable benchmark harness:

   ```sh
   cargo run --release -p cloudwind-agent --features shelf --example linux_mem_bench -- \
     --session x11 --items 0,500,5000 --cycles 20 --idle-watch-secs 60 --out "$bench/mem-x11"
   ```

   Repeat with `--session wayland` under a Wayland session. On the real Ubuntu 24.04 desktop, verify:
   - [ ] Launch `cloudwind-app` **without** `SLINT_DESTROY_WINDOW_ON_HIDE=1` (matching `packaging/app.slipstream.agent.desktop`) and confirm `/proc/$agent_pid/smaps` shows `0 KiB` of `memfd`/`SYSV` pixel buffers 10 s after hide on both X11 and Wayland.
   - [ ] Check `Private_Dirty`, `Private_Clean`, `PSS`, and `RSS` with the full Ubuntu Desktop font set (`Noto`, `Ubuntu`, emoji) compared to CI's minimal `fonts-dejavu-core` baseline in [N-linux-memory.md](perf/N-linux-memory.md).
   - [ ] Confirm closed-state idle wakeups stay near `~2/min` (`0.03 ctx/s`, only `maintenance` and `shelf-services`) with a real D-Bus session bus and GlobalShortcuts portal active (`blocking-*` threads should exit rather than polling at 500 ms).
   - [ ] Focus the Search field and type with IBus/Fcitx active, then hide and sample `smaps_rollup` and `Threads` to measure the Linux IME first-focus cost.
   - [ ] Repeat with `clipboard_capture = true` while closed (copy text + PNGs on X11 XFixes and KDE/wlroots data-control) and confirm memory re-settles within ~5 s and the clipboard worker has zero idle wakeups.
   - [ ] Confirm open-shelf scrolling (500–5,000 items), previews, and Wayland frame-callback smoothness with `M_ARENA_MAX = 2`, including during concurrent LAN transfers or thumbnail backlogs.

## Verify first and extend next

Start with GNOME X11 hotkey, placement around the shell panel, no-focus hover reveal and clipboard text/file/PNG transfers including INCR. Validate a clean package launch. Then confirm GNOME Wayland opens via a custom shortcut, reports its actual capture capability, and copies through the XWayland bridge. Measure actual portal availability on KDE or wlroots and test native data-control before extending the host.

A layer-shell window needs a Wayland host that owns an unroled `wl_surface`. Winit creates an xdg-toplevel. Keep the floating capability set empty until the native layer-surface renderer and input path can be exercised. Add layer-shell output and edge selection, a zero-exclusive-zone shelf and separate edge input, then verify fractional scaling, workspace changes and keyboard interactivity. Other gaps are Wayland data-device and drag-out, X11 text/image drop, automatic paste-back, output-local panel struts, full-screen hover behavior, active multi-seat clipboard selection, and the GStreamer helper. The Debian package dependency list and portal registration need native validation.

## Standing rules

- Keep geometry, decision logic and lifecycle shared. Put OS calls in small per-platform modules behind `cfg`. Prioritize memory, then speed, then size. Keep the dark theme and parity scope.
- Always use an explicit scratch config and synthetic fixtures. Never read or write the owner's real `~/.config/cloudwind` or `%USERPROFILE%\.config\cloudwind` in a test or harness. Configure the receive path in scratch as well.
- Do not automate mouse movement, input injection or focus stealing. Manual tests belong to the person at the Ubuntu desktop. Only terminate processes started by the current test. Leave the owner's Windows agent alone.
- Format only touched code. Keep Windows behavior and pixels stable, and keep the macOS target compiling. When changing shared UI, compare screenshot hashes and exclude timing-dependent `15h2*` and `58_preview_opening_80ms*` outputs.
- Do not put secrets or personal fixtures in commits, build a Windows zip/installer, push, or merge as part of the Linux handoff.
