package dev.cloudwind.app

import android.content.Context
import android.net.Network
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.util.Log
import androidx.annotation.RequiresApi
import dev.cloudwind.core.LanEndpoint
import dev.cloudwind.core.MdnsDiscovery
import dev.cloudwind.core.MdnsEndpoint
import java.io.Closeable
import java.net.InetAddress
import java.util.concurrent.Executor
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Bounded mDNS browser for `_slipstream._tcp` using Android's system [NsdManager].
 *
 * Lifecycle discipline:
 *  - Started ONLY while establishing a session or waiting to reconnect on Wi-Fi/Ethernet.
 *  - Stopped as soon as a verified connection succeeds, the app backgrounds, or discovery finishes.
 *  - Acquires [WifiManager.MulticastLock] ONLY on API < 33 where legacy `mdnsd` can miss packets
 *    without one, and always releases it in [close]. On API 33+, binds directly to the non-VPN
 *    Wi-Fi/Ethernet [Network] so VPNs do not block discovery.
 *  - Accepts ONLY services whose TXT `id` matches [pinnedFingerprint]; callers must still verify
 *    pinned TLS + `/lan/v1/hello` before trusting any endpoint.
 *  - Handles API 34+ via `registerServiceInfoCallback` and API 30-33 via serialized `resolveService`
 *    (preventing `FAILURE_ALREADY_ACTIVE`).
 */
