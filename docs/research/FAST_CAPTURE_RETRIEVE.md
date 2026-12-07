# Fast Capture, Screenshots, and Fast Retrieval (with Phone Wake Summary)

Research and design proposal for **Slipstream** (`cloudwind`). No production code is changed by this document; each topic lays out options, trade-offs, a recommendation, and exact proposed interactions so the owner can decide what to build next.

## Baseline & Constraints

Every design below is constrained by Slipstream's standing rules ([DIRECTION.md](../DIRECTION.md), [CROSS_OS.md](../CROSS_OS.md), [HOVER_TRIGGER.md](../HOVER_TRIGGER.md)):

- **Memory first, then speed, then binary size.** On Windows, the closed shelf + always-running agent sits at ~1 MB working set (`finish_hide` releases the DIB surface, calls `ShelfController::suspend()`, releases SQLite's page cache, and calls `trim_memory()`). Every feature proposed here adds **0 always-running threads** and **~0 B idle RAM** until triggered.
- **Cross-OS honesty.** Covers **Windows**, **macOS**, **Linux X11**, and **Linux Wayland**. Where an OS blocks an interaction (e.g., Wayland synthetic key injection or dynamic portal bindings), we state it plainly and design the real fallback.
- **Reuse existing plumbing:**
  - **Global hotkeys:** `RegisterHotKey` on Windows (`crates/cloudwind-platform/src/windows/hotkey.rs`), Carbon `RegisterEventHotKey` on macOS (`crates/cloudwind-platform/src/macos/hotkey.rs`, no Accessibility/Input Monitoring required), `XGrabKey` on Linux X11 (`crates/cloudwind-platform/src/linux/x11.rs`), and `org.freedesktop.portal.GlobalShortcuts` on Wayland (`crates/cloudwind-agent/src/shelf_ui/linux_portal.rs`).
  - **Inside-shelf keyboard:** `app.slint` already handles `Esc`, `Ctrl/Cmd+F` (search), `Ctrl/Cmd+1..9` (pick visible card with `Ctrl 1..9` footer hints), arrows/`Home`/`End`, `Space` (preview), `Enter` (pick), `Del`/`Backspace`, `Ctrl/Cmd+Z` (undo), and type-to-search. **There is currently no keyboard shortcut to switch collections.**
  - **Status Notch:** `status_notch.slint` + `StatusNotchScheduler` (`notch_queue.rs`) is already a zero-idle-cost, non-activating confirmation window on Windows (created on demand, destroyed completely after retracting).
  - **Shortcut recorder:** `crates/cloudwind-desktop/src/settings.rs` already implements `handle_shortcut_event` + `recorded_spec` + live OS trial-registration via `ShelfHotkey::update_settings`.
- **Dark theme only.** No unrequested extras outside Topics 1–4.

---

## Topic 1: Capture Shortcuts ("Micros")

**Goal:** Press one global shortcut anywhere — even when automatic `clipboard_capture` is **OFF** — to save whatever is currently selected or copied (text, link, image, or files) into **All** or straight into a specific **collection** (e.g. *Inspiration*), removing the *"copy → open shelf → drag into collection"* steps.

### 1.1 Capturing "the current selection" per OS

| Option | Content types | Idle RAM / threads | Windows | macOS | Linux X11 | Linux Wayland | Complexity |
| --- | --- | --- | --- | --- | --- | --- | --- |
| **A. Synthetic Copy (`Ctrl+C`/`⌘C`) → one-shot clipboard read → fallback to current clipboard** | **All types** (text, links, images, files in Explorer/Finder) | **0 B / 0 threads** | Full (skips terminals; UIPI-elevated apps fall back to clipboard) | Full with Accessibility; **clipboard-only fallback** without it | Full via `XTest` (terminals use `PRIMARY` first) | **Blocked** (no global key injection) → `primary_selection` + `CLIPBOARD` read | Low–Medium |
| **B. OS Accessibility / UI Automation (`IUIAutomationTextPattern` / `AXSelectedText`)** | **Text only** (no images, no files; misses many Electron/canvas/PDF apps) | Windows: **+2–5 MiB permanent** once `UIAutomationCore.dll` loads (unless helper exe) | Text only + heavy DLL | Text only; still needs Accessibility; forces Chrome/Electron AX tree on | Poor (AT-SPI inconsistent) | Poor (AT-SPI inconsistent) | High |
| **C. X11 `PRIMARY` / Wayland `primary_selection`** | **Text only** (highlighted text) | **0 B / 0 threads** | N/A | N/A | Instant, zero key injection, terminal-safe | Works when compositor exposes `ext-data-control` / `wlr-data-control` | Low |

#### Exact execution pipeline & edge cases (Option A + Linux `PRIMARY`)

1. **Bypassing `clipboard_capture == false`:**
   - The hotkey triggers a one-shot read and calls `execute_owned_capture` with an ephemeral `CapturePolicy { enabled: true, paused: false, .. }` and `.in_category(target_category_id)`.
   - Privacy exclusions still apply: password-manager blocklist (`DEFAULT_BLOCKLIST`) and OS concealed/transient markers (`ExcludeClipboardContentFromMonitorProcessing`, `org.nspasteboard.ConcealedType`, `x-kde-passwordManagerHint`) are still respected.
   - If automatic `clipboard_capture` *is* ON, the watcher suppresses the duplicate event for that clipboard sequence number (using a short-lived armed token on the sequence/timestamp) so the item lands **only** in the target collection — never duplicated in All.
2. **Modifier-release race (critical reliability detail):**
   - When the user presses e.g. `Alt+Shift+C`, `Alt` and `Shift` stay physically down for ~40–120 ms. Injecting `Ctrl+C` immediately sends `Ctrl+Alt+Shift+C` to the active app.
   - **Fix:** Poll held modifier keys (`GetAsyncKeyState` / `CGEventSourceFlagsState` / `XQueryKeymap`) every 10 ms for up to **150 ms** until the hotkey's modifiers release, then inject `Ctrl+C`/`⌘C`. If still held at 150 ms, emit synthetic key-up only for those modifiers before injecting copy (and never re-press them, avoiding stuck keys).
3. **Timing & slow apps (browsers, Word, Figma, Electron):**
   - Record `baseline_seq` (`GetClipboardSequenceNumber()` on Windows, `NSPasteboard.changeCount()` on macOS) before injecting copy.
   - Wait up to **250 ms** for the sequence number to advance, waking immediately on change (via a temporary `AddClipboardFormatListener` on Windows, or 10 ms `changeCount` poll on macOS — typical round trip is 15–45 ms).
   - **No-selection / blocked-input fallback:** If `seq == baseline_seq` after 250 ms — because the user already pressed `Ctrl+C`, the foreground window is elevated (Windows UIPI silently drops `SendInput`), macOS Accessibility isn't granted, or the session is Wayland — **capture the current clipboard** if non-empty and not excluded. That directly matches *"whatever is currently selected or copied"*.
4. **Terminal `SIGINT` guard (Windows & Linux X11):**
   - On **macOS**, `⌘C` is always copy, even in Terminal/iTerm2/Ghostty.
   - On **Windows & Linux X11**, sending `Ctrl+C` to a terminal with nothing selected sends **`SIGINT`** and kills the running command.
   - **Fix:** Check the foreground process/class against a small built-in terminal list (`WindowsTerminal`, `conhost`, `alacritty`, `wezterm-gui`, `mintty`, `putty`, `kitty`, `foot`, `gnome-terminal`, `konsole`). On X11, read `PRIMARY` selection instead of injecting `Ctrl+C`; on Windows, skip synthetic `Ctrl+C` and read the current clipboard directly so Slipstream never kills a running process.
5. **Clipboard-restore etiquette (two clean options):**
   - *The trap:* Saving and restoring *arbitrary* clipboard formats can freeze the source app (delayed-rendering OLE objects in Excel/Photoshop/Word) or spike RAM on a 50 MB bitmap. Restoring without exclusion markers also tricks clipboard managers (and Win+V) into recording a duplicate.
   - **Recommended — Bounded safe restore:**
     - Before synthetic copy, snapshot the prior clipboard **only if** it contains standard non-delayed formats (`CF_UNICODETEXT` / `public.utf8-plain-text`, `CF_HDROP` / file URLs, or `PNG` ≤ **4 MiB** total). Skip snapshot if larger or OLE/delayed-rendered.
     - After reading the newly copied selection — and only if the clipboard sequence number hasn't changed *again* — write the snapshot back **marked transient** using the exact contract already documented in [GRAIN.md §2](../integrations/GRAIN.md#2-restoring-the-users-previous-clipboard):
       - Windows: `ExcludeClipboardContentFromMonitorProcessing` + `CanIncludeInClipboardHistory = 0` + `SELF_WRITE_MARKER`.
       - macOS: `org.nspasteboard.TransientType` + `app.slipstream.clipboard`.
       - Linux: `x-kde-passwordManagerHint=secret` + `application/x-grain-transient-v1` + `application/x-slipstream-selection`.
     - If no synthetic copy succeeded (we captured the already-copied clipboard), nothing is overwritten and no restore runs.
   - *Simpler alternative (owner decision):* Leave the captured selection on the clipboard knowingly (behaves like "enhanced Copy + file to collection", zero restore race if the user immediately hits `Ctrl+V`).
6. **macOS Accessibility permission:**
   - `CGEventPostToPid` / `CGEventPost` for synthetic `⌘C` requires Accessibility (`CGPreflightPostEventAccess()`, already checked read-only in `crates/cloudwind-platform/src/macos/paste.rs` without nagging).
   - Without Accessibility, capture shortcuts still register via Carbon (no permission needed) and work cleanly in **clipboard-only mode** (user presses `⌘C`, then capture chord). Settings shows one read-only note beside the existing Accessibility status.
7. **Linux Wayland honest behavior:**
   - Wayland intentionally blocks unprivileged synthetic keystrokes. When a capture shortcut fires on Wayland, Slipstream reads via `ext-data-control` / `wlr-data-control` (already implemented in `crates/cloudwind-platform/src/linux/wayland.rs`): if `primary_selection` (highlighted text) is offered and changed more recently than `CLIPBOARD`, capture `PRIMARY`; otherwise capture `CLIPBOARD`. If the compositor offers neither data-control protocol (e.g. stock GNOME without extension), show `"Background capture unavailable on this Wayland session"`.

### 1.2 Shortcut Choice, Conflicts, Recording & Idle Cost

| Chord family | Windows | macOS | Linux | Verdict |
| --- | --- | --- | --- | --- |
| `Alt+<letter>` / `⌥<letter>` | **Collides** with Win32 menu accelerators (`Alt+F/E/V/A/D/C`) | **Broken:** types characters/diacritics (`⌥C`=`ç`, `⌥A`=`å`, `⌥E`=dead key) | **Collides** with menus & terminal Meta keys | **Reject as default** (warn if user picks it) |
| `Ctrl+Alt+<letter>` | **Collides with AltGr** on EU/non-US keyboards (`€`, `@`, `{`, `}`) | **Clean (`⌃⌥<letter>`):** never types characters; standard for Raycast/Rectangle/Paste | **Collides with AltGr** on non-US layouts | **Default on macOS (`⌃⌥`); warn on Win/Linux** |
| `Ctrl+Shift+<letter>` / `⌘⇧<letter>` | Collides with Chrome DevTools (`Ctrl+Shift+C`), Terminal Copy | Collides with DevTools (`⌘⇧C`), Figma | Collides with Terminal Copy | Avoid for `C`/`S` |
| **`Alt+Shift+<letter>`** | **Clean:** no menu conflict, no AltGr conflict, no DevTools conflict (`RegisterHotKey` consumes chord without triggering bare `Alt+Shift` layout toggle) | **Broken:** `⌥⇧<letter>` types uppercase diacritics (`Ç`, `Å`) | **Clean:** almost no app or terminal collisions | **Default on Windows & Linux** |
| `Ctrl+Shift+Alt+<letter>` | Collision-free (already used for `DEFAULT_PAUSE_HOTKEY = Ctrl+Shift+Alt+P`) | Collision-free | Collision-free | Too cramped (4 keys) for frequent capture |

#### Per-collection recording, conflict detection & zero-overhead multiplexing

- **Zero bound by default.** Only **Capture to All** has a default chord. Per-collection shortcuts are opt-in (0 extra OS registrations at idle until assigned).
- **Storage:** Per-machine map in `config.json` keyed by `CategoryId` (`capture_hotkey: Option<String>`, `open_hotkey: Option<String>`). Not synced to phones or across different OSes (since macOS and Windows modifiers differ).
- **Recording UI:** Reuse `cloudwind-desktop/src/settings.rs`'s existing `handle_shortcut_event` + `recorded_spec` widget in **Settings → Shortcuts** (listing global shortcuts + a row per collection). Add **"Shortcut…"** to the shelf collection pill right-click menu to jump straight to that collection's row in Settings.
- **3-layer conflict detection:**
  1. **Internal check:** Reject duplicates against `ShelfSettings.hotkey`, `DEFAULT_PAUSE_HOTKEY`, Capture-to-All, Screenshot, and other collections (with one-click *"Reassign"*).
  2. **Ergonomic soft warning:** Inline amber warning (still overridable) for bare `Alt+<letter>` (Win/Linux), `Ctrl+Alt+<letter>` (Win/Linux AltGr), `⌥<letter>` / `⌥⇧<letter>` (macOS character input), and core OS chords (`Ctrl+C/V/X/Z`, `⌘Q/W/C/V`).
  3. **Live OS trial registration** (reusing `ShelfHotkey::update_settings`):
     - **Windows:** `RegisterHotKey` returns `ERROR_HOTKEY_ALREADY_REGISTERED` (`1409`) → immediate error.
     - **Linux X11:** `XGrabKey` returns `BadAccess` → immediate error (already wired in `shelf_ui/linux.rs:240`).
     - **macOS:** Carbon `RegisterEventHotKey` succeeds silently on conflicts; warn against known Apple reserved chords (`⌘Space`, `⌘⇧3/4/5`, `⌘Tab`).
     - **Linux Wayland:** Because `org.freedesktop.portal.GlobalShortcuts` owns bindings and re-prompting on dynamic collection edits is disruptive on GNOME/KDE, expose a **small fixed set of portal actions**: `Open Shelf`, `Capture to All`, `Screenshot`, plus 3 optional `Capture to Slot 1–3` actions whose target collection is picked in Slipstream Settings.
- **Idle memory cost of N shortcuts:**
  - **Windows:** Refactor `windows/hotkey.rs` so **one** message-only `HWND_MESSAGE` multiplexes all hotkey IDs (`1..N`) instead of calling `CreateWindowExW` + `SetWindowSubclass` per hotkey → **0 extra HWNDs, 0 extra threads, ~1 KiB heap** for 10 shortcuts.
  - **macOS:** Share one Carbon `InstallEventHandler` dispatching by `HotkeyId.id` → **0 extra threads**.
  - **Linux X11:** Add grabs to the existing `X11Inputs` worker → **0 extra threads**.

### 1.3 Feedback: Reusing the Status Notch

Reuse `StatusNotch` (`status_notch.slint`, `notch_queue.rs`) — **no new UI surface, 0 B idle RAM**:

- Add two `StatusNotice` variants:
  - `Captured { target: String, count: u32 }` → `lead = "Saved to"`, `device = "Inspiration"` (or `"All"`), green animated check (`notice-icon = 0`). Use a snappier `1800 ms` hold time (vs `2600 ms` for phone transfers) and coalesce rapid captures to the same target (`"Saved 3 items to Inspiration"`).
  - `CaptureEmpty` / `CaptureFailed` → `lead = "Nothing to save"`, red/amber `!`.
- **Click action:** Clicking the status notch opens the shelf **already switched to that target collection** with the captured item visible.
- If the shelf is already open, reuse `ShelfToast` (`ToastKind::Success`, `"Saved to Inspiration"`).
- **Cross-OS note:** `StatusNotch` currently exists on Windows (`shelf_ui/windows.rs`). Porting the same tiny on-demand `StatusNotch` window (created on trigger, dropped on retract) to `shelf_ui/macos.rs` and `shelf_ui/linux.rs` gives identical feedback with 0 B idle cost.

### 1.4 Topic 1 Recommendation & Exact Proposed Interaction

**Recommendation:** **Option A (Synthetic Copy + bounded transient restore + clipboard fallback)** on Windows/macOS/X11, **`PRIMARY` + `CLIPBOARD`** on Wayland, with **Status Notch** feedback.

| Action | Windows / Linux | macOS | Behavior |
| --- | --- | --- | --- |
| **Capture to All** (default ON) | `Alt+Shift+C` | `⌃⌥C` | Saves current selection (or clipboard fallback) to **All** even when `clipboard_capture` is OFF. Status notch: `"Saved to All"`. |
| **Capture to `<Collection>`** (opt-in) | User-recorded (suggest `Alt+Shift+<letter>`) | User-recorded (suggest `⌃⌥<letter>`) | Saves straight to `<Collection>` (permanent, exempt from 500-item History cap). Status notch: `"Saved to <Collection>"`. |

---

## Topic 2: Screenshot Capture

**Goal:** Press a global screenshot shortcut to select a screen region and save the PNG straight into **All** (or a specific collection), even when `clipboard_capture` is OFF.

### 2.1 Options & Trade-Offs

| Option | Idle RAM / threads | Peak RAM on capture | Trigger → UI latency | UX quality | Permissions | Per-OS support | Complexity |
| --- | --- | --- | --- | --- | --- | --- | --- |
| **A. Delegate to OS screenshot tool** (`ms-screenclip:`, `screencapture -i`, `xdg-desktop-portal`) | **0 B / 0 threads** | **~5–15 MiB** (cropped PNG only) | ~80–250 ms | Native crosshair, window snap, multi-DPI, HDR tone-mapping, Retina, Wayland security | Win: none · macOS: Screen Recording · Linux: portal prompt (once) | **Win, macOS, X11, Wayland** | **Low** |
| **B. Own region-selection overlay** (DXGI/BitBlt + SCK + fullscreen Slint window) | **0 B / 0 threads** (if on-demand) | **~80–150 MiB** (full-screen bitmaps × monitors + overlay surface) | ~50–120 ms | Must rebuild mixed DPI, negative origins, HDR tone-mapping, window snap, macOS Spaces | Win: none · macOS: Screen Recording · Linux: **blocked on GNOME Wayland** | Win, macOS, X11 only (**no GNOME Wayland**) | **Very High** |

### 2.2 Platform Implementation Details (Option A)

1. **Windows — `ms-screenclip:` + one-shot clipboard arm:**
   - Invoke `ShellExecuteW(NULL, "open", "ms-screenclip:", ...)` (works from Slipstream's unpackaged Inno Setup / zip binary on Windows 10 1809+ and Windows 11).
   - *Why not `ms-screenclip://capture/image` callbacks?* Windows 11's structured callback protocol requires MSIX package identity, which unpackaged Win32 apps do not have.
   - **Capturing only that one result when `clipboard_capture == false`:**
     1. Record `baseline_seq = GetClipboardSequenceNumber()` and arm a one-shot `AddClipboardFormatListener` on the existing message-only HWND (**0 extra threads**) with `{ target_category, deadline: now + 60 s }`.
     2. When `WM_CLIPBOARDUPDATE` arrives with an image (`PNG`, `CF_DIBV5`, or `CF_DIB`), ingest that single image into `target_category`, disarm immediately, and show Status Notch `"Saved screenshot to <Target>"`.
     3. When `clipboard_capture == true`, the main watcher sees the armed one-shot target and routes that single image straight into `target_category` instead of duplicating it into All.
     4. **Cancel detection (`Esc`):** `ShellExecuteW` returns immediately and gives no exit code. If the user cancels, no image lands on the clipboard; disarm on (a) any subsequent Slipstream shortcut, (b) the 60 s safety timeout, or (c) an armed-only check that disarms 1.5 s after `ScreenClippingHost.exe` / `SnippingTool.exe` stops being the foreground window (0 cost when idle).
     5. **Failure handling:** If `ShellExecuteW` fails (stripped Windows LTSC / GPO blocking `Microsoft.ScreenSketch`), show `"Snipping Tool unavailable"` in the status notch.
2. **macOS — `/usr/sbin/screencapture -i -x <temp.png>`:**
   - Spawn `/usr/sbin/screencapture -i -x <state_dir/tmp/shot-<uuid>.png>` (monitored on a short-lived waiter; **0 idle threads**).
   - **File output beats `-c` (clipboard):** Never clobbers the user's clipboard, and **cancel detection is deterministic** — pressing `Esc` exits non-zero and writes no file.
   - On exit 0 + file exists: import PNG into `target_category`, delete temp file, show status notch.
   - **Permissions:** Check `CGPreflightScreenCaptureAccess()` read-only (never nag at idle). On first use if denied, point the user to *System Settings → Privacy & Security → Screen & System Audio Recording*. Note that on macOS 15 Sequoia, proper Developer ID signing on `Slipstream.app` is important so TCC grants persist cleanly to the `screencapture` child process.
3. **Linux (Wayland & X11) — `org.freedesktop.portal.Screenshot`:**
   - Slipstream already links `zbus` (`linux_portal.rs`, `linux_tray.rs`), so calling `org.freedesktop.portal.Screenshot.Screenshot("", { "interactive": true, "handle_token": ... })` adds **0 crates and 0 idle threads**.
   - Listen for `org.freedesktop.portal.Request::Response`:
     - `response == 0`: read `results["uri"]` (`file:///...`), copy/import the PNG into Slipstream's owned storage (**never delete the source file** — GNOME/KDE portals often save into `~/Pictures/Screenshots`), file into `target_category`, show status notch.
     - `response == 1`: user cancelled — clean no-op.
   - Works on GNOME, KDE Plasma, Hyprland, Sway (Wayland), and GTK/KDE X11. On bare X11/wlroots WMs without a portal, optionally fall back to `grim`+`slurp` or `maim -s` if on `PATH`, else show `"Screenshot portal unavailable"`.

### 2.3 Topic 2 Recommendation & Exact Proposed Interaction

**Recommendation:** **Option A — Delegate to the OS screenshot tool** on all three platforms. It keeps idle RAM at **0 B**, avoids ~100+ MiB fullscreen capture spikes, handles HDR/multi-DPI/Retina natively, and works on GNOME Wayland.

| Action | Windows / Linux | macOS | Behavior |
| --- | --- | --- | --- |
| **Screenshot to All** (default ON) | `Alt+Shift+S` | `⌃⌥S` | Launches native region capture; saves the single result into **All** (even with `clipboard_capture` OFF). Status notch: `"Saved screenshot to All"`. |
| **Screenshot to `<Collection>`** (opt-in) | User-recorded in Settings (none bound by default) | User-recorded in Settings (none bound by default) | Same flow, filed directly into `<Collection>`. |

*(Deliberate respect for `clipboard_capture == false`: pressing Windows' own `Win+Shift+S` or macOS's `⌘⇧4` stays outside Slipstream when auto-capture is off; pressing `Alt+Shift+S` / `⌃⌥S` explicitly means "snip into Slipstream".)*

---

## Topic 3: Fast Retrieval (Jump Straight to a Collection)

**Goal:** Fewest keystrokes and least thinking for the full **capture → retrieve → paste** loop, even when the shelf is closed.

### 3.1 Survey of Established Tools

| Tool | Open shortcut | Collection / tab jump | Pick & paste | Lesson for Slipstream |
| --- | --- | --- | --- | --- |
| **Paste** (macOS) | `⌘⇧V` | `⌘[` / `⌘]` or `Tab` between pinboards; optional per-pinboard hotkeys | `Enter` or `⌘1..9` | In-shelf switching + 1–2 direct hotkeys covers nearly everyone |
| **Raycast** | `⌥Space` | Direct hotkey for top 1–3 targets; type 1–2 letters + `Enter` for the rest | `Enter` (auto-paste) | **Hybrid wins:** direct chords for top collections, type-to-jump for the rest |
| **Alfred** (macOS) | `⌥⌘C` | Collection/snippet keywords + optional workflow hotkeys | `Enter` / `⌘1..9` | Keywords scale cleanly to 20+ collections without memorizing chords |
| **Maccy** (macOS) | `⌘⇧C` | No collections; immediate type-to-filter | `⌘1..9` instant paste | Validates Slipstream's existing `Ctrl+1..9` card pick hints |
| **Ditto** (Windows) | `Ctrl+\`` | `Ctrl+G` opens groups; optional per-group global hotkeys | `Enter` / `Ctrl+1..9` auto-paste | Windows users expect pick → paste without an extra `Ctrl+V` |
| **CopyQ** | Custom | `Ctrl+Tab` / arrows between tabs; optional per-tab global hotkeys | `Enter` | Fast tab keys inside the window dramatically cut global hotkey sprawl |
| **Win+V / PowerToys** | One chord per tool | Fixed tabs only | Arrows + `Enter` | Global shortcut space on Windows is tight — never claim 10 chords by default |

### 3.2 Options & Trade-Offs

| Option | Keystrokes (closed → paste) | Idle RAM / threads | Conflict risk | Win / macOS / X11 | Wayland | Complexity |
| --- | --- | --- | --- | --- | --- | --- |
| **A. Global per-collection open shortcuts** (opt-in, e.g. `Alt+Shift+G` → Grain) | **2 chords:** `Alt+Shift+G` → `Ctrl+2` | **0 B / 0 threads** (multiplexed handler) | Low when opt-in (0 bound by default); **High** if bound by default (`Alt+1..9` breaks browsers/VS Code) | Full | Awkward for dynamic collections; works for 3 fixed portal slots | Low |
| **B. Leader-key / chord mode** (1 global chord → tiny focused **Leader Notch** → 1 letter, e.g. `Alt+Shift+Space` → `G`) | **3 steps:** `Leader` → `G` → `Ctrl+2` | **0 B / 0 threads** (transient notch; **no** `WH_KEYBOARD_LL` hook) | **Lowest** (only 1 global hotkey) | Full | **Works cleanly** (uses portal's single activation token) | Medium |
| **C. Inside-shelf fast collection switching** (`Alt+1..9` / `⌃1..9`, `Tab`/`Shift+Tab`, + **search-to-jump**) | **3 steps:** `Ctrl+Shift+V` → `Alt+2` (or `gr`+`Tab`) → `Ctrl+2` | **0 B / 0 threads** (pure Slint UI while open) | **Zero** (scoped to focused shelf) | Full | **Full** | **Very Low** |

#### Why a closed-shelf global keyboard hook is rejected for Leader Mode
Waiting silently for a 2nd key without showing a window would require `WH_KEYBOARD_LL` on Windows (which [HOVER_TRIGGER.md](../HOVER_TRIGGER.md) already rejected due to win32k stall risk and game anti-cheat friction), `CGEventTap` + Input Monitoring on macOS, and is **impossible** on Wayland. If Leader Mode is added, it should use a tiny transient focused **Leader Notch** (`[G] Grain  [I] Insp  [P] Prompts  [C] Capture  [S] Shot`) that lives only during the 2-second chord window — **0 B idle RAM, 0 hooks, Wayland-safe, and discoverable without memorization**.

### 3.3 Closing the Loop: Windows Auto-Paste Parity

Today, **macOS** (`crates/cloudwind-agent/src/shelf_ui/macos.rs:703-724`, `macos/paste.rs`) restores the previous app and sends `⌘V` when picking a card (checking both foreground PID and `changeCount` first). **Windows** (`crates/cloudwind-agent/src/shelf_ui/windows.rs:767`) only copies and hides (`on_item_picked` → `Host::hide`), forcing a manual `Ctrl+V`.

Adding **optional auto-paste on Windows** for keyboard picks (`Enter` / `Ctrl+1..9`):
- Before focusing the shelf on hotkey reveal, remember `prev_hwnd = GetForegroundWindow()`.
- On pick: write clipboard → hide shelf → restore `prev_hwnd` → wait ~60 ms → verify `GetForegroundWindow() == prev_hwnd && GetClipboardSequenceNumber() == seq` → send `Ctrl+V` via `SendInput` (skipping elevated UIPI windows and terminals where paste is `Ctrl+Shift+V`, falling back harmlessly to clipboard-ready).
- Cost: **0 B idle RAM, 0 threads**, and turns retrieval into a true 2-keystroke **open → pick → pasted** loop.

### 3.4 Topic 3 Recommendation & Complete Interaction Model

**Recommendation:** Ship **Option C (Inside-shelf fast switching) + Option A (opt-in per-collection direct global shortcuts) + Windows auto-paste** as the core experience. Keep **Option B (Leader Notch)** as an optional Phase 4 addition for users with many collections or on Wayland.

#### Complete Shortcut Map (All OSes)

| Context | Action | Windows / Linux | macOS | Notes |
| --- | --- | --- | --- | --- |
| **Global (anywhere)** | Open Shelf (focused) | `Ctrl+Shift+V` *(existing)* | `Ctrl+Shift+V` *(existing; or `⌘⇧V`)* | Opens on last/All tab with keyboard focus |
| **Global (anywhere)** | Capture selection to **All** | `Alt+Shift+C` | `⌃⌥C` | Works even when `clipboard_capture` is OFF |
| **Global (anywhere)** | Screenshot region to **All** | `Alt+Shift+S` | `⌃⌥S` | Uses OS screenshot tool; works when capture is OFF |
| **Global (opt-in)** | Open `<Collection>` directly | User-assigned (e.g. `Alt+Shift+G`) | User-assigned (e.g. `⌃⌥G`) | Opens shelf straight onto that collection (`ShowReason::HotkeyCollection`) |
| **Global (opt-in)** | Capture to `<Collection>` | User-assigned (e.g. `Alt+Shift+I`) | User-assigned (e.g. `⌃⌥I`) | Saves directly to collection + Status Notch |
| **Inside open shelf** | Pick & paste visible card 1..9 | `Ctrl+1..9` *(existing)* | `⌘1..9` *(split from `⌃` in `app.slint:1143`)* | Shows `1..9` footer badges while focused |
| **Inside open shelf** | Jump to collection pill 1..9 / All | `Alt+1..9` (`Alt+0` = All) | `⌃1..9` (`⌃0` = All) | Holding `Alt`/`⌃` shows subtle `1..9` badges on pills |
| **Inside open shelf** | Cycle collections | `Tab` / `Shift+Tab` *(or `Ctrl+Tab` in search)* | `Tab` / `Shift+Tab` *(or `⌃Tab` in search)* | Moves across Favorites → Quick Send → All → Collections |
| **Inside open shelf** | **Search-to-jump** to a collection | Type prefix (e.g. `gr`) → **`Tab`** | Type prefix (e.g. `gr`) → **`Tab`** | Inline `Grain ⇥` chip appears in search bar; `Tab` enters collection & clears query; `Enter` still picks focused card |

#### End-to-End Keystroke Comparison

- **Collect an item into Inspiration:** Select → `Alt+Shift+I` (`⌃⌥I`) → Status Notch `"Saved to Inspiration"` (**1 chord**).
- **Retrieve from a favourite collection (direct shortcut bound):** `Alt+Shift+G` (`⌃⌥G`) → `Ctrl+2` (`⌘2`) → pasted (**2 chords**).
- **Retrieve from any collection (no per-collection shortcut bound):** `Ctrl+Shift+V` → `Alt+2` (or `gr` + `Tab`) → `Ctrl+2` → pasted (**3 steps, zero setup, scales to 30 collections**).

---

## Topic 4: Waking the Phone for Transfers (Summary & iOS Notes)

### Approved Android Decision (In Progress Separately)

- **Why a LAN-only "ping" can't wake a closed phone:** Dead/swiped apps have no open socket, Deep Doze suspends ordinary background networking, and UDP multicast / mDNS cannot start a stopped process. Detailed analysis lives in [BACKGROUND_DELIVERY.md](BACKGROUND_DELIVERY.md) and [ANDROID_WAKE.md](ANDROID_WAKE.md).
- **Approved direction:** **Android FCM wake** via a **free-tier cloud relay** (Cloudflare Workers + KV, $0, no credit card, never pauses) sending an **empty wake signal only** — zero file content, text, filenames, or LAN credentials ever leave the LAN; no user accounts or logins; automatic zero-config setup at pairing.
- When the phone already has a live LAN listener (app open or opt-in **Instant receive**), the PC skips the relay completely. When the phone is idle/closed, the high-priority FCM data message wakes the app to run a short transfer-only foreground service (`"Receiving from <PC>…"`), drains over pinned-TLS LAN, and stops back to 0 idle services. Phones without Google Play Services fall back to **Instant receive** and the 15-minute `OutboxWorker`.
- *A separate session is building the Android FCM wake implementation; detailed Android/relay engineering is intentionally omitted here.*

### iOS & APNs Notes

| Constraint / Mechanism | Honest reality on iOS |
| --- | --- |
| **Paid Apple Developer Program ($99/yr)** | **Mandatory for any push notification.** Free Xcode personal-team sideload signing cannot enable the `aps-environment` entitlement. Until enrolled, iOS remains foreground sync + Share Extension upload. |
| **`beginBackgroundTask` (~30 s) & `BGTaskScheduler`** | `beginBackgroundTask` only extends an *already-open* app leaving the foreground for ~30 s; it **cannot wake** a suspended/killed app, and repeated pings cannot keep an app alive. `BGAppRefreshTask` runs opportunistically (minutes to hours), never on demand. |
| **LAN-only listeners (UDP / mDNS)** | iOS suspends sockets seconds after backgrounding. (`NEAppPushProvider` Local Push Connectivity requires enterprise MDM / restricted entitlements, not consumer Wi-Fi.) |
| **APNs silent push (`content-available: 1`)** | Throttled by iOS (~2–3/hour, deferred in Low Power Mode) and **dropped completely if the user force-quit the app**. Unreliable as a wake trigger. |
| **Recommended iOS path (once paid): Visible Alert Push (tap-to-receive)** | The **same Cloudflare Worker relay** sends an APNs alert (`apns-push-type: alert`, `apns-priority: 10`) with a hardcoded generic template (`"Your PC sent N items — tap to receive"`, no content/filenames). Works even after force-quit. Tapping opens Slipstream, where `ShelfModel.setActive(true)` immediately drains the LAN outbox. |
| **`UNNotificationServiceExtension` (~30 s window)** | **Not worth it for v1.** Hard ~30 s wall clock and strict **~24 MB RAM limit** (jetsamed on larger files); cannot prompt for Local Network permission; mDNS discovery is fragile while locked; cannot save to Photos; and an off-LAN timeout delays the notification banner. Only revisit later as an optional experiment strictly for small inline text/links with a hard 3-second LAN timeout. |

---

## Phased Implementation Plan & Rough Effort

| Phase | Scope | Idle RAM / thread delta | Rough effort |
| --- | --- | --- | --- |
| **Phase 1 — Fast Retrieval & Multiplexed Hotkeys** | Inside-shelf `Tab`/`Shift+Tab`, `Alt+1..9` (`⌃1..9` on macOS, splitting `⌘1..9` card pick), search-to-jump `Collection ⇥` chip; single-HWND / single-Carbon / shared-X11 hotkey multiplexer; opt-in per-collection **Open** shortcuts in Settings (+ 3 fixed Wayland portal slots); Windows optional auto-paste on keyboard pick. | **0 B / 0 threads** | **4–5 days** |
| **Phase 2 — Capture Shortcuts ("Micros") & Status Notch Feedback** | Capture-to-All (`Alt+Shift+C` / `⌃⌥C`) + opt-in per-collection capture shortcuts; modifier-release wait + synthetic copy + terminal `SIGINT` guard + bounded transient restore + clipboard/`PRIMARY` fallback; `StatusNotice::Captured` on Windows + port on-demand `StatusNotch` to macOS/Linux. | **0 B / 0 threads** | **5–7 days** |
| **Phase 3 — OS-Delegated Screenshot Capture** | Screenshot-to-All (`Alt+Shift+S` / `⌃⌥S`) + opt-in per-collection screenshot shortcuts; Windows `ms-screenclip:` one-shot clipboard arm, macOS `screencapture -i -x <tmp>`, Linux `org.freedesktop.portal.Screenshot` via existing `zbus`. | **0 B / 0 threads** | **3–4 days** |
| **Phase 4 — Optional Additions (Deferred)** | (a) Single-hotkey **Leader Notch** (`Alt+Shift+Space` → letter) for heavy multi-collection / Wayland users (**2–3 days**); (b) iOS APNs visible alert push on the shared relay once enrolled in the paid Apple Developer Program (**2–3 days**). | **0 B / 0 threads** | **2–6 days** (optional) |

*(Android FCM wake is tracked in its separate implementation session.)*

---

## Decisions Needed from the Owner

1. **Default chords:** Confirm **`Alt+Shift+C`** (capture to All) and **`Alt+Shift+S`** (screenshot to All) on Windows/Linux, paired with **`⌃⌥C`** and **`⌃⌥S`** on macOS.
2. **Clipboard restore after Capture:** Restore the prior clipboard when safe (standard formats ≤ 4 MiB, marked transient like Grain) — **or** leave the captured selection on the clipboard knowingly (simpler, zero race if you paste right after)?
3. **Windows auto-paste on pick:** Should picking a card with `Enter` or `Ctrl+1..9` on Windows **auto-paste (`Ctrl+V`)** into the previous app (matching macOS), or stay copy-and-hide?
4. **Leader Notch:** Is **inside-shelf switching (`Alt+1..9` / `Tab` / search-to-jump) + opt-in per-collection direct shortcuts** sufficient, or do you also want the single-hotkey **Leader Notch** (`Alt+Shift+Space` → letter) in Phase 4?
5. **macOS/Linux Status Notch parity:** Port the on-demand `StatusNotch` window to macOS and Linux as part of Phase 2 so Capture and Screenshot feedback feels identical across all three desktop OSes?
6. **iOS push timeline:** Confirm iOS APNs stays parked (foreground sync + Share Extension only) until enrolled in the paid Apple Developer Program ($99/yr).

---

## As built (Phases 1–3, 2026-12-07)

The owner picked: the default chords above, restore when safe, Windows auto-paste on keyboard pick, no Leader Notch, and the on-demand notch on macOS and Linux. Everything below runs only while a shortcut is being handled or the shelf is open. It adds no always-running threads.

### Shortcuts and multiplexing

- **One listener per OS.**
  - **Windows:** every `RegisterHotKey` chord shares one message-only window on the UI thread (`cloudwind-platform/src/windows/hotkey.rs`).
  - **macOS:** one Carbon event handler is installed lazily and removed when the last chord goes (`macos/hotkey.rs`).
  - **X11:** the existing input worker grabs every chord (`linux/x11.rs`).
  - **Wayland:** the GlobalShortcuts portal has fixed IDs: `open-shelf`, `pause-capture`, `capture`, `screenshot` and `capture-1..3`.
- **Agent.** `crates/cloudwind-agent/src/shortcuts.rs` turns the settings into one ordered list:
  - Order: open, pause, capture, screenshot, then each collection's open/capture/screenshot.
  - A chord used twice is refused with a "used by both" message.
  - Registration is diffed, so changing one chord re-registers only that chord.
  - A settings change is trial-registered before it is saved, so a chord another app owns is refused instead of silently dropped.
  - macOS also refuses ⌘Space, ⌘Tab and ⌘⇧3/4/5.
- **Defaults** (both work with clipboard capture off):
  - Capture to All: `Alt+Shift+C` (`⌃⌥C` on macOS).
  - Screenshot to All: `Alt+Shift+S` (`⌃⌥S` on macOS).
  - No per-collection shortcut is bound by default.
- **Settings → Shortcuts** in the desktop app:
  - Open Shelf moved here from Settings → Shelf.
  - Capture and Screenshot rows, plus one row per collection with Open / Capture / Screenshot.
  - Recording uses the existing recorder, and × turns a shortcut off.
  - The collection pill's right-click **Shortcut…** opens this page with that collection's row first and highlighted. The agent hands the request to the next `GET /api/settings`.
  - Wayland shows three capture-slot pickers instead, and the keys are set in the desktop's shortcut settings.
  - Deleting a collection drops its shortcuts and slots.

### In the shelf

- **Collection jumps.**
  - `Alt+0` opens All, and `Alt+1..9` opens the Nth collection. On macOS the modifier is `⌃`, because `⌘1..9` picks cards there; the card badges read `⌘N` on macOS.
  - Holding the modifier shows the digits on the pills.
  - On Windows the shelf swallows `WM_SYSCHAR`, so these keys don't beep.
- **Tab cycling.** `Tab` / `Shift+Tab` cycle Favorites → Quick Send → All → collections. `Ctrl+Tab` always cycles, even from search.
- **Search-to-jump.** When the query starts a collection name (ignoring case), a `Name [Tab]` chip appears and `Tab` enters that collection. The chip shows a "Tab" keycap rather than `⇥`, because the bundled font may not have that glyph.
- **Auto-paste (Windows).** `Enter` / `Ctrl+1..9` on Windows also pastes into the app that was in front when the shelf opened. Before sending `Ctrl+V` it checks three things:
  - That app is in front again.
  - The clipboard sequence number is still ours.
  - The modifiers are released.

  Terminals and elevated (UIPI) windows get copy-only. Mouse picks only copy.

### Capture the selection (`capture_flow.rs`)

The flow runs on a short-lived thread:

1. Read the foreground app.
2. Wait up to 150 ms for the hotkey's modifiers to be released (stuck ones are released).
3. Save the clipboard, but only when safe: text, files, or PNG ≤ 4 MiB, with no delayed rendering and no concealed or transient content.
4. Send the copy chord and wait up to 300 ms for a clipboard change.
5. File the result into All or the collection, then restore the old clipboard with the GRAIN.md §2 transient markers. The restore only happens if nothing else wrote to the clipboard in between.

Other rules:
- **No copy, no restore.** If the copy changes nothing, the clipboard is never touched and the current clipboard is filed instead. On X11 and Wayland the PRIMARY selection is tried first.
- **No copy into terminals.** The copy chord is never sent into terminals (Windows and X11, by process or class name).
- **Read-only paths.** Wayland can't inject keys, and macOS can't without Accessibility permission. These read PRIMARY or the clipboard only.
- **No duplicates.** A `CaptureGate` (busy flag plus a 3 s content fingerprint) keeps the watcher from also adding the copy to All when capture is on.
- **Privacy rules still apply.** The blocklist, concealed and transient markers are respected.

### Screenshots

- **Windows:** opens `ms-screenclip:` and arms a one-shot clipboard listener on the hotkey window.
  - A 250 ms timer watches for the snipping tool to be cancelled (it stops being in front with nothing new after 1.5 s).
  - Limit: 60 s.
- **macOS:** runs `screencapture -i -x <temp>`. Screen Recording access is checked read-only (`CGPreflightScreenCaptureAccess`), never prompted.
- **Linux:** calls the Screenshot portal (interactive). The file is copied in and the source is never deleted.

### Feedback

- **Notices.** `StatusNotice::Captured { count, screenshot }` shows "Saved to Inspiration", "Saved screenshot to All" or "Saved 3 items to Inspiration". `CaptureNote` covers Nothing to capture, Private content not saved, and Failed.
- **Coalescing.** Rapid captures to one collection add up in one notch, and clicking the notch opens the shelf on that collection. With the shelf open, the result shows as a toast instead.
- **Notch window.**
  - Windows keeps its layered notch.
  - macOS and X11 create a borderless `StatusNotch` on demand and destroy it after it retracts (`shelf_ui/notch_presenter.rs`).
  - On Wayland there is no positioned overlay, so results go to Recent activity.

### Not possible / limits

- **Wayland:**
  - No key injection: capture reads PRIMARY, then the clipboard.
  - No foreground window and no positioned notch.
  - Shortcut keys are set by the desktop. Per-collection shortcuts are three capture slots.
- **macOS:**
  - Synthetic ⌘C / ⌘V need Accessibility. Without it, capture is clipboard-only and pick doesn't paste.
  - Screenshots need Screen Recording permission.
- **Windows:** no auto-paste into elevated windows or terminals (copy-only).
- **Linux clipboard restore:** text and files only (no images), and X11 only.
