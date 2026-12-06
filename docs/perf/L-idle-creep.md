# L: closed-shelf idle RAM creep (attribution and fixes)

Follow-up to [K-closed-state.md](K-closed-state.md). Method and harness: [HARNESS.md](HARNESS.md).

Host: Windows 11 x64, Rust MSVC release builds (`cargo build --release -p cloudwind-agent --features shelf`).
All runs use scratch profiles under `%TEMP%`, random `49xxx` loopback ports, and a private Windows
desktop so the user's real config, clipboard, mouse, and focus are untouched.

---

## Symptom

Right after the shelf hides, Task Manager's Memory column (Private Working Set) for `cloudwind-app.exe`
sits around `0.9 MiB`. With the shelf closed and the PC in normal use, Private WS slowly climbs to
`~1.9–2.3 MiB` and stays there. A Quick Send transfer from the phone spikes it and drops it back to the
same `~1.9 MiB`, not `~0.9 MiB`.

---

## Diagnosis: real commit growth vs. working-set fault-back

Running the new `shelf_perf --idle-creep --hover-open --activate --idle-context` scenario against the
real release `cloudwind-app.exe` (60 items, clean non-memdump runs for numbers plus a separate `--memdump`
run for module/heap attribution) isolated every closed-state activity path and separated **commit growth**
from **working-set page faults**:

### (a) Real Private Bytes (commit) growth — no Rust heap leak, but permanent Shell/COM load

1. **Clipboard source-app icon extraction (`thumbs.rs::source_artwork`):**
   On the first clipboard copy from any ordinary Win32 `.exe` while closed, `source_artwork` called
   `CoInitializeEx` + `SHCreateItemFromParsingName` + `IShellItemImageFactory::GetImage(24, SIIGBF_ICONONLY)`.
   That single call permanently loaded 14+ Windows Shell/COM/imaging DLLs (`windows.storage.dll`,
   `urlmon.dll`, `iertutil.dll`, `WindowsCodecs.dll`, `thumbcache.dll`, `PROPSYS.dll`, etc.), adding
   **`+2.39 MiB` permanent Private Bytes**, **`+2.45 MiB` Private WS**, **`+15.68 MiB` Total WS**,
   `+2` OS threads, `+165` handles, and `+36` GDI objects for the life of the process. It also made
   every future `DLL_THREAD_DETACH` touch those extra DLLs.
2. **Per-connection `lan_http` `BufReader` (`lan_http.rs`):**
   Every active LAN connection (including idle phone long-poll connections) allocated a `64 KiB`
   `BufReader` even though request headers are capped at `16 KiB` and large upload bodies read directly
   into the `256 KiB` transfer buffer.

### (b) Working-set pages faulted back in without a leak (the `0.9 → 1.9–2.3 MiB` climb)

1. **Late Windows threadpool exits (`TppWorkerThread` `DLL_THREAD_DETACH`) after 45 s and after Quick Send / status notch:**
   - Session K's one-shot `POST_HIDE_SETTLE_QUIET` fired at **`45 s`**, which is *earlier* than
     Windows's ~30–60 s threadpool idle timeout: in the baseline run, 3 OS threadpool workers exited
     between `50 s` and `63 s` after hide (`25 → 22` threads), faulting Private WS from `0.87 → 1.51 MiB`.
   - Worse, `StatusNotchWindow` (a Quick Send arrival while closed), clipboard bursts, and LAN transfers
     only armed the short `2.5 s` `IDLE_RELEASE_QUIET` trim and never a post-threadpool settle. Right
     after the status notch's `2.5 s` trim, Private WS was `0.85 MiB` (25 threads); over the next 48 s,
     5 threadpool workers exited (`25 → 20` threads, Private Bytes *dropped* `9.57 → 9.43 MiB`), faulting
     Private WS straight up to **`2.05 MiB`** (`+1.20 MiB`) where it stayed indefinitely — matching the
     owner's Quick Send observation to the tenth of a megabyte.
   - Any short `note_background_activity()` or `begin_background_work()` within the post-hide settle
     window also overwrote the single `deadline` field with `now + 2.5 s`, cancelling the delayed settle.
