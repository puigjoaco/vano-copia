package app.vano

import android.Manifest.permission.CAMERA
import android.app.Activity
import android.content.pm.PackageManager.PERMISSION_GRANTED
import android.hardware.camera2.*
import android.hardware.camera2.CameraCharacteristics.*
import android.hardware.camera2.params.OutputConfiguration
import android.hardware.camera2.params.SessionConfiguration
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import android.view.Surface
import android.widget.Toast
import java.nio.ByteBuffer

// MediaCodec puede entregar los parámetros en el formato, en uno o más
// búferes de configuración o dentro del propio IDR. Una instancia por captura.
internal class AvcHeaders {
    private var sps: ByteArray? = null
    private var pps: ByteArray? = null

    fun format(csd0: ByteBuffer?, csd1: ByteBuffer?) {
        for (buffer in listOfNotNull(csd0, csd1)) {
            val data = ByteArray(buffer.remaining())
            buffer.duplicate().get(data)
            configuration(data)
        }
    }

    fun configuration(data: ByteArray) {
        // Algunos codificadores entregan cada parámetro sin el prefijo Annex B.
        if (data.isNotEmpty() && data[0].toInt() and 31 in 7..8) {
            read(byteArrayOf(0, 0, 0, 1) + data)
        } else read(data)
    }

    fun keyFrame(data: ByteArray): ByteArray? = read(data)

    private fun read(data: ByteArray): ByteArray? {
        var spsEnd = -1
        var hasPps = false
        var start = data.startCode(0)
        while (start < data.size) {
            val header = start + if (data[start + 2] == 1.toByte()) 3 else 4
            if (header >= data.size) break
            val type = data[header].toInt() and 31
            if (type == 5) {
                val sequence = sps ?: return null
                val picture = pps ?: return null
                return when {
                    spsEnd < 0 -> if (hasPps) sequence + data else sequence + picture + data
                    hasPps -> data
                    else -> data.copyOfRange(0, spsEnd) + picture + data.copyOfRange(spsEnd, data.size)
                }
            }
            val end = data.startCode(header + 1)
            if (end > header + 1) when (type) {
                7 -> { sps = data.copyOfRange(start, end); spsEnd = end }
                8 -> { pps = data.copyOfRange(start, end); hasPps = true }
            }
            start = end
        }
        return null
    }

    private fun ByteArray.startCode(from: Int): Int {
        for (i in from until size - 2) {
            if (this[i] == 0.toByte() && this[i + 1] == 0.toByte() && this[i + 2] == 1.toByte()) {
                return if (i > from && this[i - 1] == 0.toByte()) i - 1 else i
            }
        }
        return size
    }
}

// Solo el hilo de la Activity decide si debe abrir. El sondeo de la demanda
// permite cancelar la espera al perder el foco sin dejar tareas pendientes.
internal class CameraDemand {
    private var requested = 0L
    private var retryAt = Long.MAX_VALUE
    private var delay = 0L

    fun update(token: Long, now: Long): Boolean {
        if (requested != token) {
            requested = token
            delay = 0
        } else if (now < retryAt) return false
        retryAt = Long.MAX_VALUE
        return true
    }

    fun failed(token: Long, now: Long): Boolean {
        if (token == 0L || token != requested) return false
        val warn = delay == 0L
        delay = (delay * 2).coerceIn(1000L, 8000L)
        retryAt = now + delay
        return warn
    }
}

internal class Camera(private val activity: Activity) {
    // Hilo común para Camera2 y MediaCodec. También acepta las notificaciones
    // tardías de dispositivos abiertos después de abandonar la Activity.
    private companion object {
        val worker by lazy { Handler(HandlerThread("VanoCamera").apply { start() }.looper) }
    }

    @Volatile private var display = 0
    private val demand = CameraDemand()
    private var current: Capture? = null

    fun update(token: Long) {
        if (token != 0L) display = activity.display.rotation
        if (!demand.update(token, SystemClock.elapsedRealtime())) return
        worker.post {
            current?.close()
            if (token != 0L && token == Core.cameraRequest()) {
                val capture = Capture(token)
                current = capture
                capture.attempt { open() }
            }
        }
    }

