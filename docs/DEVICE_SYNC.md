# Device sync (PC ↔ PC clipboard), contract v1

> Membership, joining and authentication are defined by [DEVICE_GROUP.md](DEVICE_GROUP.md), which wins over the token and per-pair
> parts below (`token-i2a`/`token-a2i`, stored bearer tokens, `/peer/unpair`).

Copy on one computer, paste on another. Windows, macOS and Linux Slipstream installs on the same LAN find each other,
pair with a 6-digit code and share new clipboard items in real time. No server, no account.

The behaviour is modelled on CrossPaste (real-time fan-out, reconnect catch-up, per-device permissions). **CrossPaste is
AGPL-3.0 and Slipstream is MIT/Apache-2.0: match behaviour from this document only. Do not read its source while
implementing, and never copy or translate it.** The wire protocol is our own and not compatible with CrossPaste.

## Scope

| Synced PC ↔ PC | Never synced |
| --- | --- |
| New clipboard captures: text, rich text (HTML/RTF), links, colors, images, files | Secrets and concealed items, protected items, anything from an excluded app or while capture is paused |
| Quick Send to a chosen computer | Clips received from another device are not passed on |
| Shared collections and their items ([COLLECTION_SYNC.md](COLLECTION_SYNC.md)) | History edits and deletes, private collections |

Unchanged: shelf, phone collections ([SHELF_SYNC.md](SHELF_SYNC.md)), phone Quick Send
([LAN_PROTOCOL.md](LAN_PROTOCOL.md)), Paste Stack, Grain. Phones do not capture or receive the live clipboard.

Priorities, in order: correctness, runtime memory (an unpaired install must cost almost nothing), latency, binary size.
No async runtime; blocking threads with small stacks, as in `lan_http.rs`. Shared logic is platform-agnostic; only OS
calls sit behind `cfg`. Never log clip contents, file names, codes or tokens.

## Identity and discovery

- A computer's **device id** is the lowercase hex SHA-256 of its LAN certificate (the fingerprint phones already pin).
- mDNS service `_slipstream._tcp.local.`, instance `slipstream-<first 12 hex of id>`, SRV port = LAN port, A records =
  the same filtered private IPv4 list as `/hello` `addrs`. TXT: `v=1`, `id=<64 hex>`, `n=<name, UTF-8, at most 63 bytes,
  cut at a character boundary>`, `os=windows|macos|linux`.
- Advertise while the LAN server runs (phones use it too). Browse only while a desktop peer is paired or the Devices page
  / a pairing is active. Re-announce after a name, address or port change. An unavailable mDNS socket is not fatal:
  report `discovery:"unavailable"` and keep using stored addresses and manual addresses.
- mDNS data is a hint. An endpoint is used only after TLS succeeds with the pinned id.
- Phones match `id` against their pinned fingerprint and use the advertised address before falling back to the subnet scan.

## Pairing

> Replaced by [ADD_DEVICE.md](ADD_DEVICE.md). Kept for the SPAKE2, MAC and key derivation details it refers to.

Initiator **I** picks a nearby computer (or types an address); acceptor **A** shows a 6-digit code; the user types it on I.
All calls are I → A over TLS pinned to A's id (for a typed address: the id presented on the first connection, then fixed).

1. `POST /lan/v1/peer/pair/start` `{"v":1,"id","name","os","port"}` → `200 {"v":1,"session":"<32 hex>","name","os","expires_in":120}`.
   A generates the code and shows it. `409 pairing_busy` if another session is active, `429 pairing_locked` when limited.
2. `POST /lan/v1/peer/pair/exchange` `{"session","msg":"<base64 SPAKE2 message>"}` → `{"msg":"<base64>"}`.
3. `POST /lan/v1/peer/pair/confirm` `{"session","mac":"<base64>"}` → `{"mac":"<base64>"}`, or
   `403 {"error":"wrong_code","attempts_left":N}`. I must check A's MAC before trusting A.
   A repeated correct confirm within the session returns the same answer (lost-reply retry) until the pair is revoked.
4. `POST /lan/v1/peer/pair/cancel` `{"session"}` → `204`. Either screen can cancel.

