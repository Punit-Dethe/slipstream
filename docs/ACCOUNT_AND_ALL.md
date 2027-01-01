# Folders, All with your devices, and switching Google accounts (contract)

Owner's decisions of 2026-12-22. Builds on [COLLECTION_SYNC.md](COLLECTION_SYNC.md) (merge rules, aliases, private collections),
[CLOUD.md](CLOUD.md) (Drive state, the account is the group) and [HUB.md](HUB.md). Computers, Android and iPhone behave the same.
Combining two accounts' data may come later as an option; it is not part of this.

## 0. Folders: one file, several places

Slipstream is heading toward quick file storage and retrieval, not only clipboard history. Collections are folders, and All is a
folder too. An item is **one file** that can be in several places (All and any number of collections), like labels in Gmail.

**Place actions change only the folder you are in:**

| Action | Result |
| --- | --- |
| Drag or "Add to" a collection | Also in that collection; it stays everywhere it was |
| Delete inside a collection | Removed from that collection only, **also when it is the last collection**: it stays in All |
| Delete in All | Removed from All only; it stays in its collections |
| Delete everywhere | The file is deleted (a stamped delete that syncs). Offered in the right-click menu only when the file is in more than one place |
| The file is in no place any more | The file is deleted (stamped) |

- An item captured straight into a collection that keeps it out of All was never in All, so deleting it from its last collection deletes it.
  Only the device it was captured on knows that. Another device is not told whether an item is in All when Drive is all it has to go by
  and All is not backed up. An item received without an `all` membership stays out of All until told `all` is on or its last collection is gone. Deleting from the last collection it knows of then only sends that removal, and the item stays in All there.
  The same when only this device's own clean-up took the item out of All. Grain items are never in All.
- Deleting a collection never deletes its items. One it was the last place of is in All again, on every device by the same rule: `all` is
  off, no other collection is left, and the collection was deleted after `all` was turned off.
- Undo works as today for every delete. Starred and locked items keep today's "unstar / unlock to delete" guard, for place deletes too.
- Quick Send items are not folders' items and keep their own rules.

**File actions change the file wherever it is:** star, rename, edit, protect, lock. The Starred view lists each file once.

- Being in All is a membership like any collection's (the `all` uid of section 1), stamped like the others. Locally it maps to today's
  "hidden from All" flag (hidden = not in All). Removing from All on one device removes it from All on the others when All syncs.
- Each place follows its own folder's rules: a file in shared "Work" and private "Personal" is seen in Work and never in Personal on other
  devices. A rename made while looking at it in Personal shows in Work on the other devices too, because it is the same file.
  If another device deletes the file while this device still holds it in a private place (a private collection, or All while All is private
  here), that private copy splits off as its own item with a new uid and only its private places, while the old uid becomes an ordinary
  deleted record. From then on, edits, stars, moves, collection deletes, or sharing again apply only to the copy and never revive the
  deleted item.
- Clearing old history (retention) only takes files out of All on this device, never out of collections, and never as a delete for
  other devices. A file that is then in no place is removed locally without a stamped delete.
- Phones show the same places and the same actions, including Delete everywhere.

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
- **Phones keep everything in All** (owner, 2026-12-22: Android and iPhone behave the same). Neither has a setting to clear old items. Computers keep their History limits.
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
  values differ, the joined collection gets **off** (also when they join over the local network): nothing ends up in Drive that one device kept out of it. That choice is stamped at
  the time of joining, so it wins everywhere.
- All joins the account's All by its own switches.
- If the device is already in a group of devices (joined by code or QR), those devices come along: they are the user's devices too.
- Each computer applies its own retention, and it never deletes another device's older items.

## 3. Switching to a different Google account starts fresh

When a device signs in to a Google account other than the one it last used:

1. **Warning first.** It says that everything on this device will be removed: All, every category including private ones and their
   files. It names the devices this device will leave, and how many changes have not reached another device yet.
2. **"Save a copy first"** (checked by default) writes one file with All, every category and their files to a folder the user picks
   (computers) or the Files app / Downloads (phones). Settings has "Restore from a copy", which replaces this device's data with the
   copy, while signed out or before syncing starts.
   A copy restores on the same kind of device (computer, Android, iPhone); the others refuse it with a clear message.
3. **Leave the old group.** The device publishes its signed removal to the old group (LAN and old Drive while access remains), then
   clears its Google access, as in CLOUD.md. On computers the removal goes over the local network. A device that was away keeps
   showing the computer until it learns of the removal.
4. **Wipe** the library, files, thumbnails, Drive bookkeeping, hub state and device-group records of this device. Settings that are
   not data (shortcuts, appearance, retention) stay.
