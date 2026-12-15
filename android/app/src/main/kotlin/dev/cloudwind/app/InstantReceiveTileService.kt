package dev.cloudwind.app

import android.content.ComponentName
import android.content.Context
import android.os.Build
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService

/**
 * Android Quick Settings tile for one-tap toggling of Hybrid Instant Receive while at your desk.
 */
class InstantReceiveTileService : TileService() {
    override fun onStartListening() {
        super.onStartListening()
        refreshTile()
    }

    override fun onClick() {
        super.onClick()
        val settings = Settings(this)
        if (!SecureStore(this).hasPairing()) {
            refreshTile()
            return
        }
        val next = !settings.instantReceiveEnabled
        settings.instantReceiveEnabled = next
        if (next) {
            if (!InstantReceiveService.start(this)) {
                settings.instantReceiveEnabled = false
            }
        } else {
            InstantReceiveService.stop(this)
        }
        refreshTile()
    }

    private fun refreshTile() {
        val tile = qsTile ?: return
        val paired = SecureStore(this).hasPairing()
        val enabled = paired && Settings(this).instantReceiveEnabled
        tile.label = "Instant Receive"
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            tile.subtitle = when {
                !paired -> "Not paired"
                enabled -> Settings(this).pcName ?: "Home Wi-Fi"
                else -> "Push wake"
            }
        }
        tile.state = when {
            !paired -> Tile.STATE_UNAVAILABLE
            enabled -> Tile.STATE_ACTIVE
            else -> Tile.STATE_INACTIVE
        }
        tile.updateTile()
    }

    companion object {
        fun requestRefresh(context: Context) {
            try {
                requestListeningState(
                    context.applicationContext,
                    ComponentName(context.applicationContext, InstantReceiveTileService::class.java),
                )
            } catch (_: Exception) {
            }
        }
    }
}
