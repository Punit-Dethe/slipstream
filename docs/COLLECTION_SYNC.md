# Collection sync between your devices, contract v1

Collections are the part of Slipstream people keep, so they are the same on every paired computer **and** phone. Create,
rename, recolor, reorder or delete a collection, add, move, title, star, edit or delete an item in it, on any device, online
or offline: all of them converge without losing anything.

Builds on [DEVICE_SYNC.md](DEVICE_SYNC.md) (pairing, link, blobs) and extends [SHELF_SYNC.md](SHELF_SYNC.md) (phones). The same
clean-room rule applies: do not read CrossPaste's source.

> Phones that support [DEVICE_GROUP.md](DEVICE_GROUP.md) are full members. They use
> the library endpoints and keep their own stamps and one cursor per computer.

## Model

- With several computers there is no single source of truth. Every computer holds a full copy and **merges**. The result must
  not depend on the order, repetition or route of delivery.
- **Older phones keep talking to the computer they are paired with.** Their edits are applied there as today, then travel on to the other
  computers; changes from other computers reach the phone through the normal `/shelf/changes`. Computers pass on what
  they receive, so three or more don't all need to see each other.
- Synced on the local network: shared collections and every item in at least one of them, with title, star and shared memberships.
- Private collections, concealed secrets, protected items, History and Quick Send are outside collection sync.
- Protecting a synced item, or turning it into a concealed secret, withdraws it from the other devices, as it does for phones today.
- Thumbnails, link previews and file locations are local and rebuilt on each computer.

## Identity

- Collections and items get a `sync_uid`: 128-bit random hex for collections, and for items the existing id when it has the globally unique form
  (`it-<seq>-<12 hex>`), otherwise random. Local ids never change, so phones are unaffected.
- Clip feed entries carry the item's `uid`, so an item that was first received as a clip and is later put in a collection on the source
  updates the same item here.
- **First merge.** An unknown collection can match one unambiguous local shared collection by its current name (trimmed,
  case-insensitive). A distinct local identity already recorded on any replica prevents a match by name. An item with an unknown uid and the same content in the same collection is the same item. Both sides keep the smaller
  uid and remember the other as an alias, so every computer ends up with the same choice and old references still resolve.
- "The same content" means what both items hold now. `keys` also remember earlier content and must not match by it: text that was saved,
  edited and then saved again in its original form is two items.
- **Received aliases always apply**, also to collections that are kept side by side here: another device has already joined them, and
  refusing would leave the devices different for good. In `sources` the greater uid wins per device, so the order of exchange does not matter.
- Items can arrive before their collection, also when that collection then joins a local one. They wait and appear with it. Items with
  the same key become one when their collections do.

## Versions and merging

- A change is stamped with a hybrid logical clock `<ms, 12 hex>-<counter, 4 hex>-<first 16 hex of device id>`, which compares as text.
  Receiving a stamp advances the local clock. Stamps more than 24 h ahead of local time are applied but don't advance it.
- A local change is stamped with the clock, but at least one counter step after the newest stamp the same object already has in any
  field. So a user's action always beats what that device had already seen, and a device whose clock ran years ahead cannot leave
  things that nobody can edit or delete. This does not move the clock itself.
- Only a user's action stamps a field, with the time of that action, and only the fields it changed. Adding an item to another
  collection stamps that membership and nothing else; stamping the rest again would let an outdated copy beat a newer edit made elsewhere.
- Edits to an item that has left all shared collections are still recorded with their time, but are sent only once it is in a
  shared collection again. Until then a page carries only its memberships and delete fields.
- Newest stamp wins **per field**, so renaming on one computer and recoloring on another keeps both:
  - collection: `name`, `color`, `order`, `deleted`, `cloud`
  - item: `content` (kind, text, formats, file hash, name, size, mime), `title`, `favorite`, `deleted`, and one per membership
    `(collection, present)`
- An item change newer than the item's delete brings it back (an edit is never lost to an older delete). For a collection, a newer name or color edit brings it back.
- Deleting a collection removes the collection, never its items: they fall back to History on each computer, as today.
- An item with no shared collection left leaves collections everywhere and follows normal History rules. Local retention or clearing
  History never counts as a delete for other devices.
- `order` is a sparse number; equal numbers are ordered by uid.
- Local writes are stamped by the store itself (triggers, like `rev` today) so no write path can forget. Applying a remote change writes
  the remote stamps and still bumps `rev`, which is what carries it on to phones and further computers. A change
  that alters nothing must not bump `rev`; that is what ends the echo.
- Delete records for computers are kept for 365 days. A computer that was away longer merges a full snapshot; it may bring old items back,
  and never deletes anything.

## Wire

- `GET /lan/v1/peer/library?since=<cursor>` → `{"v":1,"cursor":"…","full":bool,"more":bool,"collections":[…],"items":[…]}`, at most 500
  objects, collections before the items that use them. Cursor, epoch and paging work as in `/shelf/changes`, except that `full`
  means "merge everything", never "drop your copy". Deletes are ordinary objects with `deleted`.
