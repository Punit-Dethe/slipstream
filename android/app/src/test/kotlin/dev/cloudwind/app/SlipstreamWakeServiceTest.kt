package dev.cloudwind.app

import dev.cloudwind.app.ui.pushWakeSettingsFootnote
import dev.cloudwind.core.LanPushRegistration
import dev.cloudwind.core.SlipstreamWake
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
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
        val brokenOff = OutboxReceiver.Outcome.Checked(offered = 1, received = 0)
        assertEquals("a download that broke off is not done", WakeStep.RETRY, wakeReceiveStep(brokenOff, windowLeftMs = 1))
        assertEquals("the worker goes on with it", WakeStep.GIVE_UP, wakeReceiveStep(brokenOff, windowLeftMs = 0))
        assertEquals("waits for a tap", WakeStep.DONE, wakeReceiveStep(OutboxReceiver.Outcome.Checked(1, 0, 0, deferred = 1), windowLeftMs = 1))
        assertEquals(WakeStep.RETRY, wakeReceiveStep(OutboxReceiver.Outcome.PcNotFound, windowLeftMs = 1))
        assertEquals(WakeStep.RETRY, wakeReceiveStep(OutboxReceiver.Outcome.OffNetwork, windowLeftMs = 5_000))
        assertEquals(WakeStep.GIVE_UP, wakeReceiveStep(OutboxReceiver.Outcome.PcNotFound, windowLeftMs = 0))
        assertEquals(WakeStep.GIVE_UP, wakeReceiveStep(OutboxReceiver.Outcome.OffNetwork, windowLeftMs = -1))
        assertEquals(WakeStep.GIVE_UP, wakeReceiveStep(OutboxReceiver.Outcome.Stopped, windowLeftMs = 5_000))
    }

    @Test fun wakeStartRespectsPriorityAndAndroid15DataSyncBudget() {
        assertEquals(
            WakeStartStrategy.FOREGROUND_SERVICE,
            wakeStartStrategy(highPriority = true, fgBudgetRemainingMs = SlipstreamWakeService.MIN_FG_BUDGET_MS),
        )
        assertEquals(
            WakeStartStrategy.EXPEDITED_WORK,
            wakeStartStrategy(highPriority = false, fgBudgetRemainingMs = 3_600_000L),
        )
        assertEquals(
            WakeStartStrategy.EXPEDITED_WORK,
            wakeStartStrategy(highPriority = true, fgBudgetRemainingMs = SlipstreamWakeService.MIN_FG_BUDGET_MS - 1),
        )
        assertEquals(
            WakeStartStrategy.EXPEDITED_WORK,
            wakeStartStrategy(highPriority = true, fgBudgetRemainingMs = 0L),
        )
    }

    @Test fun safetyTimeoutsAlwaysStopTheService() {
        assertTrue(SlipstreamWakeService.GRACE_WINDOW_SECS in 1..5)
        assertTrue(SlipstreamWakeService.CONNECT_WINDOW_MS < SlipstreamWakeService.WORK_TIMEOUT_MS)
        assertTrue(SlipstreamWakeService.WORK_TIMEOUT_MS < SlipstreamWakeService.HARD_STOP_MS)
        assertTrue(SlipstreamWakeService.HARD_STOP_MS <= 11 * 60_000L)
    }

    @Test fun pushWakeStatusDegradesGracefullyWhenFcmUnavailable() {
        assertEquals(
            PushWakeStatus.NOT_BUILT_IN,
            resolvePushWakeStatus(isBuiltIn = false, playServicesReady = true, notificationsEnabled = true),
        )
        assertEquals(
            PushWakeStatus.NO_PLAY_SERVICES,
            resolvePushWakeStatus(isBuiltIn = true, playServicesReady = false, notificationsEnabled = true),
        )
        assertEquals(
            PushWakeStatus.NOTIFICATIONS_OFF,
            resolvePushWakeStatus(isBuiltIn = true, playServicesReady = true, notificationsEnabled = false),
        )
        assertEquals(
            PushWakeStatus.AVAILABLE,
            resolvePushWakeStatus(isBuiltIn = true, playServicesReady = true, notificationsEnabled = true),
        )
        assertTrue(pushWakeSettingsFootnote(PushWakeStatus.NO_PLAY_SERVICES).contains("Google Play services"))
        assertTrue(pushWakeSettingsFootnote(PushWakeStatus.NOT_BUILT_IN).contains("Open Slipstream"))
        assertTrue(pushWakeSettingsFootnote(PushWakeStatus.AVAILABLE).contains("Nothing runs while idle"))
    }

    @Test fun pushWakeStatusShowsWhetherThePcHasTheRegistration() {
        // The owner's report: Settings said "available" while the PC held no registration.
        assertEquals(
            PushWakeStatus.SETTING_UP,
            resolvePushWakeStatus(isBuiltIn = true, playServicesReady = true, notificationsEnabled = true, registeredOnPc = false),
        )
        val problem = relayRegistrationProblem(502, "fcm_project_mismatch")
        assertEquals(
            PushWakeStatus.NOT_WORKING,
            resolvePushWakeStatus(true, true, true, registeredOnPc = false, problem = problem),
        )
        assertEquals(
            PushWakeStatus.AVAILABLE,
            resolvePushWakeStatus(true, true, true, registeredOnPc = true, problem = problem),
        )
        // Notifications off still wins: the registration is withdrawn on purpose.
        assertEquals(
            PushWakeStatus.NOTIFICATIONS_OFF,
            resolvePushWakeStatus(true, true, false, registeredOnPc = false, problem = problem),
        )
        val note = pushWakeSettingsFootnote(PushWakeStatus.NOT_WORKING, problem)
        assertTrue(note, note.contains("different Firebase project"))
        assertTrue(pushWakeSettingsFootnote(PushWakeStatus.SETTING_UP).contains("open Slipstream"))
    }

    @Test fun relayRegistrationProblemsReadPlainly() {
        assertTrue(relayRegistrationProblem(400, "bad_token").contains("rejected"))
        assertTrue(relayRegistrationProblem(503, "not_configured").contains("isn't configured"))
        assertTrue(relayRegistrationProblem(429, "rate_limited").contains("busy"))
        assertEquals("the wake relay replied HTTP 500 (internal)", relayRegistrationProblem(500, "internal"))
        assertEquals("the wake relay replied HTTP 502", relayRegistrationProblem(502, null))
    }

    @Test fun aPcThatLostTheRegistrationGetsItAgain() {
        val reg = LanPushRegistration(fcm_token = "fcm-token-0123456789abcdef", ticket = "A".repeat(43))
        val synced = SlipstreamWake.registrationKey("dev-1", reg)
        // The PC says it holds nothing (rewritten paired_devices.json, relay 410, re-pair): send again.
        val after = syncedKeyAfterHello(synced, pcHasRegistration = false)
        assertEquals(null, after)
        assertTrue(shouldSyncPushRegistration(true, 1, "dev-1", reg, after))
        // The PC has it, or an older PC doesn't say: nothing to do.
        assertEquals(synced, syncedKeyAfterHello(synced, pcHasRegistration = true))
        assertEquals(synced, syncedKeyAfterHello(synced, pcHasRegistration = null))
        assertFalse(shouldSyncPushRegistration(true, 1, "dev-1", reg, synced))
        // Notifications off and the PC holds nothing: nothing to withdraw either.
        assertFalse(shouldSyncPushRegistration(true, 1, "dev-1", null, syncedKeyAfterHello(synced, false)))
    }

    @Test fun pushSyncDetectsRotatedWithdrawnAndUnsupportedPcStates() {
        val reg = LanPushRegistration(
            fcm_token = "fcm-token-0123456789abcdef",
            ticket = "A".repeat(43),
        )
        val reg2 = reg.copy(fcm_token = "fcm-token-9876543210fedcba", ticket = "B".repeat(43))
        val synced1 = SlipstreamWake.registrationKey("dev-1", reg)

        // Already synced: no work needed.
        assertFalse(shouldSyncPushRegistration(true, 1, "dev-1", reg, synced1))
        // Token rotated: must sync new token+ticket to PC.
        assertTrue(shouldSyncPushRegistration(true, 1, "dev-1", reg2, synced1))
        // Notifications turned off after syncing: must withdraw from PC.
        assertTrue(shouldSyncPushRegistration(true, 1, "dev-1", null, synced1))
        // Never synced and nothing desired: nothing to withdraw.
        assertFalse(shouldSyncPushRegistration(true, 1, "dev-1", null, null))
        // Unknown PC version (-1) with a desired registration: try syncing once.
        assertTrue(shouldSyncPushRegistration(true, -1, "dev-1", reg, null))
        // Confirmed older PC (version 0): don't keep retrying.
        assertFalse(shouldSyncPushRegistration(true, 0, "dev-1", reg, null))
        // Firebase not ready: never sync.
        assertFalse(shouldSyncPushRegistration(false, 1, "dev-1", reg, null))
    }

    @Test fun singleFileTransferProgressComputesPermilleSafely() {
        val half = TransferProgress.fileBytes("Receiving clip.mp4", 500_000_000L, 1_000_000_000L, "Saving")
        assertFalse(half.indeterminate)
        assertEquals(500, half.progress)
        assertEquals(TransferProgress.PROGRESS_MAX, half.progressMax)

        val unknown = TransferProgress.fileBytes("Receiving stream", 0L, 0L, "Saving to Downloads")
        assertTrue(unknown.indeterminate)
        assertEquals("Saving to Downloads", unknown.text)
    }

    @Test fun buildsWithoutGoogleServicesHavePushWakeOff() {
        // Unit tests build without SLIPSTREAM_GOOGLE_SERVICES_JSON: push wake must be inert.
        if (BuildConfig.SLIPSTREAM_FIREBASE_APP_ID.isEmpty()) {
            assertEquals(false, SlipstreamPush.isBuiltIn)
            assertEquals(false, SlipstreamPush.isAvailable)
        }
    }

    @Test fun foregroundNotificationIdsDoNotCollide() {
        val ids = listOf(
            Notifications.RECEIVE_FG_ID,
            Notifications.SEND_FG_ID,
            Notifications.CLOUD_FG_ID,
            InstantReceiveService.NOTIFICATION_ID,
        )
        assertEquals(ids.size, ids.toSet().size)
    }
}
