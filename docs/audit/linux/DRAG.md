# Drag and drop on Linux

State: 2026-12-31. The shelf uses X11 windows everywhere (through XWayland on Wayland desktops),
so drags in and out use the X11 way of drag and drop (XDND). The desktop passes them on to
Wayland apps. The desktop app is a true Wayland window and has its own way in, except on KDE.

## Where it was tried

| Desktop | Where | Result |
|---|---|---|
| GNOME 50, Wayland (Ubuntu 26.04) | Virtual machine | All cases pass, Escape included |
| GNOME 46, Wayland (Ubuntu 24.04) | Lab desktop without a screen | 10 of 10 with the final code; Escape does not work there (see below) |
| GNOME 46, X11 | Lab desktop | 10 of 10 |
| openbox, X11 | Lab desktop | 10 of 10 |
| KDE Plasma 6.6, Wayland | Virtual machine | All cases pass, with one limit for Escape |
| KDE Plasma 5.27, Wayland | Lab desktop | In, edge, own collections and X11 apps pass; Escape does not work, and see the limit for GTK apps |
| Sway 1.11 | Virtual machine | In, edge, own collections and X11 apps pass; out to Wayland apps is not possible |

The cases: text, links, pictures, HTML, files and 3 MB of text into the shelf, onto a collection and
onto Quick Send; the closed shelf's edge; going away again; a card to a file manager, a text
editor, Firefox, an X11 app, the star and a collection; release over nothing; Escape; the next drag
after each of these. Real apps: Files, Text Editor, Dolphin, Firefox, and a small GTK test app in an
X11 and a Wayland version. Not every app was tried on every desktop.

## What was broken and works now

| Was | Now | Tried on |
|---|---|---|
| Dragging a card out did nothing | Files, text and both together; a small picture follows; copy only; odd file names; large data in pieces | All |
| A locked secret | Can only be dropped on our own shelf, and the drag carries nothing of it | Unit test |
| Only files could be dropped in | Text, links, pictures and HTML too, on the shelf, a collection or Quick Send | All |
| "Drag to open" did not exist | A drag that touches the edge opens the shelf; it closes again when the drag goes away. Follows the setting | All; top, bottom and a side edge |
| Desktop app, Send page: only files, and no sign that a drop is possible | Links and text too, with a hint while the drag is over it | GNOME 50 |
| Desktop app on KDE: drops did nothing, because KDE offers them to the clipboard code of the toolkit | The app is an X11 window on KDE | Plasma 6.6 |
| Desktop app: no drops after its window was brought to the front again | Works | GNOME 50, Plasma 6.6 |
| Release over an empty place on GNOME left the drag hanging | Ends at once | GNOME 46 and 50 |
| GNOME put its own helper window over the shelf during a drag | The shelf goes back on top | GNOME 50 |
| The second card in a row to the same app was lost on GNOME | Arrives (7 of 7) | GNOME 50 |
| KDE offered Wayland drags neither to the shelf nor to the edge | Both take them; the strips are managed windows there | Plasma 6.6 |
| Escape on KDE left the drag hanging until the pointer came back | Ends within about half a second (6 of 6) | Plasma 6.6 |
| The shelf closed the moment another app was pressed, before the drag began | Waits 350 ms for a drag | GNOME, KDE |
| Closing the shelf in the middle of a drag could crash | Fixed | GNOME |
| On KDE the shelf stayed open after a card went to another app, and a click elsewhere did not close it | Closes after 3 seconds, unless the pointer is back on it for another card | Plasma 6.6 |
| On KDE the shelf appeared in the middle for a moment, and sometimes in the taskbar | Appears in its place and stays out of the taskbar | Plasma 6.6 |

## Limits

| Limit | Why |
|---|---|
| Sway: no card into a Wayland app | Sway passes drags only from Wayland to X11. The drag ends cleanly |
| Sway: an open shelf closes about 350 ms after the pointer enters another window | There the keyboard follows the pointer. Drag to the edge instead |
| Sway without `SWAYSOCK` in the app's environment: a card cannot leave the shelf, and the drag hangs until the pointer is back | The shelf is then not managed by Sway. Expected on other small Wayland desktops as well (not tried) |
| GNOME 46 and KDE 5.27: Escape does not cancel a card's drag | The desktop gives the key to nobody. Works on GNOME 50 and Plasma 6 |
| KDE: Escape while the card is still over the shelf or an X11 app does nothing; if the pointer then goes to a Wayland app, the drag hangs until it is back | KDE takes the key and tells nobody |
| KDE 5.27: every second drag into a GTK Wayland app is lost | The same with a plain GTK X11 app, 6 of 6. Not on Plasma 6 |
| GNOME: right after our app starts, the second card in a row can still be lost | The helper window's place is known only after the first drag over an app |

## For the owner to decide

1. The shelf waits 350 ms before it closes when another app is pressed. Holding the button longer
   before moving closes the shelf, and the drag has to go to the edge. A longer wait helps slow
   hands, but every click elsewhere then closes the shelf later.
2. Dolphin asks "Move, Copy, Link" on a drop, as it does for every app. "Copy Here" works.

## Tests

Unit tests are next to the code (`cloudwind-platform/src/linux/drag_out.rs`, `drop_in.rs`,
`xdnd.rs`, `cloudwind-desktop/src/send.rs`). `CLOUDWIND_SHELF_DRAG_TRACE=1` prints every step of a
drag.