- SPAKE2 (`spake2` crate, Ed25519 group), password = the code. Identities: initiator `slipstream-peer/1|i|<I id>`, acceptor
  `slipstream-peer/1|a|<A id>`; I uses the id it *saw* in TLS, A uses its *own* id, so a man in the middle fails.
- Keys, all 32 bytes: `HMAC-SHA256(K, label || 0x00 || session)` with labels `confirm-i`, `confirm-a`, `token-i2a`, `token-a2i`.
  The session is its 32 ASCII lowercase hex characters. `mac = HMAC-SHA256(confirm-x, SHA-256(I id || A id || msg I || msg A))`,
  using concatenation without separators, ids as ASCII lowercase hex and raw SPAKE2 messages. Compare MACs in constant time.
- Pair payloads use standard padded base64 for SPAKE2 messages and MACs. Each derived token is encoded as 64 lowercase hex
  characters for the bearer header. The tokens are never sent during pairing.
- Limits: code lives 120 s; one exchange per attempt, 5 attempts per session; one session at a time; 5 incoming starts across
  the network per rolling 10 minutes. After 10 wrong codes overall, refuse until someone opens the Devices page on A.
  Opening starts a 15-second browse lease. Polling extends that lease, and a new lease clears the wrong-code lock.
  Identical retries of an in-flight exchange return the same exchange reply. An expired session returns `410 expired`.
- Codes and key material are zeroized when the session ends.

Peers are stored in `<state_dir>/peers.json`, with the same file protection as the LAN private key:
`id, name, os, addresses (last good first, at most 8), port, inbound token hash, outbound token, allow_send, allow_receive, sync_collections,
paired_at, last_seen`. Phone and peer tokens are separate: a phone token never works on `/peer/*`, and a peer token never
works on phone routes unless a route below says so. Pairing again with a known id replaces the record.

## Connection

Every request after pairing uses `Authorization: Bearer <token>`. The receiver looks up the peer from the inbound token hash and
uses that record as the caller's identity. Outgoing connections pin the destination's TLS certificate and verify its handshake signature.

- `POST /lan/v1/peer/hello` `{"v":1,"name","os","port","addrs":[…],"accepts":bool,"sends":bool,"collections":bool,"feed_cursor":"…"|null}`
  → the same object for the answering side. `accepts`/`sends` are the caller's current permissions towards the callee,
  including the master switch. `feed_cursor` is how far the caller has received from the callee.
- One link thread per peer, only while sync is on. States: `connecting`, `connected`, `offline`, `needs_pairing`
  (`401`, or the id no longer matches at every address), `incompatible` (`v` not supported), `paused` (sync off).
- Address order: fresh mDNS, last good, remaining stored. Connect timeout 1.5 s for the first, then race the rest.
- While connected, the feed long poll is the heartbeat. Without a poll for clipboard or collection activity, say hello every 60 s.
- Retry after failure: 0.5 s doubling to 60 s, with jitter. Retry **immediately** when mDNS resolves the peer, the local
  address set changes, the machine wakes, or the peer contacts us.
- One-way networks (firewall): a peer that cannot be dialled but contacted us in the last 60 s counts as `connected`.
- `POST /lan/v1/peer/bye` → `204`: best effort on exit or when sync is switched off; the receiver shows offline at once.
- `POST /lan/v1/peer/unpair` → `204`: both sides forget each other. If the peer is offline, its next call gets
  `401 device_revoked` and it shows `needs_pairing`. The 64 most recently revoked token hashes are retained on disk.

## Clip feed

Each computer keeps one append-only feed of its own captures in `shelf.db`. The cursor is `<epoch>.<seq>`: `epoch` is random
per database, `seq` only grows. A receiver stores one cursor per source. A source that is asked for a `seq` above its own
(an older copy of its database was put back) takes a new `epoch`.

- **Append** when a local capture lands in History and nothing in *Never synced* applies. Copying an existing item again
  appends again. Keep the newest 200 entries and at most 7 days. An entry whose item is gone, now secret or now
  protected is skipped when serving.
- **Echo guard**: what we write to the clipboard for a peer is never captured again. Also do not append content equal to
  something received in the last 30 s (Universal Clipboard, Windows cloud clipboard or another tool may echo it).
  Only the last thing received counts for that long; a text that another copy followed counts for 5 s.
  A macOS capture marked as remote (`com.apple.is-remote-clipboard`) is not sent to macOS peers.

