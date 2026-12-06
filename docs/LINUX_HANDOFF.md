# Slipstream Linux handoff

Start here on Ubuntu 24.04. The Linux implementation was Rust type-checked from Windows. The Ubuntu job builds and links it, and the checks below exercise compositor behavior on a real desktop.

## What is in the tree

| File | Responsibility |
| --- | --- |
| `crates/cloudwind-agent/src/shelf_ui/linux.rs` | Lazy software-rendered Slint host, X11 edge placement, floating Wayland shelf, shared hover dwell and close, file drops from winit on X11, and shared cleanup on hide |
| `crates/cloudwind-agent/src/shelf_ui/linux_portal.rs` | GlobalShortcuts D-Bus session, preferred bindings and portal activation tokens when provided |
| `crates/cloudwind-platform/src/linux/x11.rs` | RandR output at the pointer, EWMH work area, event-driven XInput2 motion and passive hotkey grabs with Caps Lock and Num Lock variants |
| `crates/cloudwind-platform/src/linux/clipboard.rs` | XFixes owner changes and TARGETS/INCR reads and writes, local file URI lists, PNG, UTF-8, HTML, Grain and own-write exclusion |
| `crates/cloudwind-platform/src/linux/wayland.rs` | Data-control clipboard, choosing ext-data-control first and then wlr-data-control. Uses the first advertised seat |
| `crates/cloudwind-platform/src/linux_logic.rs`, `src/grain.rs` in the platform crate | Testable geometry, URI parsing, selection format preference, and the shared Grain marker validator |
| `crates/cloudwind-agent/src/shelf_services.rs`, `shelf_runtime.rs`, `shelf_api.rs`, `outbox.rs`, `web_shelf.rs` | Shared capture policy, shelf events, in-shelf file drop, send pipeline and local toggle endpoint |
| `crates/cloudwind-agent/src/{lib,autostart,runtime,tray}.rs` | Agent entry point, XDG startup, main-thread event loop, Settings edges and existing glibc trim scheduling |
| `crates/cloudwind-agent/examples/stress_library.rs` | Shared synthetic benchmark corpus. Linux requires an explicit scratch root |
| `packaging/package-linux.sh`, `packaging/app.slipstream.agent.desktop` | Tarball and optional Debian package with binaries, desktop entry and icons |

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
  target/release/cloudwind-app --config "$cfg" --open >"$scratch/agent.log" 2>&1 &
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

### Clipboard, library and LAN

- [ ] Enable capture. Copy synthetic Unicode and multiline text, a web link, an HTML selection, a screenshot exposing `image/png`, a file and multiple files with spaces, Unicode, `#` and `%` in their names. Repeat while hidden and open. Verify History type filters, file previews, thumbnail generation and **Open in player** for video. Compare Sources from X11 clients with and without a selection-owner WM_CLASS.
- [ ] Pause using the configured pause binding or UI. Copy while paused and confirm the clip is absent. Resume and copy a different item. Turn capture off, repeat, then turn it on and confirm only the next write becomes a clip. Try a slow X11 owner and a transfer larger than one INCR chunk, then replace its offer before it completes.
- [ ] Use Copy on a text and file card, then paste manually into an editor and file manager. Repeat with multi-selection, and check that the shelf does not recapture its own writes. Repeat from an XWayland and native Wayland producer. Card pick currently writes and dismisses the shelf. Automatic paste-back is pending.
- [ ] Drop one and multiple local files onto the open X11 shelf. Test History, a category and Quick Send, then cancel an in-progress drop. Test empty-space targets and URI escaping. Wayland drops, arbitrary text/image drags, closed-edge drag reveal and drag-out remain pending.
- [ ] Add, rename and delete a category, move an item into it, favorite and unfavorite it, and restart with the scratch config. Search for an older item from a different category and verify the filters and favorites.
- [ ] On the same LAN, pair the Android phone to the scratch agent using the desktop pairing flow. Send text, a link, an image and a scratch file both ways. Verify each arrives, Quick Send opens or updates as expected, retry a skipped transfer and check expiration, Save and category promotion. LAN traffic uses the scratch listener and scratch destination.
- [ ] Follow the [Grain contract](integrations/GRAIN.md). Use a Grain build that writes the Linux MIME marker, or an owner fixture that offers the marker and text together. Repeat one dictation UUID and expect one item. Copy a restore with the transient MIME and expect zero new items. Check the Grain category, the “Keep Grain dictations out of All” setting, search and send. Expect no background capture where data-control is absent.
- [ ] In scratch Settings, toggle Launch at login and inspect `$scratch/xdg/autostart/app.slipstream.agent.desktop`. Check the executable, explicit scratch config, icon and Desktop Entry escaping. Disable and confirm removal. In a throwaway desktop account, test login with a scratch-config entry in that account's actual autostart directory. Check that disabling removes the entry before the next login. Test the installed desktop icon and launcher, both native sessions and the extracted tarball.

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

A layer-shell window needs a Wayland host that owns an unroled `wl_surface`. Winit creates an xdg-toplevel. Keep the floating capability set empty until the native layer-surface renderer and input path can be exercised. Add layer-shell output and edge selection, a zero-exclusive-zone shelf and separate edge input, then verify fractional scaling, workspace changes and keyboard interactivity. Other gaps are Wayland data-device and X11 text/image drop, drag-out, automatic paste-back, output-local panel struts, full-screen hover behavior, active multi-seat clipboard selection, and the GStreamer helper. The Debian package dependency list and portal registration need native validation.

## Standing rules

- Keep geometry, decision logic and lifecycle shared. Put OS calls in small per-platform modules behind `cfg`. Prioritize memory, then speed, then size. Keep the dark theme and parity scope.
- Always use an explicit scratch config and synthetic fixtures. Never read or write the owner's real `~/.config/cloudwind` or `%USERPROFILE%\.config\cloudwind` in a test or harness. Configure the receive path in scratch as well.
- Do not automate mouse movement, input injection or focus stealing. Manual tests belong to the person at the Ubuntu desktop. Only terminate processes started by the current test. Leave the owner's Windows agent alone.
- Format only touched code. Keep Windows behavior and pixels stable, and keep the macOS target compiling. When changing shared UI, compare screenshot hashes and exclude timing-dependent `15h2*` and `58_preview_opening_80ms*` outputs.
- Do not put secrets or personal fixtures in commits, build a Windows zip/installer, push, or merge as part of the Linux handoff.