    private inner class Capture(val token: Long) {
        private var device: CameraDevice? = null
        private var session: CameraCaptureSession? = null
        private var codec: MediaCodec? = null
        private var surface: Surface? = null
        private val headers = AvcHeaders()
        private var sensor = 0
        private var awaitingKey = true

        private fun active() = current === this && Core.cameraRequest() == token

        fun close() {
            if (current !== this) return
            current = null
            runCatching { session?.close() }
            runCatching { device?.close() }
            runCatching { codec?.release() }
            surface?.release()
            Core.cameraPacket(token, 0, byteArrayOf())
        }

        private fun fail() {
            if (active()) activity.runOnUiThread {
                if (token == Core.cameraRequest() && demand.failed(token, SystemClock.elapsedRealtime())) {
                    Toast.makeText(activity, R.string.camera_unavailable, Toast.LENGTH_SHORT).show()
                }
            }
            close()
        }

        fun attempt(block: Capture.() -> Unit) {
            if (!active()) return close()
            try { block() } catch (_: Exception) { fail() }
        }

        fun open() {
            val manager = activity.getSystemService(CameraManager::class.java)
            val id = manager.cameraIdList.first { manager.getCameraCharacteristics(it)[LENS_FACING] == LENS_FACING_FRONT }
            sensor = manager.getCameraCharacteristics(id)[SENSOR_ORIENTATION]!! / 90
            if (!active() || activity.checkSelfPermission(CAMERA) != PERMISSION_GRANTED) return fail()
            manager.openCamera(id, object : CameraDevice.StateCallback() {
                override fun onDisconnected(camera: CameraDevice) { camera.close(); fail() }
                override fun onError(camera: CameraDevice, error: Int) { camera.close(); fail() }
                override fun onOpened(camera: CameraDevice) {
                    if (!active()) return camera.close()
                    device = camera
                    attempt { configure(camera) }
                }
            }, worker)
        }

        private fun configure(camera: CameraDevice) {
            val format = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, 640, 480).apply {
                setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
                setInteger(MediaFormat.KEY_FRAME_RATE, 30)
                setInteger(MediaFormat.KEY_BIT_RATE, 1_500_000)
                setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 1)
                setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
                setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED)
            }
            val encoder = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
            codec = encoder
            encoder.setCallback(object : MediaCodec.Callback() {
                override fun onInputBufferAvailable(c: MediaCodec, index: Int) {}
                override fun onOutputFormatChanged(c: MediaCodec, format: MediaFormat) = attempt {
                    headers.format(format.getByteBuffer("csd-0"), format.getByteBuffer("csd-1"))
                }
                override fun onError(c: MediaCodec, error: MediaCodec.CodecException) = fail()
                override fun onOutputBufferAvailable(c: MediaCodec, i: Int, info: MediaCodec.BufferInfo) = attempt {
                    check(info.size in 0..524288)
                    val data = ByteArray(info.size)
                    if (data.isNotEmpty()) c.getOutputBuffer(i)!!.get(data)
                    c.releaseOutputBuffer(i, false)
                    val key = info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME != 0
                    if (!key && info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0) {
                        headers.configuration(data)
                    } else if (data.isNotEmpty()) {
                        if (awaitingKey && !key) return@attempt
                        val rotation = (sensor + display) % 4
                        val packet = if (key) headers.keyFrame(data) else data
                        awaitingKey = packet == null || !Core.cameraPacket(token, rotation, packet)
                        // Tras perder un cuadro por congestión no enviar sus dependientes.
                        // El codificador también genera uno independiente cada segundo.
                        if (awaitingKey && active()) runCatching {
                            c.setParameters(Bundle().apply {
                                putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0)
                            })
                        }
                    }
                }
            }, worker)
            encoder.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
            val target = encoder.createInputSurface()
            surface = target
            encoder.start()
            val callbacks = object : CameraCaptureSession.StateCallback() {
                override fun onConfigureFailed(s: CameraCaptureSession) { s.close(); fail() }
                override fun onConfigured(s: CameraCaptureSession) {
                    if (!active()) return s.close()
                    session = s
                    attempt {
                        val record = camera.createCaptureRequest(CameraDevice.TEMPLATE_RECORD)
                        record.addTarget(target)
                        s.setRepeatingRequest(record.build(), null, worker)
                    }
                }
            }
            camera.createCaptureSession(SessionConfiguration(SessionConfiguration.SESSION_REGULAR,
                listOf(OutputConfiguration(target)), { worker.post(it) }, callbacks))
        }
    }
}
