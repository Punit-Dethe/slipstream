# P: post-feature Windows memory audit (after `5d038e3`)

Session P checks the feature wave merged after Session K/L (`b2bb80d`) for runtime-memory
regressions: shelf look (floating, themes, size tiers), DPI/monitor audit, fast capture and the
status notch, push wake, secrets protection and excluded apps, rich formats and transforms, and
Paste Stack with inline editing. Method: [HARNESS.md](HARNESS.md), [K-closed-state.md](K-closed-state.md).

Host: Windows 11 Pro x64, i5-14600KF, release builds (`--features shelf`), scratch `%TEMP%`
profiles, private desktop, random 49xxx loopback ports. Raw results: `results/P-before`,
`results/P-after`.

## Harness note: `--loopback-cli` is now required when Slipstream is running

Since `d683d70` ("Acquire the desktop launcher lock before loading config") `cloudwind-app.exe`
takes the `Local\CloudwindAgentSingleInstance` mutex even with `--config`. When the real Slipstream
is running, the agent under test exits at once and the harness reports `agent did not start its
perf probe`. Both runs here therefore use the documented loopback mode, which measures the same
daemon (`cloudwind.exe run --port … --ui-port …` skips the mutex for explicit profiles):

```powershell
shelf_perf.exe --exe target\release\cloudwind.exe --init-exe target\release\cloudwind.exe --loopback-cli `
  --items 60,500 --runs 3 --hover-open --activate --capture-burst --out <dir>
