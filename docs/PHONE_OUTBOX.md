# Cloudwind phone outbox

PC-to-phone Quick Send uses the existing LAN server in the PC's Shelf build. The Android app initiates the requests on
home Wi-Fi, using its paired TLS certificate pin and `Authorization: Bearer <per-device LAN token>` (or legacy
library-key token before re-pairing), as for `/lan/v1/hello`. Requests without valid authorization receive `401`
(`{"error":"device_revoked"}` after unpair). The app checks the queue while open. With push wake configured
(docs/PUSH_WAKE_SETUP.md), the PC wakes a closed app via a high-priority FCM signal to receive right away, then the
short-lived `dataSync` foreground service stops immediately once the queue is empty. Payloads, listings, and
acknowledgements all transfer over LAN. Pending deliveries stay in the PC queue.

## Background behavior

Slipstream does not run a persistent foreground service, boot receiver, or periodic background poller while idle.
Receiving while the app is closed uses FCM push wake only (see [PUSH_WAKE_SETUP.md](PUSH_WAKE_SETUP.md)). When FCM is
unavailable (no Google Play services, or a build without Firebase config), items stay queued on the PC and arrive when
the user opens Slipstream on home Wi-Fi.

### Legacy event subscription (PC compatibility)

`GET /lan/v1/outbox/events` uses the same pinned TLS and bearer authorization as the other outbox routes. It returns
a snapshot such as `{"v":1,"generation":"123"}`. Treat the generation as an opaque decimal string. Start each new
session by taking a snapshot, then drain the queue. Subsequent requests pass `?after=123` with the last cursor.
A different generation means an enqueue committed since the previous cursor. A matching generation is a heartbeat.
The default wait is 60 seconds. The optional `wait` parameter clamps to 0?60 seconds. An enqueue during a drain
makes the next wait return immediately, even if the queue state has since changed. Item data travels on the normal
outbox routes.

One held wait is allowed per authenticated device and four total. Excess requests receive `409`. At idle, the phone
reuses one TLS connection and the PC reuses its existing LAN connection thread (256 KiB stack reservation, 64 KiB
reader buffer). The thread sleeps on the outbox condition variable and counts toward the 32-connection LAN cap.
Ordinary routes keep their usual timeouts. A silent disconnect can occupy its slot until the heartbeat, so a quick
Wi-Fi reconnect may have to retry. The agent rechecks authorization before replying to a held request.

## List or wait

`GET /lan/v1/outbox?wait=N` returns `200` with `Content-Type: application/json`.
`N` is an integer number of seconds, clamped to 0–25 and defaulting to 0. The PC replies immediately if any item is
pending. When the queue is empty, up to two requests may wait until new items are queued or the timeout elapses.
Further polls reply immediately with the current list. Each LAN request has its own handler thread, including transfers
plans and uploads.

```json
{
  "v": 1,
  "items": [
    {
      "id": "00000000000000000000000000000001",
      "kind": "file",
      "name": "photo.jpg",
      "size": 12345,
      "mime": "image/jpeg",
      "text": null,
      "created": 1780000000
    },
    {
      "id": "00000000000000000000000000000002",
      "kind": "text",
      "name": null,
      "size": 5,
      "mime": null,
      "text": "hello",
      "created": 1780000060
    }
  ]
}
```

The list contains up to 100 items, oldest first. An empty result is `{"v":1,"items":[]}`. IDs are 32 lowercase
hexadecimal characters. `created` is Unix time in whole seconds. Files have a sanitized original filename and a
best-effort MIME type, defaulting to `application/octet-stream`. For `text` and `link`, `text` is inline and `size`
counts UTF-8 bytes. Content over 64 KiB is a `file` named `message.txt` with MIME type `text/plain`.

## Download and acknowledge

- `GET /lan/v1/outbox/{id}` returns `200` with the body, `Content-Length`, `Content-Type`, and
  `Accept-Ranges: bytes`. Text and link bodies use `text/plain; charset=utf-8`.
- A single `Range: bytes=N-` returns `206` and `Content-Range: bytes N-(size-1)/size`, with `Content-Length` equal
  to the remaining bytes. Invalid or unsatisfiable ranges return `416` and `Content-Range: bytes */size`.
- Downloading an unknown, cancelled, delivered, or expired ID returns `404`.
- `POST /lan/v1/outbox/{id}/ack` returns `204` with an empty body. Send this after storing the file or handling the
  inline text. It removes the item and deletes the queued copy. Acknowledging an unknown ID also returns `204`.

## PC behavior

After the first authenticated LAN request, the Shelf shows **Your phone (Cloudwind)**. Any authenticated request
refreshes its 90-second online indicator. The PC remembers the phone across restarts and accepts sends while it is
offline. The existing LAN protocol does not provide a phone name.

Pending metadata and file copies live in `state/outbox/` beside `shelf.db`. Copying the bytes keeps a queued send
available after a Shelf temporary file expires or a source is moved. The queue survives PC agent restarts. Displayed
progress is session-local and counts bytes served, including the offset in a resumed download. The item remains
pending until acknowledged. Pending items expire seven days after queueing. Cancel from the desktop app's **Send** page to remove a
pending item and stop any further reads of its copy. Bytes already sent over the network may still reach the phone.
