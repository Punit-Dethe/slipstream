package dev.cloudwind.app

import dev.cloudwind.core.LanDiscovery
import dev.cloudwind.core.LanDiscoveryRateLimiter

import android.content.Context

/** Non-secret preferences. */
class Settings(context: Context) {
    private val sp = context.applicationContext.getSharedPreferences("cloudwind_settings", Context.MODE_PRIVATE)

    /** In-process change notifications (main thread). The caller must keep a strong reference to [l]. */
    fun addChangeListener(l: android.content.SharedPreferences.OnSharedPreferenceChangeListener) =
        sp.registerOnSharedPreferenceChangeListener(l)

    fun removeChangeListener(l: android.content.SharedPreferences.OnSharedPreferenceChangeListener) =
        sp.unregisterOnSharedPreferenceChangeListener(l)

    /** True once we have requested Android 13+ POST_NOTIFICATIONS permission after pairing. */
    var notificationsPrompted: Boolean
        get() = sp.getBoolean("notifications_prompted", false)
        set(v) = sp.edit().putBoolean("notifications_prompted", v).apply()

    /** What the hub found this phone's clock to be off by, in milliseconds. */
    var clockOffset: Long
        get() = sp.getLong("clock_offset", 0)
        set(v) = sp.edit().putLong("clock_offset", v).apply()

    /** Whether direct home Wi-Fi transfers to the PC are enabled (default on). */
    /** Where the PC was last found on a home network, to try first next time. */
    var lastLanHost: String?
        get() = sp.getString("last_lan_host", null)
        set(v) = sp.edit().putString("last_lan_host", v).apply()

    /** Ordered MRU list of recently working LAN addresses for the paired PC (capped at 8). */
    var lastLanHosts: List<String>
        get() {
            val saved = sp.getString("last_lan_hosts", null)
                ?.lineSequence()
                ?.map { it.trim() }
                ?.filter { it.isNotEmpty() }
                ?.distinct()
                ?.toList()
                .orEmpty()
            if (saved.isNotEmpty()) return saved
            return listOfNotNull(lastLanHost?.trim()?.takeIf { it.isNotEmpty() })
        }
        set(v) {
            val clean = v.map { it.trim() }.filter { it.isNotEmpty() }.distinct().take(LanDiscovery.MAX_LAST_GOOD_HOSTS)
            sp.edit().apply {
                if (clean.isEmpty()) {
                    remove("last_lan_hosts")
                    remove("last_lan_host")
                } else {
                    putString("last_lan_hosts", clean.joinToString("\n"))
                    putString("last_lan_host", clean.first())
                }
            }.apply()
        }

    /** Records a verified PC LAN address at the front of the MRU list alongside any PC-advertised addresses. */
    fun recordLanHost(host: String, advertisedAddrs: List<String> = emptyList()) {
        val updated = LanDiscovery.recordGoodHost(lastLanHosts, host, advertisedAddrs)
        if (updated.isNotEmpty()) lastLanHosts = updated
    }

    /** Replaces the known-good LAN host list (e.g. immediately after pairing a new PC). */
    fun replaceLanHosts(host: String, advertisedAddrs: List<String> = emptyList()) {
        val updated = LanDiscovery.recordGoodHost(emptyList(), host, advertisedAddrs)
        lastLanHosts = updated
    }

    fun clearLanHosts() {
        sp.edit().remove("last_lan_hosts").remove("last_lan_host").apply()
    }

    fun loadDiscoveryRateLimit(): LanDiscoveryRateLimiter.Snapshot = LanDiscoveryRateLimiter.Snapshot(
        networkKey = sp.getString("lan_scan_net", null),
        consecutiveMisses = sp.getInt("lan_scan_misses", 0),
        lastFinishedAtMs = sp.getLong("lan_scan_at_ms", 0L),
    )

    fun saveDiscoveryRateLimit(snapshot: LanDiscoveryRateLimiter.Snapshot) {
        sp.edit().apply {
            if (snapshot.networkKey == null) remove("lan_scan_net") else putString("lan_scan_net", snapshot.networkKey)
            putInt("lan_scan_misses", snapshot.consecutiveMisses)
            putLong("lan_scan_at_ms", snapshot.lastFinishedAtMs)
        }.apply()
    }

    fun clearDiscoveryRateLimit() {
        sp.edit().remove("lan_scan_net").remove("lan_scan_misses").remove("lan_scan_at_ms").apply()
    }

