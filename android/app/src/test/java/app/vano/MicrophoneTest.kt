package app.vano

import android.Manifest.permission.RECORD_AUDIO
import android.app.Activity
import android.content.SharedPreferences
import android.content.pm.PackageManager.*
import org.junit.Assert.*
import org.junit.Test
import org.mockito.Mockito.*

class MicrophoneTest {
    private val activity = mock(Activity::class.java)
    private val prefs = mock(SharedPreferences::class.java)
    private val mic = CapturePermission(activity, prefs)

    @Test fun denialOnlyPromptsAgainAfterAnExplicitTap() {
        val editor = mock(SharedPreferences.Editor::class.java)
        `when`(prefs.edit()).thenReturn(editor)
        `when`(editor.putBoolean("micDenied", true)).thenReturn(editor)
        `when`(activity.checkSelfPermission(RECORD_AUDIO)).thenReturn(PERMISSION_DENIED)
        assertTrue(mic.explain)
        assertFalse(mic.prepareConnection())
        verify(activity).requestPermissions(arrayOf(RECORD_AUDIO), CapturePermission.CONNECT)
        verify(prefs, never()).edit()
        mic.permissionResult(false)
        verify(editor).apply()
        `when`(prefs.getBoolean("micDenied", false)).thenReturn(true)
        val next = CapturePermission(activity, prefs)
        assertFalse(next.explain)
        assertTrue(next.prepareConnection())
        assertFalse(next.enabled)
        next.toggle()
        verify(activity).requestPermissions(arrayOf(RECORD_AUDIO), CapturePermission.ENABLE)
        assertFalse(next.enabled)
        `when`(activity.checkSelfPermission(RECORD_AUDIO)).thenReturn(PERMISSION_GRANTED)
        assertTrue(next.enabled)
        `when`(editor.putBoolean("micDenied", false)).thenReturn(editor)
        next.permissionResult(true)
        verify(editor).putBoolean("micDenied", false)
        `when`(prefs.getBoolean("micDenied", false)).thenReturn(false)
        `when`(activity.checkSelfPermission(RECORD_AUDIO)).thenReturn(PERMISSION_DENIED)
        assertTrue(next.explain)
    }

    @Test fun permissionAndSessionMuteAreIndependent() {
        `when`(activity.checkSelfPermission(RECORD_AUDIO)).thenReturn(PERMISSION_GRANTED)
        assertTrue(mic.prepareConnection())
        assertTrue(mic.enabled)
        mic.toggle()
        assertFalse(mic.enabled)
        assertTrue(mic.prepareConnection())
        assertTrue(mic.enabled)
        `when`(activity.checkSelfPermission(RECORD_AUDIO)).thenReturn(PERMISSION_DENIED)
        assertFalse(mic.enabled)
        verify(activity, never()).requestPermissions(any(), anyInt())
    }

    @Test fun cameraAndVoiceHaveIndependentRequestsAndMutes() {
        val permission = android.Manifest.permission.CAMERA
        val cam = CapturePermission(activity, prefs, permission)
        `when`(activity.checkSelfPermission(RECORD_AUDIO)).thenReturn(PERMISSION_GRANTED)
        `when`(activity.checkSelfPermission(permission)).thenReturn(PERMISSION_DENIED)
        assertFalse(cam.prepareConnection())
        verify(activity).requestPermissions(arrayOf(permission), CapturePermission.CAMERA_CONNECT)
        assertTrue(mic.enabled)
        assertFalse(cam.enabled)
        `when`(prefs.getBoolean("cameraDenied", false)).thenReturn(true)
        assertTrue(cam.prepareConnection())
        cam.toggle()
        verify(activity).requestPermissions(arrayOf(permission), CapturePermission.CAMERA_ENABLE)
        `when`(activity.checkSelfPermission(permission)).thenReturn(PERMISSION_GRANTED)
        assertTrue(cam.enabled)
        cam.toggle()
        assertFalse(cam.enabled)
        assertTrue(mic.enabled)
        assertTrue(cam.prepareConnection())
        assertTrue(cam.enabled)
    }
}
