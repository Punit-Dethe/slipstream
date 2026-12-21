# The hub: one live place for all your devices (contract v1)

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

Phases: **1** changes, devices, online, clock. **2** Quick Send as a stream between two online devices. **3** live clipboard between computers on different networks.

## The key

- One random 32-byte key `K` per account, in Drive: `slipstream/v1/hub/<generation, 8 lowercase hex>-<32 random lowercase hex>.json` with `{"v":1,"key":"<standard base64 of K>"}`, at most 4 KiB.
- The valid object whose path is greatest as text counts. A device that finds none after a complete look creates generation 1. Two that do so at once end up with the same one. A device that uses the greatest
  deletes the others. Creating never waits for anything else, and a failure only means no hub until the next look.
- The device on which the user removes another device creates the next generation. The removed one learns of its removal and disconnects. One that keeps its Google access could read the new key as
  well: the removal screen already says to revoke that in the Google account.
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
- A second connection with the same address replaces the first, which is closed with `4001`: do not reconnect until something else asks for it. Other codes: `1009` too big, `4002` malformed,
  `4008` too fast (more than 60 text messages in 10 seconds). Reconnect after those with the normal backoff.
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

Nothing is confirmed or repeated. **A device that was not connected misses messages, so it looks at Drive after each connect.** That, and the slow regular look, make the hub an accelerator and never the only way.

## When a device is connected

- **Computers:** while signed in with cloud backup on. **Phones:** while the app is on screen.
- After a failure try again in 1 s, doubling up to 5 minutes, each with ±20 % jitter. A new network, waking up or opening the app tries at once.
- While connected the regular look at Drive is every 15 minutes, instead of the shorter intervals of CLOUD.md including those after signing in. Losing the connection returns to those.
- A computer connects again when its clock was set or it slept, so the correction never outlives the mistake. It is cleared on sign-out.
- **Clock:** compare `now` in `hello`, plus half the time since the request, with the local clock. A difference over 2 s is remembered and added to the local time for new stamps, sign-in times and
  introductions, until the next `hello`. Smaller differences count as 0.
- **Online** in Your devices means: linked on the local network, or here. It says nothing about whether the local network reaches it.
- One connection, no thread or timer beyond it, and no work while nothing arrives. Memory first.

## Setup

Worker source and tests: [`hub/`](../hub/README.md). Runs on Cloudflare's free plan. Ours is `https://slipstream-hub.slipstreamconnect.workers.dev` (since 2026-12-22). Measured from one home connection
that day: a message from device to device 60 ms, connecting 0.4 s, a 20 MiB binary stream 46 Mbit/s. On a computer the connection takes about 0.3 MB of memory, and an edit is on the other one after 0.4 s
including the 0.3 s that wait for more typing. The app takes the address from `slipstream_hub_url` in the config, or `SLIPSTREAM_HUB_URL` when it was built. Without either there is
no hub and nothing about it shows. Anyone can run their own.

Shared examples: [`fixtures/hub.json`](fixtures/hub.json).

## Must hold (tests)

- An edit made on one device shows on the others without any request to Drive on their side, and is uploaded once.
- With messages lost, repeated or reordered, connections dropped at any time, and the hub gone for good, the devices still end equal.
- A device with a clock two hours ahead does not win against a later edit made elsewhere.
- The hub never sees readable content, ids or names, and a message sealed for one device or sender does not open as another.
- Two groups never see each other. Signing out, turning cloud backup off or being removed disconnects.
