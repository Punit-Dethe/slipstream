# Developing Slipstream

This guide covers building Slipstream from source, running tests, packaging releases, and navigating the repository. Note that internal crate names, executables (`cloudwind.exe`, `cloudwind-app.exe`, `cloudwind-desktop.exe`), Android `applicationId` (`dev.cloudwind.app`), and the config directory (`%USERPROFILE%\.config\cloudwind`) retain the original `cloudwind` name for compatibility.

## Build from source

### PC agent & native desktop app (Rust)

Build `cloudwind-agent` and `cloudwind-desktop` in **separate** `cargo build` commands so Cargo feature unification does not leak `slint/backend-winit` into `cloudwind.exe` or TLS/SQLite into `cloudwind-desktop.exe` (see [`docs/SIZE_MEMORY.md`](SIZE_MEMORY.md)).

The Shelf UI is enabled with `--features shelf` — always include it for release builds:

```powershell
cargo build --release -p cloudwind-agent --features shelf   # -> target/release/cloudwind.exe & cloudwind-app.exe (with Shelf)
cargo build --release -p cloudwind-desktop                  # -> target/release/cloudwind-desktop.exe
```

#### CLI setup & manual run

```powershell
.\target\release\cloudwind.exe init
.\target\release\cloudwind.exe install --autostart
```

- `init` creates `%USERPROFILE%\.config\cloudwind\config.json`.
- `install --autostart` registers Slipstream in the Start Menu and starts it quietly in the tray at login.
- You can also run the agent in a terminal with `.\target\release\cloudwind.exe run`, or generate a pairing QR SVG with `.\target\release\cloudwind.exe pair --svg pair.svg`.

### Windows packaging (portable zip & installer)

