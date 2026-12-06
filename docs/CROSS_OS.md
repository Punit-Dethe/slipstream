# Slipstream across operating systems

X1 adds the macOS shelf and the shared contracts for the X2 Linux port. See the [cross-platform audit](perf/CROSS_PLATFORM.md) for the Windows memory and rendering baselines and the cross-check recipe.

## Architecture

- `cloudwind-shelf-core` owns the store, capture policy, item and transfer formats, and bounded image decoding. The agent owns the services and their wakeups.
- The agent's `shelf_ui/mod.rs` routes commands, tracks window visibility, converts incoming drops, and orders cleanup. The native host releases its rendering surface, suspends the controller, releases the SQLite cache, and trims the allocator. Windows and macOS own their window and callback integration.
- `cloudwind-platform` owns native registrations and the pure edge, cutout and hover geometry. The host resolves the configured edge against the output's capabilities. It tries the preference first, then bottom, left, right and top. An empty set leaves the shelf closed. Settings round-trip the preference and display the edges offered by the backend.
- `cloudwind-shelf-ui` shares the Slint components, controller, thumbnails and previews. The OS host supplies safe work bounds and the maximum search field width. The standalone desktop app continues to use the agent's settings API.

## Parity

The macOS and Linux columns describe code type-checked from Windows. The [Linux handoff](LINUX_HANDOFF.md) covers Ubuntu builds, native-session tests, and remaining parity work.

| Feature | Windows | macOS X1 | Linux X2 |
| --- | --- | --- | --- |
| Shelf surface | Native layered window, software renderer | Slint winit and FemtoVG with an AppKit popup-menu-level overlay window | Slint winit software renderer. X11 window or floating Wayland toplevel. Layer-shell pending |
| Docking | Four edges in monitor work area | Top edge overlays the menu bar from the physical screen top (with a black hardware-notch inset on notched MacBooks); other edges use the visible frame | RandR output and EWMH work area on X11 with shared fallback. Floating Wayland offers no edges |
| Activation and search | Non-activating reveal with Win32 focus on demand | Accessory app and inactive winit creation. Click search or use Cmd+F for keyboard activation | X11 input hint and explicit search focus. Wayland uses portal activation token when supplied |
| Edge hover | Adaptive Win32 pointer polling | AppKit local/global motion monitors with one-shot dwell and close deadlines | XInput2 events and shared deadlines on X11. Wayland pending |
| Global shortcut | Win32 registration | Carbon registration and app event handler | X11 passive grabs with Lock variants. Wayland GlobalShortcuts portal where available, with a local command for desktop custom shortcuts |
| Clipboard capture | Win32 change notifications | Pasteboard change count every 500 ms while capture is enabled and unpaused | XFixes with TARGETS/INCR. Wayland prefers ext-data-control, then wlr-data-control, and reports unavailable capture otherwise |
| Source app | Win32 process identity and icon | Best-effort frontmost bundle identity, name and icon at capture | X11 selection-owner WM_CLASS when present. Wayland attribution pending |
| Copy and paste-back | Native clipboard and existing Windows behavior | Pasteboard write and targeted Cmd+V with Accessibility permission | Native selection ownership and XWayland bridge fallback for copy. Manual paste. Automatic paste-back pending |
| Drag out and drop in | OLE and closed-edge drag strip | AppKit drag session and pasteboard drop on the visible shelf. Closed-edge drag reveal and in-shelf card drag targets are still pending | Local-file XDND drops onto the open shelf. Other payloads, drag-out, closed-edge reveal and Wayland data-device pending |
| Thumbnails | Shared decoder and Explorer providers | Shared decoder. QuickLook deferred | Shared decoder. Evaluate native providers after measuring |
| Inline video | Media Foundation helper | Open in player. AVFoundation pending | Open in player until the GStreamer helper lands |
| Launch at login | Per-user registry | Per-user LaunchAgent, applied on next login | XDG autostart entry |
| Packaging | Existing zip and installer | Unsigned `.app` build script | Tarball and optional `.deb` build script with application metadata and icons |

## X1 macOS decisions

