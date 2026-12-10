package app.syncaudio

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.view.View
import android.view.inputmethod.EditorInfo
import android.widget.ArrayAdapter
import android.widget.Button
import android.widget.EditText
import android.widget.ListView
import android.widget.TextView
import java.util.Locale

class MainActivity : Activity() {
    private lateinit var hubs: ArrayAdapter<Hub>
    private lateinit var scanStatus: TextView
    private lateinit var status: TextView
    private lateinit var stop: Button
    private lateinit var nameField: EditText
    private var scanning = false
    private val onStatus: () -> Unit = { show(Status.current) }
    private var dragging = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.main)
        scanStatus = findViewById(R.id.scan_status)
        status = findViewById(R.id.status)
        stop = findViewById(R.id.stop)
        nameField = findViewById(R.id.name)

        nameField.setText(Prefs.name(this))
        nameField.setOnEditorActionListener { _, a, _ ->
            if (a == EditorInfo.IME_ACTION_DONE) saveName()
            false
        }
        nameField.setOnFocusChangeListener { _, has -> if (!has) saveName() }

        hubs = ArrayAdapter(this, android.R.layout.simple_list_item_1, ArrayList())
        val list = findViewById<ListView>(R.id.hubs)
        list.adapter = hubs
        list.setOnItemClickListener { _, _, i, _ -> play(hubs.getItem(i)!!) }

        findViewById<Button>(R.id.rescan).setOnClickListener { scan() }
        val manual = findViewById<EditText>(R.id.manual)
        Prefs.lastHub(this)?.let { manual.setText(it) }
        findViewById<Button>(R.id.connect).setOnClickListener {
            val a = Discovery.normalize(manual.text.toString())
            if (a == null) manual.error = "Type the IP shown in SyncAudio, e.g. 192.168.1.5"
            else play(Hub(a, a))
        }
        fun media(cmd: String) = startService(
            Intent(this, PlayerService::class.java).setAction(PlayerService.ACTION_MEDIA).putExtra(PlayerService.EXTRA_CMD, cmd),
        )
        findViewById<Button>(R.id.prev).setOnClickListener { media("previous") }
        findViewById<Button>(R.id.playpause).setOnClickListener { media("play_pause") }
        findViewById<Button>(R.id.next).setOnClickListener { media("next") }
        findViewById<Button>(R.id.ask).setOnClickListener {
            startService(Intent(this, PlayerService::class.java).setAction(PlayerService.ACTION_ASK))
        }
        val vol = findViewById<android.widget.SeekBar>(R.id.volume)
        val mute = findViewById<android.widget.ToggleButton>(R.id.mute)
        fun sendVolume() = startService(
            Intent(this, PlayerService::class.java).setAction(PlayerService.ACTION_VOLUME)
                .putExtra(PlayerService.EXTRA_VOLUME, vol.progress / 100f)
                .putExtra(PlayerService.EXTRA_MUTED, mute.isChecked),
        )
        vol.setOnSeekBarChangeListener(object : android.widget.SeekBar.OnSeekBarChangeListener {
            override fun onProgressChanged(b: android.widget.SeekBar, p: Int, fromUser: Boolean) {
                if (!fromUser) return
                findViewById<TextView>(R.id.vol_label).text = "Volume $p%"
                sendVolume()
            }
            override fun onStartTrackingTouch(b: android.widget.SeekBar) { dragging = true }
            override fun onStopTrackingTouch(b: android.widget.SeekBar) { dragging = false; sendVolume() }
        })
        mute.setOnClickListener { sendVolume() }
        stop.setOnClickListener {
            startService(Intent(this, PlayerService::class.java).setAction(PlayerService.ACTION_STOP))
        }

        if (Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1)
        }
        scan()
    }

    override fun onStart() {
        super.onStart()
        Status.listen(onStatus)
    }

    override fun onStop() {
        Status.unlisten(onStatus)
        super.onStop()
    }

    private fun saveName() {
        val n = nameField.text.toString().trim().take(60)
        if (n.isEmpty() || n == Prefs.name(this)) return
        Prefs.setName(this, n)
        if (Status.current.state != "off") {
            startService(Intent(this, PlayerService::class.java).setAction(PlayerService.ACTION_RENAME).putExtra(PlayerService.EXTRA_NAME, n))
        }
    }

    /** What the host plays, its buttons (with control rights) and this phone's volume. */
    private fun showMedia(s: PlayerStatus) {
        val np = Status.media
        val c = Status.control
        findViewById<TextView>(R.id.np_title).text = np.title.ifEmpty { if (np.known) np.app else "Nothing playing on the host" }
        findViewById<TextView>(R.id.np_artist).text = listOf(np.artist, np.app).filter { it.isNotEmpty() }.joinToString(" · ")
        findViewById<View>(R.id.np_buttons).visibility = if (c.canControl) View.VISIBLE else View.GONE
        findViewById<Button>(R.id.prev).isEnabled = np.canPrevious
        findViewById<Button>(R.id.next).isEnabled = np.canNext
        findViewById<Button>(R.id.playpause).text = if (np.known && np.playing) "⏸" else "▶"
        findViewById<View>(R.id.ask).visibility = if (c.canAsk) View.VISIBLE else View.GONE
        findViewById<TextView>(R.id.ctl_hint).text = when {
            c.canControl -> ""
            c.waiting -> "Asked the host for control: waiting for them to allow it."
            c.mode == "listen_only" -> "The host allows listening only, so play/pause stays on the PC."
            c.canAsk -> "To use play/pause here, ask the host for control."
            else -> ""
        }
        if (!dragging) {
            val p = (s.volume * 100).toInt().coerceIn(0, 100)
            findViewById<android.widget.SeekBar>(R.id.volume).progress = p
            findViewById<TextView>(R.id.vol_label).text = "Volume ${(s.volume * 100).toInt()}%"
            findViewById<android.widget.ToggleButton>(R.id.mute).isChecked = s.muted
        }
    }

    private fun scan() {
        if (scanning) return
        scanning = true
        WifiRoute.init(this)
        hubs.clear()
        scanStatus.text = "Looking for SyncAudio on this network…"
        Thread {
            val last = Prefs.lastHub(this)
            // The last hub first: it's found instantly if it's still there.
            val lastHub = last?.let { Discovery.probe(it) }
            lastHub?.let { h -> runOnUiThread { hubs.add(h) } }
            Discovery.scan { h ->
                runOnUiThread { if ((0 until hubs.count).none { hubs.getItem(it)!!.name == h.name }) hubs.add(h) }
            }
            runOnUiThread {
                scanning = false
                scanStatus.text = if (hubs.isEmpty) {
                    "No SyncAudio found. Is the PC on the same network (Wi-Fi, hotspot or cable) with SyncAudio running? You can also type its address below."
                } else "Tap a hub to listen."
            }
        }.start()
    }

    private fun play(h: Hub) {
        saveName()
        Prefs.setLastHub(this, h.address)
        val i = Intent(this, PlayerService::class.java)
            .setAction(PlayerService.ACTION_PLAY)
            .putExtra(PlayerService.EXTRA_ADDRESS, h.address)
            .putExtra(PlayerService.EXTRA_HUB, h.name)
            .putExtra(PlayerService.EXTRA_NAME, Prefs.name(this))
        startForegroundService(i)
        askBatteryExemption()
    }

    /**
     * Battery saving (strong on Xiaomi, Samsung, …) stalls Wi-Fi for seconds
     * when the screen is off, which makes the hub raise everyone's delay.
     * Ask once to let SyncAudio run freely.
     */
    private fun askBatteryExemption() {
        val pm = getSystemService(android.os.PowerManager::class.java)
        if (pm.isIgnoringBatteryOptimizations(packageName)) return
        try {
            startActivity(
                Intent(android.provider.Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS)
                    .setData(android.net.Uri.parse("package:$packageName")),
            )
        } catch (_: Exception) {}
    }

    private fun show(s: PlayerStatus) {
        val panel = findViewById<View>(R.id.playing)
        if (s.state == "off") {
            status.text = "Not playing."
            stop.visibility = View.GONE
            panel.visibility = View.GONE
            return
        }
        stop.visibility = View.VISIBLE
        panel.visibility = View.VISIBLE
        showMedia(s)
        status.text = String.format(
            Locale.US,
            "%s\nsync error %.1f ms · round trip %.0f ms\nspeaker latency %.0f ms · network delay %.0f ms\ndropouts %d · skips %d · %s",
            s.state.replaceFirstChar { it.uppercase() }, s.errMs, s.rttMs, s.latencyMs, s.netDelayMs, s.underruns, s.jumps, s.codec,
        )
    }
}
