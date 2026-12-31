# Linux: everything except the shelf window and drag and drop

Tried on 2026-12-31. Where:

- **26.04**: Ubuntu 26.04, GNOME 50, Wayland, a full machine with a real login
- **24.04**: Ubuntu 24.04, GNOME 46, Wayland, without a real login
- **X11**: GNOME 46 on X11
- **KDE**: Plasma 5.27 window manager on Wayland, without its panel
- **Sway**: Sway on Wayland

Software rendering everywhere. No phone and no second computer took part.

## Was broken, is fixed

| What a person saw | Cause | Tried |
|---|---|---|
| After the first login the shelf was empty, and a second library began. Also in the published 0.2.0 | The login entry names the usual settings file, and that counted as a separate profile | 26.04: update over 0.2.0 brought all 8 items back, still there after a reboot and after logging out and in |
| Protected items: no way to open them, or an unclear message | No question for the password, no answer for a locked keyring | 26.04, 24.04: password question, then the keyring's own question. Cancelled: "The keyring with the key for protected items is locked", nothing lost |
| An update left the old version running | Nothing replaced it | 26.04: 5 updates over a running copy. The next start takes over, the tray icon stays |
| X in the desktop window did nothing (0.2.0) | Native Wayland window | 26.04, 24.04 |
| Desktop window: square corners, stayed behind other windows, kept growing after a resize | Missing on Linux | 26.04, 24.04, X11 |
| Desktop window: came back small, or stuck maximised | It is opened again to come to the front | 26.04: normal and maximised, twice in a row |
| Quit left the desktop window open | | 26.04 |
| After Quit or removal, Ctrl+Shift+V did nothing in any app | The shortcuts stayed in GNOME's settings | 26.04: after Quit, after a crash and after removal |
| One screenshot made two items | GNOME also puts it on the clipboard | 26.04: 2 of 2 give one item |
| Esc in the screenshot picker showed an error. Esc in the file window opened a second one | GNOME answers "ended" instead of "cancelled" | 26.04, 24.04 |
| "Change…" for the received files showed "Oops! Something went wrong" | The folder was not there yet | 26.04 |
| Opened files and folders stayed behind other windows | No permission to come to the front was passed on | 24.04: 3 of 3. GTK 3 apps such as Evince still stay behind |
| Very wide pictures with 16 bits per colour were not kept | Size was counted wrongly | 24.04, KDE, Sway |
| Several copied files, or files with odd names | | 26.04: 4 files, one with a name that is not UTF-8. Pasted back into Files with the exact name |
| Files had no picture on their card, media no length | Missing on Linux | 24.04 |
| Play in the video preview did nothing | There is no player inside the shelf on Linux | 24.04: opens the usual player |
| Paste into the app before did nothing on Wayland | Never tried there | X11 apps: 24.04 4 of 4, KDE 3 of 3 |
| The shelf and the clipboard died when XWayland restarted | | 24.04 |

New in the package: `sudo ufw allow Slipstream` opens the port for your devices.

If someone used 0.2.0 for longer, both libraries have items. Then the newer one stays in use and the first one stays in
`~/.local/share/cloudwind/state`. An empty second one is renamed to `~/.config/cloudwind/state-unused`.

## Works

| | 26.04 | 24.04 | X11 | KDE | Sway |
|---|---|---|---|---|---|
| Copies: text, HTML, pictures, files, 700 KB of text, 8 quick ones | Yes, by hand | Yes | Yes | 19 of 19 | 18 of 19 |
| Copies stay after Quit | | Yes | Yes | | |
| Copies that a password manager marks are left alone | | Yes | | | |
| Start from the app list, tray menu, Quit | Yes | Yes | Yes | No panel in the lab | No panel in the lab |
| Desktop app, every page, light and dark | Yes | Yes | Yes | | Yes |
| Capture the selected text | | | Yes | | |
| Install, remove (library stays), first start without questions | Yes | Yes | | | |

- The one miss on GNOME and Sway: 8 copies from X11 apps within a fraction of a second. XWayland passes on only some.
- KDE and Sway pass on copies from X11 apps only while an X11 window is in front. That is their rule.
- Network off and on: goes on without a restart.
- Full disk: text is kept while it fits, a picture is refused, and all goes on once there is room. No crash.
- Without any keyring, and with KDE's wallet, the key for protected items is in a file only the user can read. KDE's
  wallet calls itself locked towards other apps even while it is open, so using it would ask out of nowhere.

## Still open

| What | Why |
|---|---|
| Automatic paste into Wayland apps, and into any app from GNOME 47 on | Needs the "remote control" permission. See below |
| Paste stack does not move on by itself on Wayland | It cannot see the paste |
| The app a copy came from is unknown for Wayland apps on GNOME, so "Never capture from" cannot work for them | GNOME does not tell. Password managers that mark their copies are still left alone |
| **The shelf did not open on Sway** in this lab | Not looked into: belongs to the shelf window |
| Video inside the preview | Needs a player of its own (GStreamer) |
| mp4 pictures on cards | Need the system's H.264 decoder. Files has none either without it |
| PDF pictures on cards | Also missing on Windows |
| The choice of Light or Dark is forgotten | On every system |
| No shadow around the desktop window | Ours to draw on Wayland |
| Ubuntu 22.04 cannot install the package | It is built on 24.04 |
| A click on the app list only raises an open window, so after an update the old copy runs on until the next start | GNOME does not start the app then |

Not tried: sleep and wake, a read-only disk, a real KDE session with its panel and Plasma 6, fractional scaling on a
real screen, a phone or second computer.

## Memory

Release builds, GNOME 46 on Wayland, empty library, own memory (`Private_Dirty`) / with shared parts (`Pss`), in MiB:

| | Never opened | Open | 14 s after closing | 20 s idle |
|---|---|---|---|---|
| 0.2.0 | 4.2 / 18.0 | 4.6 / 24.6 | 4.3 / 23.2 | 6 wakeups, no CPU |
| Now | 4.6 / 19.2 | 5.0 / 25.1 | 4.8 / 24.6 | 3 wakeups, no CPU |

The half MiB more is the clipboard, the hover strip and the shortcuts, which 0.2.0 did not have on this desktop.
[N-linux-memory.md](../../perf/N-linux-memory.md) has 3.2 to 3.9 MiB for X11 without a real desktop.

## To decide

1. **Automatic paste on Wayland.** (a) Leave it: Enter copies, Ctrl+V pastes. (b) Offer a switch in Settings. The desktop
   then asks whether Slipstream may control the keyboard, and automatic paste could work in every app. Not tried.
   Recommended: (b), off at first.
2. **Start at login.** The package leaves it off. A switch is in General.
   Recommended: on at the first start, since the shelf is of no use when it does not run.
3. **First start.** Only the tray icon appears. A person may think nothing happened. Recommended: open the shelf once.
4. **Ubuntu 22.04.** Building the package there would make it work on both. Recommended if people ask for it.
