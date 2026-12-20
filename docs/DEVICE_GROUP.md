# Your devices: one group, join once (contract v1)

Computers and phones form one group. A device joins **once**, through any computer already in it, and from then on knows and syncs with
every other member. Devices come and go freely: whoever is on the network syncs, whoever was away catches up. No main
computer, no account, no server. In the UI this is "Your devices"; never "mesh", "peer" or "node".

This document replaces the per-pair token model in [DEVICE_SYNC.md](DEVICE_SYNC.md). Discovery, the 6-digit code, links, the clip feed and
[COLLECTION_SYNC.md](COLLECTION_SYNC.md) stay as written there unless stated here.

## Members

```json
{"id":"<64 hex>","kind":"computer|phone","os":"windows|macos|linux|ios|android","key":"<base64 DER>",
 "name":{"v":"Punit's iPhone","t":"<stamp>"},"addrs":["192.168.1.20"],"port":47615,"push":{…}|null,
 "added":{"by":"<computer id>","t":"<stamp>","sig":"<base64>"},"removed":{"by":"<id>","t":"<stamp>"}|null}
```

- Every device has its own ECDSA P-256 key. `key` is the LAN certificate (computers) or the public key as SPKI (phones), and
  `id = SHA-256(key bytes)`, so a record cannot claim someone else's id. Private keys never leave the device (Keychain, Android Keystore, or the
  existing protected key file). Stamps are the clock stamps of COLLECTION_SYNC.md.
- `sig` = ECDSA-SHA256 (DER) by the adding computer over `slipstream-member/1\n<id>\n<kind>\n<t>`.
- The list is replicated: newest stamp wins per field, and between `added` and `removed`. `addrs`, `port` and `push` come from the device itself.
- **Accepting a record** from another member: the sender is an accepted member, `id` and `sig` verify, and the adder is an accepted computer.
  Phones cannot add devices, so a stolen phone cannot let others in.
- **Trust starts at pairing**: the code or QR approves the other side *and its list*. A computer signs every record it accepted that way
  itself before passing it on.
- **Removing** works from any device and applies everywhere. The computer that applies a removal re-signs live records the removed
  device had added. A removed device gets `401 {"error":"removed"}`, forgets the group and its credentials, and keeps its own copy of the
  items. It can only return by joining again.
- **Leaving** is removing yourself.

## Joining

- Computer joins computer: the code flow of DEVICE_SYNC.md. `pair/start` and its reply carry `key`. After both MACs verify,
  each side accepts the other and they exchange lists. Tokens are no longer derived.
- Phone joins: scans the QR of any computer. `POST /lan/v1/pair` takes optional `"key","kind","os","members"` and then replies with
  `"member"` (the phone's signed record) and `"members"`. Without `key` it is an older app and gets today's behaviour.
- A phone paired before this version upgrades by itself: `POST /lan/v1/mesh/upgrade` `{"key","os","name"}` with its old token → the same
  reply; the old token stops working once the new session is used.
- If both sides already belong to groups, the groups become one. The screen says which other devices come along before confirming.
- A new member first receives everything (full library snapshot) and sends what it has. Joining never deletes anything.

## Sessions

Any member can call any computer, also one it has never met:

1. `POST /lan/v1/mesh/challenge` `{"id"}` → `{"nonce":"<base64 32 bytes>"}` (single use, 60 s).
2. `POST /lan/v1/mesh/session` `{"id","nonce","sig","member"?}` → `{"token","expires_in":86400,"members":"<digest>"}`. `sig` is over
   `slipstream-session/1\n<server id>\n<client id>\n<nonce>`. `member` is the caller's own record: a computer that has not heard of the caller
   yet accepts it on the spot if the record is acceptable.

The server certificate is pinned to the member's id as before. Tokens are random, live in memory only, and die with a removal.
Errors: `401 unknown_device`, `removed`, `session_expired` (get a new session), `bad_signature`.

- `POST /lan/v1/mesh/members` `{"members":[…]}` → `{"members":[…]}`: both sides merge. Done after a session starts when the digests differ, and
  whenever the list changes. `digest` = SHA-256 over the lines `<id> <newest stamp in the record>` sorted by id.
- Computers may use `/peer/*`, `/outbox*`, `/file`, `/quick`. Phones may use everything phones use today plus `/peer/library` and
  `/peer/blob?item=`. The clip feed is for computers only.

## Who talks to whom

- Computers keep a link to every other reachable computer. Phones only dial: an open app links to **every** reachable computer, the
  share sheet and background work to the first that answers. Phones reach each other through any computer that is on; if none is on, changes wait on the phone.
- Phones are full members of collection sync: they keep their own stamps and merge by the same rules, with one cursor per computer, instead of
  mirroring one PC. Item files are fetched when needed, from any computer that has them. Files added on a phone go to the first computer, which passes them on.
- Live clipboard goes directly between computers. Quick Send can target any member.

## What happens after being offline

Every change is stored at once on the device where it is made, with its time, and works the same offline. When two devices meet, both send what
the other has not seen. The order in which they sync does not matter.

| While apart | Result everywhere |
| --- | --- |
| You delete an item on one device | Deleted |
| You delete it on both | Deleted |
| You delete it on one and later edit, star or move it on another | Kept, with the later change |
| You change it on one and later delete it on another | Deleted |
| You add items on several devices | All are kept |
| You rename an item on one and move it on another | Both changes are kept |
| You change the same field on two devices | The later change wins |
| You delete a collection on one and add an item to it on another | The collection is deleted; the new item is kept in History on the computers (a phone keeps it until a computer has it) |
| A new or long-absent device appears | It receives everything and contributes what it has; after more than a year away, items deleted meanwhile may come back |

"Later" is the moment of the change, not of the sync. Deleting something from plain History stays on that computer.
