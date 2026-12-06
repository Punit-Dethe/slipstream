# Quick Send reliability

Quick Send is an inbox. All, collection pills, the card menu, Save to device and the favorite star
promote into the same SQLite library and owned-file folder as clipboard history, under the active
profile's state directory. The Quick Send card retains its original timer and displays Saved alongside it.
The copy owns streamed file bytes and survives History limits, source deletion, and expiry. A star
belongs to the library copy. Unstarring the copy or deleting its category leaves it saved in All.
The library currently has one collection tag per item. Saving to a different collection changes that tag.
All adds no tag and preserves an existing one. Repeating a save reuses its copy or a matching library
item with safe file ownership. Legacy saved receive records remain available through the receive index. The desktop Received activity
page uses a separate legacy endpoint for moving files into its Received folder. This change covers
Shelf card actions and their Shelf API equivalents.

| Checked | Result and coverage |
| --- | --- |
| All and collection promotion, repeat drops, expiry and file ownership | Save formerly moved the received file or cleared the source TTL in place. `quick_send_saved_copy_survives_expiry_without_duplicates` covers both targets, repeat drops, source expiry, data survival, category deletion, and cleanup of the library payload. `quick_send_hits_all_on_every_edge` exercises Slint layout on all four edges. |
| Favorites, lane changes and dedupe | Favorites moved received files in place. The favorite now lives on the library copy. `actions_route_file_changes_through_drop_store_and_text_changes_through_sqlite` checks favorite survival, dedupe against existing library text, source TTL, and delete routing. `audit_deleting_promoted_quick_send_in_shared_category_returns_204` verifies a shared copy syncs with a separate ID and can be deleted independently. |
| History sweeps and collection changes | Existing tags and favorites already exempt ordinary History rows. Saved copies need their own exemption because All has no tag and favorites can be removed. The promotion regression checks the age and byte sweeps after deleting the collection. Existing SQLite and sync tests cover category identity, rename, deletion, and tagged and favorite retention. |
| Shared paths and deletion | Existing owned-file deletion checks remaining SQLite references. DropStore owns Quick Send paths and uses unique destinations. Promotion gives the library its own path and the tests expire or delete entries in both stores. |
| Restart during transfer | LAN partial transfers already resume by offset and stale partials are reaped. The receive move journal already cleaned staging when publication failed, but a crash after cross-volume publication could strand the original file. `restart_removes_source_left_after_cross_volume_publish` reproduces the leftover source and verifies cleanup on startup. Existing journals without a source still load. |
| Disk-full and permission failures | The streamed owned-file writer stages exclusively and cleans up when a write or publication fails. Promotion removes a published candidate on transaction failure and leaves the source row alone. The promotion regression simulates a short source and verifies that the original remains intact. Physical disk exhaustion and OS permission changes were not injected. |
