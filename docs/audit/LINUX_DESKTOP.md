# Linux desktop: how the shelf works there

State: 2026-12-31. See also [drag and drop](linux/DRAG.md) and [everything else](linux/REST.md).

The reports from people using 0.2.0 on Ubuntu, all fixed after 0.2.1:

| What a person saw | Cause | Now |
|---|---|---|
| The shelf opened at the top left | A Wayland window cannot choose its place | The shelf uses X11 windows on Wayland too (XWayland) |
| Typing went to the window behind | Nobody asked for the keyboard | The shelf takes it, or asks the desktop for it |
| Dragging a card did nothing | It did not exist on Linux | Works, see DRAG.md |
| Quit left the desktop app open | Quit ended the agent only | Fixed in 0.2.1 already |
| Nothing that was copied showed up on GNOME | GNOME lets no Wayland app watch the clipboard | XWayland passes copies on |

## How it is done

| | GNOME | KDE Plasma 6 | Sway |
|---|---|---|---|
| Window | Not managed by the desktop | Managed like a panel (`Dock`) | Managed, floating, placed through Sway's control socket |
| Keyboard | Taken directly | Asked for (`_NET_ACTIVE_WINDOW`) | Asked for |
| Shortcuts | Written into GNOME's own list of custom shortcuts, taken out again on Quit | Global shortcuts portal; KDE asks once | None for apps. Bind a key to `cloudwind shortcut open` in Sway's config |
| Monitor for the shortcut | The main one | The main one | The one in use |

- Opening on hover needs an invisible strip at the edge, one mouse step deep: XWayland only tells where the pointer is
  while it is over an X11 window. A click on the strip is not passed on; the strip then gets out of the way.
- The desktop app is a Wayland window, except on KDE: there only an X11 window of ours is offered drags (DRAG.md).
- New installs on Linux use Alt+Shift+V: Ctrl+Shift+V pastes in every Linux terminal.
- `SLIPSTREAM_NATIVE_WAYLAND=1` keeps the shelf a Wayland window. Without XWayland it is one anyway: it opens where the
  desktop puts it and cannot open on hover.

## Limits

| Limit | Why |
|---|---|
| At the top the shelf opens over GNOME's clock, and the first click on the topmost pixel of the clock is lost | The strip |
| The bottom edge opens just above KDE's own panel | The panel gets the pointer first |
| A full-screen Wayland app is not noticed | XWayland does not tell |
| KDE: after "Cancel" in its question about shortcuts it never asks again | Allow them in KDE's own settings |
| Moving quickly onto a panel or dock at the shelf's edge can skip the strip | It is two pixels deep there |
| Files whose names are not valid UTF-8 cannot be sent from the desktop app | It says so |
| Hyprland, Cinnamon on Wayland and other small Wayland desktops | Not tried |

## Tests

They run in a real machine (KVM) with Ubuntu 26.04: GNOME 50, Plasma 6.6 on Wayland and X11, Sway 1.11, with its own
mouse and keyboard, one and two monitors, scales 1, 1.25, 1.5 and 2; and in a lab desktop with GNOME 46.
