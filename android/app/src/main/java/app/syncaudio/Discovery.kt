package app.syncaudio

import okhttp3.OkHttpClient
import okhttp3.Request
import org.json.JSONObject
import java.net.Inet4Address
import java.net.NetworkInterface
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

/** A SyncAudio hub found on the network. */
data class Hub(val name: String, val address: String) {
    override fun toString() = "$name  ($address)"
}

/**
 * Finds hubs by asking every address of the phone's local networks (Wi-Fi,
 * its own hotspot, USB tethering, cable) for /api/host on port 8787: no extra service or firewall rule needed on the PC.
 */
object Discovery {
    const val PORT = 8787

    private val base = OkHttpClient.Builder()
        .connectTimeout(600, TimeUnit.MILLISECONDS)
        .readTimeout(800, TimeUnit.MILLISECONDS)
        .build()
    private val clients = HashMap<javax.net.SocketFactory, OkHttpClient>()

    /** A client that reaches `host` over the right network (see WifiRoute). */
    private fun clientFor(host: String): OkHttpClient {
        val f = WifiRoute.factoryFor(host)
        return synchronized(clients) { clients.getOrPut(f) { base.newBuilder().socketFactory(f).build() } }
    }

    /** Are `a` and `b` (raw IPv4/IPv6 bytes) in the same /prefix network? */
    fun sameSubnet(a: ByteArray, b: ByteArray, prefix: Int): Boolean {
        if (a.size != b.size) return false
        var bits = prefix
        for (i in a.indices) {
            if (bits <= 0) return true
            val m = if (bits >= 8) 0xff else (0xff shl (8 - bits)) and 0xff
            if ((a[i].toInt() and m) != (b[i].toInt() and m)) return false
            bits -= 8
        }
        return true
    }

    /** The phone's own private IPv4 addresses with their prefix length. */
    fun localNetworks(): List<Pair<String, Int>> = try {
        NetworkInterface.getNetworkInterfaces().toList()
            .filter { it.isUp && !it.isLoopback }
            .flatMap { ni -> ni.interfaceAddresses.map { it to ni.name } }
            .filter { (a, _) -> a.address is Inet4Address && a.address.isSiteLocalAddress }
            .map { (a, _) -> a.address.hostAddress!! to a.networkPrefixLength.toInt() }
    } catch (e: Exception) {
        emptyList()
    }

    /**
     * Addresses to try around `ip`: the whole network for /24 or smaller,
     * otherwise just the phone's own /24 (a bigger network would be thousands
     * of addresses).
     */
    fun candidates(ip: String, prefix: Int): List<String> {
        val p = ip.split(".").map { it.toInt() }
        if (p.size != 4) return emptyList()
        val me = (p[0] shl 24) or (p[1] shl 16) or (p[2] shl 8) or p[3]
        val bits = prefix.coerceIn(24, 30)
        val mask = (-1 shl (32 - bits))
        val net = me and mask
        val size = 1 shl (32 - bits)
        return (1 until size - 1).map { net or it }.filter { it != me }.map {
            "${(it ushr 24) and 255}.${(it ushr 16) and 255}.${(it ushr 8) and 255}.${it and 255}"
        }
    }

    /** "192.168.1.5" or "192.168.1.5:9000" → "192.168.1.5:8787" / as given. */
    fun normalize(input: String): String? {
        val s = input.trim().removePrefix("http://").removeSuffix("/")
        if (s.isEmpty() || s.contains(' ') || s.contains('/')) return null
        return if (s.contains(':')) s else "$s:$PORT"
    }

    /** Ask one address; null if no hub answers there. */
    fun probe(address: String): Hub? = try {
        clientFor(address.substringBeforeLast(':')).newCall(Request.Builder().url("http://$address/api/host").build()).execute().use { r ->
            if (!r.isSuccessful) return null
            val j = JSONObject(r.body!!.string())
            if (!j.has("networks")) return null
            Hub(j.optString("name", address), address)
        }
    } catch (e: Exception) {
        null
    }

    /** Scan the Wi-Fi network; calls `found` for each hub (on a worker thread). */
    fun scan(found: (Hub) -> Unit) {
        val addrs = localNetworks().flatMap { (ip, prefix) -> candidates(ip, prefix) }.distinct()
        val pool = Executors.newFixedThreadPool(48)
        val seen = HashSet<String>()
        for (a in addrs) pool.execute {
            probe("$a:$PORT")?.let { h ->
                // A hub on several networks answers once per address: keep one.
                val first = synchronized(seen) { seen.add(h.name) }
                if (first) found(h)
            }
        }
        pool.shutdown()
        pool.awaitTermination(15, TimeUnit.SECONDS)
    }
}
