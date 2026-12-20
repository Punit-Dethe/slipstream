# Cloud backup and sync (design v1, not built yet)

Google Drive first; any S3-compatible store (R2, B2, MinIO) later behind the same small interface. The cloud does two jobs:

1. **Backup:** collections survive the loss of every device.
2. **Bridge:** devices on different networks, or never on at the same time, still sync.

It is optional. Without it everything works on the LAN as today.

## The main idea: the cloud is a mailbox, not a second brain

Every device keeps its own full copy of the collections and already merges changes by the time of the action, whatever the order, repetition or
route ([COLLECTION_SYNC.md](COLLECTION_SYNC.md)). The cloud adds a route, not a rule:

- A device writes **its changes** to the cloud as new files, in the same page format it sends over the LAN.
- Every other device reads them and merges them with the same code.
- **No file is ever edited**, so two devices can never overwrite each other. Drive has no "write only if unchanged", so a design with
  one shared database file or one editable file per item would lose changes.

| Case | What happens |
| --- | --- |
| A change arrives over the LAN and later from the cloud | The second arrival changes nothing |
| PC 1 uploaded an item, PC 2 edits it | PC 2 writes a small change with a newer time. Everyone merges to the edit |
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
| Shared collections and their items: text, rich text, code, links, colours | Always |
| Their images, videos and files | Up to the file limit |
| Larger files | LAN only, marked "Only on your network" |
| **All** (clipboard history) | Off by default; optional backup in phase 3 |
| Private collections, secrets, protected items | Never |
| Link previews | Never: rebuilt from the link |
| Thumbnails of images, videos and PDFs | Yes, at most about 30 KB each |

A thumbnail is worth its space because a phone away from home cannot make one without downloading the whole file: a thousand of them
are about 30 MB.

**Limits (defaults, adjustable):** 2 GB per file, 10 GB in total, and always leave 1 GB of the Drive free. Google gives 15 GB shared with Gmail and Photos.
Small items go first. At the total limit files stop uploading and Settings says so; text and changes continue. Phones upload files
over 10 MB only on Wi-Fi.

## When it goes up

Every change is in the local database the moment it is made, with its time, and stays marked "not in the cloud yet" until it is uploaded. So a delay cannot
miss anything: it only decides what is lost if the device itself is destroyed in that window.

- **Collections:** after 10 seconds without further changes, at most 60 seconds after the first. An item added and deleted within that time never leaves.
- **All (phase 3):** a clip is uploaded once it is 10 minutes old. Most cleaning up happens before that.
- **Going to sleep, shutting down, or a phone app closing:** upload small changes at once if possible; otherwise at the next start.
- **No double uploads:** the device where the change was made uploads it. Another device that has the change uploads it only if it is still missing
  from the cloud after 5 minutes (the first one was switched off). Should both do it, nothing breaks.

## When devices look

- A computer checks every 60 seconds while it is in use, and only if one of your devices is not connected over the LAN. Otherwise every 15 minutes.
  A phone checks on opening, on pull to refresh, and when the system grants background time.
- The check is `changes.getStartPageToken` (5 quota units). Only when the token moved does it call `changes.list` (100 units).
- Drive's own notifications need a public web server, so they are not used. Our existing wake relay can later tell phones "look now", without content.

## Deleting

- Deleting from a collection deletes it everywhere, including the cloud. The time rule above decides conflicts.
- The file itself is removed from the cloud 7 days after the last item using it is gone, in case it returns through an undo or a later edit.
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

