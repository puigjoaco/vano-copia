package app.vano

import android.content.*
import android.database.MatrixCursor
import android.net.Uri
import android.os.*
import android.os.storage.StorageManager
import android.provider.OpenableColumns
import java.io.FileNotFoundException
import java.util.UUID
import java.util.concurrent.*

// El teléfono necesita foco para consultar el portapapeles. No adelantar
// la selección anterior a la sesión salvo que el usuario pida pegarla.
internal class Clipboard(private val context: Context) : ClipboardManager.OnPrimaryClipChangedListener {
    private val manager = context.getSystemService(ClipboardManager::class.java)
    private val ui = Handler(Looper.getMainLooper())
    private var active = false
    private var stamp: Long? = null
    private var loading: CancellationSignal? = null
    private var image: ByteArray? = null
    private val description get() = runCatching { manager.primaryClipDescription }.getOrNull()
    private val time get() = description?.timestamp ?: 0L

    fun pump() {
        if (!active) {
            active = true
            manager.addPrimaryClipChangedListener(this)
            if (stamp == null) stamp = time
            else if (time != stamp) read(true)
        }
        if (Core.clipboard(this)) read(false)
    }

    fun pause() {
        if (active) manager.removePrimaryClipChangedListener(this)
        active = false
        if (loading != null) stamp = -1
        cancelRead()
    }

    private fun cancelRead() {
        val request = loading ?: return
        loading = null
        ui.removeCallbacksAndMessages(request)
        request.cancel()
    }

    fun close(focused: Boolean) {
        pause()
        image = null
        ClipProvider.retire(focused)
        if (focused) ClipProvider.clearExpired(context)
    }

    override fun onPrimaryClipChanged() {
        if (active && time != stamp) read(true)
    }

    private fun read(changed: Boolean) {
        val revision = Core.revision()
        val desc = description
        val current = desc?.timestamp ?: 0L
        if (current == stamp && loading != null) return
        cancelRead()
        val notify = changed || current != stamp
        val base = if (notify) revision else -1L
        stamp = current
        if (notify || desc == null || desc.secret) image = null
        image?.let { Core.offer(it, true, -1L); return }
        val own = ClipProvider.item
        if (own != null && desc?.owner == own.token && own.timestamp == current) {
            if (!changed) Core.offer(own.bytes, own.png, -1L)
            return
        }
        ClipProvider.retire()
        val clip = manager.publicItem(desc)
        val uri = clip?.uri
        if (uri?.scheme != ContentResolver.SCHEME_CONTENT || desc?.hasMimeType("image/png") != true) {
            Core.offer(clip?.text?.takeIf { it.length <= 262144 }?.toString()?.toByteArray(), false, base)
            return
        }
        val resolver = context.contentResolver
        val request = CancellationSignal()
        loading = request
        fun complete(bytes: ByteArray?) {
            if (!active || loading !== request) return
            cancelRead()
            if (time == current) {
                image = bytes?.takeIf { it.size <= 4 * 1024 * 1024 }
                Core.offer(image, true, base)
            } else read(true)
        }
        // Cancelar tanto la apertura como una tubería que nunca llegue a EOF.
        ui.postDelayed({ complete(null) }, request, 1500)
        images.execute {
            val bytes = runCatching {
                request.throwIfCanceled()
                resolver.openAssetFileDescriptor(uri, "r", request)?.use { file ->
                    file.createInputStream().use { stream ->
                        request.setOnCancelListener { runCatching { stream.close() } }
                        stream.readNBytes(4 * 1024 * 1024 + 1)
                    }
                }
            }.getOrNull()
            ui.post { complete(bytes) }
        }
    }

    // Llamada por JNI desde pump. Comprobar la selección antes y después
    // de la escritura, sin reemplazar la copia de otra aplicación al volver.
    fun set(bytes: ByteArray, png: Boolean): Boolean = runCatching {
        if (!canReplace(active, loading != null, time, stamp)) return false
        val item = ClipProvider.Item(bytes, png)
        val data = if (png) ClipData("Vano", arrayOf(item.type), ClipData.Item(item.uri))
            else ClipData.newPlainText("Vano", bytes.decodeToString())
        data.description.extras = PersistableBundle().apply {
            putString(ORIGIN, item.token)
            putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, true)
        }
        val previous = ClipProvider.item
        ClipProvider.item = item
        val after = runCatching { manager.setPrimaryClip(data); description }.getOrNull()
        if (after?.owner != item.token) {
            ClipProvider.item = previous
            return false
        }
        stamp = after.timestamp
        image = null
        item.timestamp = after.timestamp
        true
    }.getOrDefault(false)

    companion object {
        // Una URI puede pertenecer a un proveedor lento. Nunca leer desde el
        // hilo que despacha los toques ni acumular una cola sin límite.
        private val images = ThreadPoolExecutor(2, 2, 10, TimeUnit.SECONDS,
            ArrayBlockingQueue(1), ThreadPoolExecutor.DiscardOldestPolicy()).apply {
            allowCoreThreadTimeOut(true)
        }
    }
}

