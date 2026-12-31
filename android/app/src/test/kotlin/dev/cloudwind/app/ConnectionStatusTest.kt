package dev.cloudwind.app

import dev.cloudwind.app.ui.ConnectionTone
import dev.cloudwind.app.ui.connectionButtonContentDescription
import dev.cloudwind.app.ui.connectionPopoverModel
import dev.cloudwind.app.ui.formatLastSyncDateTime
import dev.cloudwind.core.ConnectionState
import java.time.ZoneId
import java.time.ZonedDateTime
import java.util.Locale
import org.junit.Assert.assertEquals
import org.junit.Test

class ConnectionStatusTest {
    private val utc = ZoneId.of("UTC")

    private fun ms(year: Int, month: Int, day: Int, hour: Int, minute: Int, zone: ZoneId = utc): Long =
        ZonedDateTime.of(year, month, day, hour, minute, 0, 0, zone).toInstant().toEpochMilli()

    @Test
    fun content_description_distinguishes_connected_pc_fallback_and_disconnected() {
        assertEquals("Connected to Studio PC", connectionButtonContentDescription(connected = true, pcName = "Studio PC"))
        assertEquals("Connected to Studio PC", connectionButtonContentDescription(connected = true, pcName = "  Studio PC  "))
        assertEquals("Connected to your computer", connectionButtonContentDescription(connected = true, pcName = ""))
        assertEquals("Connected to your computer", connectionButtonContentDescription(connected = true, pcName = "   "))
        assertEquals("Not connected", connectionButtonContentDescription(connected = false, pcName = "Studio PC"))
        assertEquals("Not connected", connectionButtonContentDescription(connected = false, pcName = ""))
    }

    @Test
    fun last_sync_date_time_formats_never_today_yesterday_same_year_and_prior_year() {
        val now = ms(2026, 12, 5, 16, 40)

        assertEquals("Never synced", formatLastSyncDateTime(0L, now, utc, Locale.US))
        assertEquals("Never synced", formatLastSyncDateTime(-100L, now, utc, Locale.US))
        assertEquals("Today, 09:05", formatLastSyncDateTime(ms(2026, 12, 5, 9, 5), now, utc, Locale.US))
        assertEquals("Yesterday, 23:45", formatLastSyncDateTime(ms(2026, 12, 4, 23, 45), now, utc, Locale.US))
        assertEquals("Nov 18, 08:30", formatLastSyncDateTime(ms(2026, 11, 18, 8, 30), now, utc, Locale.US))
        assertEquals("2025 Dec 15, 18:20", formatLastSyncDateTime(ms(2025, 12, 15, 18, 20), now, utc, Locale.US))
    }

    @Test
    fun last_sync_date_time_handles_year_boundary_yesterday_unknown_now_and_timezones() {
        val jan1 = ms(2026, 1, 1, 0, 30)
        val dec31 = ms(2025, 12, 31, 23, 55)
        assertEquals("Yesterday, 23:55", formatLastSyncDateTime(dec31, jan1, utc, Locale.US))

        // Unknown current time falls back to full date + time.
        assertEquals("2026 Dec 5, 14:05", formatLastSyncDateTime(ms(2026, 12, 5, 14, 5), 0L, utc, Locale.US))

        // Respects target timezone when determining calendar day and clock time.
        val est = ZoneId.of("America/New_York")
        val utcMidnight = ms(2026, 12, 5, 1, 15, utc) // 20:15 on Dec 4 in EST
        val estMorning = ms(2026, 12, 5, 15, 0, utc)  // 10:00 on Dec 5 in EST
        assertEquals("Yesterday, 20:15", formatLastSyncDateTime(utcMidnight, estMorning, est, Locale.US))
    }

