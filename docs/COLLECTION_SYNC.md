# Collection sync between computers, contract v1

Collections are the part of Slipstream people keep, so they are the same on every paired computer **and** phone. Create,
rename, recolor, reorder or delete a collection, add, move, title, star, edit or delete an item in it, on any device, online
or offline: all of them converge without losing anything.

Builds on [DEVICE_SYNC.md](DEVICE_SYNC.md) (pairing, link, blobs) and extends [SHELF_SYNC.md](SHELF_SYNC.md) (phones). The same
clean-room rule applies: do not read CrossPaste's source.

> **Phones** that support [DEVICE_GROUP.md](DEVICE_GROUP.md) are full members: they use `/peer/library` with their own stamps and merge by
> these rules. The phone-specific parts below apply to older phone apps.

## Model

- With several computers there is no single source of truth. Every computer holds a full copy and **merges**. The result must
  not depend on the order, repetition or route of delivery.
- **Phones keep talking to the computer they are paired with.** Their edits are applied there as today, then travel on to the other
  computers; changes from other computers reach the phone through the normal `/shelf/changes`. Computers pass on what
  they receive, so three or more don't all need to see each other.
- Synced: shared collections and every item in at least one of them, with title, star and all memberships.
- Not synced: private collections (a choice made per computer: the collection stays here, stops sending and ignores incoming
  changes; other computers keep their copy), concealed secrets and protected items, History, Quick Send.
- Protecting a synced item, or turning it into a concealed secret, withdraws it from the other devices, as it does for phones today.
- Thumbnails, link previews and file locations are local and rebuilt on each computer.

## Identity

- Collections and items get a `sync_uid`: 128-bit random hex for collections, and for items the existing id when it has the globally unique form
  (`it-<seq>-<12 hex>`), otherwise random. Local ids never change, so phones are unaffected.
- Clip feed entries carry the item's `uid`, so an item that was first received as a clip and is later put in a collection on the source
  updates the same item here.
- **First merge.** A collection with an unknown uid and the same name (trimmed, case-insensitive) as a local shared one is the same
  collection. An item with an unknown uid and the same content in the same collection is the same item. Both sides keep the smaller
  uid and remember the other as an alias, so every computer ends up with the same choice and old references still resolve.

## Versions and merging

- A change is stamped with a hybrid logical clock `<ms, 12 hex>-<counter, 4 hex>-<first 16 hex of device id>`, which compares as text.
  Receiving a stamp advances the local clock. Stamps more than 24 h ahead of local time are applied but don't advance it.
- Newest stamp wins **per field**, so renaming on one computer and recoloring on another keeps both:
  - collection: `name`, `color`, `order`, `deleted`
  - item: `content` (kind, text, formats, file hash, name, size, mime), `title`, `favorite`, `deleted`, and one per membership
    `(collection, present)`
- An item change newer than the item's delete brings it back (an edit is never lost to an older delete). For collections, only a change to
  the collection itself (name, color) does; adding an item to it does not.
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
- The feed poll answer and its wait also cover the library: it includes `"library":"<tip>"`, and a changed tip ends the wait.

```json
{"uid":"…","name":{"v":"Ideas","t":"<stamp>"},"color":{"v":"#A1B2C3","t":"…"},"order":{"v":3000,"t":"…"},"deleted":{"v":false,"t":"…"}}
{"uid":"…","content":{"v":{"kind":"text|link|color|image|file","text":"…","formats":{…},"name":"…","mime":"…","size":1,"sha256":"…"},"t":"…"},
 "title":{"v":null,"t":"…"},"favorite":{"v":true,"t":"…"},"in":{"<collection uid>":{"v":true,"t":"…"}},"deleted":{"v":false,"t":"…"},
 "origin":"Pixel 8","app":"Firefox","created":1764849000000}
```

- Inline text and blob rules are the feed's. Collection files come from `GET /lan/v1/peer/blob/<sha256>?item=<uid>`.
- Text-like items appear at once. An item with a file appears when its file is complete; until then it is pending and retried on every
  connection, and other items don't wait for it. Files above `max_file_mb` are not sent.

## Settings and permissions

- `device_sync.collections` (default true) and, per paired computer, `sync_collections` (default true, both directions). Both are independent of the
  clipboard switches: collections can sync while live clipboard is off. `hello` carries `"collections":bool`; both sides must agree.
- `GET /api/peers` reports `sync_collections` and `peer_collections` per computer; `POST /api/peers/<id>` accepts `sync_collections`.

## Phones

- `/shelf/changes` items gain `"categories":["…"]`, all shared collections the item is in. `category` stays for older phones (the primary one,
  or any shared one when the primary is private). Adding or removing a secondary membership is a change phones must receive.
- `POST /shelf/items/{id}/update` also accepts `"add_category"` and `"remove_category"`. Older computers ignore them, so `hello` reports
  `"multi_category":true`.

## Must hold (tests)

Randomised runs with three computers and a phone, random edits, partitions, duplicate and reordered delivery, clock skew and
restarts: after everyone has exchanged everything, all computers have identical collections and items, no item was lost except by an explicit
delete, and traffic stops.
