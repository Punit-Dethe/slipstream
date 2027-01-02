# Releasing Slipstream

1. Align the release version in `Cargo.toml`, Android's `android/app/build.gradle.kts`, and iOS's `ios/project.yml`. Keep the Inno Setup fallback in `packaging/slipstream.iss` in sync. Increase Android's `versionCode` and the iOS build number for signed distribution. Confirm that `Cargo.lock` matches the workspace version.
2. Regenerate and commit the desktop notices with `./packaging/third-party-licenses.ps1` after dependency changes. Keep the Made with Slint badge on the download page and GitHub release notes.
3. In the Windows build shell set `SLIPSTREAM_GOOGLE_CLIENT_ID` and `SLIPSTREAM_GOOGLE_CLIENT_SECRET` for the Desktop OAuth client. Keep those values in GitHub Actions secrets of the same names for macOS and Linux. Set these public URLs for the local Windows and Android builds. The macOS and Linux workflow sets both URLs, and iOS gets its hub URL and iOS OAuth client from `ios/project.yml`.

   | Variable | Value |
   | --- | --- |
   | `SLIPSTREAM_HUB_URL` | `https://slipstream-hub.slipstreamconnect.workers.dev` |
   | `SLIPSTREAM_WAKE_RELAY_URL` | `https://slipstream-wake.slipstreamconnect.workers.dev` |

4. On Windows run `./packaging/package-windows.ps1 -Shelf -Installer` for the portable ZIP and installer. Use a fresh release build. The scripts' reuse switches are for binaries already built with the same release settings. On a disposable Windows VM, install 0.1.7, enable the Private network firewall option, and upgrade in place. Check existing data, shortcuts, the TCP 47615 and UDP 5353 rules, and firewall rule cleanup on uninstall.
5. Set `SLIPSTREAM_GOOGLE_SERVICES_JSON` to the Firebase Android app JSON outside the repo. Configure the Android release signing key, then run `./gradlew.bat :app:assembleRelease` in `android/`. Verify the APK with `apksigner verify --print-certs` and confirm the certificate matches the Android OAuth client for `dev.cloudwind.app`. See [Android build setup](DEVELOPMENT.md#signed-release-apk).
6. Take the DMG and Linux `.deb` and `.tar.gz` from `cross-os.yml` on the release commit. Take the two unsigned iPhone IPAs and the App Group entitlements file from `ios.yml` on that same commit. Run either workflow manually when its path filters skip the commit. For Linux's preferred credential store, test `secret-tool` with an unlocked Secret Service provider such as GNOME Keyring.
7. Confirm public Google authorization on the release builds with a Google account outside the test-user list. Try sign-in, same-LAN use signed out, and optional Drive sync from a second network. Finish any platform signing and notarization before hashing the files. The full iPhone IPA needs `group.app.slipstream` provisioned for both the app and share extension. See [iPhone signing](../ios/README.md).
8. Write what is new for the users in a `notes.json` (one to six entries, `[{ "title": "Short name", "text": "One plain sentence." }]`) and run `node packaging/update-manifest.mjs <version> <folder with the final files> notes.json`. Upload the `update.json` and `update.json.sig` it makes with the other assets. Without them nobody gets the update. Publishing the release sends it out. See [Updates](UPDATES.md).
9. Calculate SHA-256 for the final files, record the hashes and exact filenames in `SHA256SUMS`, and upload the assets and checksum file to the GitHub release manually.
