# The hub: one live place for all your devices (contract v2)

The hub is a small program of ours on Cloudflare that every open device stays connected to. It passes messages between the devices of one group and knows which are online.
**It stores nothing and cannot read what it passes on.** Google Drive keeps the collections ([CLOUD.md](CLOUD.md)), the local network stays the shortcut for files
([DEVICE_GROUP.md](DEVICE_GROUP.md)). Without the hub everything still works, only slower.

| Without the hub | With it |
| --- | --- |
| Another device sees an edit after its next look at Drive (1 to 5 minutes) | At once, on any network |
| A new or removed device is noticed at the next look | At once |
| Online is known on the local network only | Everywhere |
| Quick Send and live clipboard need the same network | Phase 2 and 3 |

**Order is not the hub's business.** Every change has the time at which the user made it, and the latest wins (COLLECTION_SYNC.md). Ordering by arrival would let an edit made offline in
the morning undo a delete made at noon. The hub does tell the time, so a device with a wrong clock can correct itself.

**It does not depend on Google (owner's decision, 2026-12-22).** The key belongs to the *group of devices*, not to an account. Devices that were only paired by code or QR use the hub too:

| Group | What passes through the hub |
| --- | --- |
| Paired only, nobody signed in | Who is online, the clock, the device list: new and removed devices, names, current addresses |
| Signed in with cloud backup on | The same, plus `records` and `look` |

- Content of a device without cloud backup never passes through the hub, not even sealed: it travels on the local network, like backup-off collections. Relaying it would cost us money for every user.
- What paired-only devices gain: "Online" is right on any network, a removal or rename applies everywhere at once, and a computer whose address changed, or on a network that blocks
  discovery, is found again at once because its new address arrives through the hub.

Phases: **1** changes, devices, online, clock. **2** Quick Send as a stream between two online devices. **3** live clipboard between computers on different networks.

## The key

- One random 32-byte key `K` per group. Its **name** is `<generation, 8 lowercase hex>-<32 random lowercase hex>`. The greatest name as text counts, wherever it was seen. Every device keeps the current one
  in protected storage, whether signed in or not.
- **Which numbers count:** a generation from 1 to the number of seconds from 1970 to the latest time that counts (DEVICE_GROUP.md: a day after now). A key with a greater one is absent, wherever it was seen: received, stored
  or in Drive, where a device deletes it. The limit is the same on every device whatever key it has, real numbers stay far below it, and it grows every second, so there is always a next key.
- **On the local network** it travels only between accepted members, inside the authenticated session of DEVICE_GROUP.md: `"hub":{"name":"…","key":"<standard base64 of K>"}` in the request and the reply of
  `/mesh/members`. The successful enrollment reply of `/peer/pair/join` or `/pair` may carry the acceptor's key after admitting the caller. The caller offers its key on the first authenticated `/mesh/members` exchange, after both sides have accepted each other.
  The reply of `/mesh/session` carries `"hub":"<name>"` alone, so a device calls `/mesh/members` also when only the names differ.
  Absent means "has none" and changes nothing. The key never goes to a removed or not yet accepted device, one that is set aside (ACCOUNT_AND_ALL.md section 3a), a log or a diagnostic.
- **A computer** in a group with at least one other live device and no key creates generation 1. Two that do so at once end up with the greater one. A phone creates one only through Drive or by removing a device.
- **In Drive**, for signed-in devices: `slipstream/v1/hub/<generation, 8 lowercase hex>-<32 random lowercase hex>.json` with `{"v":1,"key":"<standard base64 of K>"}`, at most 4 KiB.
- **Signing in on a paired device keeps the group's key.** The greatest name among Drive and this device counts. If it is this device's, it is written to Drive under its own name; if it is Drive's, this device
  takes it and passes it to the others at the next contact on the local network. A device that finds none anywhere after a complete look creates generation 1. Two that do so at once end up with the same one. A device that uses the greatest
  deletes the others. Creating never waits for anything else, and a failure only means no hub until the next look.
- The device on which the user removes another device first sends the signed removal in the old room (`members` below), then creates the next generation and moves. The others move when they get the new key, through Drive
  or on the local network. The removed one learns of its removal, forgets the key and disconnects. One that keeps its Google access could read the new key as
  well: the removal screen already says to revoke that in the Google account. If the new key cannot be made or stored, the user is told so and the device tries again.
- **Until the new key arrives** a device that learned of a removal waits. It remembers the name of the key that the removed device knows, also across restarts. Until it has a greater one:
  - it neither sends nor accepts `records` in the old room, and it does not hand the old key to anyone;
  - from `members` it takes only the removals that a device signed for itself, and no `accounts`. Other removals and accounts arrive on the local network or through Drive;
  - everything else goes on: `look`, sync on the local network, and the search for the new key in Drive, at the intervals without a hub.

  When no new key has come after an hour, it makes the next one itself. If several do, the greatest name counts as always. A device that left by itself does not start this.
- `K` is as well protected as the collections next to it. It is kept in protected storage locally and never logged.

Derived with HMAC-SHA256(`K`, label), label as UTF-8:

| Value | Label | Form |
| --- | --- | --- |
| Room secret | `slipstream-hub/1 room` | base64url without padding, 43 characters |
| Sealing key | `slipstream-hub/1 seal` | 32 bytes |
| Address of a device | `slipstream-hub/1 device\n<device id>` | first 16 bytes, 32 lowercase hex |

So the hub learns no account, device id or name. It does see IP addresses, times and sizes, like any server. It logs none of them.

## Connecting

`GET <hub>/v1/connect` as a WebSocket with `Authorization: Bearer <room secret>` and `X-Slipstream-Address: <own address>`. TLS only, except `localhost` in tests.
The room is the lowercase hex SHA-256 of the secret as sent. Whoever has the secret is in the room, nothing is registered.
`400` malformed, `426` not a WebSocket, `429` too many connects or a full room (64 connections). `GET <hub>/` answers `{"service":"slipstream-hub","v":1}`.

Text frames are JSON, at most 256 KiB (262,144 bytes). Unknown `t` and unknown fields are ignored in both directions.

| Direction | Message | Meaning |
| --- | --- | --- |
| hub → device | `{"t":"hello","v":1,"now":<unix ms>,"online":["<address>",…]}` | First message. `online` excludes the device itself |
| hub → device | `{"t":"on","id":"<address>"}`, `{"t":"off","id":"<address>"}` | A device came or went |
| device → hub | `{"t":"msg","to":"<address>"?,"b":"<sealed>"}` | To one device, or to all others without `to` |
| hub → device | `{"t":"msg","from":"<address>","to":"<address>"?,"b":"<sealed>"}` | The same, with the sender set by the hub |

- A message to a device that is not here is answered with `off` for it.
- **Binary frames** are for phase 2: 16 bytes address (recipient on the way up, sender on the way down), then sealed bytes, at most 1 MiB + 64 KiB together. The hub passes them on already in v1.
- A second connection with the same address replaces the first, which is closed with `4001`: do not reconnect until something else asks for it.
  The others get `off` and then `on` for it, because a device that changed its network knows none of them any more. Other codes: `1009` too big, `4002` malformed,
  `4008` too fast (more than 60 messages, text and binary together, in 10 seconds). Reconnect after those with the normal backoff.
- Devices send a WebSocket ping every 60 seconds, and reconnect when no pong follows within 15 seconds. The hub sends none. It hibernates between messages, so idle connections cost nothing.

**Sealing:** `b` is standard base64 of `nonce (12 random bytes) ‖ AES-256-GCM ciphertext ‖ tag (16)`, with the additional data `slipstream-hub/1\n<sender address>\n<recipient address or *>`.
What does not open is ignored.

## Messages (phase 1)

The sealed text is JSON with `k`. Ignore an unknown `k`.

- `{"k":"records","collections":[…],"items":[…]}`: library records exactly as in a state file of CLOUD.md. Sent when the user changed something on **this** device: 300 ms after the last change
  and at most 1 s after the first, collections before items. Records received from others are never sent on. At most 180,000 bytes of JSON per message and 4 messages per batch. What does not
  fit is left to `look`. The same records as for the cloud: no private collections, no protected or concealed items.
  The receiver merges them like records from the cloud, so its own upload waits the usual 5 minutes for the sender's. Repeats and any order are harmless.
  Shared collection records include the stamped `cloud` field even with backup off. Item records carry only cloud-on shared
  memberships. An item with only cloud-off or private memberships sends no content: only a record with the membership changes
  when it leaves its last cloud-on shared collection, and a bare record (uid and `deleted` or `withdrawn` stamp) when it is
  deleted or protected. Otherwise it is withheld. An omitted row or membership never deletes anything on a receiver. Private
  collections and their memberships are excluded on every route. The full send rules are in
  [COLLECTION_SYNC.md](COLLECTION_SYNC.md#what-each-device-sends).
- `{"k":"look","keys":["<object key>",…]}`: these objects are in Drive now, at most 64. Sent after every publication: state, device introduction, hub key, file, thumbnail. Combine what is written within a second.
  The receiver looks at Drive at once, and again after 2, 4 and 8 s while a named key is missing, because Drive's list of changes lags by about 3 s. More messages meanwhile extend the same look.
- Send nothing while no other device is online.

- `{"k":"members","members":[…]}`: signed member records exactly as in `/mesh/members`, at most 180,000 bytes. Sent by every connected device, signed in or not: its own record and the removals it knows, to all after
  connecting and to a device that comes online; and the changed records when its list, name or addresses change (combine what happens within a second). A record learned from the hub is not sent on through it.
  The receiver ignores the message unless the sender's address belongs to a live member, then merges by the rules of DEVICE_GROUP.md: the hub gives no trust of its own. A computer whose address changed is dialled at once.
- A `members` message also carries `accounts` and the sender's `backup` flag. Missing `backup` means off. `records` and `look` go only to an online address that advertised `backup: true` and uses the same group account. Send them with `to` and use them only while this device is signed in with cloud backup on. A change of this setting is announced in `members`. A directed `look` from an address whose device introduction has not arrived yet may wake the Drive reader. Drive authenticates and validates the actual introduction and state.

Nothing is confirmed or repeated. **A device that was not connected misses messages, so it looks at Drive after each connect.** While an online address has no known device introduction, a device with cloud backup on also looks after 2, 4 and 8 seconds. That, and the slow regular look, make the hub an accelerator and never the only way.

## When a device is connected

- **Computers:** while the group has another live device, or while signed in with cloud backup on. **Phones:** the same, while the app is on screen. A device on its own that is not signed in makes no connection.
- Signing in, signing out and switching cloud backup on or off do not end the connection when the group and the key stay the same; they only change what is sent. Leaving the group, being removed and starting fresh with
  another account forget the key and disconnect.
- After a failure try again in 1 s, doubling up to 5 minutes, each with ±20 % jitter. A new network, waking up or opening the app tries at once.
- While connected the regular look at Drive is every 15 minutes, instead of the shorter intervals of CLOUD.md including those after signing in. Losing the connection returns to those.
- A computer connects again when its clock was set or it slept, so the correction never outlives the mistake. It is cleared on sign-out.
- **Clock:** compare `now` in `hello`, plus half the time since the request, with the local clock. A difference over 2 s is remembered and added to the local time for new stamps, sign-in times and
  introductions, until the next `hello`. Smaller differences count as 0.
- **Online** in Your devices means: linked on the local network, or here. It says nothing about whether the local network reaches it.
- One connection, no polling for group metadata, and no work while nothing arrives. Memory first.

## Setup

Worker source and tests: [`hub/`](../hub/README.md). Runs on Cloudflare's free plan. Ours is `https://slipstream-hub.slipstreamconnect.workers.dev` (since 2026-12-22). Measured from one home connection
that day: a message from device to device 60 ms, connecting 0.4 s, a 20 MiB binary stream 46 Mbit/s. On a computer the connection takes about 0.3 MB of memory, and an edit is on the other one after 0.4 s
including the 0.3 s that wait for more typing. The app takes the address from `slipstream_hub_url` in the config, or `SLIPSTREAM_HUB_URL` when it was built. Without either there is
no hub and nothing about it shows. Anyone can run their own.

Shared examples: [`fixtures/hub.json`](fixtures/hub.json), and [`fixtures/time_limit.json`](fixtures/time_limit.json) for the key numbers.

## Must hold (tests)

- An edit made on one device shows on the others without any request to Drive on their side, and is uploaded once.
- With messages lost, repeated or reordered, connections dropped at any time, and the hub gone for good, the devices still end equal.
- A device with a clock two hours ahead does not win against a later edit made elsewhere.
- The hub never sees readable content, ids or names, and a message sealed for one device or sender does not open as another.
- Two groups never see each other. Being removed, leaving or switching accounts forgets the key and disconnects.
- After a removal no records pass until the new key is there, and the group gets one also when the device that made the removal is gone.
- Two paired devices that never signed in see each other online on different networks, and no message between them carries library content.
- A paired group where one device signs in, then the others one by one, in any order, on one network or several: one key at the end, one entry per device, nothing twice and nothing lost.