2. **Unguarded LAN phone heartbeats, `lan-conn` thread exits, and `web-ui` requests:**
   - `/lan/v1/hello`, `/lan/v1/plan`, and `lan-conn` connection thread exits (`DLL_THREAD_DETACH`) never
     notified `Runtime`'s idle release, leaving `+0.35 MiB` Private WS and `+2.18 MiB` Total WS resident
     indefinitely after heartbeats or Wi-Fi reconnects.
   - `web::serve` handled local desktop API requests without `BackgroundWorkGuard`.
3. **Closed-shelf `shelf-runtime` 500 ms `PHONE_POLL`:**
   Whenever at least one phone was paired (`!phone_presence.is_empty()`), `shelf-runtime` woke every
   `500 ms` forever (even while the shelf was closed and `device_subscribers` was empty), allocating
   `Vec<PairedDevice>` + `Vec<(String, bool)>` twice per second and keeping its stack/heap hot.
   Incoming LAN requests also woke `shelf-runtime` unconditionally even with zero device subscribers.
4. **Excessive Shell/DWM IPC in `hover_zone` and `hot_zone` during normal mouse use:**
   - `hover_zone.rs` refreshed `monitor_metrics` (`4× SHAppBarMessage`) every `2 s` (`MONITOR_CACHE_TTL`).
   - `hot_zone.rs` called `strip_on` (`4× SHAppBarMessage` + `SHQueryUserNotificationState` +
     `DwmGetWindowAttribute`) on every mouse click in any app (`EVENT_SYSTEM_CAPTURESTART`) and every
     `32 ms` (31×/s) while any mouse button was held.

---

## Fixes

All changes stay platform-agnostic outside `crates/cloudwind-platform/src/windows/`, add **zero** blind
periodic trim timers, and keep zero idle wakeups once settled:

1. **Two-stage event-driven idle release (`crates/cloudwind-agent/src/runtime.rs`):**
   Split `IdleReleaseState` into `quick_deadline` (`2.5 s`) and `settle_deadline` (`65 s`). Background
   work completion and `note_background_activity()` arm both stages without cancelling the delayed settle;
   `set_shelf_open(false)` arms `settle_deadline` (`65 s`, past Windows's ~60 s `TppWorkerThread` exit
   window). Once `settle_deadline` runs, both deadlines are `None` — zero further wakeups until real
   activity happens.
2. **Stop 500 ms `PHONE_POLL` while closed (`shelf_api.rs`, `shelf_runtime.rs`, `shelf_ui.rs`, `lan.rs`):**
   Poll `phone_presence_signature()` and wake `shelf-runtime` from LAN requests only while
   `has_device_subscribers()` is true (the shelf UI is open). `finish_hide()` prunes the suspended
   shelf's disconnected device subscriber immediately.
3. **Guard LAN connection exits / non-long-poll requests and `web-ui`, shrink `lan_http` buffer (`lan_http.rs`, `lan.rs`, `web.rs`):**
   Reduced `lan_http` `BufReader` from `64 KiB` to `8 KiB`; notify `Runtime::note_background_activity()`
   on `lan-conn` close and on non-long-poll LAN requests (leaving persistent `/events` keep-alive waits
   untouched so no periodic trim sawtooth is introduced); wrap `web::serve` requests in
   `BackgroundWorkGuard`.
4. **Lightweight Win32 `.exe` icon extraction (`crates/cloudwind-platform/src/windows/thumbs.rs`):**
   Extract icons for non-packaged `.exe` clipboard sources directly via `user32::PrivateExtractIconsW` +
   `GetIconInfo`/`GetDIBits`, falling back to `IShellItemImageFactory` only for UWP `aumid` packages or
   executables without an embedded icon. Avoids loading COM and the 14+ Shell/imaging DLLs during
   clipboard capture.
