package app.syncaudio

import android.Manifest
import android.annotation.SuppressLint
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.ColorStateList
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.PowerManager
import android.provider.Settings
import android.view.View
import android.view.inputmethod.EditorInfo
import android.webkit.WebResourceRequest
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.ArrayAdapter
import android.widget.ListView
import android.widget.TextView
import androidx.activity.OnBackPressedCallback
import androidx.appcompat.app.AppCompatActivity
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import com.google.android.material.bottomnavigation.BottomNavigationView
import com.google.android.material.bottomsheet.BottomSheetDialog
import com.google.android.material.button.MaterialButton
import com.google.android.material.slider.Slider
import com.google.android.material.textfield.TextInputEditText
import java.util.Locale

/**
 * Three tabs: Listen (this phone as a speaker, with the host's player and
 * this phone's volume), Hub (the hub's own dashboard, the same page as on the
 * PC) and Settings.
 */
class MainActivity : AppCompatActivity() {
    private lateinit var tabs: BottomNavigationView
    private lateinit var web: WebView
    private var webLoadedFor: String? = null
    private var dragging = false
    private var showDetails = false
    private var hubSheet: BottomSheetDialog? = null
    private val onStatus: () -> Unit = { show() }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.main)
        tabs = findViewById(R.id.tabs)
        web = findViewById(R.id.web)
        tabs.setOnItemSelectedListener { openTab(it.itemId); true }
        // Tapping Hub again reloads the dashboard.
        tabs.setOnItemReselectedListener { if (it.itemId == R.id.tab_hub) web.reload() }

        setUpListen()
        setUpHub()
        setUpSettings()

        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                when {
                    tabs.selectedItemId == R.id.tab_hub && web.canGoBack() -> web.goBack()
                    tabs.selectedItemId != R.id.tab_listen -> tabs.selectedItemId = R.id.tab_listen
                    else -> { isEnabled = false; onBackPressedDispatcher.onBackPressed() }
                }
            }
        })

        if (Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1)
        }
        WifiRoute.init(this)
        // Saved by an older version without its name: ask the hub once.
        val last = Prefs.lastHub(this)
        if (last != null && Prefs.lastHubName(this) == null) Thread {
            Discovery.probe(last)?.let { h -> runOnUiThread { Prefs.setLastHub(this, h.address, h.name); show() } }
        }.start()
        // First time, or the last hub is gone: help choose one.
        if (Prefs.lastHub(this) == null) web.post { pickHub() }
    }

    override fun onStart() {
        super.onStart()
        Status.listen(onStatus)
    }

    override fun onResume() {
        super.onResume()
        showSettings()
    }

    override fun onStop() {
        Status.unlisten(onStatus)
        super.onStop()
    }

    private fun openTab(id: Int) {
        findViewById<View>(R.id.page_listen).visibility = if (id == R.id.tab_listen) View.VISIBLE else View.GONE
        findViewById<View>(R.id.page_hub).visibility = if (id == R.id.tab_hub) View.VISIBLE else View.GONE
        findViewById<View>(R.id.page_settings).visibility = if (id == R.id.tab_settings) View.VISIBLE else View.GONE
        if (id == R.id.tab_hub) loadDashboard()
        if (id == R.id.tab_settings) showSettings()
        showMini()
    }

    /** Hub and Settings: a strip saying this phone is listening (tap: Listen tab). */
    private fun showMini() {
        val s = Status.current
        val on = s.state != "off" && tabs.selectedItemId != R.id.tab_listen
        val mini = findViewById<View>(R.id.mini)
        mini.visibility = if (on) View.VISIBLE else View.GONE
        if (!on) return
        val synced = s.state == "playing"
        findViewById<View>(R.id.mini_dot).backgroundTintList =
            ColorStateList.valueOf(getColor(if (synced) R.color.ok else R.color.warn))
        val np = Status.media
        findViewById<TextView>(R.id.mini_title).text = "Listening on this phone"
        findViewById<TextView>(R.id.mini_sub).text = listOfNotNull(
            if (synced) String.format(Locale.US, "In sync · %.0f ms", s.rttMs) else s.state.replaceFirstChar { it.uppercase() } + "…",
            np.title.takeIf { it.isNotEmpty() },
        ).joinToString(" · ")
    }

    private fun service(action: String) = Intent(this, PlayerService::class.java).setAction(action)

    // ---------------------------------------------------------------- Listen

    private fun setUpListen() {
        findViewById<View>(R.id.hub_pick).setOnClickListener { pickHub() }
        findViewById<MaterialButton>(R.id.prev).setOnClickListener { media("previous") }
        findViewById<MaterialButton>(R.id.playpause).setOnClickListener { media("play_pause") }
        findViewById<MaterialButton>(R.id.next).setOnClickListener { media("next") }
        // The web page's glow on the main button (coloured shadows need Android 9+).
        findViewById<MaterialButton>(R.id.playpause).apply {
            elevation = 14 * resources.displayMetrics.density
            if (Build.VERSION.SDK_INT >= 28) {
                outlineSpotShadowColor = getColor(R.color.accent)
                outlineAmbientShadowColor = getColor(R.color.accent)
            }
        }
        findViewById<MaterialButton>(R.id.ask).setOnClickListener { startService(service(PlayerService.ACTION_ASK)) }

        val vol = findViewById<Slider>(R.id.volume)
        vol.addOnChangeListener { _, v, fromUser ->
            if (!fromUser) return@addOnChangeListener
            findViewById<TextView>(R.id.vol_label).text = "${v.toInt()}%"
            sendVolume(v / 100f, Status.current.muted)
        }
        vol.addOnSliderTouchListener(object : Slider.OnSliderTouchListener {
            override fun onStartTrackingTouch(s: Slider) { dragging = true }
            override fun onStopTrackingTouch(s: Slider) { dragging = false; sendVolume(s.value / 100f, Status.current.muted) }
        })
        findViewById<MaterialButton>(R.id.mute).setOnClickListener {
            val s = Status.current
            sendVolume(vol.value / 100f, !s.muted)
        }

        findViewById<MaterialButton>(R.id.listen).setOnClickListener {
            if (Status.current.state != "off") startService(service(PlayerService.ACTION_STOP))
            else {
                val a = Prefs.lastHub(this)
                if (a == null) pickHub() else play(Hub(Prefs.lastHubName(this) ?: a, a))
            }
        }
        findViewById<View>(R.id.mini).setOnClickListener { tabs.selectedItemId = R.id.tab_listen }
        findViewById<MaterialButton>(R.id.mini_stop).setOnClickListener { startService(service(PlayerService.ACTION_STOP)) }
        findViewById<View>(R.id.details_toggle).setOnClickListener { showDetails = !showDetails; show() }
    }

    private fun media(cmd: String) = startService(service(PlayerService.ACTION_MEDIA).putExtra(PlayerService.EXTRA_CMD, cmd))

    private fun sendVolume(v: Float, muted: Boolean) = startService(
        service(PlayerService.ACTION_VOLUME).putExtra(PlayerService.EXTRA_VOLUME, v).putExtra(PlayerService.EXTRA_MUTED, muted),
    )

    private fun show() {
        showMini()
        val s = Status.current
        val on = s.state != "off"
        val np = Status.media
        val c = Status.control
        val color = { id: Int -> getColor(id) }

        val last = Prefs.lastHub(this)
        findViewById<TextView>(R.id.hub_name).text = if (last == null) "Choose a hub" else (Prefs.lastHubName(this) ?: last)

        // Connection pill.
        val conn = findViewById<TextView>(R.id.conn)
        val (text, tint) = when {
            !on -> "Not listening" to R.color.muted
            s.state == "connecting" -> "Connecting…" to R.color.warn
            s.state == "syncing" -> "Syncing…" to R.color.warn
            s.underruns > 0 && s.state != "playing" -> "Catching up" to R.color.warn
            else -> String.format(Locale.US, "In sync · %.0f ms", s.rttMs) to R.color.ok
        }
        conn.text = "● $text"
        conn.setTextColor(color(tint))

        // Now playing.
        findViewById<TextView>(R.id.np_title).text = when {
            !on -> "Not listening"
            np.title.isNotEmpty() -> np.title
            np.known -> np.app
            else -> "Nothing playing on the host"
        }
        findViewById<TextView>(R.id.np_artist).text =
            if (!on) "Tap Listen to play the PC's sound on this phone, in sync with its other speakers."
            else listOf(np.artist, np.app).filter { it.isNotEmpty() }.joinToString(" · ")
        findViewById<View>(R.id.np_buttons).visibility = if (on && c.canControl) View.VISIBLE else View.GONE
        findViewById<MaterialButton>(R.id.prev).isEnabled = np.canPrevious
        findViewById<MaterialButton>(R.id.next).isEnabled = np.canNext
        findViewById<MaterialButton>(R.id.playpause).setIconResource(if (np.known && np.playing) R.drawable.ic_pause else R.drawable.ic_play)
        findViewById<View>(R.id.ask).visibility = if (on && c.canAsk) View.VISIBLE else View.GONE
        val hint = when {
            !on || c.canControl -> ""
            c.waiting -> "Asked the host for control: waiting for them to allow it."
            c.mode == "listen_only" -> "The host allows listening only, so play and pause stay on the PC."
            c.canAsk -> "To use play and pause here, ask the host for control."
            else -> ""
        }
        findViewById<TextView>(R.id.ctl_hint).apply { this.text = hint; visibility = if (hint.isEmpty()) View.GONE else View.VISIBLE }

        // Volume on the hub.
        findViewById<View>(R.id.vol_card).visibility = if (on) View.VISIBLE else View.GONE
        if (!dragging) {
            findViewById<Slider>(R.id.volume).value = (s.volume * 100).coerceIn(0f, 100f).toInt().toFloat()
            findViewById<TextView>(R.id.vol_label).text = "${(s.volume * 100).toInt()}%"
        }
        findViewById<MaterialButton>(R.id.mute).setIconResource(if (s.muted) R.drawable.ic_volume_off else R.drawable.ic_volume)
        findViewById<MaterialButton>(R.id.mute).iconTint = ColorStateList.valueOf(color(if (s.muted) R.color.bad else R.color.text))

        // Listen / Stop.
        findViewById<MaterialButton>(R.id.listen).apply {
            this.text = if (on) "Stop listening" else "Listen on this phone"
            setIconResource(if (on) R.drawable.ic_stop else R.drawable.ic_play)
            backgroundTintList = ColorStateList.valueOf(color(if (on) R.color.card else R.color.accent))
            setTextColor(color(if (on) R.color.text else android.R.color.white))
            iconTint = ColorStateList.valueOf(color(if (on) R.color.text else android.R.color.white))
            strokeColor = ColorStateList.valueOf(color(R.color.line))
            strokeWidth = if (on) 2 else 0
        }

        // Details.
        findViewById<View>(R.id.details_toggle).visibility = if (on) View.VISIBLE else View.GONE
        findViewById<TextView>(R.id.details_toggle).text = if (showDetails) "Hide details" else "Details"
        findViewById<TextView>(R.id.details).apply {
            visibility = if (on && showDetails) View.VISIBLE else View.GONE
            this.text = String.format(
                Locale.US,
                "state       %s\nsync error  %.1f ms\nround trip  %.0f ms\nspeaker     %.0f ms latency\nnet delay   %.0f ms\ndropouts    %d\nskips       %d\ncodec       %s",
                s.state, s.errMs, s.rttMs, s.latencyMs, s.netDelayMs, s.underruns, s.jumps, s.codec,
            )
        }
    }

    // ------------------------------------------------------------ Hub picker

    private fun pickHub() {
        hubSheet?.dismiss()
        val sheet = BottomSheetDialog(this)
        val v = layoutInflater.inflate(R.layout.sheet_hubs, null)
        sheet.setContentView(v)
        val hubs = ArrayAdapter<Hub>(this, android.R.layout.simple_list_item_1, ArrayList())
        val list = v.findViewById<ListView>(R.id.hubs)
        list.adapter = hubs
        list.setOnItemClickListener { _, _, i, _ -> sheet.dismiss(); choose(hubs.getItem(i)!!) }
        val status = v.findViewById<TextView>(R.id.scan_status)
        val manual = v.findViewById<TextInputEditText>(R.id.manual)
        Prefs.lastHub(this)?.let { manual.setText(it) }
        fun useManual() {
            val a = Discovery.normalize(manual.text.toString())
            if (a == null) manual.error = "Type the address shown in SyncAudio, e.g. 192.168.1.5"
            else { sheet.dismiss(); choose(Hub(a, a)) }
        }
        v.findViewById<MaterialButton>(R.id.connect).setOnClickListener { useManual() }
        manual.setOnEditorActionListener { _, a, _ -> if (a == EditorInfo.IME_ACTION_DONE || a == EditorInfo.IME_ACTION_GO) useManual(); false }

        var scanning = false
        fun scan() {
            if (scanning) return
            scanning = true
            hubs.clear()
            status.text = "Looking for SyncAudio on your networks…"
            Thread {
                Prefs.lastHub(this)?.let { Discovery.probe(it) }?.let { h -> runOnUiThread { hubs.add(h) } }
                Discovery.scan { h ->
                    runOnUiThread { if ((0 until hubs.count).none { hubs.getItem(it)!!.name == h.name }) hubs.add(h) }
                }
                runOnUiThread {
                    scanning = false
                    status.text = if (hubs.isEmpty) {
                        "No SyncAudio found. The PC must be on the same network (Wi-Fi, hotspot or USB cable) with SyncAudio running. You can also type its address."
                    } else "Tap a hub."
                }
            }.start()
        }
        v.findViewById<MaterialButton>(R.id.rescan).setOnClickListener { scan() }
        sheet.setOnDismissListener { if (hubSheet === sheet) hubSheet = null }
        hubSheet = sheet
        sheet.show()
        scan()
    }

    /** A hub was chosen: remember it and start listening to it. */
    private fun choose(h: Hub) {
        Prefs.setLastHub(this, h.address, h.name)
        webLoadedFor = null
        if (tabs.selectedItemId == R.id.tab_hub) loadDashboard()
        play(h)
    }

    private fun play(h: Hub) {
        startForegroundService(
            service(PlayerService.ACTION_PLAY)
                .putExtra(PlayerService.EXTRA_ADDRESS, h.address)
                .putExtra(PlayerService.EXTRA_HUB, h.name)
                .putExtra(PlayerService.EXTRA_NAME, Prefs.name(this)),
        )
        askBatteryExemption()
        show()
    }

    // ------------------------------------------------------------------- Hub

    /**
     * The hub's dashboard. It gets this app's device key (the page keeps its
     * key in localStorage), so control rights the host gave this phone work
     * here too, and asking for control from either place counts for both.
     */
    @SuppressLint("SetJavaScriptEnabled")
    private fun setUpHub() {
        web.settings.javaScriptEnabled = true
        web.settings.domStorageEnabled = true
        web.settings.mediaPlaybackRequiresUserGesture = true
        // Lets the page know it's inside the app (it hides "Play here": the app plays already).
        web.settings.userAgentString = web.settings.userAgentString + " SyncAudioApp"
        web.setBackgroundColor(getColor(R.color.bg))
        web.webViewClient = object : WebViewClient() {
            // The dashboard stays inside the app; other links open in the browser.
            override fun shouldOverrideUrlLoading(view: WebView, req: WebResourceRequest): Boolean {
                val hub = Prefs.lastHub(this@MainActivity) ?: return false
                if (req.url.authority == hub) return false
                try { startActivity(Intent(Intent.ACTION_VIEW, req.url)) } catch (_: Exception) {}
                return true
            }

            override fun onPageFinished(view: WebView, url: String) {
                // Older WebViews can't inject before the page runs: set the key now and reload once.
                if (!WebViewFeature.isFeatureSupported(WebViewFeature.DOCUMENT_START_SCRIPT)) {
                    view.evaluateJavascript(keyScript()) { r -> if (r == "true") view.reload() }
                }
            }
        }
    }

    private fun keyScript(): String {
        val key = Prefs.deviceKey(this)
        return "(function(){try{if(localStorage.getItem('syncaudio.key')!=='$key'){localStorage.setItem('syncaudio.key','$key');return true}}catch(e){}return false})()"
    }

    private fun loadDashboard() {
        val hub = Prefs.lastHub(this)
        findViewById<View>(R.id.hub_empty).visibility = if (hub == null) View.VISIBLE else View.GONE
        web.visibility = if (hub == null) View.GONE else View.VISIBLE
        if (hub == null || webLoadedFor == hub) return
        if (WebViewFeature.isFeatureSupported(WebViewFeature.DOCUMENT_START_SCRIPT)) {
            WebViewCompat.addDocumentStartJavaScript(web, keyScript() + ";", setOf("http://$hub"))
        }
        webLoadedFor = hub
        web.loadUrl("http://$hub/")
    }

    // -------------------------------------------------------------- Settings

    private fun setUpSettings() {
        val name = findViewById<TextInputEditText>(R.id.name)
        name.setText(Prefs.name(this))
        name.setOnEditorActionListener { _, a, _ -> if (a == EditorInfo.IME_ACTION_DONE) { saveName(); name.clearFocus() }; false }
        name.setOnFocusChangeListener { _, has -> if (!has) saveName() }
        findViewById<MaterialButton>(R.id.change_hub).setOnClickListener { pickHub() }
        findViewById<MaterialButton>(R.id.battery).setOnClickListener { askBatteryExemption(force = true) }
    }

    private fun saveName() {
        val n = findViewById<TextInputEditText>(R.id.name).text.toString().trim().take(60)
        if (n.isEmpty() || n == Prefs.name(this)) return
        Prefs.setName(this, n)
        if (Status.current.state != "off") startService(service(PlayerService.ACTION_RENAME).putExtra(PlayerService.EXTRA_NAME, n))
    }

    private fun showSettings() {
        val hub = Prefs.lastHub(this)
        findViewById<TextView>(R.id.hub_info).text =
            if (hub == null) "No hub chosen yet." else "${Prefs.lastHubName(this) ?: hub}\n$hub"
        val free = getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(packageName)
        findViewById<TextView>(R.id.battery_info).text =
            if (free) "Allowed: SyncAudio keeps playing smoothly with the screen off."
            else "Battery saving may pause Wi-Fi when the screen is off, which makes every speaker wait. Allow SyncAudio to run in the background to avoid that."
        findViewById<View>(R.id.battery).visibility = if (free) View.GONE else View.VISIBLE
        val version = try { packageManager.getPackageInfo(packageName, 0).versionName } catch (_: Exception) { "" }
        findViewById<TextView>(R.id.about).text =
            "SyncAudio $version\nPlays your PC's sound on this phone, in sync with the PC's other speakers.\nDevice ID ${Prefs.deviceId(this)}"
    }

    /**
     * Battery saving (strong on Xiaomi, Samsung, …) stalls Wi-Fi for seconds
     * when the screen is off, which makes the hub raise everyone's delay.
     */
    private fun askBatteryExemption(force: Boolean = false) {
        val pm = getSystemService(PowerManager::class.java)
        if (pm.isIgnoringBatteryOptimizations(packageName)) return
        if (!force && Prefs.askedBattery(this)) return
        Prefs.setAskedBattery(this)
        try {
            startActivity(Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS).setData(Uri.parse("package:$packageName")))
        } catch (_: Exception) {}
    }
}
