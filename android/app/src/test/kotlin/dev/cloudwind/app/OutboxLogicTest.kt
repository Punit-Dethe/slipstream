package dev.cloudwind.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class OutboxLogicTest {
    private val a = "a".repeat(32)
    private val b = "b".repeat(32)

    // ---- file names ----
    @Test fun names_are_flattened_and_cleaned() {
        assertEquals("photo.jpg", ReceivedNaming.sanitize("C:\\Users\\me\\photo.jpg"))
        assertEquals("evil.sh", ReceivedNaming.sanitize("../../evil.sh"))
        assertEquals("a_b_.txt", ReceivedNaming.sanitize("a:b?.txt"))
        assertEquals("invoicefdp.exe", ReceivedNaming.sanitize("invoice\u202Efdp.exe"))
        assertEquals("no hidden files in Downloads", "bashrc", ReceivedNaming.sanitize(".bashrc"))
        assertEquals("Received file", ReceivedNaming.sanitize("  ..  "))
        assertEquals("Received file", ReceivedNaming.sanitize(null))
        val wide = ReceivedNaming.sanitize("\u5831".repeat(150) + ".pdf")
        assertTrue(wide, wide.toByteArray().size <= 180 && wide.endsWith("\u5831.pdf"))
        val pairs = ReceivedNaming.sanitize("a" + "\uD83D\uDE00".repeat(100) + ".png")
        assertEquals("no half characters", pairs, String(pairs.toByteArray()))
        val long = ReceivedNaming.sanitize("x".repeat(300) + ".pdf")
        assertEquals(120, long.length)
        assertTrue(long.endsWith(".pdf"))
    }

    @Test fun duplicates_get_a_counter_before_the_extension() {
        val taken = setOf("photo.jpg", "photo (1).jpg", "notes")
        assertEquals("photo (2).jpg", ReceivedNaming.unique("photo.jpg") { it in taken })
        assertEquals("notes (1)", ReceivedNaming.unique("notes") { it in taken })
        assertEquals("fresh.pdf", ReceivedNaming.unique("fresh.pdf") { it in taken })
        assertEquals("archive.tar (1).gz", ReceivedNaming.unique("archive.tar.gz") { it == "archive.tar.gz" })
    }

    @Test fun mime_follows_a_known_extension_else_the_pc() {
        assertEquals("photo.jpg" to "image/jpeg", ReceivedNaming.resolve("photo.jpg", "application/octet-stream"))
        assertEquals("app.apk" to "application/vnd.android.package-archive", ReceivedNaming.resolve("app.apk", null))
        // no extension: keep the PC's type and give the file a matching extension
        assertEquals("scan.pdf" to "application/pdf", ReceivedNaming.resolve("scan", "application/pdf"))
        // unknown everything: still saved, as a generic file
        assertEquals("blob" to "application/octet-stream", ReceivedNaming.resolve("blob", "not a mime"))
        assertEquals("LICENSE" to "application/octet-stream", ReceivedNaming.resolve("LICENSE", "application/octet-stream", mimeToExt = { "bin" }))
        assertEquals("data.xyz" to "chemical/x-xyz", ReceivedNaming.resolve("data.xyz", null, extToMime = { if (it == "xyz") "chemical/x-xyz" else null }))
    }

    // ---- kind -> notification / list actions ----
    @Test fun actions_per_kind_first_is_the_tap_action() {
        assertEquals(listOf(FromPcAction.VIEW), OutboxActions.forItem("file", null))
        assertEquals(listOf(FromPcAction.COPY), OutboxActions.forItem("text", "hello"))
        assertEquals(listOf(FromPcAction.OPEN, FromPcAction.COPY), OutboxActions.forItem("link", "https://example.com/a?b=1"))
        // a "link" that isn't a web address can't be opened, only copied
        assertEquals(listOf(FromPcAction.COPY), OutboxActions.forItem("link", "javascript:alert(1)"))
        assertEquals(listOf(FromPcAction.COPY), OutboxActions.forItem("link", "file:///etc/passwd"))
        assertEquals(listOf(FromPcAction.COPY), OutboxActions.forItem("link", "see https://x.com"))
    }

    @Test fun web_links() {
        assertTrue(OutboxActions.isWebLink("  http://192.168.1.2:8080/x  "))
        assertFalse(OutboxActions.isWebLink("https://"))
        assertTrue(OutboxActions.opensInBrowser(" HTTPS://example.com/a|b?q={x} "))
        for (url in listOf("intent://x#Intent;end", "file:///sdcard/a", "tel:123", "example.com", "https://")) {
            assertFalse(url, OutboxActions.opensInBrowser(url))
        }
        assertFalse(OutboxActions.isWebLink(null))
    }

    @Test fun notification_ids_are_stable_and_clear_of_app_ids() {
        assertEquals(OutboxActions.notificationId(a), OutboxActions.notificationId(a))
        assertTrue(OutboxActions.notificationId(a) != OutboxActions.notificationId(b))
        assertTrue(OutboxActions.notificationId("f".repeat(32)) in 1000..1_000_999)
    }

    // ---- delivered-id dedupe ----
    @Test fun delivered_ids_survive_a_round_trip_and_expire() {
        val d = DeliveredIds()
        d.add(a, 1000)
        d.add(b.uppercase(), 2000)
        val back = DeliveredIds.decode(d.encode())
        assertTrue(a in back)
        assertTrue("ids are case-insensitive", b in back)
        back.prune(nowSecs = 1000 + DeliveredIds.KEEP_SECS + 1)
        assertFalse(a in back)
        assertTrue(b in back)
        assertEquals(0, DeliveredIds.decode("garbage\nnot-an-id\t5\n").size)
    }

    @Test fun delivered_ids_are_capped_oldest_first() {
        val d = DeliveredIds()
        for (i in 0 until 10) d.add("%032x".format(i), 100L + i)
        d.prune(nowSecs = 200, max = 3)
        assertEquals(3, d.size)
        assertFalse("%032x".format(0) in d)
        assertTrue("%032x".format(9) in d)
    }

    // ---- received list ----
    @Test fun received_list_round_trips_tabs_newlines_and_nulls() {
        val text = "line 1\n\tline 2 ~ % +"
        val list = listOf(
            ReceivedEntry(a, "text", ReceivedEntry.titleFor(text), text, null, null, 20, 1700),
            ReceivedEntry(b, "file", "photo (1).jpg", null, "content://media/external/downloads/5", "image/jpeg", 12345, 1600),
        )
        assertEquals(list, ReceivedEntry.decode(ReceivedEntry.encode(list)))
        assertEquals("line 1 line 2 ~ % +", list[0].title)
    }

    @Test fun received_list_is_newest_first_unique_and_capped() {
        var list = emptyList<ReceivedEntry>()
        for (i in 0 until 60) list = ReceivedEntry.prepend(list, ReceivedEntry("%032x".format(i), "text", "t$i", "t$i", at = i.toLong()))
        assertEquals(ReceivedEntry.MAX, list.size)
        assertEquals("t59", list.first().title)
        list = ReceivedEntry.prepend(list, list[3].copy(title = "again"))
        assertEquals(ReceivedEntry.MAX, list.size)
        assertEquals("again", list.first().title)
    }

    // ---- visible-app polling never spins ----
    @Test fun polling_backs_off_and_never_busy_loops() {
        val s = 1000L
        assertEquals("long-poll waited: go again", 0L, OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.Checked(0, 0), 0, 25 * s))
        assertEquals("PC answered instantly with nothing", 3 * s, OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.Checked(0, 0), 0, 100))
        assertEquals(0L, OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.Checked(2, 2), 0, 100))
        assertEquals("broken off: again soon", 3 * s, OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.Checked(1, 0), 0, 100))
        assertEquals("stuck item: slow down", 48 * s, OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.Checked(1, 0), 24 * s, 100))
        assertEquals(
            "only >100 MB files waiting for a Download tap: don't re-ask the PC every few seconds",
            5 * 60 * s,
            OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.Checked(2, 0, 0, deferred = 2), 0, 100),
        )
        assertEquals(3 * s, OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.Checked(3, 0, 0, deferred = 2), 0, 100))
        assertEquals(20 * s, OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.PcNotFound, 10 * s, 0))
        assertEquals(120 * s, OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.PcNotFound, 100 * s, 0))
        assertTrue(OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.OffNetwork, 0, 0) >= 10 * s)
        assertTrue(OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.Unsupported, 0, 0) >= 5 * 60 * s)
        assertEquals(0L, OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.Revoked, 10 * s, 0))
    }

    @Test fun download_integrity_verifies_sha256_size_reserve_and_100mb_threshold() {
        val hundredMb = 100L * 1024L * 1024L
        assertTrue(DownloadIntegrity.shouldAutoDownloadOutbox(hundredMb))
        assertFalse(DownloadIntegrity.shouldAutoDownloadOutbox(hundredMb + 1L))

        val reserve = DownloadIntegrity.FREE_SPACE_RESERVE_BYTES
        assertEquals(128L * 1024L * 1024L, reserve)
        assertTrue(DownloadIntegrity.hasEnoughSpace(availableBytes = reserve + 10_000L, neededBytes = 10_000L))
        assertFalse(DownloadIntegrity.hasEnoughSpace(availableBytes = reserve + 9_999L, neededBytes = 10_000L))

        // Simulate a Range-resumed file written in two halves and verify full-file SHA-256 + size.
        val tmp = java.io.File.createTempFile("cw-verify-", ".bin")
        val cacheDir = java.nio.file.Files.createTempDirectory("cw-cache-prune").toFile()
        try {
            val part1 = ByteArray(4096) { (it * 3 % 251).toByte() }
            val part2 = ByteArray(4096) { (it * 7 % 251).toByte() }
            val full = part1 + part2
            val goodSha = dev.cloudwind.core.Crypto.hex(java.security.MessageDigest.getInstance("SHA-256").digest(full))
            tmp.writeBytes(part1)
            java.io.FileOutputStream(tmp, true).use { it.write(part2) }

            assertEquals(DownloadIntegrity.VerifyResult.Ok, DownloadIntegrity.verifyFile(tmp, full.size.toLong(), goodSha))
            assertTrue(DownloadIntegrity.verifyFile(tmp, full.size.toLong() + 1L, goodSha) is DownloadIntegrity.VerifyResult.SizeMismatch)
            assertTrue(DownloadIntegrity.verifyFile(tmp, full.size.toLong(), "0".repeat(64)) is DownloadIntegrity.VerifyResult.HashMismatch)

            // Cache pruning evicts oldest complete files and stale >24h .part files, keeping the active file.
            val oldFile = java.io.File(cacheDir, "old.bin").apply { writeBytes(ByteArray(100)); setLastModified(1_000L) }
            val freshFile = java.io.File(cacheDir, "fresh.bin").apply { writeBytes(ByteArray(100)); setLastModified(100_000_000L) }
            val stalePart = java.io.File(cacheDir, "abandoned.part").apply { writeBytes(ByteArray(50)); setLastModified(1_000L) }
            ShelfCache.pruneDir(cacheDir, maxBytes = 120L, keep = freshFile, nowMs = 200_000_000L)
            assertFalse(oldFile.exists())
            assertFalse(stalePart.exists())
            assertTrue(freshFile.exists())
        } finally {
            tmp.delete()
            cacheDir.deleteRecursively()
        }
    }

    @Test fun outbox_drain_loop_fetches_multiple_pages_up_to_500_items() {
        // 250 items across 3 pages (100, 100, 50) all drain in a single worker run.
        val pages250 = ArrayDeque(
            listOf(
                OutboxReceiver.Outcome.Checked(offered = 100, received = 100, acknowledged = 100),
                OutboxReceiver.Outcome.Checked(offered = 100, received = 100, acknowledged = 100),
                OutboxReceiver.Outcome.Checked(offered = 50, received = 50, acknowledged = 50),
            ),
        )
        val res250 = OutboxDrainLoop.drain { pages250.removeFirst() }
        assertEquals(3, res250.pages)
        assertEquals(250, res250.totalReceived)
        assertEquals(250, res250.totalAcknowledged)

        // Burst > 500 caps cleanly at 500 items per run.
        var calls = 0
        val resCap = OutboxDrainLoop.drain {
            calls++
            OutboxReceiver.Outcome.Checked(offered = 100, received = 100, acknowledged = 100)
        }
        assertEquals(5, calls)
        assertEquals(500, resCap.totalReceived)

        // Zero-progress page (e.g. only deferred >100 MB items) stops immediately without spinning.
        var stuckCalls = 0
        val resStuck = OutboxDrainLoop.drain {
            stuckCalls++
            OutboxReceiver.Outcome.Checked(offered = 100, received = 0, acknowledged = 0, deferred = 100)
        }
        assertEquals(1, stuckCalls)
        assertEquals(0, resStuck.totalReceived)
    }

    @Test fun pending_large_downloads_round_trip_and_reconcile() {
        val c = "c".repeat(32)
        val initial = listOf(
            PendingOutboxDownload(a, "Movie (4K) ~ final.mkv", 250L shl 20, "video/x-matroska", 1700, approved = false),
            PendingOutboxDownload(b, "archive.zip", 150L shl 20, null, 1800, approved = true),
        )
        assertEquals(initial, PendingOutboxDownload.decode(PendingOutboxDownload.encode(initial)))
        assertEquals(emptyList<PendingOutboxDownload>(), PendingOutboxDownload.decode("bad-id\tname\t10\t~\t1\t0\n"))

        // Complete listing drops vanished items, drops delivered items, preserves approved flag, and sorts newest first.
        val reconciled = PendingOutboxDownload.reconcile(
            existing = initial,
            deferred = listOf(
                PendingOutboxDownload(b, "archive.zip", 150L shl 20, "application/zip", 1800, approved = false),
                PendingOutboxDownload(c, "backup.tar", 300L shl 20, "application/x-tar", 1900, approved = false),
            ),
            listedIds = setOf(b, c),
            listingComplete = true,
            deliveredOrGoneIds = emptySet(),
        )
        assertEquals(listOf(c, b), reconciled.map { it.id })
        assertTrue("existing approval survives subsequent deferred polls", reconciled.first { it.id == b }.approved)
        assertFalse(reconciled.first { it.id == c }.approved)

        // Truncated listing (>= 100 items) does not drop previously known pending downloads outside the first page.
        val partial = PendingOutboxDownload.reconcile(
            existing = initial,
            deferred = emptyList(),
            listedIds = setOf(c),
            listingComplete = false,
            deliveredOrGoneIds = setOf(b),
        )
        assertEquals(listOf(a), partial.map { it.id })
    }
}
