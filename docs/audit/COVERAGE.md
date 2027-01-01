# What has been checked, and how well

Audits of Slipstream never finish. This file says what was looked at, how, and why we decided what we did, so that the
next audit can go somewhere new. It does not say that anything is free of faults.

Decisions compared with CrossPaste are in [CROSSPASTE.md](CROSSPASTE.md).

## Rules

1. **Look first, read this afterwards.** Whoever audits an area goes through it with fresh eyes, notes what they find,
   and only then compares with the lines below. A fault that hides next to something listed here is found that way and
   no other.
2. **A line is evidence, not a tick.** It says what was tried, on what, and when. "Read" is the weakest kind.
3. **A line expires** when the code around it changes. The everyday cases below are tried again before every release,
   whatever this file says.
4. **A fault has neighbours.** After fixing one, look for the same mistake in the other direction, on the other systems
   and in the code next to it, and write down where you looked.
5. A line that turns out to be wrong stays, with what was missed. That is the most useful thing in this file.

Kinds of evidence, strongest first: **Real** (real devices and networks), **Lab** (the real app on virtual computers),
**Simulator** (two or three app cores over real connections with faults put in), **Test** (one part alone), **Read**.

## Everyday cases, before every release

- Copy text, a link, a picture and a file on each computer. It is on the other one within a second or two.
- Put each kind into a collection on every device. Open it on every other device.
- Quick Send in both directions: a photo, a video of a few hundred megabytes, four files at once.
- The same with the phone app behind other apps, closed, and with the screen off.
- Switch Wi-Fi off and on in the middle of a large file, in both directions.
- Leave home: the phone on mobile data gets a change to a collection, and sends one back.
- Delete, rename and move on one device while another is off. Switch it on.

## What was tried

