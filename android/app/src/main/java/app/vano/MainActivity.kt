package app.vano

import android.Manifest
import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.InsetDrawable
import android.net.ConnectivityManager
import android.net.InetAddresses
import android.net.NetworkCapabilities
import android.net.Network
import android.net.NetworkRequest
import android.net.LinkProperties
import android.net.RouteInfo
import android.os.*
import android.text.InputType
import android.view.*
import android.view.ViewGroup.LayoutParams.*
import android.widget.*
import android.window.OnBackInvokedDispatcher
import java.net.InetAddress

// JNI consulta cada destino desde el hilo de conexión. Solo conserva este
// adaptador de aplicación y vincula el socket a la red predeterminada.
internal class Routes(private val cm: ConnectivityManager) {
    data class Path(val network: Network, val physical: Network, val ip: InetAddress,
                    val route: RouteInfo, val addresses: Set<Pair<InetAddress, Int>>)

    @Volatile var physical: Network? = null
    @get:Synchronized @set:Synchronized var selected: Path? = null

    private fun ipv4(props: LinkProperties) = props.linkAddresses
        .filter { it.address is java.net.Inet4Address }.map { it.address to it.prefixLength }.toSet()

    private fun route(props: LinkProperties, ip: InetAddress) =
        props.routes.filter { it.matches(ip) }.maxByOrNull { it.destination.prefixLength }

    // En 464XLAT la ruta IPv4 sin pasarela puede estar en el enlace
    // apilado, invisible para getRoutes(). Android elige esa salida si la
    // red física solo publica ::/0. La LAN siempre necesita una ruta exacta.
    private fun desktop(props: LinkProperties, ip: InetAddress): RouteInfo? {
        val match = route(props, ip)
        if (match != null && match.type != RouteInfo.RTN_UNICAST) return null
        if (ip.isSiteLocalAddress) {
            return match?.takeIf { !it.hasGateway() && it.destination.prefixLength > 0 }
        }
        val default = props.routes.firstOrNull { it.isDefaultRoute && it.type == RouteInfo.RTN_UNICAST }
            ?: return null
        return match ?: default
    }

    fun changed(net: Network, props: LinkProperties): Boolean {
        val path = selected ?: return false
        val route = route(props, path.ip)
        return when (net) {
            path.physical -> path.addresses != ipv4(props) || path.route != desktop(props, path.ip)
            path.network -> route != null && route.type != RouteInfo.RTN_THROW
            else -> false
        }
    }

    // 0 = LAN, 1 = pública, 2 = consulta. Rust ya validó la clase de IPv4.
    fun network(address: String, kind: Int): Long =
        network(InetAddresses.parseNumericAddress(address), kind)

    @Synchronized fun network(ip: InetAddress, kind: Int): Long {
        val net = cm.activeNetwork ?: return 0
        val caps = cm.getNetworkCapabilities(net) ?: return 0
        val props = cm.getLinkProperties(net) ?: return 0
        val vpn = !caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
        val claimed = route(props, ip)
        if (kind == 2) {
            // Una VPN predeterminada por sí sola no identifica la red de
            // descubrimiento. Exigir IP propia y ruta de la malla 100.64/10.
            val mesh = props.linkAddresses.any {
                val bytes = it.address.address
                bytes.size == 4 && bytes[0].toInt() == 100 && (bytes[1].toInt() and 192) == 64
            }
            return if (vpn && mesh && claimed?.type == RouteInfo.RTN_UNICAST &&
                claimed.destination.prefixLength >= 10) net.networkHandle else 0
        }
        if (vpn && claimed != null && claimed.type != RouteInfo.RTN_THROW) return -1
        val base = if (vpn) physical ?: return 0 else net
        if (vpn && cm.getNetworkCapabilities(base)
                ?.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN) != true) return 0
        val direct = if (vpn) cm.getLinkProperties(base) ?: return 0 else props
        val route = desktop(direct, ip) ?: return 0
        selected = Path(net, base, ip, route, ipv4(direct))
        return net.networkHandle
    }
}

