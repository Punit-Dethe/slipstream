# Decisions compared with CrossPaste

CrossPaste solves the same problem as our copies between computers and has more users reporting faults. We look at what
it decided, what its users complained about, and whether we should decide the same. This file records the outcome, so
the next comparison starts from the reasons and not from zero.

Its code is under AGPL. Only a study session reads it, and writes down behaviour in its own words. Whoever builds here
works from that description and never from the code. Nothing of its code, names or tests may enter this repository.

How to run a comparison, and how far to trust a line below: the rules in [COVERAGE.md](COVERAGE.md#rules) apply here too.

| Compared | Theirs | Ours |
|---|---|---|
| 2026-12-31 | 3.0.1 (2026-12-29) | `feat/cross-device-sync` after 0.2.0 |

"Reasoned" means read in code on both sides. "Seen" means we ran ours.

## Followed

| Decision | Why | How sure |
|---|---|---|
| Received file names keep their ending and are changed only where a system cannot store them | Long names lost ".pdf", and "Company plan" was treated as a reserved name | Seen: 11 kinds of names between computer and phone |
| A deliberate copy always goes out | Content that had just arrived was held back for 30 seconds, also when the person copied it again after something else | Test |
| Try longer when another program holds the clipboard | A received copy went to history only, without a word | Test |
| Put received pictures on the Windows clipboard as PNG as well | Some programs look only for PNG, or lose transparency with a bitmap | Test |
| Large files never cost anything else its place | The size limit is about the disk: it covers only files stored for History alone, and the newest always stays. Text, files in collections and copied files still in their own folder neither count nor go. Dictations kept out of All don't use up its places | Test |
| Keep text longer than files | A sentence costs nothing to keep. Files and pictures go after 15 days, text only by the item limit, now 1,000 for new installs. A shorter history that somebody chose still covers everything | Test |
| One card for the same text from two computers | Two equal cards help nobody. The card moves to the top wherever it is copied next. Files stay separate, because each computer has its own | Test |
| Pause leaves the clipboard alone in both directions | Somebody who pauses is handling something. A copy from another computer still goes to history | Reasoned |
| Say when a copy was not kept or not sent | Text or a picture over the limit, a folder, a file over the limit. One quiet line, once an hour at most, and nothing when files are switched off on purpose | Test |

## Ours kept, on purpose

| Ours | Theirs | Why ours |
|---|---|---|
| A received copy never replaces something you copied meanwhile | The newest arrival wins | A large file that finishes late must not take the clipboard from you |
| Only a copy at most 15 seconds old reaches the clipboard. Older ones go to history | A switch, off by default, can put the newest missed copy there | Pasting something from hours ago is a surprise |
| Things that look like a password are recognised and never sent as live copies | Relies on the mark a password manager sets | Passwords are also copied from notes and terminals |
| Always encrypted | An option, off by default | Nobody should have to know about it |
| One group of devices. A device joins once and is removed once | Each two devices pair with each other | Fewer steps, and no forwarding through a third computer |
| Collections, stars, titles, edits and deletes reach every device | Stay on one device | The main reason our sync exists |
| A copy of several things arrives whole or leaves the clipboard alone | | Half a copy is worse than the previous one |
| Phones take no part in live copies. They have collections, history and Quick Send | Phones share the clipboard | Phone systems do not let an app read or write it dependably in the background |
| Four kinds can be switched off | Seven | Four are understood without explanation |
| Copies between computers need the same network | Also over VPN, with a choice of adapter | Finding the right adapter by itself works. A choice would mostly be chosen wrongly |
| A pasted item keeps its place in the list | Moves to the top | The list must not shift while you paste several |
| Link previews are off until switched on | On | They open links, which spoiled one-time links for their users |
| Text with a picture arrives as text | Both | Spreadsheet cells would otherwise become pictures |

## Open, for the owner to decide

| Question | What a person sees today |
|---|---|
| Warn when the network is marked Public or blocks finding devices | The page only says "Offline" |
| Send folders | They stay behind, now with a note |
| Pick an excluded app from a list | The name has to be typed |
| Slides and shapes that stay editable | They arrive as a picture or text |
| "New copies to share" also refuses incoming ones of that kind | The words promise less than the switch does |
| Copies made through a remote desktop between two computers in the group | Probably two equal copies. Not reproduced |

## Complaints of their users worth trying on ours

Each needs a real machine, so reading code does not settle it.

- Saving in the Windows Snipping Tool while the app runs
- Rich text copied from a JetBrains editor
- A received picture pasted into a web app
- The same picture copied in two encodings
- Moving the storage folder, and a settings file that cannot be read
- The window opening by itself after a cold start
