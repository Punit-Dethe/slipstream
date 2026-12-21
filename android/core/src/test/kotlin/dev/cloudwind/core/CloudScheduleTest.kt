package dev.cloudwind.core

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

class CloudScheduleTest {
    private var now = 1_000L
    private val schedule = CloudSchedule { now }
    private fun pass(wakeIn: Long? = null) { schedule.started(); schedule.succeeded(wakeIn) }

    @Test fun changesWaitForAPauseButNotForLong() {
        assertEquals(0, schedule.due(true))
        pass()
        assertNull(schedule.due(true))
        schedule.edited()
        assertEquals(10_000, schedule.due(true))
        repeat(7) { now += 8_000; schedule.edited() }
        assertEquals(4_000, schedule.due(true))
        now += 4_000
        assertEquals(0, schedule.due(true))
        assertTrue(schedule.started())
        // Made while the pass was running.
        schedule.edited()
        schedule.succeeded(null)
        assertTrue(schedule.unsaved)
        assertEquals(10_000, schedule.due(true))
        pass()
        assertFalse(schedule.unsaved)
    }

    @Test fun itOnlyLooksRegularlyWhileAComputerIsMissing() {
        pass()
        assertNull(schedule.due(true))
        assertEquals(60_000, schedule.due(false))
        schedule.watch()
        assertEquals(5_000, schedule.due(true))
        now += 180_000
        assertNull(schedule.due(true))
        assertEquals(0, schedule.due(false))
        assertFalse(schedule.started())
        schedule.succeeded(300_000)
        assertEquals(300_000, schedule.due(true))
    }

    @Test fun failuresAreRepeatedMoreAndMoreRarely() {
        pass()
        schedule.edited()
        val waits = (1..10).map { schedule.started(); schedule.failed(); schedule.due(false)!! }
        assertEquals(listOf<Long>(5, 10, 20, 40, 80, 160, 320, 640, 900, 900), waits.map { it / 1000 })
        assertTrue(schedule.unsaved)
        schedule.ask()
        assertEquals(0, schedule.due(false))
        schedule.started()
        schedule.failed()
        assertEquals(5_000, schedule.due(false))
    }
}
