package app.syncaudio

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.graphics.drawable.Icon
import android.media.MediaMetadata
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

/**
 * Plays in the background: a foreground service with a notification, a Wi-Fi
 * lock (so the phone doesn't put Wi-Fi to sleep, which would stall the
 * stream) and a CPU wake lock (so the audio thread keeps running).
 *
 * Also the lock screen / notification player: it shows what the host is
 * playing, and with control rights its buttons work the host's player.
 */
class PlayerService : Service() {
    private var player: Player? = null
    private var api: HubApi? = null
    private var session: MediaSession? = null
    private var poller: java.util.concurrent.ScheduledExecutorService? = null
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
                        if (s.state != "off") updateNotification()
                    }
                }.also { it.start() }
                api = HubApi(address, Prefs.deviceKey(this)) { Prefs.name(this) }
                startSession()
                startPolling()
            }
            ACTION_RENAME -> intent.getStringExtra(EXTRA_NAME)?.let { player?.rename(it) }
            ACTION_VOLUME -> player?.setVolume(
                intent.getFloatExtra(EXTRA_VOLUME, 1f), intent.getBooleanExtra(EXTRA_MUTED, false),
            )
            ACTION_MEDIA -> intent.getStringExtra(EXTRA_CMD)?.let { media(it) }
            ACTION_ASK -> background { api?.askControl()?.let { c -> main.post { Status.setControl(c); updateSession() } } }
        }
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        val p = player
        player = null
        api = null
        poller?.shutdownNow()
        poller = null
        session?.release()
        session = null
        // Closing the socket and audio may take a moment: off the main thread.
        Thread { p?.stop() }.start()
        Status.set(PlayerStatus("off"))
        Status.setMedia(NowPlaying())
        wifiLock?.let { if (it.isHeld) it.release() }
        cpuLock?.let { if (it.isHeld) it.release() }
        super.onDestroy()
    }

    private fun background(f: () -> Unit) = Thread(f).start()

    /** Press a button on the host's player, then show its new state. */
    private fun media(action: String) = background {
        api?.media(action)?.let { np -> main.post { Status.setMedia(np); updateSession() } }
    }

    /** What the host plays and whether we may control it: every 2 s. */
    private fun startPolling() {
        poller?.shutdownNow()
        poller = Executors.newSingleThreadScheduledExecutor().also {
            it.scheduleWithFixedDelay({
                val a = api ?: return@scheduleWithFixedDelay
                val c = a.control()
                val np = a.media()
                main.post {
                    if (c != null) Status.setControl(c)
                    if (np != null) Status.setMedia(np)
                    updateSession()
                }
            }, 0, 2, TimeUnit.SECONDS)
        }
    }

    private fun startSession() {
        if (session != null) return
        session = MediaSession(this, "SyncAudio").apply {
            setCallback(object : MediaSession.Callback() {
                override fun onPlay() = media("play")
                override fun onPause() = media("pause")
                override fun onSkipToNext() = media("next")
                override fun onSkipToPrevious() = media("previous")
                override fun onStop() { stopSelf() }
            })
            isActive = true
        }
        updateSession()
    }

    private var lastSessionKey = ""

    /** Lock screen: title, artist, and the buttons we may use. */
    private fun updateSession() {
        val s = session ?: return
        val np = Status.media
        val can = Status.control.canControl
        val key = "$np|$can"
        if (key == lastSessionKey) return
        lastSessionKey = key
        s.setMetadata(
            MediaMetadata.Builder()
                .putString(MediaMetadata.METADATA_KEY_TITLE, np.title.ifEmpty { "Playing in sync" })
                .putString(MediaMetadata.METADATA_KEY_ARTIST, listOf(np.artist, np.app).filter { it.isNotEmpty() }.joinToString(" · ").ifEmpty { "SyncAudio" })
                .putString(MediaMetadata.METADATA_KEY_ALBUM, "SyncAudio · $hubName")
                .build(),
        )
        var actions = PlaybackState.ACTION_STOP
        if (can) {
            actions = actions or PlaybackState.ACTION_PLAY or PlaybackState.ACTION_PAUSE or PlaybackState.ACTION_PLAY_PAUSE
            if (np.canNext) actions = actions or PlaybackState.ACTION_SKIP_TO_NEXT
            if (np.canPrevious) actions = actions or PlaybackState.ACTION_SKIP_TO_PREVIOUS
        }
        // "Playing" unless the host's player says paused, so the right button shows.
        val st = if (np.known && !np.playing) PlaybackState.STATE_PAUSED else PlaybackState.STATE_PLAYING
        s.setPlaybackState(PlaybackState.Builder().setActions(actions).setState(st, PlaybackState.PLAYBACK_POSITION_UNKNOWN, 1f).build())
        lastText = ""
        updateNotification()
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

    private fun pending(code: Int, i: Intent) = PendingIntent.getService(this, code, i, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
    private fun mediaIntent(code: Int, cmd: String) = pending(code, Intent(this, PlayerService::class.java).setAction(ACTION_MEDIA).putExtra(EXTRA_CMD, cmd))
    private fun action(icon: Int, label: String, pi: PendingIntent) = Notification.Action.Builder(Icon.createWithResource(this, icon), label, pi).build()

    private fun notification(text: String): Notification {
        val nm = getSystemService(NotificationManager::class.java)
        if (nm.getNotificationChannel(CHANNEL) == null) {
            nm.createNotificationChannel(NotificationChannel(CHANNEL, "Playing", NotificationManager.IMPORTANCE_LOW))
        }
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE,
        )
        val np = Status.media
        val can = Status.control.canControl
        val b = Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_note)
            .setContentTitle(if (np.title.isNotEmpty()) np.title else "SyncAudio")
            .setContentText(text)
            .setContentIntent(open)
            .setOngoing(true)
            // Song title and buttons are fine to show on the lock screen.
            .setVisibility(Notification.VISIBILITY_PUBLIC)
            .setCategory(Notification.CATEGORY_TRANSPORT)
        val compact = ArrayList<Int>()
        if (can) {
            if (np.canPrevious) { b.addAction(action(android.R.drawable.ic_media_previous, "Previous", mediaIntent(2, "previous"))) }
            val playing = !np.known || np.playing
            b.addAction(
                if (playing) action(android.R.drawable.ic_media_pause, "Pause", mediaIntent(3, "pause"))
                else action(android.R.drawable.ic_media_play, "Play", mediaIntent(4, "play")),
            )
            compact += if (np.canPrevious) 1 else 0
            if (np.canNext) b.addAction(action(android.R.drawable.ic_media_next, "Next", mediaIntent(5, "next")))
        }
        b.addAction(action(R.drawable.ic_stop, "Stop listening", pending(1, Intent(this, PlayerService::class.java).setAction(ACTION_STOP))))
        val style = Notification.MediaStyle()
        session?.let { style.setMediaSession(it.sessionToken) }
        if (compact.isNotEmpty()) style.setShowActionsInCompactView(*compact.toIntArray())
        b.setStyle(style)
        return b.build()
    }

    private fun goForeground(text: String) {
        if (Build.VERSION.SDK_INT >= 29) {
            startForeground(NOTIFICATION, notification(text), ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
        } else {
            startForeground(NOTIFICATION, notification(text))
        }
    }

    private var lastText = ""
    private fun updateNotification() {
        if (player == null) return
        val s = Status.current
        val text = "${s.state.replaceFirstChar { it.uppercase() }} · $hubName"
        if (text == lastText) return
        lastText = text
        getSystemService(NotificationManager::class.java).notify(NOTIFICATION, notification(text))
    }

    companion object {
        const val ACTION_PLAY = "app.syncaudio.PLAY"
        const val ACTION_STOP = "app.syncaudio.STOP"
        const val ACTION_RENAME = "app.syncaudio.RENAME"
        const val ACTION_VOLUME = "app.syncaudio.VOLUME"
        const val ACTION_MEDIA = "app.syncaudio.MEDIA"
        const val ACTION_ASK = "app.syncaudio.ASK"
        const val EXTRA_ADDRESS = "address"
        const val EXTRA_HUB = "hub"
        const val EXTRA_NAME = "name"
        const val EXTRA_VOLUME = "volume"
        const val EXTRA_MUTED = "muted"
        const val EXTRA_CMD = "cmd"
        private const val CHANNEL = "playing"
        private const val NOTIFICATION = 1
    }
}