```

## Summary

1. **The feature wave did not regress the measured closed or open states.** At `5d038e3` the
   numbers match K's merged results within noise: `idle_closed_5s` 3.02 MiB commit / 0.38 MiB
   private WS (K: 3.05 / 0.36), `open_cold` 8.38 / 6.02 (K: 8.40 / 6.02), `notch_gone` 6.98 / 0.70
   (K: 6.93 / 0.75), capture burst settles to 0.73 MiB private WS (K: 0.73). First hover-open stays
   at 7–11 ms (single-digit after the fixes). The new Slint parts cost nothing while closed: the clip editor is
   `if root.editor-open`, its strings are cleared on save, cancel and `suspend()`, the stack pill is
   conditional, `CardData.custom-title` is an empty `SharedString` (no allocation) unless set, and
   `CARD_COLS` / `COLS` never touch `item_formats` or `item_secrets`.
2. **One startup regression found and fixed:** Track 1 (secrets) made `credui.dll` and
   `crypt32.dll` static imports of every agent binary, so both loaded at process start for every
   user, even with no secret ever captured.
3. **Three idle-release / idle-work gaps were fixed** on paths the harness does not drive:
   paused capture still read and decoded every copy; *paste last capture* (`Alt+Shift+V`) had no
   background-work guard when it pasted successfully; push wake built a TLS client with no idle
   release afterwards.

## Before → after (median [min–max], 3 fresh processes per library)

| Library | State | Private bytes (MiB) | Private WS (MiB) | Threads |
| --- | --- | ---: | ---: | ---: |
| 60 | `startup` | 3.18 → **3.11** | 0.28 → 0.27 | 15 → 15 |
| 60 | `idle_closed_5s` | 3.02 [3.01–3.04] → **2.95** [2.94–3.00] | 0.38 → 0.35 | 15 → 15 |
| 60 | `open_cold` | 8.38 → 8.36 | 6.02 → 6.05 | 25 [25–26] → 26 |
| 60 | `closed_idle_5s` | 6.93 → 6.91 | 1.65 → 1.65 | 23 [23–24] → 24 |
| 60 | `capture_burst_settled` | 6.98 → 6.98 | 0.73 → 0.73 | 23 [23–24] → 24 |
| 60 | `notch_gone` | 6.98 → 6.98 | 0.70 → 0.69 | 23 [23–24] → 24 |
| 500 | `idle_closed_5s` | 3.02 [3.02–3.03] → **2.98** [2.95–2.98] | 0.38 → 0.38 | 15 → 15 |
| 500 | `open_cold` | 8.55 → 8.59 | 6.18 → 6.27 | 25 [25–26] → 26 [25–26] |
| 500 | `capture_burst_settled` | 7.04 → 7.06 | 0.75 → 0.74 | 23 [23–24] → 24 [23–24] |
| 500 | `notch_gone` | 7.04 → 7.06 | 0.71 → 0.72 | 23 [23–24] → 24 [23–24] |

| Timing (ms) | 60 before → after | 500 before → after |
| --- | ---: | ---: |
| `cold_open_first_frame` (first hover-open) | 11.08 [7.21–12.98] → 7.18 [6.32–7.19] | 10.65 [8.01–15.49] → 7.34 [6.95–7.64] |
| `warm_open_first_frame_p50` | 4.97 → 3.75 | 2.79 → 4.00 |
| `notch_first_frame` | 2.04 → 1.79 | 1.80 → 1.85 |

The latency changes are machine noise (none of the fixes touch the open path); the point is no
regression. Memdump (`--memdump`, 60 items, never opened): modules 40 → 39, image RW commit
576 → 536 KiB, mapped image 63.3 → 61.7 MiB; `crypt32.dll` and `credui.dll` absent until a secret
is sealed or revealed. Changes of +1 thread are Windows thread-pool workers (`ntdll` start
address, timing-dependent; the before runs already range 25–26 / 23–24) with unchanged commit.

## Fixes

### 1. Delay-load `credui.dll` and `crypt32.dll` (`crates/cloudwind-agent/build.rs`)

Root cause: `windows/secrets.rs` calls `CryptProtectData` / `CryptUnprotectData` and
`CredUIPromptForWindowsCredentialsW` directly, so the linker made both DLLs static imports. They
loaded for every user at startup and stayed resident (`crypt32` 1.5 MiB image, 32 KiB private RW;
`credui` 128 KiB image, 8 KiB RW), although they are only needed when a secret is sealed (capture
of a detected secret) or revealed with the CredUI fallback.

Fix: the agent build script passes `/DELAYLOAD:credui.dll /DELAYLOAD:crypt32.dll` plus
`delayimp.lib` (MSVC targets only). `dumpbin /dependents` now lists both under "delay load
dependencies". Gain: −40 KiB private commit and −1.6 MiB mapped image at idle, one module fewer;
the first seal/reveal pays one `LoadLibrary` (sub-millisecond, already on a worker thread).

### 2. No clipboard watcher while capture is paused (`shelf_services.rs`, Windows)

Root cause: on Windows the watcher followed only `enabled && clipboard_capture`. Pausing
(`Ctrl+Shift+Alt+P` / tray) left the `cloudwind-clipboard` and `cloudwind-capture` threads and the
listener window running, and every copy was still opened and read (text plus up to 2 MiB each of
`CF_HTML`/`CF_RTF`, or a whole PNG/DIB decoded to RGBA, e.g. ~33 MiB for a 4K screenshot) before the
callback saw `policy.paused` and dropped it. Linux already tore its watcher down on pause.

Fix: the services loop runs the native watcher only while `capture_on && !paused`, and
`toggle_pause` wakes the loop on every OS. Paused: 2 fewer threads, no listener, zero clipboard
reads. Shortcut captures (`Alt+Shift+C/S/V`) read the clipboard directly and are unaffected.

### 3. Idle release after *paste last capture* (`capture_flow.rs`)

Root cause: `paste_last_capture` copies the item (SQLite read of its payload, possibly an image
blob into the page cache), saves and restores the user's clipboard (`SavedClipboard`, every
format), and on success shows no notch — so no `BackgroundWorkGuard` covered it and no
`release_memory()` + `trim_memory()` ran until the next unrelated burst or shelf hide.

Fix: hold `runtime.begin_background_work()` for the whole shortcut; the coordinated release runs
2.5 s after it settles (cancelled if the shelf opens).

### 4. Idle release after a push-wake request (`lan.rs`)

Root cause: each wake builds a `ureq` agent and TLS session on a short-lived `push-wake` thread;
the thread and client are dropped afterwards, but nothing triggered the closed-state release, so
the freed TLS/heap pages stayed in the working set.

Fix: `with_push_wake_sender` wraps the sender so each wake request holds a background-work guard
(through a `Weak<Runtime>`, since the runtime owns the LAN receiver). No thread or client exists
between episodes (unchanged).

## Audited and found clean

- **Paste Stack (`paste_stack_host.rs`, `windows/paste_watch.rs`):** no hook, thread or timer
  while disarmed; the guard is dropped on the UI thread (no self-join from the hook thread) on
  empty, `Esc`, app switch and shelf open; every step and the final disarm show a notch, whose guard
  triggers the idle release.
- **Status notch:** window and Slint tree dropped on close; `NotchWindow` carries its own guard.
- **Secrets:** `OsSecretSealer` is zero-sized; no DPAPI/WinRT/CredUI call until seal or reveal.
  Windows Hello runs on a worker thread with a balanced `CoInitializeEx`. `next_expiry_at()`
  includes concealed secrets, so auto-expiry schedules one sweep at the expiry instead of
  reintroducing the 60 s sawtooth.
- **Rich formats:** `read_raw` allocates the exact `GlobalSize`, never a 2 MiB buffer; HTML/RTF are
  read only for non-blank text, and not at all for privacy-excluded copies. They live in
  `item_formats`, which list/card queries never read.
- **Push wake:** zero threads and zero HTTP state until items are queued for a phone with a push
  registration.
- **Cross-OS spot check:** `macos/paste_watch.rs` removes its run-loop source, invalidates the
  tap and joins on drop; `linux/secrets.rs` runs `secret-tool` only on seal/unseal, not at startup.
  No changes needed.

## Not changed (follow-ups)

- **Excluded apps still read rich formats:** the user blocklist is applied in shelf-core after
  the platform has read the payload. Skipping the read needs the blocklist (or a predicate) in the
  platform watcher. Low value: password managers rarely put HTML/RTF on the clipboard.
- **Screenshot shortcut uses `ShellExecuteW("ms-screenclip:")`** on the UI thread, which loads part
  of the Shell stack for the rest of the process. Launching through `explorer.exe ms-screenclip:`
  with `CreateProcessW` would keep those DLLs out of the process, but it needs an interactive check
  of the snip overlay, which this session couldn't run without disturbing the desktop.
