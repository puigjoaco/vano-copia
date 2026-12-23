package app.vano

import android.media.MediaCodec
import android.media.MediaCodecInfo.CodecCapabilities
import android.media.MediaCodecList
import android.media.MediaFormat
import android.util.Log
import android.util.Size
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import java.util.concurrent.Executors

// Una sola cola de códec. Al destruir la superficie se descartan sus referencias
// y la siguiente pide un IDR de una generación distinta en el mismo enlace.
internal class Video(private val view: SurfaceView, private val initial: Size,
                     private val presented: () -> Unit) : SurfaceHolder.Callback {
    @Volatile private var generation = 0
    private var request = 0
    private var size: Size? = null
    private val start = Runnable { update() }
    private var resumed = false
    private var stalled = false
    @Volatile private var lastFrame = 0L
    private var frozenAt = 0L
    private val executor = Executors.newSingleThreadExecutor()

    init {
        view.holder.addCallback(this)
    }

    fun waiting(lost: Boolean) {
        if (lost == stalled) return
        stalled = lost
        if (lost) {
            frozenAt = lastFrame
            invalidateVideo()
        } else if (view.handler?.hasCallbacks(start) != true) update()
    }

    fun resume(active: Boolean) {
        resumed = active
        if (!active) {
            invalidateVideo()
            Core.surface(0, 0)
        } else if (view.handler?.hasCallbacks(start) != true) update()
    }

    @Synchronized private fun invalidateVideo() {
        view.removeCallbacks(start)
        generation = 0
        Core.resizing()
    }

    @Synchronized private fun update() {
        val size = size ?: return
        val target = view.holder.surface
        if (stalled || !resumed || !target.isValid || executor.isShutdown || generation != 0) return
        if (size != initial && size != Size(initial.height, initial.width)) {
            Core.stop(true)
            return
        }
        target.setFrameRate(60f, Surface.FRAME_RATE_COMPATIBILITY_DEFAULT)
        val ticket = ++request
        generation = ticket
        executor.execute { decode(target, ticket, size) }
    }

    fun close() {
        resume(false)
        executor.shutdown()
    }

    override fun surfaceCreated(holder: SurfaceHolder) {}
    override fun surfaceDestroyed(holder: SurfaceHolder) {
        size = null
        invalidateVideo()
    }
    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        val next = Size(width, height)
        if (size == next) return
        invalidateVideo()
        size = next
        // Android puede entregar tamaños transitorios durante la animación.
        view.postDelayed(start, 120)
    }

    private fun decoder(surface: Surface, size: Size): MediaCodec {
        val mime = MediaFormat.MIMETYPE_VIDEO_HEVC
        val codecs = MediaCodecList(MediaCodecList.ALL_CODECS).codecInfos
            .filter { !it.isEncoder && !it.isAlias && mime in it.supportedTypes }
            .filter { !it.getCapabilitiesForType(mime).isFeatureRequired(CodecCapabilities.FEATURE_SecurePlayback) }
            .sortedByDescending { info ->
                val low = info.getCapabilitiesForType(mime).isFeatureSupported(CodecCapabilities.FEATURE_LowLatency)
                (if (info.isHardwareAccelerated && !info.name.startsWith("c2.goldfish.")) 4 else if (info.isSoftwareOnly) 1 else 0) +
                    (if (low) 2 else 0) + (if ("low_latency" in info.name) 1 else 0)
            }
        Log.i("Vano", "HEVC candidates=" + codecs.map { it.name })
        for (info in codecs) {
            val caps = info.getCapabilitiesForType(mime)
            val low = caps.isFeatureSupported(CodecCapabilities.FEATURE_LowLatency)
            val supported = caps.videoCapabilities?.areSizeAndRateSupported(size.width, size.height, 60.0)
            Log.i("Vano", "HEVC ${info.name} low=$low ${size}p60=$supported")
            val codec = runCatching { MediaCodec.createByCodecName(info.name) }.getOrNull() ?: continue
            try {
                val format = MediaFormat.createVideoFormat(mime, size.width, size.height).apply {
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 4 * 1024 * 1024)
                    setInteger(MediaFormat.KEY_FRAME_RATE, 60)
                    setInteger(MediaFormat.KEY_PRIORITY, 0)
                    if (low) setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                }
                codec.configure(format, surface, null, 0)
                codec.start()
                return codec
            } catch (e: Exception) {
                codec.release()
                Log.w("Vano", "HEVC ${info.name} ${e.javaClass.simpleName}")
            }
        }
        error("HEVC")
    }

    private fun decode(target: Surface, ticket: Int, size: Size) {
        var codec: MediaCodec? = null
        try {
            val c = decoder(target, size)
            codec = c
            // El primer IDR llega cuando el códec ya puede recibirlo.
            val id = synchronized(this) {
                if (ticket != generation) return
                Core.surface(size.width, size.height)
            }
            if (id == 0) return
            c.setOnFrameRenderedListener({ source, _, _ ->
                if (ticket == generation) {
                    Core.presented(id)
                    presented()
                    if (view.context.applicationInfo.flags and android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE != 0) {
                        val gap = if (frozenAt == 0L) 0 else (System.nanoTime() - frozenAt) / 1_000_000
                        Log.i("Vano", "presented=$id size=$size freeze_ms=$gap")
                    }
                    frozenAt = 0L
                    runCatching { source.setOnFrameRenderedListener(null, null) }
                }
            }, android.os.Handler(android.os.Looper.getMainLooper()))
            val info = MediaCodec.BufferInfo()
            var index = -1
            var since = System.nanoTime()
            var frames = 0
            var elapsed = 0L
            while (ticket == generation) {
                // Rust comprueba la vigencia cuando el códec ya tiene espacio.
                if (index < 0) index = c.dequeueInputBuffer(0)
                if (index >= 0) Core.frame(id)?.let { frame ->
                    c.getInputBuffer(index)!!.apply { clear(); put(frame) }
                    c.queueInputBuffer(index, 0, frame.size, System.nanoTime() / 1000, 0)
                    index = -1
                }
                val out = c.dequeueOutputBuffer(info, 1500)
                if (out >= 0) {
                    val now = System.nanoTime()
                    c.releaseOutputBuffer(out, ticket == generation)
                    if (ticket == generation) lastFrame = now
                    elapsed += now / 1000 - info.presentationTimeUs
                    frames++
                    if (now - since >= 5_000_000_000L) {
                        Log.i("Vano", "surface=$id frames=$frames fps=${frames * 1e9 / (now - since)} decode_us=${elapsed/frames} rtt_us=${Core.rtt()}")
                        since = now
                        frames = 0
                        elapsed = 0
                    }
                }
            }
        } catch (e: Exception) {
            if (ticket == generation) {
                Log.e("Vano", "MediaCodec ${e.javaClass.simpleName}")
                Core.stop(true)
            }
        } finally {
            codec?.release()
        }
    }
}