/** The latest state, for the screen and the notification (main thread only). */
object Status {
    var current = PlayerStatus("off")
        private set
    var media = NowPlaying()
        private set
    var control = ControlState()
        private set
    private val listeners = ArrayList<() -> Unit>()

    fun set(s: PlayerStatus) { current = s; changed() }
    fun setMedia(n: NowPlaying) { if (n != media) { media = n; changed() } }
    fun setControl(c: ControlState) { if (c != control) { control = c; changed() } }
    private fun changed() = listeners.toList().forEach { it() }

    fun listen(f: () -> Unit) { listeners += f; f() }
    fun unlisten(f: () -> Unit) { listeners -= f }
}

/** Saved choices. */
object Prefs {
    private fun p(c: Context) = c.getSharedPreferences("syncaudio", Context.MODE_PRIVATE)

    /** This phone's listener id: the hub remembers its volume and delay by it. */
    fun deviceId(c: Context): String = p(c).getString("id", null) ?: ("app-" + java.util.UUID.randomUUID().toString().take(13)).also {
        p(c).edit().putString("id", it).apply()
    }

    /** This phone's secret device key, for control rights (like the web page's). */
    fun deviceKey(c: Context): String = p(c).getString("key", null) ?: java.util.UUID.randomUUID().toString().replace("-", "").also {
        p(c).edit().putString("key", it).apply()
    }

    fun name(c: Context): String = p(c).getString("name", null) ?: Build.MODEL
    fun setName(c: Context, v: String) = p(c).edit().putString("name", v).apply()
    fun lastHub(c: Context): String? = p(c).getString("hub", null)
    fun lastHubName(c: Context): String? = p(c).getString("hubName", null)
    fun setLastHub(c: Context, address: String, name: String) =
        p(c).edit().putString("hub", address).putString("hubName", name).apply()

    /** Asked for the battery exemption once already (Settings has a button for more). */
    fun askedBattery(c: Context) = p(c).getBoolean("askedBattery", false)
    fun setAskedBattery(c: Context) = p(c).edit().putBoolean("askedBattery", true).apply()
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
