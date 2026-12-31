# Linux desktop: known errors and what we learned

Status: 4 is fixed. The others are written down, not started. Sync comes first.

Tried on 2026-12-31 with the published 0.2.0 on Ubuntu 24.04, GNOME 46 on Wayland (the default), software rendering.
Reports 1 to 4 come from people using it.

| # | What a person sees | Seen by us | Cause |
|---|---|---|---|
| 1 | The shelf opens at the top left | Yes | A Wayland window cannot choose its place, and GNOME puts it there |
| 2 | Typing goes to the window behind the shelf | Yes, with Wayland and with X11 | The shelf is shown without asking for the keyboard |
| 3 | Dragging a card out does nothing | Read in code | `start_drag` does not exist on Linux (`cloudwind-platform/src/stub.rs`) |
| 4 | Quit leaves the desktop app open | Read in code | Quit ended the agent only. **Fixed**: Quit now closes the window too, on every system |
| 5 | Nothing that is copied shows up | Yes | GNOME offers no way for a Wayland app to watch the clipboard in the background |

## A way that could solve 1 and 5

Run the shelf through XWayland on GNOME. With `XDG_SESSION_TYPE=x11` and without `WAYLAND_DISPLAY`, the same 0.2.0 kept
what was copied in Wayland apps and sat at the bottom edge as on X11.

A test window placed at y = 0 over GNOME's top bar was drawn above it when it was an override-redirect window, and got
the pointer and, when asked for, the keyboard. A `DOCK` window stayed under the bar. So a notch at the very top is
possible. Still to be solved:

- XWayland only tells where the pointer is while it is over an X11 window. Opening on hover needs a thin window at the
  edge, and closing has to work from the pointer leaving the shelf. An input-only strip got no events.
- That strip would also take clicks on the topmost pixels of GNOME's clock.
- GNOME 46 has no portal for global shortcuts, and X11 grabs do not work over Wayland windows.
- A click outside the shelf over a Wayland window is not reported.
- KDE and Sway have ways of their own and were not tried.