    /** The last pass found the PC on this network. */
    var pcOnNetwork: Boolean
        get() = sp.getBoolean("pc_on_network", false)
        set(v) = sp.edit().putBoolean("pc_on_network", v).apply()

    /** True when the paired PC's `/hello` reported `"multi_category":true`. */
    var pcMultiCategory: Boolean
        get() = sp.getBoolean("pc_multi_category", false)
        set(v) = sp.edit().putBoolean("pc_multi_category", v).apply()

    /** Files moved by each route in the last pass (for the status line). */
    /** Custom display name for this phone (null = use device model). Sent on every LAN request. */
    var deviceName: String?
        get() = sp.getString("device_name", null)?.trim()?.takeIf { it.isNotEmpty() }
        set(v) {
            val clean = v?.trim()?.take(80)?.takeIf { it.isNotEmpty() }
            if (clean == null) sp.edit().remove("device_name").apply()
            else sp.edit().putString("device_name", clean).apply()
        }

    fun effectiveDeviceName(): String = deviceName ?: Device.defaultName()

    /** Friendly name of the paired PC, learned from QR, pair response, hello, or X-Cloudwind-Pc-Name. */
    var pcName: String?
        get() = sp.getString("pc_name", null)?.trim()?.takeIf { it.isNotEmpty() }
        set(v) {
            val clean = v?.trim()?.take(64)?.takeIf { it.isNotEmpty() }
            if (clean == null) sp.edit().remove("pc_name").apply()
            else sp.edit().putString("pc_name", clean).apply()
        }

    /** True when the paired PC explicitly revoked this phone's access (local data was preserved). */
    var revokedByPc: Boolean
        get() = sp.getBoolean("revoked_by_pc", false)
        set(v) = sp.edit().putBoolean("revoked_by_pc", v).apply()

    /** Remembered PC name for the post-revocation re-pair prompt. */
    var revokedPcName: String?
        get() = sp.getString("revoked_pc_name", null)?.trim()?.takeIf { it.isNotEmpty() }
        set(v) {
            val clean = v?.trim()?.take(64)?.takeIf { it.isNotEmpty() }
            if (clean == null) sp.edit().remove("revoked_pc_name").apply()
            else sp.edit().putString("revoked_pc_name", clean).apply()
        }


    /** The computer with the older protocol whose collections are still shown after it has ended the pairing. */
    var earlierComputer: String?
        get() = sp.getString("earlier_computer", null)
        set(v) = sp.edit().apply { if (v == null) remove("earlier_computer") else putString("earlier_computer", v) }.apply()

    /** Computers by how recently the user sent something to them. */
    var sendTargets: List<String>
        get() = sp.getString("send_targets", null)?.split(',').orEmpty()
        set(v) = sp.edit().putString("send_targets", v.take(16).joinToString(",")).apply()

    /** Opt-in Hybrid Instant Receive (`connectedDevice` foreground service on home Wi-Fi). Default off. */
    var instantReceiveEnabled: Boolean
        get() = sp.getBoolean("instant_receive_enabled", false)
        set(v) = sp.edit().putBoolean("instant_receive_enabled", v).apply()

    /** Local retention window in days for All history (0 = keep forever). Default 30 days. */
    var allRetentionDays: Int
        get() = sp.getInt("all_retention_days", DEFAULT_RETENTION_DAYS)
        set(v) = sp.edit().putInt("all_retention_days", v.coerceAtLeast(0)).apply()

    /**
     * Clears pairing/connection state for an account switch while preserving non-data settings
     * (device name, appearance, retention, notification preferences) per docs/ACCOUNT_AND_ALL.md §3.
     */
    fun clearConnectionState() {
        sp.edit()
            .remove("clock_offset")
            .remove("last_lan_host")
            .remove("last_lan_hosts")
            .remove("lan_scan_net")
            .remove("lan_scan_misses")
            .remove("lan_scan_at_ms")
            .remove("pc_on_network")
            .remove("pc_multi_category")
            .remove("pc_name")
            .remove("revoked_by_pc")
            .remove("revoked_pc_name")
            .remove("earlier_computer")
            .remove("send_targets")
            .apply()
    }

    fun clear() = sp.edit().clear().apply()

    companion object {
        const val DEFAULT_RETENTION_DAYS = 30
    }
}
