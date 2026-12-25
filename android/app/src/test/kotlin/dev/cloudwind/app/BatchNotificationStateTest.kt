package dev.cloudwind.app

import dev.cloudwind.core.Outbox
import dev.cloudwind.core.OutboxItem
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class BatchNotificationStateTest {
    @Test
    fun notification_ids_are_deterministic_per_batch_and_clear_of_existing_ranges() {
        val idA = BatchProgressMath.notificationIdForBatch("batch-alpha")
        val idB = BatchProgressMath.notificationIdForBatch("batch-beta")
        assertEquals(idA, BatchProgressMath.notificationIdForBatch("batch-alpha"))
        assertNotEquals(idA, idB)
        assertTrue(idA in 2_000_000..2_999_999)
        assertTrue(idB in 2_000_000..2_999_999)
    }

    @Test
    fun receiving_batch_updates_one_notification_id_and_morphs_to_completion() {
        val tracker = BatchTransferTracker(
            direction = BatchDirection.RECEIVING,
            batchId = "pc-batch-10",
            pcName = "Desktop",
            initialTotalItems = 10,
            initialTotalBytes = 10_000L,
        )

        val start = tracker.onStart(nowMs = 1_000L)
        assertEquals("Receiving 0 of 10 from Desktop", start.title)
        assertTrue(start.ongoing)
        assertTrue(start.onlyAlertOnce)
        assertFalse(start.isComplete)
        assertEquals(1000, start.progressMax)
        assertEquals(0, start.progress)

        // Throttled byte update inside 250 ms returns null; after 250 ms updates in place.
        assertNull(tracker.onItemBytes("i1", 400L, nowMs = 1_100L))
        val byteUpdate = tracker.onItemBytes("i1", 500L, nowMs = 1_300L)
        assertNotNull(byteUpdate)
        assertEquals(start.notificationId, byteUpdate!!.notificationId)
        assertEquals(50, byteUpdate.progress)
        assertTrue(byteUpdate.onlyAlertOnce)

        // Complete items 1..9 -> determinate progress climbs cleanly.
        var last = byteUpdate
        for (i in 1..9) {
            last = tracker.onItemDone("i$i", 1_000L, nowMs = 1_300L + i * 300L)
            assertEquals(start.notificationId, last.notificationId)
            assertEquals("Receiving $i of 10 from Desktop", last.title)
            assertFalse(last.isComplete)
            assertTrue(last.ongoing)
            assertTrue(last.onlyAlertOnce)
            assertEquals(i * 100, last.progress)
        }

        // Final item turns the SAME notification ID into a single completion notification.
        val done = tracker.onItemDone("i10", 1_000L, nowMs = 5_000L)
        assertEquals(start.notificationId, done.notificationId)
        assertEquals("10 files received", done.title)
        assertEquals("From Desktop", done.text)
        assertTrue(done.isComplete)
        assertFalse(done.ongoing)
        assertFalse(done.isFailure)
        assertEquals(0, done.progressMax)
    }

    @Test
    fun sending_batch_supports_partial_failure_and_total_failure_summaries() {
        val partial = BatchTransferTracker(
            direction = BatchDirection.SENDING,
            batchId = "phone-batch-12",
            pcName = null,
            initialTotalItems = 12,
            initialTotalBytes = 12_000L,
        )
        val start = partial.onStart(nowMs = 0L)
        assertEquals("Sending 0 of 12 to your computer", start.title)
        for (i in 1..10) {
            val step = partial.onItemDone("f$i", 1_000L, nowMs = i * 100L)
            assertFalse(step.isComplete)
            if (i == 3) assertEquals("Sending 3 of 12 to your computer", step.title)
        }
        val midFail = partial.onItemFailed("f11", nowMs = 1_100L)
        assertFalse(midFail.isComplete)
        val finalPartial = partial.onItemFailed("f12", nowMs = 1_200L)
        assertEquals(start.notificationId, finalPartial.notificationId)
        assertTrue(finalPartial.isComplete)
        assertTrue(finalPartial.isFailure)
        assertFalse(finalPartial.ongoing)
        assertEquals("10 of 12 sent, 2 failed", finalPartial.title)
        assertEquals("To your computer", finalPartial.text)

        val allFailed = BatchTransferTracker(
            direction = BatchDirection.RECEIVING,
            batchId = "fail-all",
            pcName = "Workstation",
            initialTotalItems = 4,
            initialTotalBytes = 4_000L,
        )
        val doneFail = allFailed.finish(interruptedRemainingAsFailed = true)
        assertTrue(doneFail.isComplete)
        assertTrue(doneFail.isFailure)
        assertEquals("Couldn't receive 4 files", doneFail.title)
    }

    @Test
    fun receive_coordinator_preserves_single_items_spans_pages_and_coalesces_old_pc_bursts() {
        val coord = BatchReceiveCoordinator()

        // 1. Single unbatched item stays SingleItem (existing notification behavior).
        val solo = OutboxItem(id = "0".repeat(32), kind = Outbox.FILE, name = "a.jpg", size = 100)
        val soloPlans = coord.preparePage(listOf(solo), "PC", nowMs = 1_000L)
        assertTrue(soloPlans[solo.id] is BatchReceiveCoordinator.ItemPlan.SingleItem)

        // 2. Explicit 150-item batch across two 100-item pages uses ONE tracker and ONE notification ID.
        val page1 = (1..100).map { i ->
            OutboxItem(
                id = "%032x".format(i),
                kind = Outbox.FILE,
                name = "img_$i.jpg",
                size = 1_000,
                batch_id = "b150",
                batch_total = 150,
                batch_bytes = 150_000,
            )
        }
        val plans1 = coord.preparePage(page1, "Desktop", nowMs = 10_000L)
        val firstPlan = plans1[page1[0].id] as BatchReceiveCoordinator.ItemPlan.Batched
        assertNotNull(firstPlan.initialNotification)
        assertEquals("Receiving 0 of 150 from Desktop", firstPlan.initialNotification!!.title)
        val tracker = firstPlan.tracker
        for (item in page1) {
            val plan = plans1[item.id] as BatchReceiveCoordinator.ItemPlan.Batched
            assertEquals(tracker.notificationId, plan.tracker.notificationId)
            tracker.onItemDone(item.id, item.size, nowMs = 10_100L)
        }
        // More pages are coming -> finalizePage keeps tracker alive (no premature completion).
        assertTrue(coord.finalizePage(listOf(tracker), hasMorePages = true, interrupted = false, nowMs = 10_200L).isEmpty())
        assertFalse(tracker.isFinished())

        val page2 = (101..150).map { i ->
            OutboxItem(
                id = "%032x".format(i),
                kind = Outbox.FILE,
                name = "img_$i.jpg",
                size = 1_000,
                batch_id = "b150",
                batch_total = 150,
                batch_bytes = 150_000,
            )
        }
        val plans2 = coord.preparePage(page2, "Desktop", nowMs = 10_300L)
        val secondPageFirst = plans2[page2[0].id] as BatchReceiveCoordinator.ItemPlan.Batched
        assertEquals(tracker.notificationId, secondPageFirst.tracker.notificationId)
        assertNull("continuation page must not re-announce initial 0-of-150 notification", secondPageFirst.initialNotification)
        var completion: BatchNotificationModel? = null
        for (item in page2) {
            completion = secondPageFirst.tracker.onItemDone(item.id, item.size, nowMs = 10_400L)
        }
        assertNotNull(completion)
        assertTrue(completion!!.isComplete)
        assertEquals("150 files received", completion.title)
        assertTrue(coord.finalizePage(listOf(tracker), hasMorePages = false, interrupted = false, nowMs = 10_500L).isEmpty())

        // 3. Old PC with no batch_id sending 5 files coalesces into ONE batch notification.
        val oldPcItems = (1..5).map { i ->
            OutboxItem(id = "%032x".format(1000 + i), kind = Outbox.FILE, name = "old_$i.jpg", size = 500)
        }
        val oldPlans = coord.preparePage(oldPcItems, "OldPC", nowMs = 20_000L)
        val oldFirst = oldPlans[oldPcItems[0].id] as BatchReceiveCoordinator.ItemPlan.Batched
        assertNotNull(oldFirst.initialNotification)
        assertEquals("Receiving 0 of 5 from OldPC", oldFirst.initialNotification!!.title)
        for (i in 1 until oldPcItems.size) {
            val plan = oldPlans[oldPcItems[i].id] as BatchReceiveCoordinator.ItemPlan.Batched
            assertEquals(oldFirst.tracker.notificationId, plan.tracker.notificationId)
            assertNull(plan.initialNotification)
        }
        var oldDone: BatchNotificationModel? = null
        for (item in oldPcItems) {
            oldDone = oldFirst.tracker.onItemDone(item.id, item.size, nowMs = 20_500L)
        }
        assertTrue(oldDone!!.isComplete)
        assertEquals("5 files received", oldDone.title)
    }

    @Test
    fun outbox_parse_reads_optional_batch_fields_and_ignores_them_when_absent() {
        val json = """
            {
              "v": 1,
              "items": [
                {
                  "id": "00000000000000000000000000000001",
                  "kind": "file",
                  "name": "a.jpg",
                  "size": 1234,
                  "mime": "image/jpeg",
                  "created": 1780000000,
                  "batch_id": "abcdef0123456789abcdef0123456789",
                  "batch_total": 12,
                  "batch_bytes": 55555
                },
                {
                  "id": "00000000000000000000000000000002",
                  "kind": "text",
                  "size": 5,
                  "text": "hello",
                  "created": 1780000001
                }
              ]
            }
        """.trimIndent()
        val parsed = Outbox.parse(json)
        assertEquals(2, parsed.size)
        assertEquals("abcdef0123456789abcdef0123456789", parsed[0].batch_id)
        assertEquals(12, parsed[0].batch_total)
        assertEquals(55555L, parsed[0].batch_bytes)
        assertNull(parsed[1].batch_id)
        assertNull(parsed[1].batch_total)
        assertNull(parsed[1].batch_bytes)
    }
}
