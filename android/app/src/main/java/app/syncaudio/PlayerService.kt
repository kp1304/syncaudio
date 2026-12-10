package app.syncaudio

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager

/**
 * Plays in the background: a foreground service with a notification, a Wi-Fi
 * lock (so the phone doesn't put Wi-Fi to sleep, which would stall the
 * stream) and a CPU wake lock (so the audio thread keeps running).
 */
class PlayerService : Service() {
    private var player: Player? = null
    private var wifiLock: WifiManager.WifiLock? = null
    private var cpuLock: PowerManager.WakeLock? = null
    private val main = Handler(Looper.getMainLooper())
    private var hubName = ""

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                stopSelf()
                return START_NOT_STICKY
            }
            ACTION_PLAY -> {
                val address = intent.getStringExtra(EXTRA_ADDRESS) ?: return START_NOT_STICKY
                hubName = intent.getStringExtra(EXTRA_HUB) ?: address
                val name = intent.getStringExtra(EXTRA_NAME) ?: Build.MODEL
                goForeground("Connecting to $hubName…")
                acquireLocks()
                WifiRoute.init(this)
                player?.stop()
                player = Player(address, Prefs.deviceId(this), name) { s ->
                    main.post {
                        Status.set(s)
                        if (s.state != "off") updateNotification("${s.state.replaceFirstChar { it.uppercase() }} · $hubName")
                    }
                }.also { it.start() }
            }
            ACTION_RENAME -> intent.getStringExtra(EXTRA_NAME)?.let { player?.rename(it) }
        }
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        val p = player
        player = null
        // Closing the socket and audio may take a moment: off the main thread.
        Thread { p?.stop() }.start()
        Status.set(PlayerStatus("off"))
        wifiLock?.let { if (it.isHeld) it.release() }
        cpuLock?.let { if (it.isHeld) it.release() }
        super.onDestroy()
    }

    private fun acquireLocks() {
        if (wifiLock == null) {
            val wm = applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager
            @Suppress("DEPRECATION")
            val mode = if (Build.VERSION.SDK_INT >= 29) WifiManager.WIFI_MODE_FULL_LOW_LATENCY else WifiManager.WIFI_MODE_FULL_HIGH_PERF
            wifiLock = wm.createWifiLock(mode, "syncaudio:wifi").apply { setReferenceCounted(false); acquire() }
        }
        if (cpuLock == null) {
            val pm = getSystemService(Context.POWER_SERVICE) as PowerManager
            cpuLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "syncaudio:play").apply { setReferenceCounted(false); acquire() }
        }
    }

    private fun notification(text: String): Notification {
        val nm = getSystemService(NotificationManager::class.java)
        if (nm.getNotificationChannel(CHANNEL) == null) {
            nm.createNotificationChannel(NotificationChannel(CHANNEL, "Playing", NotificationManager.IMPORTANCE_LOW))
        }
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE,
        )
        val stop = PendingIntent.getService(
            this, 1, Intent(this, PlayerService::class.java).setAction(ACTION_STOP), PendingIntent.FLAG_IMMUTABLE,
        )
        return Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_note)
            .setContentTitle("SyncAudio")
            .setContentText(text)
            .setContentIntent(open)
            .setOngoing(true)
            .addAction(Notification.Action.Builder(null, "Stop", stop).build())
            .build()
    }

    private fun goForeground(text: String) {
        if (Build.VERSION.SDK_INT >= 29) {
            startForeground(NOTIFICATION, notification(text), ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
        } else {
            startForeground(NOTIFICATION, notification(text))
        }
    }

    private var lastText = ""
    private fun updateNotification(text: String) {
        if (text == lastText || player == null) return
        lastText = text
        getSystemService(NotificationManager::class.java).notify(NOTIFICATION, notification(text))
    }

    companion object {
        const val ACTION_PLAY = "app.syncaudio.PLAY"
        const val ACTION_STOP = "app.syncaudio.STOP"
        const val ACTION_RENAME = "app.syncaudio.RENAME"
        const val EXTRA_ADDRESS = "address"
        const val EXTRA_HUB = "hub"
        const val EXTRA_NAME = "name"
        private const val CHANNEL = "playing"
        private const val NOTIFICATION = 1
    }
}

/** The latest player status, for the screen (main thread only). */
object Status {
    var current = PlayerStatus("off")
        private set
    private val listeners = ArrayList<(PlayerStatus) -> Unit>()

    fun set(s: PlayerStatus) {
        current = s
        listeners.toList().forEach { it(s) }
    }

    fun listen(f: (PlayerStatus) -> Unit) { listeners += f; f(current) }
    fun unlisten(f: (PlayerStatus) -> Unit) { listeners -= f }
}

/** Saved choices. */
object Prefs {
    private fun p(c: Context) = c.getSharedPreferences("syncaudio", Context.MODE_PRIVATE)

    /** This phone's listener id: the hub remembers its volume and delay by it. */
    fun deviceId(c: Context): String = p(c).getString("id", null) ?: ("app-" + java.util.UUID.randomUUID().toString().take(13)).also {
        p(c).edit().putString("id", it).apply()
    }

    fun name(c: Context): String = p(c).getString("name", null) ?: Build.MODEL
    fun setName(c: Context, v: String) = p(c).edit().putString("name", v).apply()
    fun lastHub(c: Context): String? = p(c).getString("hub", null)
    fun setLastHub(c: Context, v: String) = p(c).edit().putString("hub", v).apply()
}

/**
 * Picks the network to reach an address over. A Wi-Fi or cable network
 * without internet (a hotspot, some home routers) makes Android send apps'
 * traffic over mobile data, where the hub can't be reached: addresses on
 * such a network go through it explicitly. Anything else (this phone's own
 * hotspot or USB tethering) uses normal routing.
 */
object WifiRoute {
    private var cm: android.net.ConnectivityManager? = null

    fun init(c: Context) {
        cm = c.applicationContext.getSystemService(android.net.ConnectivityManager::class.java)
    }

    fun factoryFor(host: String): javax.net.SocketFactory {
        val cm = cm ?: return javax.net.SocketFactory.getDefault()
        val target = try { java.net.InetAddress.getByName(host) } catch (e: Exception) { null }
            ?: return javax.net.SocketFactory.getDefault()
        for (n in cm.allNetworks) {
            val caps = cm.getNetworkCapabilities(n) ?: continue
            // Wi-Fi, or a cable (USB-C Ethernet adapter, docks).
            val local = caps.hasTransport(android.net.NetworkCapabilities.TRANSPORT_WIFI) ||
                caps.hasTransport(android.net.NetworkCapabilities.TRANSPORT_ETHERNET)
            if (!local) continue
            val lp = cm.getLinkProperties(n) ?: continue
            if (lp.linkAddresses.any { Discovery.sameSubnet(it.address.address, target.address, it.prefixLength) }) {
                return n.socketFactory
            }
        }
        return javax.net.SocketFactory.getDefault()
    }
}
