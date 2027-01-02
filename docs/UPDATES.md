# Updates

Every release on GitHub carries two more files, `update.json` and `update.json.sig`. The apps read them, show what is new, and put the new version in place when the user says so.

## update.json

`https://github.com/Punit-Dethe/slipstream/releases/latest/download/update.json` always leads to the newest *published* release. Drafts and pre-releases are not found there, so publishing is what sends an update out.

```json
{
 "format": 1,
 "version": "0.2.5",
 "date": "2027-01-03",
 "notes": [{ "title": "Short name", "text": "One plain sentence." }],
 "files": {
  "windows-x64":   { "name": "slipstream-0.2.5-windows-x64-setup.exe", "size": 1, "sha256": "…" },
  "macos":         { "name": "slipstream-0.2.5-macos-universal.dmg", "size": 1, "sha256": "…" },
  "linux-x64-deb": { "name": "slipstream-0.2.5-linux-x86_64.deb", "size": 1, "sha256": "…" },
  "linux-x64":     { "name": "slipstream-0.2.5-linux-x86_64.tar.gz", "size": 1, "sha256": "…" },
  "android":       { "name": "slipstream-0.2.5-android.apk", "size": 1, "sha256": "…" }
 }
}
```

- `version` is three numbers. An app only goes up: the same or an older version is no update.
- `notes` has one to six entries, a title of up to 40 and a text of up to 140 letters.
- A kind of file can be missing. Then there is no update for that system.
- The address of a file is not in there. It is always `https://github.com/Punit-Dethe/slipstream/releases/download/slipstream-v<version>/<name>`, and `name` may only have letters, digits, `.`, `_` and `-`.
- An app ignores fields it does not know. A `format` other than 1 is not read.

## The signature

`update.json.sig` is the base64 of an ECDSA signature (P-256, SHA-256, DER) over the exact bytes of `update.json`. The apps have the public key built in and read nothing of `update.json` before the signature fits. Then they check the size and SHA-256 of the file they downloaded. So a stolen GitHub account is not enough to send out an update.

The private key is outside of the repository (`~/.slipstream-release/update-key.pem`), next to the key that signs the Android app. Without it, installed apps take no more updates, so keep a copy of it.

`docs/fixtures/update` has a manifest signed with a throwaway key, for the tests of all apps.

## When an app looks

- A minute after it starts, and then once a day. Nothing about the user or the device is sent.
- "Look for updates" in the settings turns it off. Looking by hand still works.
- Nothing is downloaded before the user presses Update.
- A new version is announced once. After "Later" it stays quiet, and the update stays in its place in the settings.

## What an update does

| System | How |
| --- | --- |
| Windows (installer) | Runs the new setup silently, which starts Perch again |
| macOS | Puts the app of the DMG in the place of the old one and starts it |
| Linux (.deb) | Installs the package; the system asks for the password |
| Linux (.tar.gz) | Puts the new files in the place of the old ones |
| Android | Hands the APK to the system, which asks the first time; later ones only need the press on Update |
| Anything else (portable folder, iPhone) | Opens the download page |