Requires `cargo-about` (`cargo install cargo-about --locked --features cli`) to generate `THIRD_PARTY_LICENSES.md`, and [Inno Setup 6](https://jrsoftware.org/isinfo.php) (`winget install --id JRSoftware.InnoSetup --scope user`) for the installer:

```powershell
# Portable zip with Shelf (dist\slipstream-<version>-windows-x64-portable.zip)
.\packaging\package-windows.ps1 -Shelf

# Portable zip + per-user Windows installer (dist\slipstream-<version>-windows-x64-setup.exe)
.\packaging\package-windows.ps1 -Shelf -Installer

# Build only the installer from an existing staged directory
.\packaging\package-installer.ps1 -SkipStage
```

See [Releasing](RELEASING.md) for the desktop packaging variables. For local development packages without those settings, set `SLIPSTREAM_DEV_PACKAGE=1`.

> **Slint license requirement:** Any release that ships `cloudwind-desktop.exe` or the Shelf must include `THIRD_PARTY_LICENSES.md` and display the "Made with Slint" badge on its download / GitHub Release page.

### Android app

Requires JDK 17 and the Android SDK (`ANDROID_HOME` set, `compileSdk = 35`, `minSdk = 30`).

#### Debug APK

```powershell
cd android
.\gradlew.bat :app:assembleDebug       # -> app/build/outputs/apk/debug/app-debug.apk
adb install -r app\build\outputs\apk\debug\app-debug.apk
```

#### Signed release APK

Never commit keystores or `keystore.properties` (`*.jks`, `*.keystore`, and `keystore.properties` are gitignored). Supply release signing credentials via either:

1. **A properties file outside the repo** containing `storeFile`, `storePassword`, `keyAlias`, and `keyPassword`:
   - Set env var `SLIPSTREAM_KEYSTORE_PROPERTIES=C:\path\to\keystore.properties`, **or**
   - Add `slipstream.keystoreProperties=C:/path/to/keystore.properties` to `~/.gradle/gradle.properties`.
2. **Environment variables directly:** `SLIPSTREAM_KEYSTORE_PATH`, `SLIPSTREAM_KEYSTORE_PASSWORD`, `SLIPSTREAM_KEY_ALIAS`, and `SLIPSTREAM_KEY_PASSWORD`.

Release APKs require `SLIPSTREAM_GOOGLE_SERVICES_JSON` (path outside the repo), `SLIPSTREAM_WAKE_RELAY_URL` and `SLIPSTREAM_HUB_URL`. Debug builds can omit them. See [Releasing](RELEASING.md) for the URLs and [Push Wake Setup](PUSH_WAKE_SETUP.md) for Firebase.

Then build and verify the release APK:

```powershell
cd android
.\gradlew.bat :app:assembleRelease     # -> app/build/outputs/apk/release/app-release.apk
& "$env:LOCALAPPDATA\Android\Sdk\build-tools\35.0.0\apksigner.bat" verify --verbose --print-certs app\build\outputs\apk\release\app-release.apk
```

## Tests

- **Rust workspace (including Shelf):**
  ```powershell
  cargo test --workspace --features cloudwind-agent/shelf --no-fail-fast
  ```
- **Android core & app unit tests:**
  ```powershell
  cd android
  .\gradlew.bat :core:test :app:testDebugUnitTest
  ```
- **Android UI snapshots (Paparazzi):**
  ```powershell
  cd android
  .\gradlew.bat :app:verifyPaparazziDebug
  # Re-record snapshots after intentional UI changes:
  .\gradlew.bat :app:recordPaparazziDebug
  ```
- **Cloudflare Worker (optional backup worker):**
  ```sh
  cd worker && npx tsc --noEmit
  ```

## Project layout

| Path | What |
| --- | --- |
| `crates/cloudwind-core` | Encrypted file format and crypto (XChaCha20-Poly1305 STREAM, Rust). |
| `crates/cloudwind-agent` | Background PC agent (`init`, `pair`, `run`), LAN server, tray, and the loopback JSON API (`127.0.0.1:47616`) used by the desktop app. Each start writes a new token to `api-token` next to `config.json`; every request sends it as `X-Slipstream-Token`. `--features shelf` enables the Shelf. |
| `crates/cloudwind-shelf-core` | Shelf item model, SQLite store, shared-category sync, retention, clipboard capture rules, thumbnails, and link previews (OS-independent). |
| `crates/cloudwind-platform` | Native Windows Shelf bindings: no-focus notch window, OLE drag-and-drop, hot zone, hover trigger, hotkeys, clipboard listener, and shell thumbnails. |
| `crates/cloudwind-shelf-ui` | Screen-edge Shelf window (Slint). |
| `crates/cloudwind-desktop` | On-demand native desktop app (Slint): Library, Devices, and Settings. |
| `android/core` | Plain Kotlin: crypto, file format, keep-alive `LanHttp`, shelf sync, and outbox. |
| `android/app` | Clipboard-first Android app (Jetpack Compose and WorkManager). |
| `packaging/` | Windows zip & Inno Setup installer scripts and `cargo-about` third-party license config. |
| `assets/brand/` | Slipstream logo, Windows `.ico`, and Android adaptive icon generator. |
| `worker/` | Standalone Cloudflare Worker (R2 and D1) for optional encrypted backup. |

## Performance & footprint

Measured on Windows 11 x64 (full methodology in [`docs/LAN_SPEED.md`](LAN_SPEED.md) and [`docs/SIZE_MEMORY.md`](SIZE_MEMORY.md)):

- **LAN throughput:** Custom keep-alive `rustls` server (`lan_http.rs`) + `LanHttp` Android client with on-the-fly SHA-256 hashing and batched planning (~820–1,380 MB/s local stack, ~1.8–2.3× faster than LocalSend's receiver on large files, 0.28 ms plan round trip).
- **Agent memory & idle cost:** ~3.1–3.2 MiB private bytes idle (~4.9 MiB private WS with 500 items & thumbnails loaded, trimming back to <1 MiB hidden), event-driven idle (~11–12 ctx/s, ~0% CPU).
- **Desktop app memory:** ~13 MiB private WS with 500 items and thumbnails open, exiting cleanly to 0 MB when closed.

## Shelf database backup & recovery

The PC Shelf stores its SQLite database and owned files under `%USERPROFILE%\.config\cloudwind\state\` (or beside `--config`):

- `state\shelf.db` — SQLite metadata index in WAL mode (`shelf.db-wal`, `shelf.db-shm`).
- `state\shelf\` — Owned payload files (screenshots, small copied files, and `thumbs\` cache).

Always back up `shelf.db` and `state\shelf\` together. Either quit Slipstream from the system tray first, or snapshot online with SQLite's backup API:

```powershell
sqlite3 "$env:USERPROFILE\.config\cloudwind\state\shelf.db" ".backup 'D:\Backup\slipstream-shelf\shelf.db'"
```

If `shelf.db` is ever damaged at startup, Slipstream moves it aside to `shelf.corrupt-<timestamp>.db*`, leaves `state\shelf\` untouched, starts a fresh database, and shows a recovery banner.

## Deeper documentation

- [`docs/DIRECTION.md`](DIRECTION.md) — Product direction and architecture decisions.
- [`docs/SHELF_PLAN.md`](SHELF_PLAN.md) — Shelf architecture and work plan.
- [`docs/SHELF_SYNC.md`](SHELF_SYNC.md) — Two-way shared-category sync protocol (v1).
- [`docs/PHONE_OUTBOX.md`](PHONE_OUTBOX.md) — PC → phone Quick Send outbox and Instant receive protocol.
- [`docs/LAN_SPEED.md`](LAN_SPEED.md) — LAN throughput benchmarks vs LocalSend.
- [`docs/SIZE_MEMORY.md`](SIZE_MEMORY.md) — Binary size, runtime RAM, and idle wakeup measurements.
- [`docs/HOVER_TRIGGER.md`](HOVER_TRIGGER.md) — Screen-edge Shelf hover trigger design.
- [`docs/TESTING.md`](TESTING.md) — Manual test checklist (Windows Shelf, desktop app, and Android).
- [`docs/research/BACKGROUND_DELIVERY.md`](research/BACKGROUND_DELIVERY.md) — Android background delivery research.
