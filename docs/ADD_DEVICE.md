# Adding a device (contract v1)

One screen for every new device, on any network. A computer that is already in use shows a QR code and a short code; a new phone scans, a new computer types.
Owner's decision, 2026-12-22. Replaces the pairing in [DEVICE_SYNC.md](DEVICE_SYNC.md#pairing) and the joining calls of [DEVICE_GROUP.md](DEVICE_GROUP.md#joining). What a device becomes by joining
(signed records, one group, one Google account) does not change.

**This only connects devices.** Library content and files never pass through the hub here. Afterwards devices that are not signed in to Google sync on the same network only, as [HUB.md](HUB.md) says.

## What the user sees

| Where | What |
| --- | --- |
| Computer, Your devices → **Add a device** | One card: the QR code, the short code `K7MP-4XQ2`, "Scan this with Slipstream on your phone, or type the code on your other computer." No choice between phone and computer, no list of nearby computers, no address |
| New computer → **Enter a code** | One field. Typing the last character starts it. Next to it, as today: Sign in with Google |
| New phone → **Scan QR Code** | As today, on any network. Android keeps pasting the copied code |
| Both, afterwards | "<name> joined your devices", once |

- Showing the code is the approval. The computer that shows it asks nothing, and no notice with a code appears on it any more.
- The new device asks once, only if it already has other devices: "Join devices with <name>?" with the names that come along, as today.
- If it is done but the two cannot reach each other and are not both signed in to Google, say so in place: "Added. They sync when both are on the same Wi-Fi. To sync from anywhere, sign in with Google on both."
- Errors in plain words: wrong code ("That code doesn't match. Check it on the other computer."), expired or closed ("That code is no longer shown. Open Add a device on the other computer again."), different Google accounts (ACCOUNT_AND_ALL.md
  section 3a), no connection ("Couldn't reach the other device. Check the internet connection, or connect both to the same Wi-Fi.").
- Only computers show codes. Phones cannot let devices in (DEVICE_GROUP.md).

## The code

- 8 characters from `0123456789ABCDEFGHJKMNPQRSTVWXYZ`, random, shown as `XXXX-XXXX`. Input ignores case, spaces and dashes and reads `O` as `0`, `I` and `L` as `1`.
- The first four characters are the **meeting point** `M`. All eight are the password of the key exchange. The hub could work out `M`; the other four are only ever tried online, five wrong tries per code.
- Code, QR offer and meeting point live only while the card is open, at most 10 minutes. They are replaced after that, after each device that joined, and after five wrong tries. Closing the card or the window ends them
  within 15 seconds. They are kept in memory only, zeroized, never logged and never in Debug output.
- QR: `cloudwind://pair/<base64url JSON>` with `{"v":3,"f","t","n","a","p"?,"m":"<M>"}`. `f`, `n`, `a` and `p` as in v2, `t` the single-use offer with at least 128 random bits.

## Meeting

Room secret `base64url(HMAC-SHA256(key "slipstream-add/1", "room\n" + M))` without padding, on the hub of HUB.md, with no change there. Each side uses a random address made for this meeting, never its group address.
The connection exists only while the card is open or a code is being tried, besides the group's own connection.

A payload is standard base64 of one type byte and the rest:

| Byte | Rest |
| --- | --- |
| 0 | JSON in clear, padded with spaces to at least 40 bytes. Key exchange only: never a name, id or address of a device |
| 1 | `nonce (12) ‖ AES-256-GCM ‖ tag`, key from the code exchange |
| 2 | The same, key `HMAC-SHA256(t, "slipstream-add/1 seal")`, for a device that scanned |

Additional data for 1 and 2: `slipstream-add/1\n<sender address>\n<recipient address or *>`. Ignore what does not open and every unknown `k`.

**Typed code**, N = new computer, S = the one showing the code:

1. N → all: `{"k":"find"}`. S → N: `{"k":"ready"}`.
2. N → S: `{"k":"hi","msg":"<SPAKE2>"}`. S → N: `{"k":"hi","msg"}`. SPAKE2 as in DEVICE_SYNC.md with the code as password and identities `slipstream-add/1|n|<N address>`, `slipstream-add/1|s|<S address>`.
3. N → S: `{"k":"ok","mac"}`. S → N: sealed (type 1) `{"k":"who","mac","member","members","accounts"}`, or clear (type 0) `{"k":"no"}`, which counts as a wrong try. MACs and derived keys as in DEVICE_SYNC.md, labels `confirm-n`, `confirm-s`, `seal`, `session`, with `<N address><S address>` in place of `session` and the two addresses in place of the ids.
   N goes on only after opening the reply and checking the MAC of S, then shows the question if it has devices of its own, or refuses for another Google account.
4. N → S, sealed: `{"k":"join",…}` with `sig`, `member`, `members`, `hub`, `accounts` as in `/peer/pair/join`; `session` is the first 16 bytes of the derived `session` key in hex. S checks the same things as today, then answers sealed
   `{"k":"joined","members","hub","accounts"}` or `{"k":"refused","error"}`.
   If the card closes before step 4 finishes, S sends clear `{"k":"closed"}` on the hub (best effort) and answers `410 {"error":"offer_closed"}` on the local network.

**Scanned QR:** the phone first calls `POST /lan/v1/pair` at the addresses in the code, as today. Without an answer after 1.5 s (or sooner if all local addresses fail) it also goes to the meeting point and sends `{"k":"pair","body":<the same request body>}` to all, type 2;
the answer is `{"k":"paired","status":200,"body":<the same reply>}`. The first answer counts.

- Every step can be repeated: the same request gets the same answer while the card is open, on either route, so a lost answer never uses up the code or adds a device twice. After a device joins, S keeps its reply for 15 s for retries (refusing all other joiners) before replacing the code, QR offer and meeting point.
- A message is at most 180,000 bytes before sealing. S keeps at most four exchanges at a time.

**Without internet, or without a hub:** N tries the hub first. When it cannot connect or nobody answers within 3 s, it looks on the local network for the computer whose mDNS record has `add=<first 16 hex of SHA-256 of the room secret>`,
present only while the card is open, and sends the same payloads as `POST /lan/v1/add` `{"from","to"?,"b"}` → `{"from","to"?,"b"}`. The certificate is not pinned there: the exchange proves the other side. Only if that finds nothing either does the
error offer "Enter its address".

Shared examples: [`fixtures/add_device.json`](fixtures/add_device.json).

## Goes away

Nearby list, "wants to join" card and code in the notch, `/peer/pair/*`, the 7-day offer, and the choice between Computer and Phone. Browsing with mDNS stays for links between devices and for the fallback above.

## Must hold (tests)

- Computer + computer and computer + phone join through the hub alone, through the local network alone, and with either route dying at any step; one device entry each, one key, one group.
- Two groups join; two different Google accounts do not, and nothing was merged.
- Someone who knows `M` or runs the hub learns no name, id, address, key or member and cannot join or pose as either side without the whole code.
- Five wrong tries replace the code. After fifteen in all, typed codes are refused as if the card were closed until "Add a device" is opened again; the QR code keeps working. A closed card, an old code and an old QR are refused.
- Nothing of the library is ever in a message of this document.
- With the card closed there is no extra connection, thread, timer or mDNS field.