5. **Cache monitor and fullscreen queries in `hover_zone.rs` and `hot_zone.rs`:**
   Raised `hover_zone` `MONITOR_CACHE_TTL` from `2 s` to `15 s` (still invalidated immediately on
   monitor change); cached `monitor_metrics` (`15 s` per `HMONITOR`) and `fullscreen_on` (`500 ms` per
   `(foreground HWND, HMONITOR)`) in `hot_zone::Position::refresh`.

---

## Before → After (`shelf_perf --idle-creep`, 60 items, clean non-memdump runs)

Memory in MiB. Both runs use `--hover-open --activate --idle-context` on release `cloudwind-app.exe`.

| Closed-shelf scenario | Private bytes (before → after) | Private WS (before → after) | Total WS (before → after) | Threads | Handles | GDI |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Post-hide settled (`50 s` → `70 s`) | `7.09 → 8.25`* | **`0.87 → 0.82`** | `2.62 → 2.54` | `25 → 22` | `426 → 423` | `45 → 45` |
| Hover-zone poll (15×, `+5 s`) | `7.04 → 8.26` | **`1.06 → 0.88`** (`−0.18`) | `3.15 → 2.71` | `23 → 22` | `425 → 423` | `45 → 45` |
| Hot-zone click/arm (10×, `+5 s`) | `7.01 → 8.26` | **`1.51 → 0.92`** (`−0.59`) | `4.45 → 2.93` | `22 → 22` | `423 → 423` | `45 → 45` |
| Clipboard excluded event (`+5 s`) | `7.00 → 8.26` | `0.77 → 0.80` | `2.48 → 2.52` | `22 → 22` | `423 → 423` | `45 → 45` |
| **Clipboard source-app icon (`.exe`)** | **`+2.39 → +0.08` Δ** (`9.39 → 8.34`) | **`3.21 → 1.05`** (`−2.16`) | **`18.15 → 3.39`** (`−14.76`) | **`24 → 22`** (`+2 → +0`) | **`588 → 423`** (`+165 → +0`) | **`81 → 45`** (`+36 → +0`) |
| **LAN keep-alive burst (`+5 s`)** | **`9.52 → 8.47`** (`−1.05`) | **`3.48 → 0.82`** (`−2.66`) | **`20.50 → 2.54`** (`−17.96`) | `25 → 24` | **`601 → 436`** | `81 → 45` |
| **LAN TLS reconnect (4×, `+5 s`)** | **`9.57 → 8.47`** (`−1.10`) | **`3.59 → 0.81`** (`−2.78`) | **`20.61 → 2.53`** (`−18.08`) | `25 → 24` | **`601 → 436`** | `81 → 45` |
| **Quick Send notch settled (`+48 s` → `+70 s`)** | **`9.43 → 8.20`** (`−1.23`) | **`2.05 → 0.84`** (`−1.21`) | **`5.67 → 2.56`** (`−3.11`) | **`20 → 17`** | **`592 → 426`** | `81 → 45` |
| **Hide + burst at 5 s, settled (`+55 s` → `+78 s`)** | **`9.54 → 8.23`** (`−1.31`) | **`1.02 → 0.86`** (`−0.16`) | `2.99 → 2.58` | **`20 → 16`** | **`594 → 428`** | `81 → 45` |

*\*Single-run TSF/segment-heap closed baseline varies by `~1 MiB` Private Bytes between process launches;
the real commit win is visible in the clipboard source-app icon delta (`+2.39 MiB → +0.08 MiB`) and final
Private Bytes after all scenarios (`9.54 → 8.23 MiB`, `−1.31 MiB`).*

Every closed-shelf activity now re-settles cleanly to **`0.80–0.86 MiB` Private WS** (`~2.54 MiB` Total WS,
`16–17` threads once OS threadpool workers exit) with zero periodic trim timers and zero idle wakeups.
