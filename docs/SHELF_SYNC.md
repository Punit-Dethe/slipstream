# Shared shelf categories (phone ↔ PC sync), contract v1

Shelf categories are **shared** with the paired Cloudwind phone by default: the phone mirrors every shared category and
its items, and can add, star, move and delete items and create, rename, recolor and delete categories. The PC is the
single source of truth. Phone edits are requests the PC applies in the order they arrive (last write wins), through the
same code paths the PC shelf uses, so they appear on the PC immediately. Categories can be made **private** (PC only).

Not synced: History (the raw clipboard stream) and Quick Send items that are not in a category (Quick Send to the phone
has its own queue, [PHONE_OUTBOX.md](PHONE_OUTBOX.md)). Shelf mutations, attachments, thumbnails, and changes all
transfer over LAN. Android shares enter through **Add to category**, with a **New category** option. Pending edits
are kept on the phone until the PC is reachable.

PC code: `crates/cloudwind-shelf-core/src/sqlite/sync.rs` (store: revisions, tombstones, triggers) and
`crates/cloudwind-agent/src/shelf_sync.rs` (HTTP-independent handlers; `lan.rs` only routes `/lan/v1/shelf/*`).

## Transport

Same as `/lan/v1/hello`: HTTPS with the pinned PC certificate and `Authorization: Bearer <per-device LAN token>` on every
request (or the legacy shared-key HMAC token for pre-upgrade phones; `401 {"error":"unauthorized"}` for unknown tokens,
`401 {"error":"device_revoked"}` for unpaired phones). Bodies are JSON (`Content-Type: application/json`) unless noted;
both sides ignore unknown fields. Errors are `{"error":"<code>"}`.

The phone sends `X-Cloudwind-Device-Name: <URL-encoded name>` on **every** LAN request. The PC records the latest value
(control characters removed, at most 64 characters) on that phone's pairing record (and `shelf.db`) and shows it in Settings, on the Shelf's phone chip, and as the source of phone-added items.
Authenticated LAN responses include `X-Cloudwind-Pc-Name: <URL-encoded PC name>` so PC renames reach the phone without
extra round trips.

## Objects

Category:

```json
{"id":"cat-1f0c…","name":"Ideas","color":"#A1B2C3","order":3,"updated":1764849000123}
```

- `id`: opaque string. Categories made on the PC have slug ids (`cat-prompts`); categories made on the phone get
  `cat-<16 hex>`. A PC slug can be reused after a delete (see *Deletes*).
- `color`: `#RRGGBB` (uppercase) or `null`. `order`: ascending sort order. `updated`: Unix ms of the last change.

Item:

```json
{"id":"it-000000000042-9f3a1c0b7e21","category":"cat-…","kind":"text","text":"hello","title":null,"url":null,
 "color":null,"name":null,"mime":"text/plain","size":5,"favorite":false,"source":"Phone (Pixel 8)",
 "created":1764849000000,"updated":1764849000123,"has_file":false,"has_thumb":false}
```

| kind | fields |
| --- | --- |
| `text` | `text` (inline, see below), `mime` `text/plain` |
| `link` | `url`, and `text` = the URL; `title` = page title if the PC fetched link previews |
| `color` | `color` `#RRGGBB` or `#RRGGBBAA`, and `text` = the same string |
| `image`, `file` | `name`, `mime`, `size` (bytes), `has_file: true` |

- The PC never sends `code` (it has no code kind; see *Adding items*). **PC video items are sent as `file`** with a
  `video/*` `mime`.
- `size`: file size, or UTF-8 byte length of the text.
- Text up to 64 KiB is inline. Longer text is cut (at a character boundary) to at most 65,536 bytes and has
  `has_file: true`; the full text comes from the file endpoint.
- `source`: the source app for PC clipboard items, `"Phone (<device name>)"` for phone-added items, the sender for
  Quick Send items, `null` for things made on this PC without a known app.
- `created`: Unix ms (second precision). `updated`: Unix ms of the last change the phone can see.
- `has_thumb`: the PC has a thumbnail (images, videos, files the shell can preview) or a link preview image.
- Ids are opaque. New item ids are `it-<seq>-<12 hex>` and unique across devices; items created before this version
  keep `it-<seq>`.