class MainActivity : Activity() {
    private val handler = Handler(Looper.getMainLooper())
    private val path get() = noBackupFilesDir.resolve("vano").path
    private val prefs by lazy { getSharedPreferences("vano", MODE_PRIVATE) }
    private val microphone by lazy { CapturePermission(this, prefs) }
    private val camera by lazy { CapturePermission(this, prefs, Manifest.permission.CAMERA) }
    private val capture by lazy { Camera(this) }
    private val scales = listOf(200, 250, 275)
    private var computer: Computer? = null
    private var computers = emptyList<Computer>()
    private val scaleKey get() = computer?.scaleKey.orEmpty()
    private val scale get() = prefs.getInt(scaleKey, 250).takeIf { it in scales } ?: 250
    private var scaleDialog: AlertDialog? = null
    private var target = ""
    private var name = ""
    private var nameField: EditText? = null
    private val probes = java.util.concurrent.Executors.newFixedThreadPool(3)
    private val labels = mutableMapOf<Computer, TextView>()
    private var probeRound = 0
    private var pairing = false
    private var waking = false
    private var retry = false
    private var showingError = false
    private var reconnecting = false
    private var openingDesktop = false
    private var privacyShown = false
    private var resumed = false
    private var previous = ""
    private val cm by lazy { getSystemService(ConnectivityManager::class.java) }
    private val routes by lazy { Routes(applicationContext.getSystemService(ConnectivityManager::class.java)) }
    private var retryUntil = 0L
    private val tryAgain = Runnable {
        if (SystemClock.elapsedRealtime() < retryUntil) connect() else show("offline")
    }
    private val failures = setOf("error", "offline", "busy", "vpn", "reconnect", "handoff")

    private fun changed() {
        if (pairing) Core.stop(true) else Core.networkChanged()
    }

