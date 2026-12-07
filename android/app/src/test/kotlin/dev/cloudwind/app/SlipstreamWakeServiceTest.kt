package dev.cloudwind.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class SlipstreamWakeServiceTest {
    @Test fun handledQueuesStopTheServiceAtOnce() {
        for (outcome in listOf(
            OutboxReceiver.Outcome.Checked(offered = 3, received = 3),
            OutboxReceiver.Outcome.Checked(offered = 0, received = 0),
            OutboxReceiver.Outcome.Busy, // the open app or a worker is already receiving
            OutboxReceiver.Outcome.Revoked,
            OutboxReceiver.Outcome.Unpaired,
            OutboxReceiver.Outcome.Unsupported,
        )) {
            assertEquals(outcome.toString(), WakeStep.DONE, wakeReceiveStep(outcome, windowLeftMs = 10_000))
        }
    }

    @Test fun unreachablePcIsRetriedOnlyWithinTheWindow() {
        assertEquals(WakeStep.RETRY, wakeReceiveStep(OutboxReceiver.Outcome.PcNotFound, windowLeftMs = 1))
        assertEquals(WakeStep.RETRY, wakeReceiveStep(OutboxReceiver.Outcome.OffNetwork, windowLeftMs = 5_000))
        assertEquals(WakeStep.GIVE_UP, wakeReceiveStep(OutboxReceiver.Outcome.PcNotFound, windowLeftMs = 0))
        assertEquals(WakeStep.GIVE_UP, wakeReceiveStep(OutboxReceiver.Outcome.OffNetwork, windowLeftMs = -1))
        assertEquals(WakeStep.GIVE_UP, wakeReceiveStep(OutboxReceiver.Outcome.Stopped, windowLeftMs = 5_000))
    }

    @Test fun safetyTimeoutsAlwaysStopTheService() {
        assertTrue(SlipstreamWakeService.CONNECT_WINDOW_MS < SlipstreamWakeService.WORK_TIMEOUT_MS)
        assertTrue(SlipstreamWakeService.WORK_TIMEOUT_MS < SlipstreamWakeService.HARD_STOP_MS)
        assertTrue(SlipstreamWakeService.HARD_STOP_MS <= 11 * 60_000L)
    }

    @Test fun buildsWithoutGoogleServicesHavePushWakeOff() {
        // Unit tests build without SLIPSTREAM_GOOGLE_SERVICES_JSON: push wake must be inert.
        if (BuildConfig.SLIPSTREAM_FIREBASE_APP_ID.isEmpty()) {
            assertEquals(false, SlipstreamPush.isBuiltIn)
            assertEquals(false, SlipstreamPush.isAvailable)
        }
    }
}