Computers keep downloading files up to a size (default 512 MB, today's setting) and leave larger ones on demand.

## Storage layout

```
slipstream/v1/
  log/<device>/<number>.json.gz      changes by one device, numbered without gaps, never edited
  snap/<time>-<device>.json.gz       everything merged so far + which log numbers it includes
  blob/<sha256>                      file content, never edited
  thumb/<sha256>                     thumbnail of that file
  hist/<device>/…                    phase 3
```

- A log file holds one library page (COLLECTION_SYNC.md "Wire") with a header: format version, device id, number, `enc` (reserved).
- A device writes only under its own id, so numbers never clash. A retry uses the same pre-generated Drive id, so it cannot duplicate.
- Readers keep one number per device. A gap means "not visible yet" (Drive lists with a delay): wait, and after 10 minutes read the newest snapshot.
- **Snapshots** keep it small: after 200 log files or 5 MB, the uploading device writes one. Logs it includes are deleted 7 days later. Two devices doing so at the
  same time is harmless. Delete records stay in snapshots for 365 days.
- A new device reads the newest snapshot, then the later logs, then thumbnails as cards are shown.
- Blobs carry their hash as the name and are checked after download. If an item refers to a blob that is missing and this device has
  the file, it uploads it again. That covers every race with clean-up.
- To know what is missing, each device remembers, per object, the stamps of the fields it has seen in the cloud.

**Store interface:** `put(key, stream)`, `get(key, offset)`, `list(prefix, after)`, `delete(key)`, `usage()`. Nothing else, no locks, no conditional
writes, so S3 fits as it is (`list` with `start-after`). Uploads are resumable and streamed in 8 MB pieces; a file is never held in memory.

## Google Drive specifics (checked 2026-12-20)

- Scope **`drive.file`**: the app sees only files it created. Google classes it non-sensitive: no security assessment, and full
  verification is not mandatory. Brand verification is wanted to show the app's name.
- A visible folder, not the hidden app-data folder: that one is erased when someone disconnects the app from their Drive, and people could
  not see what fills their storage. The folder contains a readme saying not to edit it. Files are found by app properties, not by folder, so
  moving or renaming it does no harm.
- The API is free at our size: per minute 1,000,000 units per project and 325,000 per user, no daily request limit. Back off on 403/429.
- Sign-in: desktop uses the system browser with a loopback address and PKCE, iPhone the system sign-in sheet, Android Google Play services.
  Tokens are kept in the operating system's protected storage. The consent screen must be published: in "Testing" sign-ins expire after 7 days.
- **Must be proven first:** that the desktop, iPhone and Android client ids of one Google Cloud project see each other's `drive.file` files.
  Google's pages do not state it, and one library author reports isolation per client id for the app-data folder. If they are isolated, phones use the same client id through
  the browser sign-in, or the design changes before any phone work.

## Your devices and the cloud

- Each device signs in to Google itself, so a computer never hands its Google access to another device.
- Signing in to the same Google account is enough to sync collections through the cloud. Direct LAN access, live clipboard and Quick Send still need joining once.
- Removing a device stops LAN sync at once and signs it out of Google when it hears about the removal. A stolen device that stays offline keeps its access until the
  user revokes it in their Google account; the removal screen must say so and link there.
- Turning the cloud off asks: keep the backup, or delete it from Drive.

## Encryption: needs the owner's decision

Files travel over TLS and Google encrypts its disks, but Google, or someone in the account, could read them.

- **A (recommended): not encrypted by us in v1, with an optional passphrase later.** Restoring needs only the Google sign-in. The `enc`
  header is there from the first day, so adding it does not change the format.
- **B: always end-to-end encrypted.** Best privacy, but someone who loses all devices and has not saved a recovery code loses the backup, which is the one thing
  it is for.

## Order of work

0. **Proof** with a real Google project: sign-in on three platforms, shared visibility, listing delay, resumable upload, quota errors.
1. **Computers:** engine against a fake store, then Drive; collections, files, thumbnails, snapshots; the "not here" states; Settings.
2. **Phones:** same format, shared test fixtures, away-from-home use.
3. **All** as an optional backup.
4. Quick Send through the cloud. Then S3-compatible stores.

## Must hold (tests)

- Random runs with three computers and a phone, each step using LAN, cloud or neither, with duplicated, delayed and reordered listings, interrupted uploads, concurrent snapshots and
  clean-up, and a full restore on a new device: all end equal, nothing is lost except by an explicit delete, and uploads stop.
- A change received over the LAN that is already in the cloud causes no upload.
- Private, concealed and protected items never reach the store interface.
- Idle memory does not grow with the size of the library or of a file.

## What this asks of the sync being built now

Nothing has to be undone. Pages, per-field stamps, aliases and delete records are reused as they are. One addition is needed on computers: show an item whose file
is not here, instead of hiding it until the download finishes.