## Endpoints

### `GET /lan/v1/shelf/changes?since=<cursor>&wait=<0..25>`

```json
{"v":1,"cursor":"<opaque>","full":false,"more":false,
 "categories":[…],"items":[…],"deleted":{"categories":["…"],"items":["…"]}}
```

- No `since` (or one the PC cannot answer: from another database, older than the tombstone window, malformed): a
  **full snapshot**, `full: true`. The phone must drop its mirror and rebuild it from this page and the pages that follow.
- Otherwise only what changed after `since`. Each object is sent in its **current** state; an id appears at most once
  per page; apply `deleted` and the upserts in any order.
- `categories` / `items`: only shared categories and items in them. Moving a shared item to History or into a
  private category can remove its previous shared membership. Making a collection private stops sending updates about it.
  A delta omits items with a previously shared membership in that collection because legacy phones replace the whole
  membership list from each item. A legacy full snapshot still rebuilds the mirror using the shared collections it receives.
- Paging: at most 500 entries (categories + items + deletes; a full snapshot's first page carries every shared category
  on top). `more: true`: call again **immediately** with the returned `cursor` (with `wait=0`). Within a sync, a
  category always arrives no later than its items.
- `wait=N`: long-poll. If nothing changed, the PC holds the request up to N seconds (clamped to 0..25) and answers as soon
  as something changes, or with an empty delta and the same cursor on timeout. At most 4 polls wait at once; further
  polls answer immediately (like the outbox).
- Store the cursor only after the page has been applied.

### `GET /lan/v1/shelf/items/{id}/file` and `/thumb`

- `/file`: the file's bytes with its `Content-Type`, or the full text (`text/plain; charset=utf-8`) for text-like items.
  `Range: bytes=N-` → `206` with `Content-Range: bytes N-(size-1)/size` and exact `Content-Length`; a start at or beyond
  the size (or any other Range form) → `416` with `Content-Range: bytes */size`. No compression, no chunking.
- `/thumb`: a PNG or JPEG thumbnail (`Content-Type` says which), or 404 if there is none yet. Thumbnails are generated
  in the background, so `has_thumb` may turn true in a later change.
- 404 for unknown ids and for anything not visible to the phone (private, History).

### `POST /lan/v1/shelf/items` — add an item

Text, link, color, code:

```json
{"client_id":"<uuid>","category":"<id>","kind":"text|link|color|code","text":"…"}
```

`code` is stored (and later reported) as `text`. `link` is trimmed. `color` accepts `#RGB`, `#RRGGBB`, `#RRGGBBAA`
(400 `bad_color` otherwise). Empty text → 400; text over 1 MiB → 413.

File / image: raw body, `Content-Type` = the file's MIME type, `Content-Length` required (411 without it), query
`?client_id=<uuid>&category=<id>&kind=file|image&name=<URL-encoded file name>`. The PC streams the body into its shelf
folder (temp file → rename; a body shorter than `Content-Length` leaves nothing behind and answers 400
`length_mismatch`). Limits match the PC's own shelf copies: images up to 64 MiB, other files up to 50 MiB (413
`too_large`, checked before reading). The kind is derived from the MIME type / extension.

Response 200: the item. 404 `unknown_category`, 403 `private_category`. **Idempotent by `client_id`**: a retry returns
the same item (200) without storing the body again. (If the item was deleted on the PC in between, a retry adds it
again.) Phone items land in the category with source `Phone (<device name>)` and show up on the PC shelf at once.
They are **not Quick Send items**: they are stored in the shelf folder (not the Quick Send `Temp` folder), never
expire, and use the same lane as a file dropped onto a category on the PC, so they don't appear in the Quick Send
tab, its badge, or the Quick Send arrival auto-reveal. Quick Send from the phone keeps using `PUT /lan/v1/file/…?delivery=quick`.

### `POST /lan/v1/shelf/items/{id}/update`

