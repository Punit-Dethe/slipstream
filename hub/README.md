# slipstream-hub

A small Cloudflare Worker (free plan) that keeps the devices of one Slipstream group connected in a live room, tells them who is online and what time it is, and passes sealed messages and binary frames between them. It stores nothing and cannot read what it relays.

Full protocol and client contract: [docs/HUB.md](../docs/HUB.md).

## Endpoints and messages

- `GET /` → `200 {"service":"slipstream-hub","v":1}`.
- `GET /v1/connect` → WebSocket upgrade (TLS only, except `localhost` in tests) with:
  - `Authorization: Bearer <room secret>` (43-char unpadded base64url; the room is its lowercase hex SHA-256)
  - `X-Slipstream-Address: <address>` (32 lowercase hex chars)
  - Rejections: `400` malformed headers, `426` not TLS or not a WebSocket upgrade, `429` too many connects from an IP or room full.

Text frames are JSON (unknown `t` and unknown fields are ignored):

| Direction | Message | Meaning |
| --- | --- | --- |
| hub → device | `{"t":"hello","v":1,"now":<unix ms>,"online":["<address>",…]}` | First message (`online` excludes the device itself) |
| hub → device | `{"t":"on","id":"<address>"}`, `{"t":"off","id":"<address>"}` | A device joined, left, or was addressed while offline |
| device → hub | `{"t":"msg","to":"<address>"?,"b":"<sealed>"}` | Send to one device, or broadcast to all others without `to` |
| hub → device | `{"t":"msg","from":"<address>","to":"<address>"?,"b":"<sealed>"}` | Relayed message with `from` set by the hub |

Binary frames carry a 16-byte address followed by sealed bytes: the client puts the recipient address in the first 16 bytes, and the hub swaps in the sender's 16-byte address before forwarding (or replies with `off` if the recipient is not connected).

## Privacy

- **Zero storage:** the `Room` Durable Object never writes to storage, sets no timers or alarms, and holds only live socket attachments (address and text rate window) while connected.
- **No reading:** payloads in `b` and binary frames are end-to-end sealed with the group's key; the hub only sees opaque addresses, room hashes, timing, sizes and client IPs.
- **No logs:** the worker logs nothing, `[observability]` is turned off in `wrangler.toml`, no account ids or secrets live in the repository, and the `Authorization` secret is never put in a URL, error message or Durable Object request.

## Limits

| Limit | Value | When exceeded |
| --- | --- | --- |
| Connects per IP | 30 per minute (`CONNECT_LIMITER`, in-memory fallback when unbound) | HTTP `429` |
| Connections per room | 64 | HTTP `429` |
| Text frame size | 256 KiB (262,144 UTF-8 bytes) | Close `1009` |
| Binary frame size | 1 MiB + 64 KiB (1,114,112 bytes; at least 17 bytes) | Close `1009` / `4002` |
| Malformed JSON, address or base64 | `b` must be valid standard base64 of ≥ 28 bytes | Close `4002` |
| Text message rate | 60 text messages per 10 seconds per socket (binary frames are not capped here) | Close `4008` |
| Duplicate address in a room | Replaces the older socket | Close `4001` on the old socket |

## Cloudflare free-plan numbers

Checked on **2026-12-22** against Cloudflare's documentation:

| Resource | Free plan allowance | How slipstream-hub uses it |
| --- | --- | --- |
| [Workers requests](https://developers.cloudflare.com/workers/platform/pricing/) | 100,000 / day, 10 ms CPU per invocation | 1 Worker request per WebSocket connect (`Upgrade`); messages over an open WebSocket do not count as Worker requests. |
| [Durable Objects requests](https://developers.cloudflare.com/durable-objects/platform/pricing/) | 100,000 / day (SQLite-backed classes only; `new_sqlite_classes`) | 1 request per connect; incoming WebSocket messages are billed at a **20:1 ratio** (20 incoming messages = 1 billable request, so up to ~2,000,000 incoming messages/day). Outgoing messages and incoming RFC 6455 protocol pings are free. |
| [Durable Objects duration](https://developers.cloudflare.com/durable-objects/platform/pricing/) | 13,000 GB-s / day | Uses the [WebSocket Hibernation API](https://developers.cloudflare.com/durable-objects/best-practices/websockets/). Idle rooms hibernate and accrue **0 GB-s**. Protocol-level WebSocket pings get automatic pongs from the Cloudflare runtime without waking the object. |
| [Durable Objects SQLite storage](https://developers.cloudflare.com/durable-objects/platform/limits/) | 5 GB total, 5M row reads/day, 100k row writes/day | 0 used (no storage calls). Max received WebSocket message size is 32 MiB; max hibernated WebSockets per object is 32,768. |
| [Workers Rate Limiting](https://developers.cloudflare.com/workers/runtime-apis/bindings/rate-limit/) | Included on the free plan (Wrangler ≥ 4.36.0) | 1 binding (`CONNECT_LIMITER`, 30 connects / 60 s per IP per location). |

Daily free limits reset at 00:00 UTC.

## Test locally

Requires Node 20+.

```sh
cd hub
npm install
npm test
```

`npm test` runs unit tests for the pure validation/rate-limit/room logic and integration tests against the local Cloudflare Worker runtime (`wrangler`), including a 20 MiB binary stream throughput check.

## Deploy your own

You need a free Cloudflare account and Node 20+:

```sh
cd hub
npm install
npx wrangler login
npx wrangler deploy
```

Wrangler prints your worker URL (for example `https://slipstream-hub.<your-subdomain>.workers.dev`). Check it with:

```sh
curl https://slipstream-hub.<your-subdomain>.workers.dev/
# {"service":"slipstream-hub","v":1}
```

Then set `slipstream_hub_url` in Slipstream's config (or `SLIPSTREAM_HUB_URL` at build time) as described in [docs/HUB.md](../docs/HUB.md#setup).
