# Cloud backup and sync (design v2)

Google Drive first; any S3-compatible store (R2, B2, MinIO) later behind the same small interface. The cloud does two jobs:

1. **Backup:** collections survive the loss of every device.
2. **Bridge:** devices on different networks, or never on at the same time, still sync.

It is optional. Without it everything works on the LAN as today.

## The main idea: every device leaves its current state in the cloud

Every device keeps its own full copy of the collections and already merges changes by the time of the action, whatever the order, repetition or
route ([COLLECTION_SYNC.md](COLLECTION_SYNC.md)). The cloud adds a route, not a rule:

- Each device has its own folder in the cloud with the **current state** of the items it contributed, in small files. Only that device writes there.
- Every other device reads those files and merges them with the code that already merges LAN pages.
- **No file has two writers**, so two devices can never overwrite each other. Drive has no "write only if unchanged", so one shared
  database file or one editable file per item would lose changes.
- **State, not history.** There is no log of changes to number, replay, compact or clean up. An old name or text is simply no longer there, which also
  means deleted text really leaves the cloud.

| Case | What happens |
| --- | --- |
| A change arrives over the LAN and later from the cloud | The second arrival changes nothing |
| PC 1 uploaded an item, PC 2 edits it | PC 2 writes its newer version to its own folder. Everyone merges to the edit, and PC 1 updates its own copy |
| Two devices edit while apart | Same result as on the LAN: the later action wins, per field |
| Deleted on one device, edited later on another | Same as on the LAN: the edit is kept |
| The cloud is months old and a device returns | It merges; nothing is replaced wholesale |

## Which route is used

- **Changes (names, text, moves, deletes):** both. The LAN is instant; the cloud follows shortly after.
- **Files:** a device that needs a file asks devices on the LAN first, then the cloud. Dropbox does the same (file data over the LAN, the rest
  through the cloud).
- **Live clipboard:** LAN only. It is for "now, on the next screen".
- **Quick Send:** LAN when the target is reachable. Through the cloud for a target on another network in phase 4.

## What goes up

| What | Cloud |
| --- | --- |
| Shared collection records, including their stamped `cloud` field | Always |
| Items in a cloud-on shared collection: text, rich text, code, links, colours | With cloud-on shared memberships only |
| Eligible items' images, videos and files | Up to the file limit |
| Larger files | LAN only, marked "Only on your network" |
| **All** (clipboard history) | Off by default; optional backup in phase 3 |
| Private collections, secrets, protected items | Never |
| Link previews | Never: rebuilt from the link |
| Thumbnails of images, videos and PDFs | Yes, at most about 30 KB each |

