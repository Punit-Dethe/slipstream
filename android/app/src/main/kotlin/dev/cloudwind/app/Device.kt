package dev.cloudwind.app

import android.content.Context
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.Build
import androidx.work.Constraints
import androidx.work.NetworkType
import dev.cloudwind.core.Ipv4Subnet
import dev.cloudwind.core.LanDiscovery
import java.net.Inet4Address
import java.net.Socket
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow

/**
 * Tracks active non-VPN Wi-Fi / Ethernet [Network] instances via a single process-wide
 * [ConnectivityManager.NetworkCallback], so LAN sockets can be bound per-socket via
 * `network.socketFactory` even when a full-tunnel Android VPN owns `cm.activeNetwork`.
 */
internal object LocalNetworkMonitor {
    private val lock = Any()
    private val registered = AtomicBoolean(false)
    private val networks = LinkedHashSet<Network>()
    private val subnetKeys = HashMap<Long, String>()
    private val changeSeq = AtomicLong(0L)
    private val _networkChanges = MutableStateFlow(0L)
    val networkChanges: StateFlow<Long> = _networkChanges

    private fun emitNetworkChange() {
        _networkChanges.value = changeSeq.incrementAndGet()
    }

    private val callback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) {
            val changed = synchronized(lock) {
                networks.remove(network)
                networks.add(network)
            }
            if (changed) {
                LanSession.onNetworkChanged()
                InstantReceiveService.onNetworkAvailable()
                emitNetworkChange()
            }
        }

        override fun onLinkPropertiesChanged(network: Network, linkProperties: LinkProperties) {
            val subnet = extractLocalSubnet(linkProperties)
            val key = subnet?.let { "${LanDiscovery.formatIpv4(it.localAddr)}/${it.prefixLength}" } ?: ""
            val changed = synchronized(lock) {
                val prev = subnetKeys.put(network.networkHandle, key)
                prev != null && prev != key
            }
            if (changed) {
                LanSession.onNetworkChanged()
                InstantReceiveService.onNetworkAvailable()
                emitNetworkChange()
            }
        }

        override fun onLost(network: Network) {
            val removed = synchronized(lock) {
                subnetKeys.remove(network.networkHandle)
                networks.remove(network)
            }
            if (removed) {
                LanSession.onNetworkChanged()
                emitNetworkChange()
            }
        }
    }

    internal fun extractLocalSubnet(linkProperties: LinkProperties?): Ipv4Subnet? {
        val addrs = linkProperties?.linkAddresses ?: return null
        val raw = addrs.mapNotNull { la ->
            val v4 = la.address as? Inet4Address ?: return@mapNotNull null
            v4.address to la.prefixLength
        }
        return selectLocalIpv4Subnet(raw)
    }

    /** Pure IPv4 subnet picker: skips loopback/public/non-v4 and prefers RFC1918 over 169.254 link-local. */
    internal fun selectLocalIpv4Subnet(addresses: List<Pair<ByteArray, Int>>): Ipv4Subnet? {
        var fallback: Ipv4Subnet? = null
        for ((bytes, rawPrefix) in addresses) {
            if (bytes.size != 4) continue
            val ip = ((bytes[0].toInt() and 0xFF) shl 24) or
                ((bytes[1].toInt() and 0xFF) shl 16) or
                ((bytes[2].toInt() and 0xFF) shl 8) or
                (bytes[3].toInt() and 0xFF)
            if (!LanDiscovery.isPrivateLanIpv4(ip)) continue
            val prefix = rawPrefix.coerceIn(1, 32)
            val subnet = Ipv4Subnet(ip, prefix)
            val firstOctet = (ip ushr 24) and 0xFF
            if (firstOctet != 169) return subnet
            if (fallback == null) fallback = subnet
        }
        return fallback
    }

    fun ensureRegistered(ctx: Context) {
        if (!registered.compareAndSet(false, true)) return
        try {
            val cm = ctx.applicationContext.getSystemService(ConnectivityManager::class.java)
            val request = NetworkRequest.Builder()
                .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                .addTransportType(NetworkCapabilities.TRANSPORT_ETHERNET)
                .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                .removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                .build()
            cm.registerNetworkCallback(request, callback)
        } catch (_: Exception) {
            registered.set(false)
        }
    }

    fun current(ctx: Context): Network? {
        val app = ctx.applicationContext
        ensureRegistered(app)
        val cm = app.getSystemService(ConnectivityManager::class.java)
        synchronized(lock) {
            val iter = networks.iterator()
            var best: Network? = null
            while (iter.hasNext()) {
                val n = iter.next()
                if (isNonVpnLocal(cm, n)) {
                    best = n
                } else {
                    iter.remove()
                }
            }
            if (best != null) return best
        }
        val active = cm.activeNetwork
        if (active != null && isNonVpnLocal(cm, active)) return active
        // Cold-start fallback (e.g. FCM wake): registerNetworkCallback delivers onAvailable
        // asynchronously, and activeNetwork may point to a VPN. Scan allNetworks synchronously
        // so the first LAN attempt never falsely reports OffNetwork.
        @Suppress("DEPRECATION")
        val fallback = try {
            cm.allNetworks.firstOrNull { isNonVpnLocal(cm, it) }
        } catch (_: Exception) {
            null
        }
        if (fallback != null) {
            synchronized(lock) { networks.add(fallback) }
        }
        return fallback
    }

    private fun isNonVpnLocal(cm: ConnectivityManager, network: Network): Boolean {
        val caps = cm.getNetworkCapabilities(network) ?: return false
        if (caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)) return false
        return caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
            caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)
    }
}