- On every Mac (notched or not), the top shelf opens **over** the macOS menu bar, anchored to the physical top of `NSScreen.frame` (horizontally centered on the full display while still clearing a bottom Dock via `visibleFrame.bottom`). AppKit reports the top camera cutout through `safeAreaInsets.top` and `auxiliaryTopLeftArea`/`auxiliaryTopRightArea` (macOS 12+). On notched MacBooks, the shelf reserves a solid `#000` black `top-inset` strip matching the cutout height so the shelf grows seamlessly out of the hardware notch; search, pills, cards, toasts and About sit fully below the cutout with full search width. Bottom, left and right edges stay inside `visibleFrame`.
- To prevent mis-opens while using the menu bar, top-edge hover activation is restricted to the top-center width only (tightened to the hardware notch width on notched MacBooks), uses the shared dwell timer, ignores mouse-button-down drags/clicks, and suppresses opening while another app's menu window (`NSPopUpMenuWindowLevel`) is open.
- The window uses `NSPopUpMenuWindowLevel` so it draws cleanly above the menu bar and status items, joins all Spaces, and can accompany fullscreen windows. The agent starts as an accessory app with inactive window attributes. Winit creates an `NSWindow` and retains control of ordering and key-window behavior. Real-Mac tests must confirm foreground preservation on reveal and card click before relying on NSPanel-like behavior. If AppKit activates the app on click, a native `NSPanel` host is the follow-up.
- FemtoVG is the initial renderer because softbuffer 0.4.8's CoreGraphics path discards alpha. The packaged app and LaunchAgent set Slint's destroy-on-hide switch so the surface can be freed before the shared cleanup. Direct binary runs can set the same environment variable. Measure hidden memory, first-open memory and frame latency before choosing a lower-memory native renderer.
- Carbon uses the shared shortcut parser and a scoped event handler with no additional crate or idle thread. Mac virtual keys map to ANSI key positions. Paste-back restores the originating app when the shelf owns the foreground and checks both the foreground PID and clipboard change count before sending Cmd+V. Without Accessibility permission, the pasteboard write still works.
- Capture reads data only when `changeCount` changes. The service stops polling when capture is disabled or paused, and establishes a fresh baseline when it resumes. Closing the shelf releases the UI and leaves opt-in capture active. The foreground app at poll time is an approximation. Intermediate writes can be coalesced by the poll.

The Windows screenshot example generated 188 images into scratch storage both before and after X1. Every pre-change and post-change pair had the same hash. The tracked About image already differed from the pre-change render. The generated set is outside the commit.

### Build and distribute on a Mac

With Xcode command-line tools and Rust installed, run `sh packaging/package-macos.sh`. The script bundles the background agent and on-demand desktop binary together. Open `target/Slipstream.app`, or use the menu-bar status item to reopen the desktop. To test with scratch data, invoke the bundled agent with `--config /path/to/scratch/config.json` after preparing that config with the CLI.

For distribution, use a Developer ID Application certificate and the hardened runtime. Sign the nested desktop executable before signing the outer app. Verify with `codesign --verify --deep --strict`. Submit a zipped signed bundle to Apple's notarization service with `xcrun notarytool submit --wait`, then staple and validate the ticket on the app. Check Gatekeeper on a separate user account. Keep signing material out of the repository and defer release packaging until the native checklist passes.

## X2 implementation order