“Back up to Google Drive” is a replicated collection setting shared by your devices. When it is off, the collection record
keeps syncing through Drive, but its memberships and items travel only directly over the local network. A mixed item still
qualifies through a cloud-on shared collection, with only its cloud-on shared memberships; a republish drops an old cloud-off
membership. An item with only cloud-off or private memberships sends no content, file or thumbnail. Two records still go out
for it: a record with only the membership changes, no content, when it leaves its last cloud-on shared collection, and a bare
record (uid and `deleted` or `withdrawn` stamp, no content, no memberships) when it is deleted or protected. Drive never keeps
an old row of a deleted or protected item. The switch, or making a collection private, leaves other existing Drive data in
place: each device carries its previous rows of withheld items and private collections into its next write of the shard.
Turning backup on again makes current items eligible. A private collection and its memberships are otherwise excluded
entirely. The full send rules are in [COLLECTION_SYNC.md](COLLECTION_SYNC.md#what-each-device-sends).

**Older devices ignore `cloud`.** A device from before these switches does not know the field. It sees the withheld rows as
missing from Drive and, after its usual 5 minutes, publishes those items with all their memberships, files and thumbnails.
While such a device is in the group, “Back up to Google Drive” off does not keep the collection's items out of Drive. Its
collection fingerprint also differs, so it republishes the collection record once; that is harmless, because a record without
`cloud` leaves the stored value alone.

A thumbnail is worth its space because a phone away from home cannot make one without downloading the whole file: a thousand of them
are about 30 MB.

**Limits (defaults, adjustable):** 2 GB per file, 10 GB in total, and always leave 1 GB of the Drive free. Google gives 15 GB shared with Gmail and Photos.
Small items go first. At the total limit files stop uploading and Settings says so; text and changes continue. Phones upload files
over 10 MB only on Wi-Fi.

## When it goes up

Every change is in the local database the moment it is made, with its time, and stays marked "not in the cloud yet" until it is uploaded. So a delay cannot
miss anything: it only decides what is lost if the device itself is destroyed in that window.

- **Collections:** after 10 seconds without further changes, at most 60 seconds after the first. An item added and deleted within that time sends no payload.
  Its delete record may still be needed if a LAN copy can relay the item later.
- **All (phase 3):** a clip is uploaded once it is 10 minutes old. Most cleaning up happens before that.
- **Going to sleep, shutting down, or a phone app closing:** upload small changes at once if possible; otherwise at the next start.
- **Few double uploads:** the device where the change was made uploads it. A device that got the change over the LAN waits 5 minutes and uploads it only if the cloud
  still lacks it (the first one was switched off). Check the cloud before relaying, even when the next regular check is later. Should both do it, nothing breaks.
- An item counts as **backed up** only when its record and its file are both in the cloud. Settings shows how many are waiting and which are over the limit.
- A cloneable file handle starts immediate requests without waiting for a sync tick or the engine lock. It runs up to four requests concurrently, including
  while a background transfer waits for I/O. The engine sends up to four state shards or four small local files at a time. Larger files follow the small
  files. Background uploads pause between buffer reads when state work or a requested download arrives. Transfer errors back off per file hash and direction,
  starting at five seconds and growing to five minutes. A disconnected store ends the current background pass. Upload workers reserve the bytes they need
  against both file quotas before sending blobs or thumbnails. State uploads can use the free-space reserve. No transfer workers stay alive while idle.

## When devices look

- A computer checks about every 60 seconds for 10 minutes after a library change, an arrival, or opening the shelf or desktop app. After that it checks
  about every five minutes, regardless of which devices are on the LAN. Opening after a quiet period or waking the computer asks for a check sooner.
  Signing in starts a three-minute period with checks every five seconds. Network errors still back off.
  A phone checks on opening, on pull to refresh, and when the system grants background time.
- These checks leave file transfers running. Sync now is an explicit flush and can pause them.
- A timed idle poll uses `changes.getStartPageToken` (5 quota units) and calls `changes.list` (100 units) if the token advanced. A wake, flush or pass already
  processing changes calls `changes.list` directly with the saved token and gets both the changes and the next checkpoint.
- Drive's own notifications need a public web server, so they are not used. Our existing wake relay can later tell phones "look now", without content.

## Deleting

- Deleting from a collection deletes it everywhere, including the cloud. The time rule above decides conflicts.
- The text is gone from the cloud with the next upload of each device that had published it. Long text is also kept inline in cloud state files, so replacing state
  removes its old text. File and thumbnail objects are removed after a computer has observed 30 days without a reference, in case an undo or a returning
  device needs them.
- **All (phase 3):** deleting a clip, or Clear, removes it from the backup too: people delete things because they want them gone. Automatic
  clean-up by age or count does **not**; the backup has its own age limit (default 90 days). That backup is kept per computer, to look things up
  and restore. It does not fill the other devices' All.

## A file that is not here

Phones already show a thumbnail and fetch the file on demand. Computers get the same state:

| State | Card |
| --- | --- |
| Here | Nothing |
| In the cloud | Cloud icon; click or Play downloads, a drag waits for the download |
| On another device only, reachable | Download icon |
| On another device only, not reachable | "On Work PC" |
| Being uploaded | Small progress on the card where it was added |

Computers keep downloading by themselves, so most things are simply here: from the LAN up to 512 MB per file (today's setting), from the cloud up to 100 MB. Larger files stay on
demand. Opening a collection moves its missing files to the front of the queue.

### Dragging, copying and previewing something that is not here

Dropping and pasting need real files: many apps accept only those, and an app that waits for a file during a drop freezes. So nothing is promised before it exists.

- **Pictures and normal files are here already.** This is the answer for nearly every drag, and why computers do not keep thumbnails only.
- **Selecting or pressing a card that is not here starts its download at once.** With 5 photos selected, all five start, up to four at a time, with one shared progress.
- **Dragging** starts as usual once all selected files are here. Until then the cards show progress and the drag does not start. When the download finishes after the button was released, the
  files are put on the clipboard and the notch says "5 photos ready. Paste them", so nobody has to repeat the selection.
- **Copy** works the same way: the notch shows progress and then that they can be pasted. Copying something else meanwhile cancels that, never the download.
- **Preview** shows the thumbnail at once and replaces it when the picture is here. A video downloads with progress, then plays. Playing while downloading can follow, since stores serve parts of a file.
- Files promised to the system (virtual files on Windows, file promises on macOS) are not used at first: not every app takes them. They can be added later without changing anything above.

## Storage layout

```
slipstream/v1/
  state/<writer>/collections/<write>.json.gz     this device's version of shared collections
  state/<writer>/items-<00..3f>/<write>.json.gz  its items in 64 files by hash of the item's uid
  blob/<sha256>                          file content, never edited
  thumb/<sha256>                         thumbnail of that file
  device/<device id>/<write>.json        introduces a device (see "Joining by signing in"); not library state
  hist/<writer>/…                        phase 3
```

- A state file holds library records (COLLECTION_SYNC.md "Wire") with a header: format version, writer, write id, `enc` (reserved). Changing one item rewrites one
  file: about 12 KB for a library of 5,000 text items. Each gzip stream holds one JSON header followed by one JSON record per line. A writer has at most one
  current file per shard. Replacements have unique keys so readers can tell the old and new objects apart.
- **What a device publishes:** its own changes, and changes it received that the cloud lacks. It compares the replicated fields and aliases with the merged
  state it observed in the cloud. Name and content matching hints alone do not trigger uploads. Once a device publishes a record, it keeps its copy current.
- **Reading:** ask which files changed, then merge by uid and explicit aliases across all folders, collections before items. An unknown cloud collection can
  join a local collection by its current name if that local identity is absent from the cloud view. Keep distinct uploaded identities until an explicit alias
  joins them. A complete view can still contain a new collection or item before a different writer or shard publishes the rename or edit that made room for it.
  Ordinary changes only rebuild affected shards. Item aliases can connect shards, so they are merged together. A changed collection alias can affect memberships in
  every shard. A verified local publication updates coverage without being imported back into the library. SQLite tracks changed library rows and file work by shard.
  Shard replacement, missing objects, and omitted rows or memberships only change cloud coverage. They never retract fields from
  the local library. Only explicit stamped changes can remove an item or membership. A writer has at most one current file per
  shard: rows it withholds (backup switch or a private collection) are copied unchanged from its previous file into the next one,
  together with the file and thumbnail references they keep alive, and the previous file is cleaned up as usual. Rows of deleted
  or protected items and old cloud-off memberships of mixed items are not copied.
- Unreadable state objects remain in place, do not count as coverage, and are surfaced in status. Other objects still merge. Readers cap headers at 4 KiB,
  record lines at 8 MiB, and each gzip stream at 256 MiB after decompression. Unknown versions and non-null `enc` headers are unreadable.
  Before deleting a replaced shard, the engine checks the current Drive checksum by file ID, or reads the bytes if the checksum is unavailable. A takeover
  still reads the source to check that every record is covered. Blob cleanup waits while a state file is unreadable because it could contain the only reference.
- **Replacing a file** means uploading a new key and verifying it before recording the previous key for cleanup. This avoids Drive retaining old file versions.
  The cleanup phase is persisted, runs after publication and resumes after a restart. A reader that finds a file gone lists again.
- **Writer id:** random per database. The write id is stored locally before the upload. If a device finds a file in its folder that it does not remember writing (restored
  backup, cloned disk), it treats the folder as another device's, takes a new writer id and publishes there what is missing.
- **Folders of removed devices, or ones not updated for 180 days:** another device publishes whatever only that folder holds, checks it by reading it back, then deletes the folder.
  A device that returns after that publishes again what is missing. This keeps outdated copies from outliving the delete records, which last 365 days.
- A new device reads all folders, then thumbnails as cards are shown. A thumbnail begins with a 32-byte SHA-256 checksum of its image bytes.
- Blobs carry their hash as the name and are checked after download. A device that has the verified file of a live item uploads it again if the cloud copy is
  missing or corrupt.

**Store interface:** `put(key, stream)`, `get(key, offset)`, `list(prefix)`, `changed(token)`, `delete(key)`, `usage()`. No locks and no conditional writes. An
initial or expired checkpoint returns a complete inventory. Incremental results can lag or repeat, and give the final outcome per key at the returned checkpoint.
On S3, `changed` compares listings. The upload stream is seekable so an adapter can resume a partial upload. The engine keeps its inventory and staged library on disk
and processes records and blob ranges incrementally.

## Google Drive specifics (checked 2026-12-20)

- Scope **`drive.file`**: the app sees only files it created. Google classes it non-sensitive: no security assessment, and full
  verification is not mandatory. Before release the consent screen needs a home page and a privacy policy on a domain we have verified, and brand verification to show the app's name.
- A visible folder, not the hidden app-data folder: that one is erased when someone disconnects the app from their Drive, and people could
  not see what fills their storage. The folder contains a readme saying not to edit it. Files are found by app properties, not by folder, so
  moving or renaming it does no harm.
- Take the change token first, then list everything, then continue from that token, so nothing uploaded in between is skipped.
- The API is free at our size: per minute 1,000,000 units per project and 325,000 per user, no daily request limit. Back off on 403/429.
- Sign-in: desktop uses the system browser with a loopback address and PKCE, iPhone the system sign-in sheet, Android Google Play services.
  Tokens are kept in the operating system's protected storage. The consent screen must be published: in "Testing" sign-ins expire after 7 days.
- **Proven with real Google on 2026-12-20:** the desktop and iPhone client ids of one Google Cloud project see each other's `drive.file` files. Both ways:
  listing, search by app properties, download and the change feed (each visible within about 0.7 s), and each can change and delete the other's files.
  So access belongs to the project, not to the client id, and phones can use their own normal sign-in. Android is expected to behave the same but has no client id yet: check it first there.

- Drive supplies `sha256Checksum` in upload responses, listings and changes. The engine compares it with the local state checksum or blob key and reads the object
  for verification when the checksum is absent. It caches the verified local state on disk. Fresh write IDs and absent blob or thumbnail keys skip the search before creation.
  The change index selects the same file ID on all devices and removes byte-identical duplicates after checking both files' current metadata.
- Drive requests reuse connections while work is active and release sockets when the engine and transfers go idle. Control requests have an overall deadline,
  transfers have read and write stall limits, and JSON can use gzip. Large resumable uploads stream the remaining bytes in one PUT and ask for the acknowledged offset
  after interruption. [Google Drive upload guide](https://developers.google.com/workspace/drive/api/guides/manage-uploads)
- **Real Drive run, 2026-12-21.** The original 15.6 s edit trace spent time on sequential searches, upload readbacks, old-file checks and new TLS connections.
  Now an edit is published in 2.1 to 3.0 s and appears on the other computer 6.1 to 8.3 s after it was made. About 3 s of that is Google's change feed, which returns nothing until then.
  A 3 MiB file takes 2.2 s up and 1.3 s down. A sync-now request pauses file transfers, so the app reserves it for an explicit user action.
  The probe has separate `edits`, `files`, `large` and `contract` runs under disposable namespaces. Wrappers can set `SLIPSTREAM_DRIVE_PROBE_PART`
  instead of forwarding an argument. Run the large-file measurement separately from the other probes.

## How the app uses it

- **One service** (`cloud/service.rs`) owns sign-in, the engine, its schedule and the files. Signed out it uses no thread, timer or connection. Signed in and idle, one parked thread.
- **When it runs:** a local change, a time the engine asks for, the regular check, the computer waking up, or something the user did. Sync now asks for a flush.
  After an error it waits longer each time: up to a minute while offline, up to 15 minutes otherwise. It starts again at once when the user asks or the computer wakes up.
- **Files not here:** `ItemFiles` in `Runtime::item_files` is the only thing the shelf knows about routes. It is installed also while signed out, and then only uses your devices on the LAN.
  Take it again for each request: signing in or out replaces it.
- **Settings:** account, on/off, how much is backed up or waiting, what is over the limit, limits, Sync now, and signing out with "keep the backup" or "delete it from Drive".

## Building with Google sign-in

Set SLIPSTREAM_GOOGLE_CLIENT_ID and SLIPSTREAM_GOOGLE_CLIENT_SECRET in your local build environment,
then run the usual packaging script or build the agent with cargo build --release -p cloudwind-agent --features shelf --bins.
Use OAuth credentials for a Google Desktop app. Builds without both values hide Cloud backup in Settings.
Cargo tracks both variables through option_env! and recompiles the agent when either value changes.

## Signing in, your devices and other people's computers

- **Signing in with Google is a way in of its own.** Install Slipstream, choose "Sign in with Google", and the collections appear, with no other device switched on or nearby.
  No account system of our own.
- **The account is the group (owner's decision, 2026-12-22).** Signing in makes a device one of "Your devices", everywhere and at once: no code, no number and no question on any device.
  Devices that were there first show "<name> joined your devices" once, and the list has Remove. The price is that whoever gets into the Google account also gets live clipboard and
  Quick Send, as with any app people sign in to.
- **Someone else's computer (later):** the sign-in screen offers "This isn't my computer". Then nothing joins the group, files download only on demand, and signing out, or 12 hours without use,
  removes every item, file and token from it.
- Each device signs in to Google itself, so a computer never hands its Google access to another device.
- The Google account is trusted for collections: whoever has it can read, change or erase what is in the cloud, and the devices would merge it. Erasing cloud files never deletes
  anything on a device.
- Removing a device stops LAN sync at once and signs it out of Google when it hears about the removal. A stolen device that stays offline keeps its access until the
  user revokes it in their Google account; the removal screen must say so and link there.
- Turning the cloud off asks: keep the backup, or delete it from Drive.

## Joining by signing in (contract v2)

The group's devices have one account at most ([ACCOUNT_AND_ALL.md](ACCOUNT_AND_ALL.md#3a-one-group-one-google-account)). Collections sync as soon as a device is signed in. This part is only about joining the device group of DEVICE_GROUP.md, using Drive as the letterbox instead of a code or QR.
There is no new kind of membership: it ends in the same signed records that pairing creates. Version 1 asked on both sides and showed a check number; it was never released.

**What each device leaves in the cloud:** one object, `device/<device id>/<write>.json`, plain JSON up to 256 KiB:

```json
{"v":1,"id":"<own member id>","since":<sign-in unix ms>,"at":<publication unix ms>,"members":[<signed member records, own record included>],"sig":"<padded base64>"}
```

- `members` uses the signed records of DEVICE_GROUP.md, including removed ones. It contains at most 128 records with distinct IDs. The writer's record matches the top-level ID and the 64 lowercase
  hexadecimal digits in the path. The write ID is 32 lowercase hexadecimal digits. A phone without an admission can introduce itself with a self-signed placeholder in `added`. This signature
  identifies the phone. Membership still requires a computer's signed admission.
- The writer signs the UTF-8 bytes of `slipstream-device/1\n<id>\n<since>\n<at>\n<sha256>` using its existing device key and signature scheme. The last field is lowercase hex SHA-256 of the exact
  UTF-8 JSON bytes of the `members` array, including its brackets. The checksum ends the signature input. Member and profile signatures still follow DEVICE_GROUP.md. The signature covers the dates
  and the list, so replaying an old object with a different date cannot make it a new request.
- `since` is the time of the last successful explicit sign-in, and at least one millisecond after any removal of this device that it knows of. A session saved before this feature uses 1. `at` advances with each replacement and may be at most 24 hours ahead
  of the reader's clock. Publish after sign-in and when the signed records change, including admissions, removals, names, addresses and push registrations. Write and verify a new key first,
  then delete the previous key. The local publication journal recovers interrupted writes and deletions. The shared change feed supplies the newest valid object per writer, ordered by `at`
  then by key. The computer saves up to 256 valid objects on disk and updates its cache before advancing the shared checkpoint. Invalid, oversized and future-version objects are ignored.
  If the full local list exceeds the wire limit, keep the previous cloud introduction until the list fits again. Pausing collection sync leaves introductions available while signed in
  with Cloud backup enabled.
- Signing out with "keep the backup" deletes the device's own object when Drive is reachable. When a device leaves the group itself, publish its signed removal before clearing Google access,
  leaving that object for the other devices to read. The engine excludes introductions from library state, coverage and file retention.

**What a device does with someone else's object:**

1. The writer is already an accepted member: merge its `members` exactly as `POST /mesh/members` would. So additions and removals also travel between networks.
2. The writer was removed from the group but has an admission newer than the removal, signed by an accepted computer: merge as well.
3. The writer is live, and `since` is later than every removal of it that the reader or the object knows: **it joins**. The age of the object does not matter, because a device that
   changes nothing publishes nothing.
4. Otherwise ignore it.

Repeat over all writers until nothing changes: a list can make another writer acceptable, or contain the removal of a device that joined a moment ago.

**Signing in and removing are on one timeline, and the later one wins.** So the admission carries the time of the sign-in, not of the moment someone read about it: its stamp is
`<since, 12 hex>-0000-<first 16 hex of the writer's id>`. Every computer signs the same stamp. A newcomer that finds the abandoned object of a device removed long ago may admit it for a
moment, and the older stamp loses as soon as it reads the removal.

- A computer joins the writer by the rules of DEVICE_GROUP.md: import the writer's list, sign the admission with that stamp, and keep the writer's own signed profile. Then publish.
- A phone cannot admit anyone. It accepts the computer and its list, and vouches for itself until a computer admits it. Until the list of that computer shows the phone as live, the phone
  does not dial it. Two phones learn about each other through a computer.
- On an explicit sign-in a device also signs its own admission with the stamp of that sign-in, which covers a removal that it has not heard about yet.
- A device that has read about another can dial it before that one has: `401 unknown_device`. Keep the membership and retry with the normal slow backoff.
- A device announces only those that signed in after itself, once, when they become live. A new device announces nothing.
- The first device to sign in sees nothing. There is no waiting screen anywhere: collections are already arriving.

**Speed:** after signing in, look for changes every 5 s for up to 3 minutes, then return to normal checks. The hub ([HUB.md](HUB.md)) removes the wait on the other devices.

Fixtures for the object and the cases above live in `docs/fixtures/cloud_devices.json`, generated by the computer implementation and used by the phones.

## Encryption (owner's decision, 2026-12-20)

Not encrypted by us for now. Files travel over TLS and Google encrypts its disks, but Google, or someone in the account, could read them; the sign-in screen says so in one sentence.
An optional passphrase may come later. The `enc` header exists from the first day, so that needs no new format. No switch is shown until it works.

## Order of work

0. **Proof** with a real Google project: sign-in on three platforms, shared visibility, listing delay, resumable upload, quota errors.
1. **Computers:** engine against a fake store, then Drive; sign-in; collections, files, thumbnails; the "not here" states with dragging; Settings. Joining by sign-in and "This isn't my computer" follow.
2. **Phones:** same format, shared test fixtures, away-from-home use.
3. **All** as an optional backup.
4. Quick Send through the cloud. Then S3-compatible stores.

## Must hold (tests)

- Random runs with three computers and a phone, each step using LAN, cloud or neither, with duplicated, delayed and reordered listings, interrupted uploads, crashes between any two steps, a restored
  database, clean-up of old folders, and a full restore on a new device: all end equal, nothing is lost except by an explicit delete, and uploads stop.
- An old name or text in a folder that lags behind never joins two collections or items on a fresh restore, including when a new item shard becomes visible
  before the shard containing the edit.
- After a delete or protection has reached every device, the text is nowhere in the cloud.
- A change received over the LAN that is already in the cloud causes no upload.
- Private, concealed and protected items never reach the store interface.
- Idle memory does not grow with the size of the library or of a file. The ignored `cloud_cost_20k` test samples the process working set and timings for
  edits, idle polling and a restore from three writers.
- A bad state object does not block a good shard or get deleted during takeover. A stalled background transfer does not block a requested download or a state upload.

## What this asks of the sync being built now

Nothing has to be undone. Records, per-field stamps, aliases and delete records are reused as they are; LAN cursors stay separate from what the cloud has. One addition is needed on computers: show an item whose file
is not here, instead of hiding it until the download finishes.

## Changes from design v1

A review on 2026-12-20 broke the first version, which stored numbered change files and snapshots: replaying an old page joined two collections by an outdated name (reproduced
in a test), two snapshots made at the same time could each delete the other's only copy, and a restored database could reuse a number. Storing state removes all three.