### Entry

```json
{"seq":42,"uid":"<item sync_uid>","group":"<32 hex>","group_size":2,"group_index":0,"age_ms":120,"kind":"text|link|color|image|file",
 "text":"…","formats":{"html":"<base64>","rtf":"<base64>"},"app":"Firefox",
 "name":"a.png","mime":"image/png","size":12345,"sha256":"<64 hex>"}
```

- Items from one copy share a `group`, so several files are pasted together.
- `age_ms` is measured by the source when it answers, so clocks don't matter. The answer to a poll also carries `held_ms`,
  how long the source held the request; the rest of the time was spent on the way and is added when the copy is compared
  with one made on the receiving computer.
- Text up to 64 KiB is inline; longer text has `size`, `sha256` and no `text`, and is fetched as a blob. Formats above
  1 MiB in total are dropped. HTML uses native HTML bytes without the Win32 format header.
  Bitmap captures are PNG blobs. Copied filesystem paths are `file`, including images and videos.
  Directory references stay in the local shelf. The feed only transfers regular files.

### Pull (normal path)

- `GET /lan/v1/peer/feed?after=<cursor>&wait=45&live=1` → `{"v":1,"cursor":"…","reset":bool,"entries":[…]}`, oldest first, at most 50.
  Missing, unknown-epoch or too-old `after`: `reset:true` and only the **newest 50**; older ones are not sent.
  More than 50 waiting: only the newest 50 as well. After filtering, the answer can have no entries and still advance the cursor past the filtered positions.
  A timeout with no changes keeps the cursor. A page has an 8 MiB JSON budget and keeps the newest complete groups within it.
- A group is never split across answers. Apply the sender policy first, then number the remaining entries from zero.
- The first poll on a link omits `live=1`. Once caught up, the receiver includes it on later polls. A source that observed
  the receiver caught up may set `live_group` to the newest group, if it is still young enough. The source can mark a copy
  that arrives while the first poll is parked. A reset page cannot be live.
- `clips=0` omits clip entries and leaves the clip cursor alone. The optional `library=<last tip>` ends the wait
  when the authorized collection feed's tip differs and includes the current `library` in the answer.
- `GET /lan/v1/peer/blob/<sha256>?seq=<seq>` with `Range: bytes=N-` → `200`/`206`, `ETag`. Served only for an entry this
  peer may receive. `404` if the file changed or is gone.
- Parked peer listeners have their own limit (one per peer, 8 in total) and never use up phone slots.

### Push (the receiver cannot dial us)

If entries wait for a peer that has had no parked listener for 2 s, and we can dial it:

- `POST /lan/v1/peer/feed` `{"v":1,"epoch":"…","entries":[…]}` → `{"cursor":"…","want":["<sha256>",…]}`
- `PUT /lan/v1/peer/blob/<sha256>?size=N&offset=N` → `200`, `202 {"have":N}`, `409 {"have":N}`, `422 hash_mismatch`.

Pull and push go through one receive path, serialized per source. `seq` at or below the stored cursor is ignored, so an
entry is applied exactly once whichever way it arrives.

### Receiving

1. Check `allow_receive`, type switches and size limit. Refused entries are skipped for good and still advance the cursor.
2. Text-like entries go into History in the same transaction as the cursor. Blobs are recorded as pending in that
   transaction, then downloaded: at most 3 at once, resumable, SHA-256 checked, continued after a restart or reconnect,
   dropped when the source answers `404` or after 5 failed connections.
3. Items use the source computer's name for `Origin.device` and the captured application for `Origin.app`. They follow
   History retention. Repeated copies with the same UID refresh the existing item and keep its collection memberships. Files up to 50 MiB and images up to 64 MiB are shelf-owned. Larger files go to the Received folder and are referenced.
4. **Clipboard**: only the newest **live** group (`age_ms` ≤ 15 000 on arrival) is written to the OS clipboard, with all its
   formats, once its blobs are complete, and only if nothing newer was copied here or received since it arrived. News
   can be late (behind a large file of the collections): what was copied here after the received copy was made is newer.
   Catch-up items never touch the clipboard. Writing can be switched off (`write_clipboard`). On Wayland this works where
   the desktop offers a data-control protocol (KDE Plasma, sway and others based on wlroots). That protocol has no
   conditional write, so the check for a newer copy runs directly before the write. GNOME offers no such protocol: there
   received clips go into History only, for manual copying.
