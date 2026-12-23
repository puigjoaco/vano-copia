package app.vano

import android.app.Activity
import android.util.Size

internal object Core {
    init { System.loadLibrary("vano_android") }

    external fun open(path: String, pending: String, fallback: String, forget: String): String?
    external fun probe(path: String, pin: String, network: Routes): Int
    external fun position(): Long

    lateinit var videoSize: Size
        private set

    fun start(activity: Activity, path: String, target: String, peer: String, position: Long,
              pair: Boolean, resume: Boolean, wake: Boolean, network: Routes, scale: Int): Boolean {
        // La sesión oculta ambas barras. Medir la ventana completa aunque el
        // IME esté abierto. HEVC 4:2:0 requiere dos dimensiones pares.
        val bounds = activity.windowManager.currentWindowMetrics.bounds
        val size = Size(bounds.width() and -2, bounds.height() and -2)
        val dpi = activity.resources.configuration.densityDpi
        if (!begin(path, target, peer, position, pair, resume, wake, network, size.width, size.height, dpi, activity.display.rotation, scale)) return false
        videoSize = size
        return true
    }

    private external fun begin(path: String, target: String, peer: String, position: Long,
        pair: Boolean, resume: Boolean, wake: Boolean, network: Routes,
        width: Int, height: Int, dpi: Int, rotation: Int, scale: Int): Boolean
    external fun networkChanged()
    external fun camera(enabled: Boolean)
    external fun cameraRequest(): Long
    external fun cameraPacket(token: Long, rotation: Int, packet: ByteArray): Boolean
    external fun microphone(enabled: Boolean)
    external fun clipboard(adapter: Clipboard): Boolean
    external fun revision(): Long
    external fun offer(data: ByteArray?, png: Boolean, base: Long)
    external fun status(): String
    external fun approve()
    external fun stop(failed: Boolean = false)
    external fun surface(width: Int, height: Int): Int
    external fun resizing()
    external fun waiting(): Boolean
    external fun frame(id: Int): ByteArray?
    external fun presented(id: Int)
    external fun rtt(): Long
    external fun edit(op: Int, text: String = "", before: Int = 0, after: Int = 0): Boolean
    external fun key(code: Int): Boolean
    external fun hardware(scan: Int, down: Boolean): Boolean
    external fun pressed(code: Int): Boolean
    external fun configure(w: Float, h: Float, slop: Float, doubleSlop: Float, doubleMs: Int)
    external fun touch(action: Int, id: Int, x: Float, y: Float, ms: Long): Int
    fun cancel() { touch(3, 0, 0f, 0f, 0) }
}
