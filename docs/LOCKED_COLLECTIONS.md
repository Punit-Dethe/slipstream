# Locked collections (contract v1)

A collection can be locked. What is in it is encrypted on every device, on the way between devices and in Google Drive, and is only
shown after the person unlocks it with Windows Hello, Touch ID, Face ID, a fingerprint or the device's own code. Builds on
[COLLECTION_SYNC.md](COLLECTION_SYNC.md), [ACCOUNT_AND_ALL.md](ACCOUNT_AND_ALL.md) and [DEVICE_GROUP.md](DEVICE_GROUP.md). All apps behave the same.

## What the person sees

- **Lock** in a collection's menu. Its items leave All, Starred, every other collection and search at once, on every device. The name, colour
  and place of the collection stay visible, with a lock and without a count.
- **Open** asks for Windows Hello or the phone's unlock. One unlock opens all locked collections. Inside, everything works as usual, and search
  looks only in there. They lock again when the Shelf closes, when the phone app leaves the screen, and with "Lock now".
- **Adding never asks.** Anything can be dropped, moved or saved into a locked collection; it disappears into it.
- Moving an item out, removing the lock and deleting the collection need it open. After removing the lock, items are back in All if they were there before.
- **A new device** sees the collection but cannot open it until another device allows it once: "Allow *MacBook* to open locked collections?" is asked
  in an open locked collection. Being in the same Google account is not enough, so someone who gets into the account cannot read them.
- **Recovery code.** The first lock shows a code of 25 letters and digits. It opens locked collections when no other device is left. Slipstream
  cannot show it again, but can make a new one, which replaces the old one.

## Rules

- An item that is in a locked collection is in no unlocked one and not in All. Sealing it stamps those memberships `false`. If another device adds one at the
  same time, the lock wins: such an item stays hidden everywhere.
- A locked collection always syncs: "Sync with your devices" cannot be turned off for it, and a collection with it turned off cannot be locked.
  "Back up to Google Drive" keeps working and stores only encrypted content.
- The lock is one more stamped collection field, `locked: {v,t}`; newest wins.
- The device that locks seals everything it has. Content that is still readable in a locked collection (added elsewhere before that device heard of the lock, or a
  file the locking device did not have) is hidden at once and sealed by a device that has the key and the content, 60 s after it was seen, so that devices do not all do it.
- The reverse: sealed content that is in All or an unlocked collection and in no locked one is opened and stamped again by a device that can.
- Stars and memberships are not encrypted, nor are the time an item was added and the device it came from. Everything else is: text, title,
  app, file name, type, size, formats and picture.
- Items protected one by one become part of the locked collection and then sync. The envelope remembers it (`secret`).

## Keys

All use P-256, AES-256-GCM and HKDF-SHA256, which every system has built in.

- **Box:** seal bytes for a public key. `e` = fresh key pair, `Z` = x coordinate of ECDH, `key = HKDF(ikm Z, salt e.pub ‖ recipient.pub, info "slipstream-box/1", 32)`.
  Box = `01 ‖ e.pub (65, uncompressed) ‖ AES-256-GCM(key, nonce 0¹², aad = purpose, bytes) ‖ tag`. The key is used once, so the nonce is fixed.
- **Vault:** a key pair made with the first lock. `id` = first 8 bytes of SHA-256 of the public key. Two devices that lock at the same time while apart make two
  vaults. Both stay valid; new content uses the one with the smallest id. Anyone with the public key can add, only the private key opens.
- **At rest:** computers seal the private key with DPAPI, the Keychain or the Secret Service and ask before using it to show something. Phones keep it encrypted by a
  hardware key that needs the person's unlock for every use (Keychain with user presence, Android Keystore with user authentication).
- **Box key of a device:** its own key pair for receiving the vault.

The keys travel in the pseudo collection `vault`, `{"uid":"vault","vault":{"<field>":{v,t}}}`, over every route and also in Drive:

| Field | Value |
| --- | --- |
| `box:<member id>` | `<base64 public key>.<base64 signature>`, signed with the member's key over `slipstream-box-key/1\n<member id>\n<base64 public key>` |
| `wrap:<vault id>:<member id>` | base64 box of the vault's private key (32 bytes) for that member, purpose `slipstream-vault/1\n<vault id>\n<member id>` |
| `code:<vault id>` | base64 AES-256-GCM of the private key, key `HKDF(ikm code, salt vault id bytes, info "slipstream-recovery/1", 32)`, nonce 0¹², no aad |

- A device writes its own `box:` field when it starts with this version. A `box:` that does not verify with the member's key counts as absent.
- When a vault is made, it is wrapped for every member that has a box key. Later members need "Allow". A device that got the vault back from the code wraps it for itself.
- A device uses only vault keys it opened itself: it derives the public key from the private one and never takes a public key from a record.
- A removed device keeps what it could read before, but no longer gets anything new.
- **Code:** 25 characters of `0123456789ABCDEFGHJKMNPQRSTVWXYZ`, shown as five groups. Typing is forgiving: lower case, spaces and dashes are fine, `O` is `0`, `I` and `L` are `1`.

## Items

`content` of a sealed item is `{"kind":"locked","text":"","formats":{"sealed":"<base64>"}}`, or for one with a file
`{"kind":"locked","sha256","size","formats":{"sealed"}}`, where `sha256` and `size` are those of the encrypted file. `sealed` = vault id (8 bytes) ‖ box, purpose
`slipstream-item/1`. `title` is stamped `null`, `app` and `keys` are left out and forgotten by the receiver.

The box holds JSON:

```json
{"v":1,"kind":"text|link|color|image|file","text":"…","title":"…","app":"…","name":"…","mime":"…","size":123,"key":"<base64>",
 "thumb":"<base64 PNG or JPEG, at most 32 KiB>","formats":{"html":"<base64>","rtf":"<base64>"},"link":{"title":"…","description":"…"},
 "in":["all","<collection uid>"],"secret":true}
```

- Absent fields are left out. `in` lists where the item was before it was sealed, for removing the lock.
- **Encrypted file:** a random 32-byte `key` per file. The file is cut into pieces of 262,144 bytes, each AES-256-GCM with the nonce `f ‖ 000000 ‖ n` (`f` = 1 for the last piece, else 0;
  `n` = number of the piece, 8 bytes big endian), stored as ciphertext ‖ tag one after the other. An empty file is one empty last piece. Any part can be read without the rest.
- JSON over 900 KiB: first `formats` are dropped, then the text goes to the file as UTF-8 (`kind` stays, `text` is absent, `key` is present).

## Limits

- Content that was in Drive before the lock is replaced at once in the records; files stay up to 30 days until the usual clean-up, only readable in the owner's Google account.
- Opening decrypts to memory. A file that is opened, copied or dragged is decrypted to a temporary folder, which is wiped on locking and on start.
- Devices with an app older than this version do not take part.

Fixtures: [locked_collections.json](fixtures/locked_collections.json). All three apps test against it.