internal fun canReplace(active: Boolean, reading: Boolean, time: Long, stamp: Long?) =
    active && !reading && time == stamp

private const val ORIGIN = "app.vano.clip"
private val ClipDescription.owner get() = extras?.getString(ORIGIN)
private val ClipDescription.secret get() = extras?.getBoolean(ClipDescription.EXTRA_IS_SENSITIVE) == true

// No leer contenido sensible. Comprobar de nuevo la marca en la propia
// selección si otra app la cambió entre las dos consultas.
internal fun ClipboardManager.publicItem(desc: ClipDescription?): ClipData.Item? = runCatching {
    if (desc == null || desc.secret) return null
    primaryClip?.takeIf { it.itemCount == 1 && !it.description.secret &&
        it.description.timestamp == desc.timestamp }?.getItemAt(0)
}.getOrNull()

// Un URI nuevo por copia, solo de lectura. No hay archivos ni historial.
// Al terminar en segundo plano Android no deja consultar la selección;
// invalidamos sus bytes de inmediato y retiramos el URI al recuperar foco.
class ClipProvider : ContentProvider() {
    internal class Item(val bytes: ByteArray, val png: Boolean) {
        val type = if (png) "image/png" else "text/plain"
        val token = UUID.randomUUID().toString()
        var timestamp = 0L
        val uri: Uri = Uri.parse("content://$ORIGIN/$token")
    }

    internal companion object {
        @Volatile var item: Item? = null
        private var expired: Pair<String, Long>? = null

        fun retire(focused: Boolean = true) {
            val old = item ?: return
            // En Inicio el texto sigue disponible como una copia normal.
            expired = if (focused || old.png) old.token to old.timestamp else null
            item = null
        }

        fun clearExpired(context: Context) {
            val (token, stamp) = expired ?: return
            val board = context.getSystemService(ClipboardManager::class.java)
            runCatching {
                val current = board.primaryClipDescription
                if (current?.owner == token && current.timestamp == stamp) board.clearPrimaryClip()
                expired = null
            }
        }
    }

    override fun onCreate() = true
    private fun current(uri: Uri) = item?.takeIf { it.png && it.uri == uri } ?: throw FileNotFoundException()
    override fun getType(uri: Uri) = current(uri).type
    override fun getStreamTypes(uri: Uri, filter: String) = current(uri).type
        .takeIf { ClipDescription.compareMimeTypes(it, filter) }?.let { arrayOf(it) }
    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        if (mode != "r") throw FileNotFoundException()
        current(uri)
        return context!!.getSystemService(StorageManager::class.java).openProxyFileDescriptor(
            ParcelFileDescriptor.MODE_READ_ONLY, object : ProxyFileDescriptorCallback() {
                override fun onGetSize() = current(uri).bytes.size.toLong()
                override fun onRead(offset: Long, size: Int, data: ByteArray): Int {
                    val bytes = current(uri).bytes
                    if (offset !in 0L until bytes.size.toLong()) return 0
                    val n = minOf(size, bytes.size - offset.toInt())
                    bytes.copyInto(data, 0, offset.toInt(), offset.toInt() + n)
                    return n
                }
                override fun onRelease() {}
            }, Handler(Looper.getMainLooper()))
    }
    override fun query(uri: Uri, projection: Array<out String>?, s: String?, args: Array<out String>?, order: String?) =
        MatrixCursor(arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE)).apply {
            val value = current(uri)
            addRow(arrayOf<Any>(if (value.png) "Vano.png" else "Vano.txt", value.bytes.size))
        }
    override fun insert(uri: Uri, values: ContentValues?) = null
    override fun delete(uri: Uri, s: String?, args: Array<out String>?) = 0
    override fun update(uri: Uri, values: ContentValues?, s: String?, args: Array<out String>?) = 0
}