- `POST /lan/v1/peer/library` with the same page → `{"cursor":"…","want":["<sha256>",…]}`, for a receiver that cannot dial the source.
- `PUT /lan/v1/peer/blob/<sha256>?size=N&offset=N` (`item=<uid>` optional, never `seq`) sends a wanted file; answers as in
  DEVICE_SYNC.md. A hash missing from `want` proves nothing: the file can be over that computer's limit or its collection private there.
  Before a phone lets go of its only copy, it uploads the file or gets a `200`/`206` for `GET …/blob/<sha256>?item=<uid>&offset=<size-1>`.
- The feed poll answer and its wait also cover the library: it includes `"library":"<tip>"`, and a changed tip ends the wait.

```json
{"uid":"…","name":{"v":"Ideas","t":"<stamp>"},"color":{"v":"#A1B2C3","t":"…"},"order":{"v":3000,"t":"…"},"deleted":{"v":false,"t":"…"},"cloud":{"v":false,"t":"<stamp>"}}
{"uid":"…","content":{"v":{"kind":"text|link|color|image|file","text":"…","formats":{…},"name":"…","mime":"…","size":1,"sha256":"…"},"t":"…"},
 "title":{"v":null,"t":"…"},"favorite":{"v":true,"t":"…"},"in":{"<collection uid>":{"v":true,"t":"…"}},"deleted":{"v":false,"t":"…"},
 "origin":"Pixel 8","app":"Firefox","created":1764849000000}
```

- Inline text and blob rules are the feed's. Collection files come from `GET /lan/v1/peer/blob/<sha256>?item=<uid>`.
- Text-like items appear at once. An item with a file appears when its file is complete; until then it is pending and retried on every
  connection, and other items don't wait for it. Files above `max_file_mb` are not sent.

## Settings and permissions

Each collection has two switches on computers and phones:

- **Sync with your devices** defaults on and is local to this device. When off, the collection is private. Its records and
  membership changes stop going out by any route, apart from deletes and protections (rule 1 below), and incoming changes to it are ignored. Other devices keep their copies.
  A collection created private never appears elsewhere. On computers, the Grain dictation collection identified by
  `meta.grain_category` is created private. Upgrading makes the existing Grain collection private once, so a later user
  decision to share it survives restarts. Show a lock and the footnote “Only on this device. Your other devices keep what they already have.”
- **Back up to Google Drive** defaults on and applies to all your devices. A missing `cloud` field means on for a collection
  without a recorded value. A page without the field leaves an existing explicit value alone. Like `name` and `color`, the newest
  stamp wins. Only a user changing the switch stamps it. Older apps can ignore the field. A cloud change alone does not revive
  a deleted collection. Disabling local sync disables this control without changing its stored value.
- With backup off, the shared collection record still travels over the local network, Drive and the hub. Its items and memberships
  travel only directly over the local network. An item also in a cloud-on shared collection can travel through Drive and the hub
  with only the cloud-on shared memberships. An item whose only shared memberships are cloud-off sends no content, file or
  thumbnail through either cloud route; it sends a record only for the membership changes and deletes in the rules below.
  Turning backup off deletes nothing locally, remotely or in Drive. A missing row or membership on a cloud route never counts as a
  deletion. Turning backup on again makes the current items eligible for cloud sync.
  Show a crossed-out cloud and the footnote “Syncs only over your Wi-Fi. What's already in Google Drive stays there.”

### What each device sends

Computers, Android and iPhone follow these rules exactly. A route is the local network, Drive or the hub. A collection is
allowed on a route when it is shared on this device, and for Drive and the hub also cloud-on. The merge rules above do not
change: newest stamp wins per field, a `cloud` tie goes to true, a missing `cloud` means on.

1. **Deletes and protections always reach Drive and the hub.** When an item that may already be in Drive, or was sent over the
   hub, is deleted or protected, send a bare record: its uid and its `deleted` or `withdrawn` stamp, no content and no
   memberships. This holds even when all its collections are backup-off or private. Drive never keeps an old row of a deleted
   or protected item. The local network keeps the private rule: there the delete waits until sync is turned back on (rule 6).
2. **Leaving the last allowed collection sends the removal.** When an item loses its last membership allowed on a route, send
   a record with only the membership changes (`{"<collection>": false}` with their stamps), no content. An item is withheld
   from a route entirely only when it has nothing left to send there.
3. **One current Drive file per shard.** A device keeps the rows it withholds one by one: the next write of a shard carries
   the previous row of each withheld item or private collection unchanged, minus what rules 1 and 7 drop. It never keeps a
   whole superseded shard file.
4. **Changes made while a collection is private are recorded.** Removing an item from a private collection or deleting it is
   stamped like any other change, and sent when “Sync with your devices” is turned back on.
