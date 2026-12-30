package dev.cloudwind.app

import dev.cloudwind.core.ShelfSync
import java.io.File
import java.io.IOException
import java.nio.file.Files
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class SendPipelineTest {
    @Test
    fun failed_queue_publication_does_not_leak_a_payload_or_change_the_previous_queue() {
        val dir = Files.createTempDirectory("cw-send-publication").toFile()
        try {
            val queue = SendQueue(dir)
            val first = queue.stageText("first", SendDelivery.QUICK)
            val blockedTemp = File(dir, "jobs.tsv.tmp").apply { mkdir() }

            assertThrows(IOException::class.java) { queue.stageText("second", SendDelivery.QUICK) }
            val failedShelfAdd = File(dir, "failed-shelf-add").apply { writeText("keep this") }
            assertThrows(IOException::class.java) {
                queue.enqueueStagedFile("shared.txt", failedShelfAdd, SendDelivery.QUICK)
            }
            assertEquals("keep this", failedShelfAdd.readText())
            assertEquals(listOf(first), queue.list())
            assertEquals(listOf(first.fileNameOnDisk), dir.list().orEmpty().filter { it.endsWith(".bin") })

            blockedTemp.delete()
            val orphan = File(dir, "0123456789abcdef.bin").apply { writeText("orphan") }
            queue.cleanOrphanTemps(maxAgeMs = 0)
            assertFalse(orphan.exists())
            assertTrue(queue.fileFor(first).exists())
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun quick_send_picker_empty_and_unpaired_do_not_schedule_work() {
        var scheduled = 0

        val empty = enqueueQuickSendItems(
            items = emptyList<String>(),
            hasPairing = true,
            onLocalNetwork = true,
            pcName = "Studio PC",
            stageItem = { error("should not stage") },
            onScheduleBackground = { scheduled++ },
        )
        assertEquals(QuickSendOutcome.Empty, empty)
        assertEquals(0, scheduled)

        val unpaired = enqueueQuickSendItems(
            items = listOf("a.jpg"),
            hasPairing = false,
            onLocalNetwork = true,
            pcName = "Studio PC",
            stageItem = { error("should not stage") },
            onScheduleBackground = { scheduled++ },
        )
        assertEquals(QuickSendOutcome.NotPaired, unpaired)
        assertEquals("Open Slipstream and connect a computer first", unpaired.toastMessage())
        assertEquals(0, scheduled)
    }

    @Test
    fun quick_send_picker_stages_files_into_send_queue_and_schedules_once() {
        val dir = Files.createTempDirectory("cw-picker-send").toFile()
        try {
            val queue = SendQueue(dir)
            var scheduled = 0
            val src1 = File(dir, "pick1.tmp").apply { writeBytes(byteArrayOf(1, 2, 3)) }
            val src2 = File(dir, "pick2.tmp").apply { writeBytes(byteArrayOf(4, 5, 6, 7)) }

            val multiOnline = enqueueQuickSendItems(
                items = listOf("photo.jpg" to src1, "notes.pdf" to src2),
                hasPairing = true,
                onLocalNetwork = true,
                pcName = "Studio PC",
                stageItem = { (name, file) -> queue.enqueueStagedFile(name, file, SendDelivery.QUICK) },
                onScheduleBackground = { scheduled++ },
            )
            assertEquals(QuickSendOutcome.Queued(2, onLocalNetwork = true, pcName = "Studio PC"), multiOnline)
            assertEquals("Sending 2 items…", multiOnline.toastMessage())
            assertEquals(1, scheduled)
            val queuedJobs = SendQueue(dir).list()
            assertEquals(listOf("photo.jpg", "notes.pdf"), queuedJobs.map { it.name })
            assertTrue(queuedJobs.all { it.delivery == SendDelivery.QUICK })

            val src3 = File(dir, "pick3.tmp").apply { writeBytes(byteArrayOf(9)) }
            val singleOffline = enqueueQuickSendItems(
                items = listOf("clip.mp4" to src3),
                hasPairing = true,
                onLocalNetwork = false,
                pcName = "Studio PC",
                stageItem = { (name, file) -> queue.enqueueStagedFile(name, file, SendDelivery.QUICK) },
                onScheduleBackground = { scheduled++ },
            )
            assertEquals(QuickSendOutcome.Queued(1, onLocalNetwork = false, pcName = "Studio PC"), singleOffline)
            assertEquals("Sends once this phone and Studio PC are on the same Wi-Fi", singleOffline.toastMessage())
            assertEquals(2, scheduled)

            val singleOnline = QuickSendOutcome.Queued(1, onLocalNetwork = true, pcName = null)
            assertEquals("Sending…", singleOnline.toastMessage())
            assertEquals(
                "Sends once this phone and your computer are on the same Wi-Fi",
                QuickSendOutcome.Queued(1, onLocalNetwork = false, pcName = "   ").toastMessage(),
            )
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun quick_send_picker_partial_failure_schedules_only_when_some_items_staged() {
        var scheduled = 0
        val firstFail = enqueueQuickSendItems(
            items = listOf("bad.bin"),
            hasPairing = true,
            onLocalNetwork = true,
            pcName = "Studio PC",
            stageItem = { throw IOException("write failed", IOException("ENOSPC (No space left on device)")) },
            onScheduleBackground = { scheduled++ },
        )
        assertEquals(QuickSendOutcome.Error("This phone is low on space. Free some up, then try again."), firstFail)
        assertEquals(0, scheduled)

        val partialIo = enqueueQuickSendItems(
            items = listOf("ok.jpg", "broken.jpg", "never.jpg"),
            hasPairing = true,
            onLocalNetwork = true,
            pcName = "Studio PC",
            stageItem = { if (it == "broken.jpg") throw IOException("boom") },
            onScheduleBackground = { scheduled++ },
        )
        assertEquals(
            QuickSendOutcome.PartialError(1, "Sending 1. The rest couldn't be read."),
            partialIo,
        )
        assertEquals(1, scheduled)

        val partialSec = enqueueQuickSendItems(
            items = listOf("ok1.jpg", "ok2.jpg", "denied.jpg"),
            hasPairing = true,
            onLocalNetwork = true,
            pcName = "Studio PC",
            stageItem = { if (it == "denied.jpg") throw SecurityException("revoked") },
            onScheduleBackground = { scheduled++ },
        )
        assertEquals(
            QuickSendOutcome.PartialError(2, "Sending 2. The rest couldn't be read."),
            partialSec,
        )
        assertEquals(2, scheduled)
    }

    @Test
    fun category_add_stages_all_files_enqueues_ops_and_triggers_sync() {
        val enqueued = mutableListOf<Pair<String, StagedShelfFile>>()
        var syncTriggered = 0

        val outcome = enqueueCategoryItems(
            items = listOf("a.png" to "image/png", "b.pdf" to "application/pdf"),
            hasPairing = true,
            resolveCategory = { "cat-1" to "Assets" },
            stageItem = { (name, mime) ->
                StagedShelfFile(
                    name = name,
                    mime = mime,
                    kind = shelfKindForMime(mime),
                    size = 1024L,
                    path = "/tmp/$name.bin",
                )
            },
            cleanupStaged = { error("no cleanup expected on success") },
            enqueueFile = { catId, staged -> enqueued += catId to staged },
            onEnqueued = { syncTriggered++ },
        )

        assertEquals(CategoryAddOutcome.Added(count = 2, categoryId = "cat-1", categoryName = "Assets"), outcome)
        assertEquals("Added 2 items to Assets", outcome.toastMessage())
        assertEquals(1, syncTriggered)
        assertEquals(2, enqueued.size)
        assertEquals("cat-1", enqueued[0].first)
        assertEquals(ShelfSync.KIND_IMAGE, enqueued[0].second.kind)
        assertEquals(ShelfSync.KIND_FILE, enqueued[1].second.kind)
        assertEquals(
            "Added to Assets",
            CategoryAddOutcome.Added(1, "cat-1", "Assets").toastMessage(),
        )
    }

    @Test
    fun category_add_oversized_file_cleans_up_prior_staged_files_without_creating_category() {
        val dir = Files.createTempDirectory("cw-cat-limit").toFile()
        try {
            val firstTemp = File(dir, "first.bin").apply { writeBytes(byteArrayOf(1, 2, 3)) }
            var categoryResolved = false
            var enqueuedCount = 0
            var syncTriggered = 0

            val outcome = enqueueCategoryItems(
                items = listOf("small.jpg", "huge.mp4"),
                hasPairing = true,
                resolveCategory = {
                    categoryResolved = true
                    "cat-new" to "Assets"
                },
                stageItem = { name ->
                    if (name == "huge.mp4") {
                        throw ShelfFileTooLargeException("huge.mp4", 60L * 1024 * 1024)
                    }
                    StagedShelfFile(name, "image/jpeg", ShelfSync.KIND_IMAGE, 3L, firstTemp.absolutePath)
                },
                enqueueFile = { _, _ -> enqueuedCount++ },
                onEnqueued = { syncTriggered++ },
            )

            assertEquals(CategoryAddOutcome.TooLarge("huge.mp4", 60L * 1024 * 1024), outcome)
            assertFalse("Staged temp file from earlier item must be cleaned up", firstTemp.exists())
            assertFalse("Category must not be resolved/created when validation fails", categoryResolved)
            assertEquals(0, enqueuedCount)
            assertEquals(0, syncTriggered)
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun category_add_error_cleans_up_staged_files_and_handles_empty_or_unpaired() {
        val cleaned = mutableListOf<String>()
        var syncTriggered = 0

        val err = enqueueCategoryItems(
            items = listOf("one.txt", "two.txt"),
            hasPairing = true,
            resolveCategory = { error("must not resolve on staging failure") },
            stageItem = { name ->
                if (name == "two.txt") throw SecurityException("denied")
                StagedShelfFile(name, "text/plain", ShelfSync.KIND_FILE, 10L, "/tmp/$name")
            },
            cleanupStaged = { cleaned += it.path },
            enqueueFile = { _, _ -> error("must not enqueue") },
            onEnqueued = { syncTriggered++ },
        )
        assertEquals(CategoryAddOutcome.Error("Slipstream isn't allowed to read this. Try adding it again."), err)
        assertEquals(listOf("/tmp/one.txt"), cleaned)
        assertEquals(0, syncTriggered)

        val empty = enqueueCategoryItems(
            items = emptyList<String>(),
            hasPairing = true,
            resolveCategory = { "c1" to "Assets" },
            stageItem = { error("no-op") },
            enqueueFile = { _, _ -> error("no-op") },
            onEnqueued = { syncTriggered++ },
        )
        assertEquals(CategoryAddOutcome.Empty, empty)

        val unpaired = enqueueCategoryItems(
            items = listOf("a.txt"),
            hasPairing = false,
            resolveCategory = { "c1" to "Assets" },
            stageItem = { error("no-op") },
            enqueueFile = { _, _ -> error("no-op") },
            onEnqueued = { syncTriggered++ },
        )
        assertEquals(CategoryAddOutcome.NotPaired, unpaired)
        assertEquals(0, syncTriggered)
    }

    @Test
    fun shelf_kind_for_mime_classifies_images_and_files() {
        assertEquals(ShelfSync.KIND_IMAGE, shelfKindForMime("image/jpeg"))
        assertEquals(ShelfSync.KIND_IMAGE, shelfKindForMime("IMAGE/PNG"))
        assertEquals(ShelfSync.KIND_FILE, shelfKindForMime("video/mp4"))
        assertEquals(ShelfSync.KIND_FILE, shelfKindForMime("application/pdf"))
        assertEquals(ShelfSync.KIND_FILE, shelfKindForMime(null))
    }
}