| When | Area | Evidence | What was tried | Result |
|---|---|---|---|---|
| 2026-12-31 | Computer to phone, app off | Real (Android 16, Wi-Fi, Google's push) | Small file to a phone in the background, with the screen off, locked, in forced deep sleep, with the app ended, and with the app ended while Wi-Fi was off | Was never woken when its last request was still parked on the computer. Fixed: 21 of 21 within 3.5 s |
| 2026-12-31 | Computer to phone, network cut | Real | 60 MB with Wi-Fi off for 5 and 20 s, a change to mobile data, airplane mode, app ended, app left | Waited up to 45 s after the network was back, for the same reason. Fixed: goes on within a few seconds |
| 2026-12-31 | Computer to computer | Lab, Simulator | Links replaced, programs killed, no name lookup, copies during large files, 200 random orders | Eight faults fixed |
| 2026-12-31 | What stays in History | Test | Limits by number and by days, for text and files, with stars and collections | Rules changed on purpose, see CROSSPASTE.md. **Missed the limit by size**, see below |
| 2026-12-31 | Phone to computer, network cut | Real | 45 MB into a collection and 60 MB as Quick Send, with Wi-Fi off, a change to mobile data, airplane mode, app ended, app left; 400 MB without a cut | A sent file was refused as "busy" while the dead upload still held its place, and gave up. Fixed: one whole copy each time, 6 to 30 s |
| 2026-12-31 | Computer app closed before or during a transfer | Real | Closed for 5, 20 and 40 s, both directions | The phone waited up to 60 s before it looked again. Fixed: within 8 s while the app is open |
| 2026-12-31 | Changes while apart | Real | Text, file, star, delete and Quick Send made while the computer app was closed or the phone away; both sides changing one entry | Right on both sides within 5 s. Files that came by Drive waited 40 s after every start. Fixed: 7 s |
| 2026-12-31 | Phone restarted | Real | File sent before the first unlock and after it, app never opened | Arrives, the first one 21 s after the unlock. The wake for it was dropped after 5 minutes; now kept for 7 days |
| 2026-12-31 | Phone away on mobile data, Drive and hub | Real | Text, photo, video and document into a collection from the phone, text from the computer | Took 2 to 4 minutes instead of seconds. Computers and iPhones refused every introduction of an Android phone over the hub, and whoever changed networks was not introduced to again. Both fixed. Every app had tested only against messages made by itself: test what one app **really sends** on the others |
| 2026-12-31 | Phone away for longer than it keeps trying | Real | File sent while the locked phone, app gone and in forced deep sleep, was away from the Wi-Fi for 15 s to 7 minutes, with and without mobile data | Arrives 4 to 5 s after the Wi-Fi is back |
| 2026-12-31 | History filled with large files | Real, Test | Found by accident: sixteen test files of 45 MB in collections emptied the History of the computer they were synced to | The limit by size took everything older, text too, and counted files that it could not free. Dictations that All does not show used up its places. Both fixed |
| 2026-12-31 | Many changes at once | Real | 40 texts on each side in the same seconds, some starred and some deleted at once; 33 kinds of files both ways, compared by checksum | Both sides the same 0.2 s after the last one |
| 2026-12-31 | Collection without backup | Real | Changes while the phone is on mobile data, then home again | Never goes to Drive or over the hub. Right within 5 s of coming home |
| 2026-12-31 | Change while the network switches | Real | Text added in the 2 s between Wi-Fi and mobile data | Arrives after 19 s, by the regular look at Drive |
| 2026-12-31 | Drive after large deletions | Real, Test | 221 entries and 1 GB of files deleted at once | The settings counted each deletion as one more item in the backup. Fixed. The files themselves stay in Drive for 30 days on purpose |
| 2026-12-31 | File added on the phone while the computer app is closed, 8 MB | Real, Test | 25 starts after the fix: closed for 6 and 20 s, closed again before it was done, and with everything left to merge | 1 to 9 s. Before, some starts took 30 to 40 s: a file already in Drive waited until everything else had been read and merged, one small file at a time, although the phone had named it over the Wi-Fi after 2 s. A program closed in the middle of that began again with the whole list |
| 2026-12-31 | Wake message that gets lost | Real, Test | About 160 wakes in one day, app closed, screen off, deep sleep, app just updated | The phone reacts 0.3 to 3 s after the message. Twice Google lost it or delivered it late, and the file took 36 and 39 s, because the second message went out after 31 s. Now after 10 s |
| 2026-12-31 | A newer copy while an older file is still arriving | Test, Lab | Own copy made during the transfer, over bad connections | The late file replaced the newer copy. Fixed |
| 2027-01-01 | Who can hold a listener up | Test | Head and body trickled a byte at a time, endless header lines: LAN server, local API. Sign-in listener read | LAN server and local API could be held for days, no pairing or token needed. Fixed. Sign-in listener has one deadline and a fixed buffer. Not done: nothing stops one address taking every LAN connection again and again |
| 2027-01-01 | File names from another system | Test, Read | Long non-Latin names: computer shelf, received files, Android cleaner (alone, not in the app), iPhone cleaner (read, left to CI) | Names legal on Windows could not be written on Linux or macOS, and the phones cut by characters, not bytes. Fixed |
| 2027-01-01 | Internet services | Test, Read | `hub/` and `relay/` with their tests, client send limits read. `worker/` read | Relay read a body of any size when no length was declared. Fixed. No app calls `worker/` |
| 2027-01-01 | Text from the clipboard | Test | 400,000 random strings through type and secret detection and transforms, 1 MB repeats, 4,000 random searches | Nothing found |
| 2027-01-01 | Link previews, protected items | Read | Private-address guard, what Protect and Lock leave on disk and their tests, cleanup of readable copies | Nothing found |
Not tried: a phone that slept for hours by itself, a phone without Google services, a computer that sleeps in the middle
of a transfer, networks that keep devices apart, more than three computers.

What to learn from the emptied History: it was noticed only because the two devices were compared item by item after a
long series of tests. The rules had been read and tested the same day, one limit at a time. Compare the **whole** content
after a long run, not only what the test itself made.

What to learn from the first two lines: they are one fault, and it had been looked for in the wrong place twice. A
request that waits says that a device **was** there. Nothing may be concluded from it about now. The same mistake was
found between computers on the same day.
