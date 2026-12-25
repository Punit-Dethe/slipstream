# Locked collections and protected items (contract v1)

A collection can be locked, and a single item can be protected. What is in them is encrypted on every device, on the way between devices and in
Google Drive, and is only shown after the person unlocks it with Windows Hello, Touch ID, Face ID, a fingerprint or the device's own code. Builds on
[COLLECTION_SYNC.md](COLLECTION_SYNC.md), [ACCOUNT_AND_ALL.md](ACCOUNT_AND_ALL.md) and [DEVICE_GROUP.md](DEVICE_GROUP.md). All apps behave the same.

## What the person sees

**Locked collection**

- **Lock** in a collection's menu. Its items leave All, Starred, every other collection and search at once, on every device. The name, colour
  and place of the collection stay visible, with a lock and without a count.
- **Open** asks for Windows Hello or the phone's unlock. One unlock opens all locked collections. Inside, everything works as usual, and search
  looks only in there. They lock again when the Shelf closes, when the phone app leaves the screen, and with "Lock now".
- **Adding never asks.** Anything can be dropped, moved or saved into a locked collection; it disappears into it.
- Moving an item out, removing the lock and deleting the collection or a protected item need the unlock. After removing the lock, items are back in All if they were there
  before. Deleting the collection deletes what is in it, on every device.

**Protected item** (passwords, API keys and similar that Slipstream notices by itself, and anything a person protects: text, links, pictures, files)

- It stays where it is, in All and in its collections, as a card that shows its title and what kind of secret it is, and nothing of what is in it.
- It syncs like any other item, with the same switches: "Sync with your devices" and "Back up to Google Drive" of the collections it is in, and of All.
- Showing, copying, editing, opening and removing the protection ask for the unlock of the device the person is on.
- It stays until somebody deletes it. History limits do not remove it, on any device.
- In a locked collection it is like everything else in there. When it leaves, it is protected again, with its title.

**Every device uses its own unlock.** No device has to be allowed by another one, and there is no code to write down. A new device can open everything as
soon as it has synced. Until the key has arrived, a locked collection says "Its key is still on the way from your other devices".

## What it protects from

- Somebody at an unlocked computer or phone, somebody who looks at the screen, other apps that read Slipstream's files, and a lost disk.
- Not from somebody who can sign in to the owner's Google account: the key travels with the library, also to Drive, so that new devices can open it.

## Rules

- An item that is in a locked collection is in no unlocked one and not in All. Sealing it stamps those memberships `false`. If another device adds one at the
  same time, the lock wins: such an item stays hidden everywhere.
- A locked collection always syncs: "Sync with your devices" cannot be turned off for it, and a collection with it turned off cannot be locked.
  "Back up to Google Drive" keeps working and stores only encrypted content.
- If the backup of a collection was turned off and Drive kept what it had, sealing an item that was in the collection by then still replaces it in Drive.
- The lock is one more stamped collection field, `locked: {v,t}`; newest wins.
- The device that locks seals everything it has. Content that is still readable in a locked collection (added elsewhere before that device heard of the lock, or a
  file the locking device did not have) is hidden at once and sealed by a device that has the key and the content, 60 s after it was seen, so that devices do not all do it.
- The reverse: sealed content that is in All or an unlocked collection and in no locked one, and is not protected by itself, is opened and stamped again by a device that can.
- In a locked collection, stars and memberships are not encrypted, nor are the time an item was added and the device it came from. Everything else is: text, title,
  app, file name, type, size, formats and picture. Of a protected item, the title, the app and the kind of secret are not encrypted either.
- A protected item that is moved into a locked collection leaves a device only after its title is in the box too.
- Secrets from before this version were sealed by one computer for itself. They are sealed again in this form after the update and then sync.

## Keys

All use P-256, AES-256-GCM and HKDF-SHA256, which every system has built in.