/** Reads what the route planner needs to know about the phone right now. */
object Device {
    /** Monotonic counter incremented whenever non-VPN Wi-Fi/Ethernet connectivity or IPv4 subnet changes. */
    val networkChanges: StateFlow<Long> get() = LocalNetworkMonitor.networkChanges

    /** Starts monitoring non-VPN Wi-Fi/Ethernet networks at app launch. */
    fun initNetworkMonitor(ctx: Context) {
        LocalNetworkMonitor.ensureRegistered(ctx)
    }

    /** Default display name for this phone (sent to the PC as X-Cloudwind-Device-Name). */
    fun defaultName(): String {
        val model = try { Build.MODEL?.trim().orEmpty() } catch (_: Throwable) { "" }
        return model.ifEmpty { "Android Phone" }
    }

    /** Active non-VPN Wi-Fi or Ethernet [Network], even when a full-tunnel VPN is active. */
    fun localNetwork(ctx: Context): Network? = LocalNetworkMonitor.current(ctx)

    /** Per-socket factory bound to the active non-VPN Wi-Fi/Ethernet [Network] so VPNs don't hijack LAN traffic. */
    fun localSocketFactory(ctx: Context): (() -> Socket)? =
        localNetwork(ctx)?.let { net -> { net.socketFactory.createSocket() } }

    /** Current private IPv4 address + prefix on [network] (Wi-Fi/Ethernet) for bounded LAN recovery. */
    fun localIpv4Subnet(ctx: Context, network: Network? = localNetwork(ctx)): Ipv4Subnet? {
        val net = network ?: return null
        val cm = ctx.applicationContext.getSystemService(ConnectivityManager::class.java)
        return try {
            LocalNetworkMonitor.extractLocalSubnet(cm.getLinkProperties(net))
        } catch (_: Exception) {
            null
        }
    }

    /** Stable per-network identity for discovery rate limiting (changes on Wi-Fi switch or DHCP IP change). */
    fun networkDiscoveryKey(network: Network, subnet: Ipv4Subnet): String =
        "${network.networkHandle}:${LanDiscovery.formatIpv4(subnet.localAddr)}/${subnet.prefixLength}"

    /** Wi-Fi or Ethernet: somewhere the PC could be. Cellular can't be "the same network". */
    fun onLocalNetwork(ctx: Context): Boolean = localNetwork(ctx) != null

    /**
     * WorkManager constraints for LAN-only sync/outbox/send workers: requires Wi-Fi or Ethernet
     * (without requiring `NET_CAPABILITY_INTERNET`, so offline local LANs still run) so work queued
     * off-Wi-Fi runs promptly when the phone returns to Wi-Fi.
     */
    fun localNetworkConstraints(): Constraints = Constraints.Builder()
        .setRequiredNetworkRequest(
            // JobScheduler checks the app's *default* network, which is the VPN while one is up (a VPN
            // carries its underlying Wi-Fi transport). So NOT_VPN (also a Builder default) must go, as
            // JobInfo itself does; the worker then binds its sockets to the real Wi-Fi network.
            NetworkRequest.Builder()
                .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                .addTransportType(NetworkCapabilities.TRANSPORT_ETHERNET)
                .removeCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                .removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                .build(),
            NetworkType.UNMETERED,
        )
        .build()
}
