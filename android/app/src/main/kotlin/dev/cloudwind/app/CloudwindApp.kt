package dev.cloudwind.app

import android.app.Application

class CloudwindApp : Application() {
    override fun onCreate() {
        super.onCreate()
        RetiredBackup.cleanUp(this)
        Device.initNetworkMonitor(this)
        Notifications.ensureChannel(this)
        SlipstreamPush.init(this)
        if (SecureStore(this).loadPairing() != null) OutboxScheduler.schedule(this)
    }
}