    private val networkChanges = object : ConnectivityManager.NetworkCallback() {
        override fun onLost(network: Network) {
            refreshSoon()
            if (network == routes.selected?.network) changed()
        }
        override fun onAvailable(network: Network) {
            refreshSoon()
            if (routes.selected?.let { it.network != network } == true) changed()
        }
        override fun onLinkPropertiesChanged(network: Network, props: LinkProperties) {
            refreshSoon()
            if (routes.changed(network, props)) changed()
        }
    }
    // Una VPN dividida puede conservar su identificador incluso al perder Wi-Fi.
    private val physicalChanges = object : ConnectivityManager.NetworkCallback() {
        override fun onLinkPropertiesChanged(network: Network, props: LinkProperties) {
            routes.physical = network
            refreshSoon()
            val path = routes.selected ?: return
            if (path.network != path.physical &&
                (path.physical != network || routes.changed(network, props))) changed()
        }
        override fun onLost(network: Network) {
            if (network != routes.physical) return
            routes.physical = null
            refreshSoon()
            if (routes.selected?.physical == network) changed()
        }
    }
    private var session: Desktop? = null
    private var disconnectUntil = 0L
    private var disconnectNotice: Toast? = null
    private var field: EditText? = null

    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        cm.registerDefaultNetworkCallback(networkChanges, handler)
        cm.registerBestMatchingNetworkCallback(
            NetworkRequest.Builder().addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET).build(),
            physicalChanges, handler)
        onBackInvokedDispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT) {
            when {
                previous == "waiting" -> Unit
                session != null -> confirmDisconnect()
                field != null && computers.isNotEmpty() -> home()
                showingError || handler.hasCallbacks(tryAgain) -> home()
                previous in listOf("", "idle", "paired") || previous in failures -> finish()
                else -> Core.stop()
            }
        }
        previous = Core.status()
        if (previous in listOf("", "idle", "paired") || previous in failures) home()
        else if (previous == "playing") previous = ""
        else show(previous)
        handler.post(check)
    }

    private fun confirmDisconnect() {
        val now = SystemClock.elapsedRealtime()
        if (now < disconnectUntil) {
            resetDisconnect()
            Core.stop()
        } else {
            disconnectUntil = now + 2000
            disconnectNotice = Toast.makeText(this, R.string.confirm_disconnect, Toast.LENGTH_SHORT)
            disconnectNotice?.show()
        }
    }

    private fun resetDisconnect() {
        disconnectUntil = 0L
        disconnectNotice?.cancel()
        disconnectNotice = null
    }

    override fun onResume() {
        super.onResume()
        resumed = true
        refresh.run()
        updateDevices()
        session?.resume(true)
    }

    override fun onPause() {
        handler.removeCallbacks(refresh)
        savePosition()
        updateDevices(false)
        resetDisconnect()
        session?.resume(false)
        resumed = false
        super.onPause()
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (session?.forward(event) == true) return true
        return super.dispatchKeyEvent(event)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) ClipProvider.clearExpired(this)
        updateDevices(hasFocus)
        if (!hasFocus) session?.cancel()
    }

    private fun updateDevices(focused: Boolean = hasWindowFocus()) {
        val visible = session != null && resumed && focused
        val mic = visible && microphone.enabled
        val video = visible && camera.enabled
        Core.microphone(mic)
        Core.camera(video)
        capture.update(Core.cameraRequest())
        session?.devices(mic, video)
    }

    override fun onConfigurationChanged(config: Configuration) {
        super.onConfigurationChanged(config)
        session?.cancel()
        if (session == null) {
            val choosing = scaleDialog?.isShowing == true
            scaleDialog?.dismiss()
            target = field?.text?.toString() ?: target
            val selected = computer
            name = nameField?.text?.toString() ?: name
            if (field != null) addComputer()
            else if (previous in failures && !showingError && !handler.hasCallbacks(tryAgain)) home() else show(previous)
            if (choosing && selected != null) chooseScale(selected)
        }
    }

    override fun onDestroy() {
        scaleDialog?.dismiss()
        handler.removeCallbacks(check)
        handler.removeCallbacks(refresh)
        probes.shutdownNow()
        handler.removeCallbacks(tryAgain)
        cm.unregisterNetworkCallback(networkChanges)
        cm.unregisterNetworkCallback(physicalChanges)
        leave()
        Core.stop()
        super.onDestroy()
    }

    private fun savePosition() {
        if (session != null) computer?.let {
            prefs.edit().putLong(it.positionKey, Core.position()).apply()
        }
    }

    private fun leave() {
        savePosition()
        Core.microphone(false)
        Core.camera(false)
        capture.update(0)
        resetDisconnect()
        session?.close()
        session = null
        stopService(Intent(this, Playback::class.java))
        window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        window.insetsController?.show(WindowInsets.Type.systemBars())
    }

    private val check = object : Runnable {
        override fun run() {
            val status = Core.status()
            if (previous != status) {
                if (status != "playing" || resumed) {
                    previous = status
                    show(status)
                }
            }
            session?.connection(Core.waiting())
            if (session != null) capture.update(Core.cameraRequest())
            handler.postDelayed(this, 75)
        }
    }

    private fun show(status: String) {
        handler.removeCallbacks(tryAgain)
        val now = SystemClock.elapsedRealtime()
        val disconnected = status == "reconnect" || status == "handoff"
        if (disconnected && retryUntil == 0L && !showingError) retryUntil = now + 18_000
        val resume = (disconnected || status == "offline") && now < retryUntil
        showingError = status in failures && !resume
        // Los intentos intermedios pasan por connecting y offline hasta que arranca Plasma.
        if (status == "handoff") openingDesktop = true
        if (showingError || status == "playing") openingDesktop = false
        if (status == "playing") {
            retryUntil = 0L
            if (session != null) return
            if (!privacyShown) {
                Toast.makeText(this, R.string.visible, Toast.LENGTH_SHORT).show()
                privacyShown = true
            }
            startForegroundService(Intent(this, Playback::class.java))
            window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            field = null
            session = Desktop(this, Core.videoSize,
                { microphone.toggle(); updateDevices() },
                { camera.toggle(); updateDevices() }).also {
                setContentView(it)
                it.resume(resumed)
            }
            updateDevices()
            return
        }
        if (session != null) {
            reconnecting = true
            leave()
        }
        if (resume) {
            reconnecting = true
            retry = true
            handler.postDelayed(tryAgain, if (disconnected) 300L else 900L)
        }
        when {
            status in listOf("idle", "", "paired") -> home()
            showingError -> page {
                routes.selected = null
                retryUntil = 0L
                desktop(R.drawable.unavailable)
                title(when (status) {
                    "busy" -> R.string.busy
                    "vpn" -> R.string.vpn
                    else -> R.string.error
                })
                if (status != "busy" && status != "vpn") hint(R.string.detail)
                action(R.string.retry) { privacyShown = false; retry = true; connect() }
                if (status == "offline" && !pairing && computer?.canWake == true) {
                    action(R.string.wake, false) { privacyShown = false; retry = true; connect(wake = true) }
                }
                action(R.string.back, false) { home() }
            }
            resume || status in listOf("connecting", "waking", "closing", "failing", "switching", "waiting") -> page {
                addView(ProgressBar(context), dp(48), dp(48))
                title(when {
                    status == "waiting" -> R.string.waiting
                    status == "waking" -> R.string.waking
                    openingDesktop -> R.string.handoff
                    retry && reconnecting -> R.string.retrying
                    else -> R.string.connecting
                })
                if (status != "waiting") action(R.string.cancel, false) {
                    if (resume) home() else Core.stop()
                }
            }
            else -> page {
                title(R.string.compare)
                hint(R.string.verify)
                addView(label(status, 36).apply {
                    gravity = Gravity.CENTER
                    typeface = Typeface.MONOSPACE
                    setTextColor(getColor(R.color.accent))
                    setPadding(0, dp(28), 0, dp(12))
                })
                action(R.string.match) {
                    if (prefs.edit().putString("pendingName", name).putString("address", target).commit()) {
                        Core.approve()
                        previous = "waiting"
                        show(previous)
                    } else notice(R.string.storage)
                }
                action(R.string.cancel, false) { Core.stop() }
            }
        }
    }

    private fun home(forget: Computer? = null) {
        handler.removeCallbacks(tryAgain)
        retryUntil = 0L
        routes.selected = null
        previous = Core.status()
        showingError = false
        retry = false
        reconnecting = false
        openingDesktop = false
        privacyShown = false
        pairing = false
        computer = null
        name = ""
        target = ""
        val pending = prefs.getString("pendingName", "").orEmpty()
        val rows = Core.open(path, pending,
            prefs.getString("address", "").orEmpty(), forget?.pin.orEmpty())
        if (rows == null) {
            page { hint(R.string.storage) }
            return
        }
        forget?.forget(prefs)
        val last = prefs.getString("last", null)
        computers = Computer.list(rows, last)
        if (computers.none { it.address.isEmpty() && it.name == pending.ifEmpty { "Torre" } }) {
            prefs.edit().remove("address").remove("pendingName").apply()
        }
        if (computers.isEmpty()) return addComputer()
        page {
            title(R.string.machines)
            for (pc in computers) {
                val chosen = pc.pin == last
                val card = LinearLayout(context).apply {
                    gravity = Gravity.CENTER_VERTICAL
                    background = rounded(if (chosen) R.color.tint else R.color.panel, true)
                    setPadding(dp(16), dp(14), dp(4), dp(14))
                    setOnClickListener { select(pc, false) }
                    addView(ImageView(context).apply { setImageResource(R.drawable.desktop) }, dp(42), dp(42))
                    addView(column().apply {
                        gravity = Gravity.START
                        setPadding(dp(14), 0, 0, 0)
                        addView(label(pc.name, 20).apply { setTypeface(null, Typeface.BOLD) })
                        val status = label(getString(R.string.checking), 15)
                        status.setTextColor(getColor(R.color.muted))
                        labels[pc] = status
                        addView(status)
                    }, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
                    addView(label("⋮", 24).apply {
                        contentDescription = getString(R.string.options, pc.name)
                        gravity = Gravity.CENTER
                        setOnClickListener { options(pc) }
                    }, dp(48), dp(48))
                }
                addView(card, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = dp(14) })
            }
            action(R.string.pair) { addComputer() }
            if (microphone.explain) hint(R.string.microphone_reason)
            if (camera.explain) hint(R.string.camera_reason)
        }
        refresh.run()
    }

    private fun refreshSoon() {
        if (resumed && labels.isNotEmpty()) {
            handler.removeCallbacks(refresh)
            handler.postDelayed(refresh, 400)
        }
    }

    private val refresh = object : Runnable {
        override fun run() {
            handler.removeCallbacks(this)
            if (!resumed || labels.isEmpty()) return
            val round = ++probeRound
            for ((pc, label) in labels) {
                val adapter = Routes(cm).apply { physical = routes.physical }
                probes.execute {
                    val result = Core.probe(path, pc.pin, adapter)
                    handler.post {
                        if (round == probeRound && labels[pc] === label) {
                            val state = pc.status(result, adapter.selected != null)
                            label.text = if (pc.tower || state == R.string.home_only) getString(state)
                                else getString(R.string.local_state, getString(state))
                        }
                    }
                }
            }
            handler.postDelayed(this, 15_000)
        }
    }

    private fun select(pc: Computer, wake: Boolean) {
        pairing = false
        computer = pc
        target = pc.address
        name = pc.name
        prefs.edit().putString("last", pc.pin).apply()
        waking = wake
        if (microphone.prepareConnection() && camera.prepareConnection()) connect(wake)
    }

    private fun options(pc: Computer) {
        val actions = mutableListOf(R.string.scale, R.string.unlink)
        if (pc.canWake) actions.add(0, R.string.wake)
        val items = actions.map {
            if (it == R.string.scale) getString(R.string.current_scale, prefs.getInt(pc.scaleKey, 250))
            else getString(it)
        }
        AlertDialog.Builder(this).setTitle(pc.name)
            .setItems(items.toTypedArray()) { _, which ->
                when (actions[which]) {
                    R.string.scale -> chooseScale(pc)
                    R.string.wake -> select(pc, true)
                    R.string.unlink -> AlertDialog.Builder(this).setMessage(getString(R.string.forget, pc.name))
                        .setNegativeButton(R.string.cancel, null)
                        .setPositiveButton(R.string.unlink) { _, _ -> home(pc) }.show()
                }
            }.show()
    }

    private fun addComputer() = page {
        desktop()
        title(R.string.pair)
        val needsTower = computers.none { it.tower }
        hint(if (needsTower) R.string.tower_prompt else R.string.prompt)
        fun input(caption: Int, example: String, value: String): EditText {
            addView(label(getString(caption), 15).apply {
                setPadding(0, dp(14), 0, dp(6))
            }, MATCH_PARENT, WRAP_CONTENT)
            val edit = EditText(context).apply {
                isSingleLine = true
                hint = example
                setHintTextColor(getColor(R.color.muted))
                setText(value)
                setTextColor(getColor(R.color.ink))
                background = rounded(R.color.panel, true)
                setPadding(dp(14), dp(12), dp(14), dp(12))
            }
            addView(edit, MATCH_PARENT, WRAP_CONTENT)
            return edit
        }
        nameField = input(R.string.name, if (needsTower) "Torre" else "Galaxy Book", name)
        field = input(R.string.address, "192.168.1.24", target).apply {
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
            setOnEditorActionListener { _, _, event -> if (event == null || event.action == KeyEvent.ACTION_DOWN) pair(); true }
        }
        action(R.string.next) { pair() }
        if (computers.isNotEmpty()) action(R.string.cancel, false) { home() }
    }

    private fun chooseScale(pc: Computer) {
        computer = pc
        val labels = scales.map { getString(R.string.percent, it) }.toTypedArray()
        scaleDialog = AlertDialog.Builder(this, R.style.ScaleDialog)
            .setCustomTitle(label(getString(R.string.scale), 20).apply {
                gravity = Gravity.CENTER
                setTypeface(null, Typeface.BOLD)
                setPadding(dp(20), dp(28), dp(20), dp(16))
            })
            .setSingleChoiceItems(labels, scales.indexOf(scale)) { dialog, index ->
                val old = scale
                if (!prefs.edit().putInt(scaleKey, scales[index]).commit()) {
                    prefs.edit().putInt(scaleKey, old).apply()
                    notice(R.string.save_failed)
                }
                dialog.dismiss()
                home()
            }
            .setNegativeButton(R.string.cancel, null)
            .show().apply {
                window?.setBackgroundDrawable(InsetDrawable(rounded(R.color.panel), dp(12)))
                getButton(AlertDialog.BUTTON_NEGATIVE).isAllCaps = false
            }
    }

    private fun pair() {
        target = field?.text.toString().trim()
        name = nameField?.text.toString().trim().let { if (it.equals("Torre", true)) "Torre" else it }
        if (!Computer.valid(name, target, computers)) return notice(R.string.invalid_name)
        pairing = true
        connect()
    }

    private fun connect(wake: Boolean = false) {
        if (Build.VERSION.SDK_INT >= 37 && checkSelfPermission(Manifest.permission.ACCESS_LOCAL_NETWORK) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(arrayOf(Manifest.permission.ACCESS_LOCAL_NETWORK), if (wake) 6 else 1)
            return
        }
        val addr = runCatching { InetAddresses.parseNumericAddress(target.substringBefore(':')) }.getOrNull()
        if (addr == null || !addr.isSiteLocalAddress ||
            target.substringAfter(':', "48372").toIntOrNull() !in 1..65535) {
            notice(R.string.invalid)
            return
        }
        window.insetsController?.hide(WindowInsets.Type.ime())
        routes.selected = null
        val peer = if (pairing) name else computer?.pin ?: return home()
        val position = computer?.let { prefs.getLong(it.positionKey, -1L) } ?: -1L
        if (!Core.start(this, path, target, peer, position, pairing, retryUntil != 0L, wake, routes, scale)) {
            home()
            return notice(R.string.display_error)
        }
        previous = if (wake) "waking" else "connecting"
        show(previous)
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        val granted = grantResults.firstOrNull() == PackageManager.PERMISSION_GRANTED
        when (requestCode) {
            1, 6 -> if (granted) connect(wake = requestCode == 6) else notice(R.string.permission)
            CapturePermission.CONNECT, CapturePermission.ENABLE -> {
                if (grantResults.isNotEmpty()) microphone.permissionResult(granted)
                if (requestCode == CapturePermission.CONNECT) {
                    if (camera.prepareConnection()) connect(waking)
                } else {
                    updateDevices()
                    if (!granted) notice(R.string.microphone_permission)
                }
            }
            CapturePermission.CAMERA_CONNECT, CapturePermission.CAMERA_ENABLE -> {
                if (grantResults.isNotEmpty()) camera.permissionResult(granted)
                if (requestCode == CapturePermission.CAMERA_CONNECT) connect(waking)
                else {
                    updateDevices()
                    if (!granted) notice(R.string.camera_permission)
                }
            }
        }
    }

    private fun notice(message: Int) = Toast.makeText(this, message, Toast.LENGTH_LONG).show()
    private fun dp(n: Int) = (resources.displayMetrics.density * n).toInt()
    private fun rounded(color: Int, border: Boolean = false) = GradientDrawable().apply {
        cornerRadius = dp(14).toFloat()
        setColor(getColor(color))
        if (border) setStroke(dp(1), getColor(R.color.line))
    }
    private fun column() = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        gravity = Gravity.CENTER_HORIZONTAL
    }
    private fun label(value: String, size: Int) = TextView(this).apply {
        text = value
        textSize = size.toFloat()
        setTextColor(getColor(R.color.ink))
    }
    private fun LinearLayout.desktop(icon: Int = R.drawable.desktop) = addView(ImageView(context).apply {
        setImageResource(icon)
    })
    private fun LinearLayout.title(id: Int) = addView(label(getString(id, name), 26).apply {
        gravity = Gravity.CENTER
        setTypeface(null, Typeface.BOLD)
        setPadding(0, dp(20), 0, 0)
    })
    private fun LinearLayout.hint(id: Int) = addView(label(getString(id), 16).apply {
        gravity = Gravity.CENTER
        setTextColor(getColor(R.color.muted))
        setPadding(0, dp(10), 0, dp(12))
    })
    private fun LinearLayout.action(id: Int, primary: Boolean = true, click: () -> Unit): Button {
        val button = Button(context).apply {
            setText(id)
            isAllCaps = false
            textSize = 17f
            setTextColor(getColor(if (primary) R.color.onAccent else R.color.accent))
            background = if (primary) rounded(R.color.accent) else null
            minHeight = dp(54)
            setOnClickListener { click() }
        }
        addView(button, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = dp(if (primary) 22 else 4) })
        return button
    }

    private fun page(body: LinearLayout.() -> Unit) {
        handler.removeCallbacks(refresh)
        labels.clear()
        nameField = null
        field = null
        val lightBars = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or
            WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS
        window.decorView.windowInsetsController?.setSystemBarsAppearance(
            if (resources.configuration.isNightModeActive) 0 else lightBars, lightBars)
        val content = column().apply {
            setPadding(dp(24), dp(24), dp(24), dp(24))
            addView(label(" Vano", 24).apply {
                setCompoundDrawablesWithIntrinsicBounds(R.drawable.mark, 0, 0, 0)
                setTypeface(null, Typeface.BOLD)
            }, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { gravity = Gravity.START })
            addView(column().apply { gravity = Gravity.CENTER; body() },
                LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT, 1f))
        }
        setContentView(ScrollView(this).apply {
            setBackgroundColor(getColor(R.color.bg))
            isFillViewport = true
            addView(content)
            setOnApplyWindowInsetsListener { v, insets ->
                val safe = insets.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.ime() or WindowInsets.Type.displayCutout())
                val margin = maxOf(safe.left, safe.right, (v.width - dp(520)) / 2)
                v.setPadding(margin, safe.top, margin, safe.bottom)
                insets
            }
        })
    }
}
