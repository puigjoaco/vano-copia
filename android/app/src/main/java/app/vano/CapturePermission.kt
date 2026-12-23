package app.vano

import android.Manifest.permission.RECORD_AUDIO
import android.app.Activity
import android.content.SharedPreferences
import android.content.pm.PackageManager.PERMISSION_GRANTED

internal class CapturePermission(private val activity: Activity, private val prefs: SharedPreferences,
    private val permission: String = RECORD_AUDIO) {
    companion object {
        const val CONNECT = 2
        const val ENABLE = 3
        const val CAMERA_CONNECT = 4
        const val CAMERA_ENABLE = 5
    }

    private val camera = permission == android.Manifest.permission.CAMERA
    private val denied = if (camera) "cameraDenied" else "micDenied"
    private var muted = false
    private val permitted get() = activity.checkSelfPermission(permission) == PERMISSION_GRANTED
    val explain get() = !permitted && !prefs.getBoolean(denied, false)
    val enabled get() = !muted && permitted

    // Solo el botón Conectar inicia otra sesión. Reintentar y los cambios
    // de ruta mantienen la decisión de cada interruptor.
    fun prepareConnection(): Boolean {
        muted = false
        if (!explain) return true
        activity.requestPermissions(arrayOf(permission), if (camera) CAMERA_CONNECT else CONNECT)
        return false
    }

    // Al caducar «Solo esta vez» se vuelve a ofrecer el permiso.
    fun permissionResult(granted: Boolean) {
        prefs.edit().putBoolean(denied, !granted).apply()
    }

    fun toggle() {
        if (permitted) muted = !muted
        else {
            muted = false
            activity.requestPermissions(arrayOf(permission), if (camera) CAMERA_ENABLE else ENABLE)
        }
    }
}