1. **Backend and output selection.** Add Linux behind the same host command and cleanup contracts. Detect the current session and compositor protocol globals. Use X11 geometry and work areas on X11. For KDE and wlroots compositors, use `zwlr_layer_shell_v1` when advertised, with a small edge input surface, an overlay shelf and explicit output selection. Leave the exclusive zone at zero for the shelf. Start with keyboard interactivity disabled and request it when the user opens search.
2. **GNOME and other compositors without layer-shell.** Test XWayland placement on GNOME before enabling it by default. Report only edges the backend can actually place and try the shared fallback order. If a compositor offers no edge anchoring, provide a shortcut-opened floating shelf and leave the edge capability set empty. Test panels on every side, fractional scaling, monitor unplugging and fullscreen.
3. **Shortcuts and hover.** On X11 use `XGrabKey`, covering Caps Lock and Num Lock variants and surfacing key conflicts. On Wayland use the xdg-desktop-portal GlobalShortcuts session when supported, with binding selection and activation signals. Use XInput2 or layer-surface pointer events with the shared dwell and close machines. Keep the idle path event-driven.
4. **Clipboard.** On X11 subscribe to XFixes owner changes and transfer selections with TARGETS/INCR support. On Wayland prefer `ext-data-control`, then `wlr-data-control`, and keep reads and writes tied to the active seat. Verify protocol availability on KDE, wlroots and GNOME. Report unavailable background capture when the compositor offers neither protocol. Keep intended ownership alive after copy and avoid recapturing our own writes.
5. **Drag and drop.** Use XDND or Wayland data-device source/offer actions for file URIs, UTF-8 text and supported images. Copy by default. Open on edge drag enter where supported and route drops through the shared History, category and Quick Send targets. Test file paths and URI escaping, cross-app cancel, mixed payloads and text from both native Wayland and XWayland apps.
6. **Autostart and packaging.** Install a user-controlled `.desktop` entry in `~/.config/autostart`, with correctly escaped `Exec` and stable desktop ID. Package an AppImage and/or `.deb` with assets, desktop metadata and runtime dependencies. Validate the package on a fresh account with X11 and Wayland.
7. **Memory.** Reuse the existing glibc `malloc_trim` cleanup after hiding and during settled idle. Measure repeated open and hide cycles before trying early `mallopt(M_ARENA_MAX, 2)`. Compare RSS and private bytes for 0, 500 and 5,000 items. Benchmark software partial redraw and Wayland frame callbacks separately from X11.
8. **Video.** Load `libgstreamer-1.0` with `dlopen` in the helper only. Reuse the shared command protocol and add a POSIX `shm_open`/`mmap` frame ring. Use `playbin3`, `videoconvertscale` and a bounded BGRx appsink. Test preroll, seeks, mute, missing plugins and teardown on stdin EOF. See the [video section in the audit](perf/CROSS_PLATFORM.md#video-playback-round-4-v1).

## Needs testing on a real Mac

- Build and link the bundle and launch it on macOS 12 and a current release. Verify the status item, Settings (dark native traffic-light title bar, no duplicate Windows controls), auto-start at the next login and successful Quit.
- On a real notched MacBook (and an external non-notched display): verify the top shelf opens **over** the menu bar anchored to the physical screen top, blends cleanly into the black camera housing notch with no text or interactive content in the cutout strip, places the search field and pills fully below the cutout, and allows typing a long search query without colliding with the notch. Try each edge (top, bottom, left, right), different scale factors and arrangement origins, and verify bottom/left/right still respect the visible frame. Move between Spaces and validate shelf placement alongside fullscreen apps.
- Verify menu-bar mis-open guards: hovering or clicking menu items on the left and status icons on the right never opens the top shelf; passing briefly through the top center / notch does not open it; opening a menu-bar dropdown and moving through the top center does not open it; dragging across the top edge with a button held does not open it.
- Check focus in a separate app during hover reveal, hotkey reveal, a card click, Cmd+F and explicit search focus. Verify paste-back with and without Accessibility permission. Change the foreground app or clipboard during the paste delay.
- Check hover dwell and withdrawal, Escape, button-drag suppression and app switching. Verify the shelf does no periodic hover polling. Check that closing and reopening recreates the renderer correctly.
- Copy text, links, HTML, files and screenshots. Verify opt-in capture, pause/resume, concealed pasteboard exclusions, source icons and own-write exclusion. Drag individual and selected cards into Finder and a text editor. Drop data onto History, a category and Quick Send.
- Measure idle and open memory, hidden memory after 20 cycles and time to first present. Validate inline video falls back to the system player.

The later macOS video session should add the AVFoundation helper behind the shared video interface. Share the POSIX frame ring with Linux, use `AVPlayerItemVideoOutput` for BGRA frames and a display-link clock, and keep QuickLook thumbnail evaluation separate. See the [video audit](perf/CROSS_PLATFORM.md#video-playback-round-4-v1).
