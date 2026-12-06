# Desktop Settings and Send audit

## Settings

| Area | What was checked |
| --- | --- |
| General | Device name commits on Enter or when focus leaves the field. Polling preserves drafts and the save reply supplies the canonical display name. Clearing the field restores the OS computer name. General also contains launch at login, phone pairing and unpairing, and received-file preferences. Phone names come from the phones. |
| Shelf | Enable, supported screen edges, hover and a delay slider, Windows drag strip, arrival reveal, card size, text size and weight, and previews all map to the persisted Shelf settings. The native hosts consume settings updates. The recorder rejects bare keys, preserves the working shortcut if replacement fails, and shows native modifier names. Wayland remains compositor-managed. |
| Clipboard | Capture, Grain visibility, age and count limits, and link-preview opt-in still use the existing store and service settings. The macOS view explains the Accessibility permission for paste-back. |
| About | Version is visible by default. The receive-folder path, Windows Start menu shortcut, network details, and activity are behind Advanced. A changed local API port is used on agent restart. |

The regression checks cover stale device-name responses, hostname fallback and Unicode limits, and a rejected shortcut registration leaving both the live settings and the on-disk configuration intact. The existing API tests cover persistence for identity, Shelf preferences and Quick Send expiry.

## Send

- Checked single-phone and multiple-phone target selection, online and queued states, the drop indicator, file chooser, compose, and empty queue. The note composer starts at three lines, grows to five, and scrolls thereafter. Enter sends, Shift+Enter inserts a newline, and a failed send preserves the draft. A failed refresh keeps the last successful transfer lists and displays an error.
- Received uses the Library card model, renderer and thumbnail endpoint. Incoming links and videos use the same artwork and poster support.
- Save to device exports in the background and shows a persistent tick. Temporary items retain their expiry and Delete asks for confirmation.
- Windows uses its existing OLE drop target. macOS and Linux use native window file-drop events. The Linux file chooser uses Zenity or KDialog when installed.
- Live keyboard registration conflicts and pairing against a phone were not exercised on the host. The Windows test suite runs on a private desktop with a scratch profile.

## Verification

- The Windows workspace run found one stale Favorites fixture expectation. After updating it, the affected Shelf Core suite passed all 195 tests. Across the workspace run and the corrected rerun, 488 tests passed and 11 were ignored.
- macOS ARM64 and Linux x86-64 workspace type-checks passed using the stub C compiler and pkg-config recipe in [CROSS_PLATFORM.md](../perf/CROSS_PLATFORM.md).
- Reviewed all changed [desktop captures](../screenshots/desktop/), including the compact Send states and Advanced Settings at the minimum window width.
