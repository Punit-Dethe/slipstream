package dev.cloudwind.app

import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage
import dev.cloudwind.core.SlipstreamWake

/**
 * Receives Slipstream wake signals (`{t:"wake", p:<device id>}`, nothing else) and token
 * rotations. Only registered with Firebase when the build includes push wake.
 */
class SlipstreamMessagingService : FirebaseMessagingService() {
    override fun onNewToken(token: String) {
        SlipstreamPush.onNewToken(this, token)
    }

    override fun onMessageReceived(message: RemoteMessage) {
        val secure = SecureStore(this)
        if (!secure.hasPairing()) return
        val deviceId = secure.loadPairing()?.deviceId
        if (!SlipstreamWake.isWakeFor(message.data, deviceId)) return
        // Android 12+ lets a high-priority FCM message start a foreground service. A message FCM
        // delivered at normal priority (deprioritised) cannot, so it schedules the regular
        // check instead (expedited where quota allows).
        SlipstreamWakeService.start(this, highPriority = message.priority == RemoteMessage.PRIORITY_HIGH)
    }
}