5. **Join the new account** as a new device and take its data, as any fresh install does.

- Signing in again to the earlier account later is another switch: it starts fresh and gets that account's data back from Drive and its
  devices. Only what lived on this device alone (private categories, items never synced) is gone, which is what the copy is for.
- Two devices in one group signed in to different accounts cannot stay in one group. The second sign-in is a switch, with the warning.
- Cancelling at the warning keeps the previous sign-in and library. On Android, explicit sign-in or switching opens Google's account
  chooser. Renewing access uses the account already signed in.

## 3a. One group, one Google account

A paired group has one account, or none. Otherwise a device paired with both would carry one account's library into the other.

- Each device tells its group which account it is signed in to, as `accounts: {"<member id>": {"v": "<64 hex>"|null, "t": "<stamp>"}}` next to `members` in `/mesh/members`, `/peer/pair/join` and `/pair`, and in the
  hub's `members` message. `v` is the lowercase hex SHA-256 of `slipstream-account/1\n<Drive permission id>`, never the address or name. Null after signing out. The newest stamp per member wins and is passed on. Entries stamped more than a day ahead do not count (DEVICE_GROUP.md).
  A difference is a reason to call `/mesh/members`: the reply of `/mesh/session` carries `"accounts": "<SHA-256 of the lines <id> <t>\n sorted by id, live members only>"`.
- **The group's account** is the `v` with the oldest stamp among live members that are signed in. Refreshing or repeating sign-in to the current account keeps the stamp. Signing in after an explicit sign-out gets a new stamp.
- **Signing in to another account than the group's is a switch** (section 3), also on a device that was never signed in before. The warning then says that the user's other devices use a different Google account.
- **Pairing two devices or groups with different accounts is refused** before anything is merged: "These devices use different Google accounts. Sign in with the same one on both." A signed-out device can pair if its existing group has no conflicting account.
- **Two members that signed in to different accounts while apart:** when they learn of it, everyone sets aside the devices that are not on the group's account: no library, files, Quick Send, clipboard or hub key either way.
  They stay in the list with "Uses another Google account" and Remove. Nothing is deleted. It ends when the device signs in to the group's account, signs out, or is removed. The device that is set aside says the same and
  offers to sign in with the other account.
- A paired device that is not signed in keeps working on the local network. What it adds reaches Drive through a signed-in device, by the backup switches as usual.

## 4. Turning backup off for one collection

When "Back up to Google Drive" is turned off for a collection (or All), ask once:

- **Keep what's in Drive** (default): as today, nothing is deleted, new changes stop going to Drive and the hub.
- **Remove it from Drive:** the collection's record and the memberships of its items are removed from Drive state. Items that no longer
  belong to any backed-up collection are removed from Drive state too, and their files follow the 30-day unused-file rule of CLOUD.md.
  Nothing is deleted on any device.

"Remove it from Drive" reaches every device, because each one has its own files in Drive. It is a stamped collection field,
`drive_removed: {v: true, t}`, written after `cloud` in records and stamped with the same stamp as `cloud: {v: false, t}`. It counts
while `cloud` is off and `drive_removed.t >= cloud.t`, so any later change of the switch ends it. While it counts:

- records for Drive and the hub carry no name, colour, order or keys (records on the local network are complete);
- a row a device keeps from its previous Drive file loses its memberships in the collection, and leaves when none is left.

### Deleting the whole backup

- Signing out keeps All, every collection and the files stored on the device. Files stored only in Drive need a device with a copy
  or a later sign-in to an account that still has the backup. The device can still sync over the local network.
- Choose **Sign Out and Keep Backup**, **Delete Backup from Drive and Sign Out**, or turn off cloud backup and delete it while staying
  signed in. Deleting without signing out pauses Drive backup on this device until the user turns it back on.
- Stop this device's Drive transfers before deleting. If the deletion is interrupted, keep it pending for the same Google account
  and pause Drive backup on this device. The user can retry after reopening the app or signing in again to that account. Only sign out
  after the deletion succeeds. A computer can also automatically finish an interrupted deletion after restart.
- Delete the Slipstream backup objects owned by the account, including those in the Drive bin. The containing folder and unrelated
  files stay. No delete is sent to the library on any device.
- Other devices that still use the same Google account and have cloud backup enabled can back up their eligible collections and
  local files again. They use their existing backup settings. Signing in again on this device to the same account can also back up
  its local data again. An account switch keeps the two accounts' backups separate.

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

## 6. The hub and backup-off collections

- **Decided by the owner on 2026-12-22:** the hub follows "Back up to Google Drive", for All and for collections, as today. So with backup off, changes travel only
  over the local network.
  Relaying more would cost us money for every user.