5. Silent for small clips: no notch. A file group above 8 MiB uses the one-notch batch progress, never stacked notches.

Target: text copied on one computer is on the other's clipboard within 150 ms on a normal LAN.

## Settings

The live clipboard carries what goes to All. While All's "Sync with your devices" is off on a computer, it neither sends nor takes it.

`shelf.device_sync` in the agent config: `enabled` (true), `write_clipboard` (true), `text`, `links`, `images`, `files` (all true;
`text` includes rich text and colors), `collections` (true), `max_file_mb` (512, range 1–4096). The type switches and size limit apply both when sending
and when receiving. Changes apply without a restart.

## Local API (desktop app → agent)

Same loopback and Origin checks as the other local endpoints.

- `GET /api/peers` →
  ```json
  {"this":{"id","name","os"},"discovery":"on|unavailable","settings":{…device_sync…},
   "nearby":[{"id","name","os"}],
   "peers":[{"id","name","kind":"computer","os","legacy":false,"state":"connected","last_seen":1764849000,"allow_send":true,"allow_receive":true,
             "sync_collections":true,"peer_accepts":true,"peer_sends":true,"peer_collections":true}],
   "incoming_pair":{"session","name","os","code":"482193","expires_in":97}}
  ```
  `nearby` excludes group computers. `peers` includes group and legacy phones with `kind:"phone"`, `id`, `name`, `os`,
  `legacy`, `state` and `last_seen`. The clipboard and remote permission fields belong to computers. `incoming_pair` is `null`
  when none. Polling this endpoint keeps browsing on for 15 s.
- `POST /api/peers/pair` `{"id"}` or `{"address":"192.168.1.20[:port]"}` → `{"session","name","os","expires_in","also_joining":[]}`;
  errors `unreachable`, `pairing_busy`, `pairing_locked`, `incompatible`, `self`.
- `POST /api/peers/pair/<session>/code` `{"code","preview":true}` → `{"session","also_joining":[{"name","os"}]}`.
  Then `POST /api/peers/pair/<session>/join` → `{"peer":{…}}`. Omitting `preview` joins immediately and returns
  `{"peer":{…},"also_joining":[{"name","os"}]}` for existing desktop clients. Errors include `wrong_code`
  (with `attempts_left`), `expired` and `unreachable`.
- `POST /api/peers/pair/<session>/cancel` → `204` (either role).
  Cancel on the initiator also sends a best-effort remote cancel. Cancel on the acceptor ends the incoming session immediately
  and the initiator sees `expired` on its next exchange or confirm.
- `POST /api/peers/<id>` `{"allow_send"?,"allow_receive"?,"sync_collections"?}` → the computer. These switches stay local.
- `POST /api/peers/<id>/remove` removes a device from the group and returns the `GET` payload.
  `/unpair` remains an alias for older desktop clients. `POST /api/peers/leave` leaves the group and returns the `GET` payload.
- `POST /api/peers/settings` with any subset of the settings → the settings.

The agent also shows the incoming pairing code itself (shelf notch), because the desktop app may be closed.

## Quick Send to a computer

Paired computers appear next to phones as send targets (`peer:<id>`). Sends use the existing Outbox with that id as device id, so
staging, caps, expiry, progress and cancel are shared. A feed answer carries `"outbox":true` when items wait; the receiver then uses
`/lan/v1/outbox*` with its peer token. If the receiver cannot dial us, we push through `PUT /lan/v1/file/…?delivery=quick` and
`POST /lan/v1/quick` with our peer token and the Outbox id as `client_id`. Items land in Quick Send, as from a phone.

## Code layout

`crates/cloudwind-agent/src/peer/`: `mod.rs` (shared types, this boundary), `store.rs`, `discovery.rs`, `pairing.rs`, `client.rs`,
`link.rs` (identity, pairing, connection); `feed.rs`, `receive.rs` (feed). Database parts: `cloudwind-shelf-core/src/sqlite/peer_feed.rs`.
`lan.rs` and `web.rs` only route.