    @Test
    fun popover_model_preserves_pc_name_status_pending_edits_unsupported_and_action() {
        val now = ms(2026, 12, 5, 16, 40)
        val syncedToday = ms(2026, 12, 5, 16, 35)

        val connectedNamed = connectionPopoverModel(
            ui = UiState(pcOnNetwork = true, pcName = "Studio PC", shelfLastSyncedAtMs = syncedToday),
            nowMs = now,
            zoneId = utc,
            locale = Locale.US,
        )
        assertEquals("Studio PC", connectedNamed.title)
        assertEquals("Connected over Wi-Fi", connectedNamed.statusText)
        assertEquals(ConnectionTone.CONNECTED, connectedNamed.tone)
        assertEquals("Today, 16:35", connectedNamed.lastSyncText)
        assertEquals("Sync now", connectedNamed.actionLabel)

        val connectedUnnamed = connectionPopoverModel(
            ui = UiState(pcOnNetwork = true, pcName = "", shelfLastSyncedAtMs = syncedToday),
            nowMs = now,
            zoneId = utc,
            locale = Locale.US,
        )
        assertEquals("Connected", connectedUnnamed.title)
        assertEquals("Over Wi-Fi", connectedUnnamed.statusText)
        assertEquals(ConnectionTone.CONNECTED, connectedUnnamed.tone)
        assertEquals("Sync now", connectedUnnamed.actionLabel)

        val syncingOne = connectionPopoverModel(
            ui = UiState(pcOnNetwork = true, pcName = "Studio PC", shelfPendingCount = 1, shelfLastSyncedAtMs = syncedToday),
            nowMs = now,
            zoneId = utc,
            locale = Locale.US,
        )
        assertEquals("Syncing 1 change…", syncingOne.statusText)
        assertEquals(ConnectionTone.SYNCING, syncingOne.tone)

        val syncingMany = connectionPopoverModel(
            ui = UiState(pcOnNetwork = true, pcName = "Studio PC", shelfPendingCount = 3, shelfLastSyncedAtMs = syncedToday),
            nowMs = now,
            zoneId = utc,
            locale = Locale.US,
        )
        assertEquals("Syncing 3 changes…", syncingMany.statusText)
        assertEquals(ConnectionTone.SYNCING, syncingMany.tone)

        val disconnectedNamed = connectionPopoverModel(
            ui = UiState(pcOnNetwork = false, pcName = "Studio PC", shelfLastSyncedAtMs = ms(2026, 12, 4, 21, 10)),
            nowMs = now,
            zoneId = utc,
            locale = Locale.US,
        )
        assertEquals("Studio PC", disconnectedNamed.title)
        assertEquals("Not connected", disconnectedNamed.statusText)
        assertEquals(ConnectionTone.DISCONNECTED, disconnectedNamed.tone)
        assertEquals("Yesterday, 21:10", disconnectedNamed.lastSyncText)
        assertEquals("Reconnect", disconnectedNamed.actionLabel)

        val disconnectedUnnamed = connectionPopoverModel(
            ui = UiState(pcOnNetwork = false, pcName = "", shelfLastSyncedAtMs = 0L),
            nowMs = now,
            zoneId = utc,
            locale = Locale.US,
        )
        assertEquals("Not connected", disconnectedUnnamed.title)
        assertEquals("Connects on the same Wi-Fi as your computer", disconnectedUnnamed.statusText)
        assertEquals("Never synced", disconnectedUnnamed.lastSyncText)
        assertEquals("Reconnect", disconnectedUnnamed.actionLabel)

        val disconnectedPending = connectionPopoverModel(
            ui = UiState(pcOnNetwork = false, pcName = "Studio PC", shelfPendingCount = 2, shelfLastSyncedAtMs = syncedToday),
            nowMs = now,
            zoneId = utc,
            locale = Locale.US,
        )
        assertEquals("Not connected · 2 changes waiting", disconnectedPending.statusText)
        assertEquals(ConnectionTone.WARNING, disconnectedPending.tone)
        assertEquals("Reconnect", disconnectedPending.actionLabel)

        val unsupported = connectionPopoverModel(
            ui = UiState(pcOnNetwork = true, pcName = "Studio PC", shelfUnsupported = true, shelfLastSyncedAtMs = 0L),
            nowMs = now,
            zoneId = utc,
            locale = Locale.US,
        )
        assertEquals("Update Slipstream on Studio PC", unsupported.statusText)
        assertEquals(ConnectionTone.WARNING, unsupported.tone)

        val connecting = connectionPopoverModel(
            ui = UiState(paired = true, pcName = "Studio PC", shelfLastSyncedAtMs = syncedToday)
                .withConnectionState(ConnectionState.CONNECTING),
            nowMs = now,
            zoneId = utc,
            locale = Locale.US,
        )
        assertEquals("Studio PC", connecting.title)
        assertEquals("Connecting to Studio PC…", connecting.statusText)
        assertEquals(ConnectionTone.SYNCING, connecting.tone)
        assertEquals("Reconnect", connecting.actionLabel)

        assertEquals("Connecting to Studio PC", connectionButtonContentDescription(ConnectionState.CONNECTING, "Studio PC"))
        assertEquals("Connecting to your computer", connectionButtonContentDescription(ConnectionState.CONNECTING, ""))
        assertEquals("Not connected", connectionButtonContentDescription(ConnectionState.NEEDS_PAIRING, "Studio PC"))
        assertEquals(ConnectionState.NEEDS_PAIRING, UiState().connectionState)
        assertEquals(ConnectionState.OFFLINE, UiState(paired = true).connectionState)
        assertEquals(ConnectionState.CONNECTED, UiState(paired = true, pcOnNetwork = true).connectionState)
    }
}
