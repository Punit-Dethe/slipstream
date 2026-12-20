package dev.cloudwind.app

import dev.cloudwind.app.ui.connectionPopoverModel
import dev.cloudwind.core.ConnectionState
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.ShelfItem
import java.net.ServerSocket
import java.nio.file.Files
import kotlin.random.Random
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class YourDevicesLogicTest {
    private val desk = "a".repeat(64)
    private val laptop = "b".repeat(64)

    @Test fun theLastUsedComputerComesFirst() {
        val all = listOf(SendTarget("1", "Zeta"), SendTarget("2", "alpha"), SendTarget("3", "Beta"))
        assertEquals(listOf("2", "3", "1"), SendTargets.ordered(all, emptyList()).map { it.id })
        assertEquals(listOf("1", "3", "2"), SendTargets.ordered(all, listOf("1", "gone", "3")).map { it.id })
    }

    @Test fun theChosenComputerIsKeptWithTheShare() {
        val dir = Files.createTempDirectory("send-target").toFile()
        try {
            val queue = SendQueue(dir)
            queue.stageText("for the desk", SendDelivery.QUICK, target = desk)
            queue.stageText("for any", SendDelivery.QUICK)
            assertEquals(listOf(desk, null), SendQueue(dir).list().map { it.target })
            // Rows written before there were several computers have no such column.
            val old = SendNaming.encodeManifest(queue.list()).lines().first().substringBeforeLast('\t')
            assertNull(SendNaming.decodeManifest(old).single().target)
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test fun oneMissingComputerDoesNotHoldBackTheOthers() {
        val dir = Files.createTempDirectory("send-groups").toFile()
        val closed = ServerSocket(0).use { it.localPort }
        try {
            val queue = SendQueue(dir)
            queue.stageText("one", SendDelivery.QUICK, target = desk)
            queue.stageText("two", SendDelivery.QUICK, target = laptop)
            queue.stageText("three", SendDelivery.QUICK)
            val asked = ArrayList<String?>()
            val lost = ArrayList<LanClient>()
            val gone = LanClient("127.0.0.1", closed, "c".repeat(64), "token", connectTimeoutMs = 300)
            val runner = SendRunner(queue, onLost = lost::add) { target ->
                asked += target
                gone.takeIf { target == desk }
            }
            val failure = runCatching { runner.sendJobs { false } }.exceptionOrNull()
            assertTrue(failure is java.io.IOException)
            assertEquals(listOf(desk, laptop, null), asked)
            assertEquals(listOf(gone), lost)
            assertEquals(3, queue.list().size)
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test fun severalComputersGiveOneAnswer() {
        fun checked(offered: Int, received: Int) = OutboxReceiver.Outcome.Checked(offered = offered, received = received)
        val away = OutboxReceiver.Outcome.PcNotFound
        assertNull(OutboxReceiver.together(emptyList()))
        assertEquals(away, OutboxReceiver.together(listOf(away)))
        assertEquals(checked(3, 2), OutboxReceiver.together(listOf(checked(1, 1), away, checked(2, 1))))
        assertEquals(OutboxReceiver.Outcome.Busy, OutboxReceiver.together(listOf(away, OutboxReceiver.Outcome.Busy)))
        assertEquals(OutboxReceiver.Outcome.Revoked, OutboxReceiver.together(listOf(checked(1, 1), OutboxReceiver.Outcome.Revoked)))
    }

    @Test fun anOrderedListIsChangedWithoutSortingItAgain() {
        val random = Random(7)
        var list = emptyList<ShelfItem>()
        val all = HashMap<String, ShelfItem>()
        repeat(300) {
            val changed = List(random.nextInt(4)) {
                ShelfItem(id = "i${random.nextInt(60)}", category = "c", kind = "text", created = random.nextLong(20), updated = random.nextLong(5))
            }.distinctBy { it.id }
            val removed = List(random.nextInt(3)) { "i${random.nextInt(60)}" }.toSet() - changed.map { it.id }.toSet()
            list = ShelfLists.updated(list, changed, removed, ShelfLists.itemOrder, ShelfItem::id)
            removed.forEach(all::remove)
            changed.forEach { all[it.id] = it }
            assertEquals(all.values.toSet(), list.toSet())
            assertEquals(all.size, list.size)
            assertTrue(list.zipWithNext().all { (a, b) -> ShelfLists.itemOrder.compare(a, b) <= 0 })
        }
    }

    @Test fun statesAreSaidInPlainWords() {
        val phone = DeviceRow("p", "Pixel", thisPhone = true, connected = false, computer = false)
        val here = DeviceRow(desk, "Desk", thisPhone = false, connected = true, computer = true)
        val away = DeviceRow(laptop, "Laptop", thisPhone = false, connected = false, computer = true)
        assertEquals(listOf("This phone", "Connected", "Offline", "Phone"), listOf(phone, here, away, phone.copy(thisPhone = false)).map { it.stateText })
        val ui = UiState(loaded = true, paired = true, pcName = "your computers", devices = listOf(phone, here, away))
            .withConnectionState(ConnectionState.CONNECTED)
        val model = connectionPopoverModel(ui, nowMs = 0)
        assertEquals("Your computers", model.title)
        assertEquals("Connected to 1 of 2", model.statusText)
        assertEquals("Collections are turned off for this phone on Desk", SyncNowStatus.messageFor(ShelfSyncManager.Outcome.CollectionsOff, "Desk"))
    }
}