internal class MdnsBrowser(
    context: Context,
    private val pinnedFingerprint: String,
    private val network: Network? = null,
    private val onEndpoint: (LanEndpoint) -> Unit,
    private val onUnavailable: () -> Unit = {},
    private val groupEndpoint: ((MdnsEndpoint) -> Unit)? = null,
    private val acceptsDevice: (String) -> Boolean = { false },
) : Closeable {
    private val app = context.applicationContext
    private val nsdManager: NsdManager? = try {
        app.getSystemService(NsdManager::class.java)
    } catch (_: Throwable) {
        null
    }

    private val lock = Any()
    private val started = AtomicBoolean(false)
    private val closed = AtomicBoolean(false)
    private var discoveryActive = false
    private var multicastLock: WifiManager.MulticastLock? = null

    // API 34+ ServiceInfoCallback tracking (Any to keep pre-34 bytecode verification safe).
    private val infoCallbacks = HashMap<String, Any>()

    // API < 34 serialized resolveService queue (Android rejects concurrent resolveService calls).
    private val pendingResolves = ArrayDeque<NsdServiceInfo>()
    private val queuedNames = HashSet<String>()
    private var resolveInFlight = false

    private val discoveryListener = object : NsdManager.DiscoveryListener {
        override fun onStartDiscoveryFailed(serviceType: String?, errorCode: Int) {
            Log.d(TAG, "mDNS start discovery failed: $errorCode")
            synchronized(lock) { discoveryActive = false }
            onUnavailable()
            close()
        }

        override fun onStopDiscoveryFailed(serviceType: String?, errorCode: Int) {
            synchronized(lock) { discoveryActive = false }
        }

        override fun onDiscoveryStarted(serviceType: String?) {
            if (closed.get()) {
                // close() already cleared discoveryActive and may have raced ahead of start, so stop directly.
                try {
                    nsdManager?.stopServiceDiscovery(this)
                } catch (_: Exception) {
                }
            }
        }

        override fun onDiscoveryStopped(serviceType: String?) {
            synchronized(lock) { discoveryActive = false }
        }

        override fun onServiceFound(serviceInfo: NsdServiceInfo) {
            if (closed.get()) return
            if (!MdnsDiscovery.matchesServiceType(serviceInfo.serviceType)) return
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                registerInfoCallbackApi34(serviceInfo)
            } else {
                enqueueLegacyResolve(serviceInfo)
            }
        }

        override fun onServiceLost(serviceInfo: NsdServiceInfo) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                unregisterInfoCallbackApi34(serviceInfo.serviceName)
            }
        }
    }

    private fun resolvePin(info: NsdServiceInfo): String? = if (groupEndpoint == null) {
        pinnedFingerprint.takeIf { MdnsDiscovery.matchesPinnedFingerprint(info.attributes, it) }
    } else {
        MdnsDiscovery.parseTxtId(info.attributes)?.takeIf(acceptsDevice)
    }

    private fun publish(endpoint: MdnsEndpoint) {
        groupEndpoint?.invoke(endpoint) ?: onEndpoint(LanEndpoint(endpoint.host, endpoint.port))
    }

    /** Starts browsing. Returns false if mDNS could not be started (caller continues without mDNS). */
    fun start(): Boolean {
        if (closed.get() || !started.compareAndSet(false, true)) return false
        val mgr = nsdManager ?: run {
            onUnavailable()
            close()
            return false
        }
        if (groupEndpoint == null && MdnsDiscovery.normalizeFingerprint(pinnedFingerprint) == null) {
            onUnavailable()
            close()
            return false
        }
        acquireMulticastLockIfRequired()
        synchronized(lock) {
            if (closed.get()) return false
            discoveryActive = true
        }
        return try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && network != null) {
                mgr.discoverServices(
                    MdnsDiscovery.SERVICE_TYPE,
                    NsdManager.PROTOCOL_DNS_SD,
                    network,
                    CALLBACKS,
                    discoveryListener,
                )
            } else {
                mgr.discoverServices(
                    MdnsDiscovery.SERVICE_TYPE,
                    NsdManager.PROTOCOL_DNS_SD,
                    discoveryListener,
                )
            }
            true
        } catch (e: Exception) {
            Log.d(TAG, "mDNS unavailable: ${e.javaClass.simpleName}")
            synchronized(lock) { discoveryActive = false }
            onUnavailable()
            close()
            false
        }
    }

    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        stopDiscoverySafe()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            unregisterAllInfoCallbacksApi34()
        }
        val mlToRelease: WifiManager.MulticastLock?
        synchronized(lock) {
            pendingResolves.clear()
            queuedNames.clear()
            resolveInFlight = false
            mlToRelease = multicastLock
            multicastLock = null
        }
        try {
            if (mlToRelease?.isHeld == true) mlToRelease.release()
        } catch (_: Exception) {
        }
    }

    private fun stopDiscoverySafe() {
        val mgr = nsdManager ?: return
        val wasActive = synchronized(lock) {
            val active = discoveryActive
            discoveryActive = false
            active
        }
        if (!wasActive) return
        try {
            mgr.stopServiceDiscovery(discoveryListener)
        } catch (_: IllegalArgumentException) {
            // Already stopped or never started.
        } catch (_: Exception) {
        }
    }

    private fun acquireMulticastLockIfRequired() {
        // Android 13+ (API 33) Connectivity mainline mDNS acquires multicast filtering internally.
        // On API 30-32, some OEM Wi-Fi chipsets drop mDNS packets unless the app holds MulticastLock.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) return
        try {
            val wm = app.getSystemService(WifiManager::class.java) ?: return
            val ml = wm.createMulticastLock("slipstream-mdns").apply {
                setReferenceCounted(false)
                acquire()
            }
            synchronized(lock) {
                if (closed.get()) {
                    try { if (ml.isHeld) ml.release() } catch (_: Exception) {}
                } else {
                    multicastLock = ml
                }
            }
        } catch (_: SecurityException) {
            // Non-fatal: continue with system NsdManager.
        } catch (_: Exception) {
        }
    }

    @RequiresApi(Build.VERSION_CODES.UPSIDE_DOWN_CAKE)
    private fun registerInfoCallbackApi34(serviceInfo: NsdServiceInfo) {
        val mgr = nsdManager ?: return
        val name = serviceInfo.serviceName ?: return
        val cb = object : NsdManager.ServiceInfoCallback {
            override fun onServiceInfoCallbackRegistrationFailed(errorCode: Int) {
                synchronized(lock) { infoCallbacks.remove(name) }
            }

            override fun onServiceUpdated(resolved: NsdServiceInfo) {
                if (closed.get()) return
                val endpoints = MdnsDiscovery.resolveEndpoints(
                    attributes = resolved.attributes,
                    pinnedFingerprint = resolvePin(resolved),
                    port = resolved.port,
                    addresses = resolved.hostAddresses,
                )
                if (endpoints.isNotEmpty()) {
                    for (ep in endpoints) {
                        if (closed.get()) break
                        publish(ep)
                    }
                } else if (resolved.attributes.isNotEmpty() &&
                    resolvePin(resolved) == null
                ) {
                    // Another PC on the LAN: stop watching this non-matching instance.
                    unregisterInfoCallbackApi34(name)
                }
            }

            override fun onServiceLost() {
                unregisterInfoCallbackApi34(name)
            }

            override fun onServiceInfoCallbackUnregistered() {
                synchronized(lock) { infoCallbacks.remove(name) }
            }
        }
        val prev = synchronized(lock) {
            if (closed.get()) return
            infoCallbacks.put(name, cb)
        }
        if (prev is NsdManager.ServiceInfoCallback) {
            try { mgr.unregisterServiceInfoCallback(prev) } catch (_: Exception) {}
        }
        try {
            mgr.registerServiceInfoCallback(serviceInfo, CALLBACKS, cb)
            if (closed.get()) {
                synchronized(lock) { infoCallbacks.remove(name, cb) }
                try { mgr.unregisterServiceInfoCallback(cb) } catch (_: Exception) {}
            }
        } catch (_: Exception) {
            synchronized(lock) { infoCallbacks.remove(name) }
        }
    }

    @RequiresApi(Build.VERSION_CODES.UPSIDE_DOWN_CAKE)
    private fun unregisterInfoCallbackApi34(name: String?) {
        if (name == null) return
        val mgr = nsdManager ?: return
        val removed = synchronized(lock) { infoCallbacks.remove(name) }
        if (removed is NsdManager.ServiceInfoCallback) {
            try { mgr.unregisterServiceInfoCallback(removed) } catch (_: Exception) {}
        }
    }

    @RequiresApi(Build.VERSION_CODES.UPSIDE_DOWN_CAKE)
    private fun unregisterAllInfoCallbacksApi34() {
        val mgr = nsdManager ?: return
        val all = synchronized(lock) {
            val copy = infoCallbacks.values.toList()
            infoCallbacks.clear()
            copy
        }
        for (item in all) {
            if (item is NsdManager.ServiceInfoCallback) {
                try { mgr.unregisterServiceInfoCallback(item) } catch (_: Exception) {}
            }
        }
    }

    private fun enqueueLegacyResolve(serviceInfo: NsdServiceInfo) {
        val name = serviceInfo.serviceName ?: return
        synchronized(lock) {
            if (closed.get()) return
            if (queuedNames.add(name)) {
                pendingResolves.addLast(serviceInfo)
            }
            pumpLegacyResolveLocked()
        }
    }

    private fun pumpLegacyResolveLocked() {
        if (closed.get() || resolveInFlight) return
        val next = pendingResolves.removeFirstOrNull() ?: return
        next.serviceName?.let { queuedNames.remove(it) }
        val mgr = nsdManager ?: return
        resolveInFlight = true
        try {
            @Suppress("DEPRECATION")
            mgr.resolveService(next, object : NsdManager.ResolveListener {
                override fun onResolveFailed(serviceInfo: NsdServiceInfo?, errorCode: Int) {
                    synchronized(lock) {
                        resolveInFlight = false
                        pumpLegacyResolveLocked()
                    }
                }

                override fun onServiceResolved(resolved: NsdServiceInfo) {
                    if (!closed.get()) {
                        @Suppress("DEPRECATION")
                        val addresses: List<InetAddress> = listOfNotNull(resolved.host)
                        val endpoints = MdnsDiscovery.resolveEndpoints(
                            attributes = resolved.attributes,
                            pinnedFingerprint = resolvePin(resolved),
                            port = resolved.port,
                            addresses = addresses,
                        )
                        for (ep in endpoints) {
                            if (closed.get()) break
                            publish(ep)
                        }
                    }
                    synchronized(lock) {
                        resolveInFlight = false
                        pumpLegacyResolveLocked()
                    }
                }
            })
        } catch (_: Exception) {
            resolveInFlight = false
            pumpLegacyResolveLocked()
        }
    }

    companion object {
        private const val TAG = "CloudwindMdns"

        /**
         * Android may answer after a browser is closed, and an executor that was shut down then
         * crashes the app. This one is never shut down; its one thread ends when idle.
         */
        private val CALLBACKS: Executor = ThreadPoolExecutor(0, 1, 30, TimeUnit.SECONDS, LinkedBlockingQueue()) { r ->
            Thread(r, "cw-mdns").apply { isDaemon = true }
        }
    }
}