- **Box:** seal bytes for a public key. `e` = fresh key pair, `Z` = x coordinate of ECDH, `key = HKDF(ikm Z, salt e.pub ‖ recipient.pub, info "slipstream-box/1", 32)`.
  Box = `01 ‖ e.pub (65, uncompressed) ‖ AES-256-GCM(key, nonce 0¹², aad = purpose, bytes) ‖ tag`. The key is used once, so the nonce is fixed.
- **Vault:** a key pair made with the first lock or the first secret, without asking. `id` = first 8 bytes of SHA-256 of the public key, as hex. Two devices that make one at the same
  time while apart make two vaults. Both stay valid; new content uses the one with the smallest id. Sealing needs only the public key and never asks.
- **At rest:** every device keeps the private key sealed by its system (DPAPI, the Keychain, the Secret Service, the Android Keystore) and asks for the unlock before
  it uses it to show something.
- **On the way:** the key travels in the pseudo collection `vault`, over every route and also in Drive:
  `{"uid":"vault","vault":{"key:<vault id>":{"v":"<base64 private key, 32 bytes>","t":"<stamp>"}}}`. A receiver derives the public key and drops a field whose id does not match.
- A device that cannot store a key it received forgets the field again, so that the next sync brings it once more.
- After a change of the Google account the keys are forgotten with everything else. A saved copy brings them back on the same computer.

## Items

`content` of a sealed item is `{"kind":"locked","text":"","formats":{"sealed":"<base64>"}}`, or for one with a file
`{"kind":"locked","sha256","size","formats":{"sealed"}}`, where `sha256` and `size` are those of the encrypted file. `sealed` = vault id (8 bytes) ‖ box, purpose
`slipstream-item/1`.

- **In a locked collection:** `title` is stamped `null`, `app` and `keys` are left out and forgotten by the receiver.
- **Protected by itself:** `content` also has `"secret":"<kind>"`. `title` and `app` travel as usual, `keys` are left out. Kinds: `api_key`, `password`, `auth_token`,
  `private_key`, `credit_card`, `connection_string`, `sign_in_link`, `license_key`, `protected_note`, `protected_link`, `protected_file`. A receiver shows a kind it does not know as a protected note or file.

The box holds JSON:

```json
{"v":1,"kind":"text|link|color|image|file","text":"…","title":"…","app":"…","icon":"<base64 PNG, at most 32 KiB>","name":"…","mime":"…","size":123,"key":"<base64>",
 "thumb":"<base64 PNG or JPEG, at most 32 KiB>","formats":{"html":"<base64>","rtf":"<base64>"},"link":{"title":"…","description":"…"},
 "in":["all","<collection uid>"],"secret":"<kind>"}
```

- Absent fields are left out. `in` lists where the item was before its collection was locked, for removing the lock. `secret` is there for protected items, also in a
  locked collection, where nothing outside the box tells it. `title`, `app`, `icon` and `in` are only used there.
- `icon` is the small icon of `app`. It is optional: phones ignore it, and a computer without it shows the icon other items of that app have.
- **Encrypted file:** a random 32-byte `key` per file. The file is cut into pieces of 262,144 bytes, each AES-256-GCM with the nonce `f ‖ 000000 ‖ n` (`f` = 1 for the last piece, else 0;
  `n` = number of the piece, 8 bytes big endian), stored as ciphertext ‖ tag one after the other. An empty file is one empty last piece. Any part can be read without the rest.
- JSON over 900 KiB: first `formats` are dropped, then the text goes to the file as UTF-8 (`kind` stays, `text` is absent, `key` is present).

## Limits

- Content that was in Drive before it was sealed is replaced at once in the records; files stay up to 30 days until the usual clean-up, only readable in the owner's Google account.
- Opening decrypts to memory. A file that is opened, copied or dragged is decrypted to a temporary folder, which is wiped on locking and on start.
- Devices with an app older than this version do not take part.

Fixtures: [locked_collections.json](fixtures/locked_collections.json). All three apps test against it.
