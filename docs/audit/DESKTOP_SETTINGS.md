# Desktop Settings and Send audit

## Settings

| Area | What was checked |
| --- | --- |
| General | Device edits survive polling and late reads. The save reply supplies the canonical display name. Clearing the field restores the OS computer name. The empty-field hint and fallback are `My PC`. Launch at login uses the existing Windows, macOS and Linux autostart implementations. Windows installation is shown only on Windows. |
| Shelf | Enable, supported screen edges, hover and dwell time, Windows drag strip, arrival reveal, card size, text size and weight, and previews all map to the persisted Shelf settings. The native hosts consume settings updates. The recorder rejects bare keys, preserves the working shortcut if replacement fails, and shows native modifier names. Wayland remains compositor-managed. |
| Clipboard | Capture, Grain visibility, age and count limits, and link-preview opt-in still use the existing store and service settings. The macOS view explains the Accessibility permission for paste-back. |
| Devices | Pairing QR generation, renaming and unpair confirmation remain in Devices. Unpair revokes the selected phone's credential. |
| Files | Received folder creation and persistence, opening the current folder, and temporary file expiry use the existing agent routes. The current expiry is passed to the shelf bridge and retained across restart. |
| About | Version is visible by default. Addresses, ports, paths, certificate and activity are behind Advanced. A changed local API port is used on agent restart. |

The regression checks cover stale device-name responses, hostname fallback and Unicode limits, and a rejected shortcut registration leaving both the live settings and the on-disk configuration intact. The existing API tests cover persistence for identity, Shelf preferences and Quick Send expiry.

## Send

- Checked single-phone and multiple-phone target selection, online and queued states, the drop indicator, file chooser, compose, and empty queue. An unsuccessful send keeps its draft. A failed refresh keeps the last successful transfer lists and displays an error.
- Received uses the same card renderer as Library. The received-files endpoint supplies file drops. Recent image drops can show a small thumbnail through the Library decoder. Notes and links stored as separate shelf items continue to appear in Library.
- The selected received card exposes Open, Show in folder, and the existing temporary-file Save and Delete actions. Delete now asks for confirmation.
- Windows uses its existing OLE drop target. macOS and Linux use native window file-drop events. The Linux file chooser uses Zenity or KDialog when installed.
- Live keyboard registration conflicts and pairing against a phone were not exercised on the host. The Windows test suite runs on a private desktop with a scratch profile.

## Verification

- Windows workspace suite with the agent Shelf feature enabled passed with 476 tests and 11 ignored.
- macOS ARM64 and Linux x86-64 workspace type-checks passed using the stub C compiler and pkg-config recipe in [CROSS_PLATFORM.md](../perf/CROSS_PLATFORM.md).
- Reviewed all changed [desktop captures](../screenshots/desktop/), including the compact Send states and Files and Advanced Settings at the minimum window width.
