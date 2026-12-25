package dev.cloudwind.app

import android.app.Application
import kotlin.concurrent.thread

class CloudwindApp : Application() {
    override fun onCreate() {
        super.onCreate()
        HubClock.load(this)
        RetiredBackup.cleanUp(this)
        Device.initNetworkMonitor(this)
        Notifications.ensureChannel(this)
        SlipstreamPush.init(this)
        LockedKeeper.start(this)
        // Ends an interrupted move into the shared collections.
        if (SecureStore(this).hasGroup()) thread(name = "slipstream-join") { YourDevices.finishJoining(this) }
    }
}
