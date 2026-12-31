package dev.cloudwind.app

import android.util.Log
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage
import dev.cloudwind.core.SlipstreamWake

/**
 * Receives Slipstream wake signals (`{t:"wake", p:<device id>}`, nothing else) and token
 * rotations. Only registered with Firebase when the build includes push wake.
 */
class SlipstreamMessagingService : FirebaseMessagingService() {
    override fun onNewToken(token: String) {
        Log.i(TAG, "FCM token rotated; registering again")
        SlipstreamPush.onNewToken(this, token)
    }

    override fun onMessageReceived(message: RemoteMessage) {
        val secure = SecureStore(this)
        if (!secure.hasPairing()) {
            Log.i(TAG, "wake ignored: not paired")
            return
        }
        // Any of the user's computers wakes this phone by its own id.
        val deviceId = YourDevices.current(this)?.own ?: secure.loadPairing()?.deviceId
        if (!SlipstreamWake.isWakeFor(message.data, deviceId)) {
            Log.i(TAG, "wake ignored: not a wake for this pairing")
            return
        }
        val high = message.priority == RemoteMessage.PRIORITY_HIGH
        Log.i(TAG, "wake received (high priority=$high, sent as high=${message.originalPriority == RemoteMessage.PRIORITY_HIGH})")
        // Android 12+ lets a high-priority FCM message start a foreground service. A message FCM
        // delivered at normal priority (deprioritised) cannot, so it schedules the regular
        // check instead (expedited where quota allows).
        SlipstreamWakeService.start(this, highPriority = high)
    }

    /** More than 100 wakes waited for a phone that was off for days. Google drops them all and says only this. */
    override fun onDeletedMessages() {
        if (!SecureStore(this).hasPairing()) return
        Log.i(TAG, "waiting wakes were dropped, checking")
        SlipstreamWakeService.start(this, highPriority = false)
    }

    private companion object {
        const val TAG = "SlipstreamPush"
    }
}