`{"favorite":true?,"category":"<id>"?}` → 200 item. 404 `not_found` if the item is not visible to the phone,
404 `unknown_category` / 403 `private_category` for the target. Temporary Quick Send IDs are private to the PC.
On the PC, **Save to device** exports to the configured Received folder (Downloads by default).
The export leaves the Quick Send timer intact and records a saved tick for that item. Dropping on All or a collection creates a library copy.
Stars are available on library items. When the PC drops a Quick Send item on a shared collection,
the library copy has its own ID and syncs
like any other library item.

### `POST /lan/v1/shelf/items/{id}/delete`

204, idempotent. Deletes only items the phone can see; ids of private, History or unknown items answer 204 and change
nothing. Files the shelf owns are removed with the item; Quick Send drops are removed through their drop store.

### `POST /lan/v1/shelf/categories`

`{"client_id":"<uuid>","name":"…","color":"#RRGGBB"?}` → 200 category, idempotent by `client_id` (the retry returns
the category created the first time). New categories are shared and go last.

### `POST /lan/v1/shelf/categories/{id}/update`

`{"name":"…"?,"color":"#RRGGBB"|null?}` (`null` clears the color; absent = unchanged) → 200 category.
404 `unknown_category` for unknown or private categories.

### `POST /lan/v1/shelf/categories/{id}/delete`

204, idempotent (unknown ids → 204; private → 404). **Deleting a category keeps its items**: they become uncategorized
on the PC (back in History or Quick Send, under that lane's normal retention again) and are reported to the phone as
deleted. This is also what the PC shelf's category delete does (`ShelfApi::delete_category`); before this change the PC
had no way to delete a category.

## Semantics

- **Conflicts**: none to resolve on the PC. Requests are applied in arrival order; the next `changes` returns the
  result. An edit to something that is gone or private fails (404/403) or is a no-op (delete); the phone should drop
  its local copy then and resync.
- **Offline edits on the phone**: queue them and send them in order once the PC is reachable, then pull `changes`.
- **Revisions and cursor**: every write the phone can see bumps one database-wide counter and stamps the row with it
  (SQLite triggers on `items` and `categories`, so every PC write path is covered). The cursor is opaque to the phone
  (`<random database epoch>.<revision>`, or an internal paging token while a multi-page full snapshot is in progress);
  writes and reads share one connection lock, so pages are consistent and nothing is missed or repeated.
- **Deletes and tombstones**: deleting a visible item or shared category — or one that was previously visible before
  being hidden (moved to History/private or its category made private) — leaves a tombstone. Tombstones are kept for
  **30 days**; a phone whose cursor is older than the newest pruned tombstone gets `full: true`. A category recreated
  with the same id is sent as a live category, not as deleted.
- **Private categories**: `shared = false` keeps a category and its memberships on the PC. Making a category
  shared again sends its current records. Full-member phones merge snapshots and retain their copies of private collections.
  See [Collection sync](COLLECTION_SYNC.md).

## PC side: private toggle and settings

- `ShelfApi::category_shared(id)`, `ShelfApi::set_category_shared(id, shared)`, `ShelfApi::delete_category(id)`
  (default methods; the agent implements them). The desktop app should show a "Private (don't sync to phone)" toggle in
  the category menu.
- Local API (same loopback Host / no-Origin check as every local API endpoint):
  - `GET /api/shelf/categories` → `{"categories":[{"id","name","color","order","shared"}]}`
  - `POST /api/shelf/categories/{id}/shared` with `{"shared":false}` → `{"id","shared"}` (404 unknown, 400 bad body).

## Database (schema v3, migrated automatically)

- `categories`: `shared` (default 1, so existing categories are shared), `color`, `rev`, `updated_ms`, `client_id`
  (unique when set).
- `items`: `rev`, `updated_ms`, `sync_touch` (internal: re-announces items when their category's sharing changes);
  index on `rev`.
- `sync_state` (one row: `rev`, random `epoch`, `floor` = newest pruned tombstone) and `sync_tombstones`
  (`rev`, `kind`, `id`, `deleted_ms`).
- Migration gives existing categories and categorized items their first revisions (categories first) and
  `updated_ms = created_at`. The phone's name is in `meta` under `phone.device_name`; phone-added items carry
  `external_id = phone:<client_id>`.

## Privacy

The PC never logs item contents or file names for sync requests. Private categories never leave the PC. Requests
without the LAN token are refused before any shelf code runs.
