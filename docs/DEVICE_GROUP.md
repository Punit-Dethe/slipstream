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
 "added":{"by":"<computer id>","t":"<stamp>","sig":"<base64>"},
 "removed":{"by":"<id>","t":"<stamp>","sig":"<base64>"}|null,
 "profile":{"by":"<id>","t":"<stamp>","sig":"<base64>"}}
```

- Every device has its own key. New computers and phones use ECDSA P-256. Computers keep their existing LAN certificate,
  including certificates using ECDSA P-384, Ed25519 or RSA. `key` is the LAN certificate (computers) or the public key as SPKI (phones), and
  `id = SHA-256(key bytes)`, so a record cannot claim someone else's id. Private keys never leave the device (Keychain, Android Keystore, or the
  existing protected key file). Stamps are the clock stamps of COLLECTION_SYNC.md.
- `sig` uses the signer's key over the literal UTF-8 bytes of `slipstream-member/1\n<id>\n<kind>\n<t>`. P-256 signatures are
  ECDSA-SHA256 in DER. P-384 uses ECDSA-SHA384 in DER, Ed25519 uses its raw signature, and RSA uses PKCS#1 v1.5 with SHA-256.
  Keys, nonces and signatures use standard padded base64.
- Admission, removal and profile have independent stamps. The newer of `added` and `removed` determines whether a device is
  in the group. Device name, OS, addresses, port and push registration share one signed profile snapshot. A profile signature covers
  `slipstream-profile/1\n<id>\n<t>\n` followed by a compact UTF-8 JSON array
  `[os,name,[address,...],port,[fcm_token,ticket,updated_at]|null]`. Use JSON string escaping for control characters, quotes and
  backslashes, and leave other Unicode and forward slashes unescaped. `name.t` equals the profile stamp. The device can sign
  its own profile. A computer can also attest a profile when enrolling a device or receiving a phone's authorized push update.
- **Accepting a record** from another member: the sender is an accepted member, `id` and `sig` verify, and the adder is an accepted computer.
  Phones cannot add devices, so a stolen phone cannot let others in.
  An optional `grants` array carries the newest older admission from each other issuer, with the same shape and signature input as
  `added`. Keep these independent approvals so two computers do not depend solely on each other's approval. A receiver can follow
  any grant whose issuer it already accepts. Approvals of the same admission keep its entire stamp, including the original device
  suffix. Verify the approval with the key of `by`. For equal stamps, prefer the greatest issuer ID among accepted issuers.
- **Trust starts at pairing**: the code or QR approves the other side *and its list*. A computer signs every record it accepted that way
  itself before passing it on, using the original admission stamp.
- **Removing** works from any device and applies everywhere. Sign `slipstream-remove/1\n<target id>\n<t>` with the removing device's key.
  A removal sent to another member is carried in the target's signed record. The computer that applies a removal re-signs live records the removed
  device had added, using the original admission stamps. A removed device gets `401 {"error":"removed"}`, forgets the group and
  its credentials, and keeps its own copy of the items. A computer's refusal at sign-in also carries `members`: the signed removal and its
  signer's admission, so a returning computer verifies the removal before it forgets the group. A later code, QR or cloud sign-in can supersede the removal.
- **Leaving** is removing yourself.
- Stamp a removal (including leaving) or an explicit re-join with the local clock, at least one counter step after the newest stamp
  that decides whether the target is in the group: `added`, `removed` and the grants, not its profile. Bumping the record stamp for this rule does not advance the local clock.
- **Only stamps up to a day ahead count.** The latest time that counts is 24 hours after now, by the clock that the hub corrected ([HUB.md](HUB.md#when-a-device-is-connected)), or the
  device's own stamp clock if that is later. An admission, grant, removal, profile or [account entry](ACCOUNT_AND_ALL.md#3a-one-group-one-google-account) with a later stamp is ignored on every route, and the rest of its
  record is still used. A stored one counts as absent. Nothing is lost by that: every exchange carries the whole list, so an ignored entry is taken once its time counts.
- A device whose own clock was more than a day ahead signs what it said itself (its profile, account entry, removals and, on a computer, approvals) again with the right time once the hub has told it. Only the
  hub's time turns its stamp clock back.

## Joining

> How a device is added is defined by [ADD_DEVICE.md](ADD_DEVICE.md), which wins over the code flow and the QR call below.

- Devices signed in to the same Google account belong to one group, without a question or a code. See [CLOUD.md](CLOUD.md#joining-by-signing-in-contract-v2).
- Computer joins computer: the code flow of DEVICE_SYNC.md. `pair/start` and its reply carry `key` and the certificate must
  match the TLS pin. A successful `pair/confirm` returns the acceptor MAC, an opaque short-lived `ticket` and an `also_joining`
  preview (id, name and OS). It grants no membership by itself. Once the initiator approves, it sends
  `POST /lan/v1/peer/pair/join` with `{session,ticket,sig,member,members}`. Sign
  `slipstream-join/1\n<acceptor id>\n<initiator id>\n<session>` with the initiator's LAN key. The acceptor grants membership
  and returns `{"members":[…]}`. The same request can be retried until the pairing session expires.
- Phone joins: scans the QR of any computer. `POST /lan/v1/pair` takes optional `"key","kind","os","members"` and then replies with
  `"member"` (the phone's signed record) and `"members"`. Without `key` it is an older app and gets today's behaviour.
- A phone paired before this version upgrades by itself: `POST /lan/v1/mesh/upgrade` `{"key","os","name"}` with its old token → the same
  reply. Retrying with the same key returns the same member record; the old token stops working after the first authenticated request
  using the new session. Pending and staging outbox items move to the member id.
- If both sides already belong to groups, the groups become one. The screen says which other devices come along before confirming.
- A new member first receives everything (full library snapshot) and sends what it has. Joining never deletes anything.

## Sessions

Any member can call any computer, also one it has never met:

1. `POST /lan/v1/mesh/challenge` `{"id"}` → `{"nonce":"<base64 32 bytes>"}` (single use, 60 s).
2. `POST /lan/v1/mesh/session` `{"id","nonce","sig","member"?}` → `{"token","expires_in":86400,"members":"<digest>"}`. `sig` is over
   `slipstream-session/1\n<server id>\n<client id>\n<nonce>`. `member` is the caller's own record: a computer that has not heard of the caller
   yet accepts it on the spot if the record is acceptable.

The server certificate is pinned to the member's id as before. Treat the returned token as an opaque string. Tokens are random,
live in memory only, and die with a removal.
Errors: `401 unknown_device`, `removed`, `session_expired` (get a new session), `bad_signature`.

- `POST /lan/v1/mesh/members` `{"members":[…]}` → `{"members":[…]}`: both sides merge. Done after a session starts when the digests differ, and
  whenever the list changes. `digest` = SHA-256 over the UTF-8 lines `<id> <newest stamp in the record, not counting grants>\n` sorted by id,
  including the final LF. For a removed device the stamp is that of its removal. Hex digests use lowercase.
- Computers may use `/peer/*`, `/outbox*`, `/file`, `/quick`. Phones may use everything phones use today plus `/peer/library` and
  `/peer/blob?item=`. The clip feed is for computers only.

- The messages above also carry the hub key ([HUB.md](HUB.md#the-key)) and which Google account each member uses ([ACCOUNT_AND_ALL.md](ACCOUNT_AND_ALL.md#3a-one-group-one-google-account)). Members that do not know these
  fields ignore them.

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

The generated [device-group fixtures](fixtures/device_group.json) include verification cases, the digest encoding and a phone session signature.
The [time limit fixtures](fixtures/time_limit.json) hold the cases for stamps and hub key numbers that count or not. All three apps test against both.
