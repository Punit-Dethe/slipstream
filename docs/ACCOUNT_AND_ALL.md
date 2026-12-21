# All with your devices, and switching Google accounts (contract draft)

Owner's decisions of 2026-12-22. Builds on [COLLECTION_SYNC.md](COLLECTION_SYNC.md) (merge rules, aliases, private collections),
[CLOUD.md](CLOUD.md) (Drive state, the account is the group) and [HUB.md](HUB.md). Computers, Android and iPhone behave the same.
Not built yet. Combining two accounts' data may come later as an option; it is not part of this.

## 1. All syncs with your devices

- **All is a built-in collection** with the fixed uid `all`, the same on every device. It is never matched by name, renamed, recoloured,
  reordered or deleted, and it is not counted or shown as a category.
- Every item on a device is a member of `all`, except secrets, concealed and protected items, clips from excluded apps and clips captured
  while capture is paused. Those never leave the device, as today.
- Item records already carry memberships (`in`). `all` is one more membership, stamped like the others. So adds, stars, title edits and
  deletes in All reach every device by the existing merge rules, and an item removed from its last category stays in All.
- **"Sync with your devices" for All:** per device, **on** by default. Off means All behaves like a private collection: nothing about
  items that are only in All leaves this device, and incoming All-only items are ignored. Items also in a synced category still sync
  through that category.
- **"Back up to Google Drive" for All:** the group-wide `cloud` field of `all`, **off** by default. With it off, All-only items travel
  only over the local network, like any backup-off category (CLOUD.md). With it on, All state is written to Drive in batches, at
  most once every 5 minutes, never on every copy. Files of All-only items follow the usual file limits.
- **Keeping history (retention) is local.** Each device clears old All items by its own setting, and a clean-up is never a delete for
  other devices (COLLECTION_SYNC.md). An incoming All-only item older than this device's retention is not stored here.
  Only a delete the user makes is sent.
- **Phones** get an All tab. Phones do not capture the clipboard. They can copy, star, delete and open items in All, and files download
  when opened, as in categories. The share sheet still offers Quick Send or a category.
- **Live clipboard** (DEVICE_SYNC.md) is unchanged: writing a new copy to another computer's system clipboard stays its own switch. A new
  capture becomes an All record either way.
- The feed of new captures and the All records describe the same item uid, so an item that arrives by both is one item.

## 2. First sign-in on a device combines

A device that has never been signed in to Google, or was last signed in to this same account, adds what it has:

- Collections set to sync are added to the account with their settings. Private collections stay on the device, never uploaded and never
  joined by name. Each device's Grain stays its own.
- A synced collection with the same name as one in the account joins it (the first-merge rule of COLLECTION_SYNC.md). If their `cloud`
  values differ, the joined collection gets **off**: nothing ends up in Drive that one device kept out of it. That choice is stamped at
  the time of joining, so it wins everywhere.
- All joins the account's All by its own switches.
- If the device is already in a group of devices (joined by code or QR), those devices come along: they are the user's devices too.
- Each device applies its own retention, so a 7-day phone never deletes a computer's older items.

## 3. Switching to a different Google account starts fresh

When a device signs in to a Google account other than the one it last used:

1. **Warning first.** It says that everything on this device will be removed: All, every category including private ones and their
   files. It names the devices this device will leave, and how many changes have not reached another device yet.
2. **"Save a copy first"** (checked by default) writes one file with All, every category and their files to a folder the user picks
   (computers) or the Files app / Downloads (phones). Settings has "Restore from a copy", which replaces this device's data with the
   copy, while signed out or before syncing starts.
3. **Leave the old group.** The device publishes its signed removal to the old group (LAN and old Drive while access remains), then
   clears its Google access, as in CLOUD.md.
4. **Wipe** the library, files, thumbnails, Drive bookkeeping, hub state and device-group records of this device. Settings that are
   not data (shortcuts, appearance, retention) stay.
5. **Join the new account** as a new device and take its data, as any fresh install does.

- Signing in again to the earlier account later is another switch: it starts fresh and gets that account's data back from Drive and its
  devices. Only what lived on this device alone (private categories, items never synced) is gone, which is what the copy is for.
- Two devices in one group signed in to different accounts cannot stay in one group. The second sign-in is a switch, with the warning.
- Cancelling at the warning changes nothing.

## 4. Turning backup off for one collection

When "Back up to Google Drive" is turned off for a collection (or All), ask once:

- **Keep what's in Drive** (default): as today, nothing is deleted, new changes stop going to Drive and the hub.
- **Remove it from Drive:** the collection's record and the memberships of its items are removed from Drive state. Items that no longer
  belong to any backed-up collection are removed from Drive state too, and their files follow the 30-day unused-file rule of CLOUD.md.
  Nothing is deleted on any device.

Signing out keeps its existing choice: keep the backup, or delete it from Drive.

## 5. Edge cases

| Case | Handling |
| --- | --- |
| Device away for months comes back | Deletes are remembered 365 days, so older copies do not return. A device away longer re-reads everything before sending. |
| Wrong clock on a device | The hub clock check corrects stamps, as today. |
| Drive full or over the limit | Syncing with your devices continues; only backup waits and says why. |
| A switch while files are downloading or uploading | Transfers stop before the wipe; the saved copy holds only what is on the device. |
| Same item in All on two devices before first sign-in | Matched by uid; text copied separately on each device stays two items unless the first-merge rule joins them. |
| All sync off on one device, on elsewhere | That device neither sends nor takes All-only items; category items still sync. |
| Older builds without this feature | They ignore `all` and its switches; they keep syncing categories only. Update every device. |

## 6. Open question

- With All's backup off, All-only items do not reach a phone away from home (the hub follows the backup switch, as for categories).
  If the owner wants All everywhere but not stored in Drive, the hub would need to follow "Sync with your devices" for All instead.
