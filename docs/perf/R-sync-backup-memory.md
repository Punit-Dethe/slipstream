# R: memory with sync and backup on (`3d099437`, 2026-12-25)

Windows 11 x64, i5-14600KF, release build with `--features shelf`. MiB, sampled every 60 ms. **Memory** is private working set (Task Manager
"Memory"), **commit** is private bytes.

## The installed app, signed in and connected

A real profile with about 370 items, Google Drive backup on (192 MB in Drive), connected to the hub, one phone in the group.

| State | Memory at the end | Peak | Commit |
| --- | ---: | ---: | ---: |
| Start, connect and first check of Drive (20 s) | 2.3 | 7.3 | 7.4 |
| Closed and connected, 75 s | 1.7 | 2.8 | 6.9 |
| Closed after 3 h of use, 90 s | 2.1 (mean) | 2.6 | 10.4 |
| Shelf open | 6.9 | 7.3 | 10.9 |
| Scrolling | 6.8 | 6.9 | 10.8 |
| Searching | 6.5 | 8.9 | 10.5 |
| Preview of an image | 11.0 | 12.6 | 15.1 |
| Video playing in the preview | 11.4 | 11.6 | 15.9 |
| 5 s after closing | 1.5 | - | 8.2 |
| A new text is synced and backed up | 3.8 | 5.8 | 10.3 |
| A 40 MB file is backed up to Drive | 2.0 | 9.4 | 9.9 |
| Desktop app window (own process) | 5.2 | - | 6.1 |

Closing a playing video peaks at 13.8. The highest commit in the whole session was 20.8.

## A new computer joins (two scratch profiles on one PC)

The stress library of 2,000 items. The new computer received all 520 items of the shared collections, with 427 MB of files, in about 15 s. The rest is
history older than its 15 day limit.

| Side | Peak memory | Peak commit | 10 s after the transfer |
| --- | ---: | ---: | ---: |
| Computer that has the library | 16.5 | 19.6 | 3.9 |
| New computer | 16.0 | 18.9 | 1.7 |

## Against 0.1.7 (harness, 500 items, no account, one run each)

| State | 0.1.7 | New |
| --- | ---: | ---: |
| Closed, never opened | 0.41 | 0.50 |
| Shelf open | 6.09 | 6.80 |
| Scrolled | 6.54 | 7.29 |
| Preview | 10.46 | 11.21 |
| Closed again, 5 s | 1.26 | 1.15 |
| Commit, closed | 7.26 | 8.50 |

Not measured: the first backup of a large library to a new Google account.