5. **Incoming edits and deletes to an item that is only in private collections on this device are ignored.**
6. **Turning “Sync with your devices” back on reads again first.** The device first reads again from every route: a full pull
   from each computer on the network and a re-merge of Drive. Then it restamps the collection's name, colour, order and current
   memberships. It never restamps `cloud`. Computers restamp after those reads finish, or after two minutes at most.
7. **Mixed items.** An item in a backup-on and a backup-off collection keeps only its backup-on memberships in Drive. A
   republish drops an old backup-off membership. A check whether Drive already has an up-to-date row ignores withheld
   memberships.
8. **Making a collection private deletes nothing in Drive.** Its collection record and its items stay there (rule 3).
   A private collection still takes the backup switch (`cloud`, `drive_removed`) from other devices, and nothing else, so
   “Remove it from Drive” chosen elsewhere also clears what this device wrote.
9. **Devices without these switches ignore `cloud`.** See CLOUD.md.

- `device_sync.collections` (default true) and, per paired computer, `sync_collections` (default true, both directions). Both are independent of the
  clipboard switches: collections can sync while live clipboard is off. `hello` carries `"collections":bool`; both sides must agree.
- `GET /api/peers` reports `sync_collections` and `peer_collections` per computer; `POST /api/peers/<id>` accepts `sync_collections`.

## Phones

Full-member phones pull and push changes through any reachable computer. Each phone keeps
its own stamps, aliases, and per-computer cursor. A phone can fetch a file when needed from
any computer that has it. A computer answers a library POST with the hashes it still needs.
The endpoints below remain available to older apps.

- `/shelf/changes` items gain `"categories":["…"]`, all shared collections the item is in. `category` stays for older phones (the primary one,
  or any shared one when the primary is private). Adding or removing a secondary membership is a change phones must receive.
- `POST /shelf/items/{id}/update` also accepts `"add_category"` and `"remove_category"`. Older computers ignore them, so `hello` reports
  `"multi_category":true`.

## Must hold (tests)

Randomised runs with three computers and a phone, random edits, partitions, duplicate and reordered delivery, clock skew and
restarts: after everyone has exchanged everything, all computers have identical collections and items, no item was lost except by an explicit
delete, and traffic stops.

## Merge and storage decisions

- A delete is stamped independently of the other fields. A newer content, title, star or
  membership change revives an item. A newer name or color change revives a collection.
  Membership edits never change the collection's own clock. An item added to a concurrently
  deleted collection falls back to History until another shared membership applies.
- A collection renamed before group contact matches its current name. If Ideas is renamed
  to Work and a new Ideas is created, another matching Ideas joins the current Ideas. Names have
  no uniqueness constraint. Collections already kept side by side on a replica carry distinct
  local identities. When a name is ambiguous, replicas keep the collections.
  Seeded collections participate in the same rule. Built-in shelf tabs stay local. A computer
  keeps its Grain routing through a rename or alias. Recreating Grain after deletion gets a new uid.
- Matching, aliases and field stamps are independent of local row ids. Legacy ids keep their
  local value and get a random uid. A History clip with the same feed uid is promoted in place.
  Even after leaving shared collections, a History row follows local retention. Undo cancels a
  staged delete before it reaches the store. Clear History and retention do not write computer
  delete records.
- An unreadable file never becomes a deletion. Pending metadata survives a restart, and a
  completed transfer is checked before it can replace a visible payload. A sender may advertise
  the metadata of a file beyond a peer's transfer limit. The blob endpoint enforces the cap.
- A local private toggle leaves other devices' copies alone and holds back that category's
  membership fields until sync is turned back on. A protect or conceal transition is a relayed withdrawal. Its
  separate `withdrawn` field keeps stale edits from reintroducing the payload while the item is
  protected. Unprotect writes a newer withdrawal field with `false`. Other devices may retain a
  local file referenced by a private item.
- Each database session records its starting and ending library revision. Older cursors stay
  incremental across an ordinary restart. A backup that lacks a later session or ended before a
  cursor's revision forces a merge snapshot, even if new writes have since passed that revision.
  Closed sessions age out with the computer delete records. The HLC continues from the stored
  time and accepts in-window peer time after a restore or a backward clock adjustment. A
  far-future stamp wins its field without moving the receiver's clock forward.
- Library v1 pages can include `aliases`, `keys` (unambiguous normalized names), `sources` (local collection identities), `meta_t` (creation
  metadata stamp), and `withdrawn`. Deletes and withdrawals can omit payload fields. A receiver
  keeps fields for unknown category uids until the category arrives. This also covers revisions
  that move across a snapshot boundary while it is being paged.

The [shared merge fixtures](fixtures/collection_merge.json) contain a starting page, an
ordered list of received pages, and the expected retained fields and HLC state for each case.
Use replica id `01234567890123456789012345678901` and initialize the fixture clock at zero and apply the starting page before the trace. The Rust
store also verifies the counts of projected collection, visible item, and History rows.
