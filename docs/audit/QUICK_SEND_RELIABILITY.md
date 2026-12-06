# Quick Send reliability

**Save to device** exports a file into the Received folder in Settings, which defaults to Downloads.
The save control shows a spinner while a worker copies the bytes and a tick after publication.
The tick survives reopening the Shelf or app. Saving the same item again does nothing.
An existing filename gets a numbered suffix. The copy is staged in the destination folder and
published under its final name only after it is complete. Failed exports clear the spinner and can
be retried. The temporary original keeps its timer, and the export survives its expiry or deletion.

Dropping a Quick Send item on **All** or on a collection creates a permanent copy in the library.
Collection drops tag the copy. All preserves an existing tag, and repeated drops reuse the copy.
The Quick Send card keeps its timer and shows **Saved** while a permanent library copy exists.
Stars are available on library items. Legacy saved receives remain accessible through Received.

| Checked | Result and coverage |
| --- | --- |
| All and collection promotion, repeat drops, expiry and file ownership | Save formerly moved the received file or cleared the source TTL in place. `quick_send_saved_copy_survives_expiry_without_duplicates` covers both targets, repeat drops, source expiry, data survival, category deletion, and cleanup of the library payload. `quick_send_hits_all_on_every_edge` exercises Slint layout on all four edges. |
| Favorites, lane changes and dedupe | Quick Send items reject starring. `actions_route_file_changes_through_drop_store_and_text_changes_through_sqlite` checks collision-safe exports, dedupe against existing library text, source TTL, and delete routing. `audit_deleting_promoted_quick_send_in_shared_category_returns_204` verifies a shared copy syncs with a separate ID and can be deleted independently. |
| History sweeps and collection changes | Existing tags and favorites already exempt ordinary History rows. Saved copies need their own exemption because All has no tag and favorites can be removed. The promotion regression checks the age and byte sweeps after deleting the collection. Existing SQLite and sync tests cover category identity, rename, deletion, and tagged and favorite retention. |
| Save progress and expiry | The shelf test holds a fake writer open and runs an event-loop heartbeat. DropStore tests cover staged publication, collision naming, cleanup and retry, and expiry during a copy. |
| Shared paths and deletion | Existing owned-file deletion checks remaining SQLite references. DropStore owns Quick Send paths and uses unique destinations. Promotion gives the library its own path and the tests expire or delete entries in both stores. |
| Restart during transfer | LAN partial transfers already resume by offset and stale partials are reaped. The receive move journal already cleaned staging when publication failed, but a crash after cross-volume publication could strand the original file. `restart_removes_source_left_after_cross_volume_publish` reproduces the leftover source and verifies cleanup on startup. Existing journals without a source still load. |
| Disk-full and permission failures | The streamed owned-file writer stages exclusively and cleans up when a write or publication fails. Promotion removes a published candidate on transaction failure and leaves the source row alone. The promotion regression simulates a short source and verifies that the original remains intact. Physical disk exhaustion and OS permission changes were not injected. |
