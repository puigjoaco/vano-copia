package app.vano

import android.view.KeyEvent
import android.view.KeyEvent.*
import org.junit.Assert.*
import org.junit.Test
import org.mockito.Mockito.*

class KeyboardTest {
    private val events = mutableListOf<String>()

    private fun send(code: Int, scan: Int = 0, char: Int = 0, down: Boolean = true,
                     repeat: Int = 0, ctrl: Boolean = false): Boolean {
        val event = mock(KeyEvent::class.java)
        `when`(event.keyCode).thenReturn(code)
        `when`(event.scanCode).thenReturn(scan)
        `when`(event.action).thenReturn(if (down) ACTION_DOWN else ACTION_UP)
        `when`(event.repeatCount).thenReturn(repeat)
        `when`(event.isCtrlPressed).thenReturn(ctrl)
        `when`(event.unicodeChar).thenReturn(char)
        return event.forward(
            { key, pressed -> events.add("scan $key $pressed") },
            { op, text, before, after -> events.add("$op/$before/$after/$text") },
            { events.add("key $it"); false }
        )
    }

    @Test fun systemKeysStayLocal() {
        for (code in listOf(KEYCODE_BACK, KEYCODE_HOME, KEYCODE_APP_SWITCH, KEYCODE_POWER,
            KEYCODE_CAMERA, KEYCODE_VOLUME_UP, KEYCODE_VOLUME_DOWN, KEYCODE_VOLUME_MUTE,
            KEYCODE_MEDIA_PLAY, KEYCODE_MEDIA_STOP, KEYCODE_MEDIA_SKIP_FORWARD)) {
            assertFalse(send(code, 30))
            assertFalse(send(code, char = 65))
        }
        assertTrue(events.isEmpty())
    }

    @Test fun physicalAndPaste() {
        send(KEYCODE_A, 30, 65)
        send(KEYCODE_A, 30, 65, repeat = 1)
        send(KEYCODE_A, 30, down = false)
        send(KEYCODE_CTRL_RIGHT, 97)
        send(KEYCODE_V, 47, ctrl = true)
        send(KEYCODE_V, 47, repeat = 1, ctrl = true)
        send(KEYCODE_V, 47, down = false)
        send(KEYCODE_CTRL_RIGHT, 97, down = false)
        send(KEYCODE_PASTE)
        assertEquals(listOf("scan 30 true", "scan 30 false", "scan 97 true",
            "6/0/0/", "scan 47 false", "scan 97 false", "6/0/0/"), events)
    }

    @Test fun injectedCharactersAndEditing() {
        for (code in listOf(KEYCODE_SHIFT_LEFT, KEYCODE_CTRL_RIGHT, KEYCODE_ALT_LEFT,
            KEYCODE_META_RIGHT, KEYCODE_CAPS_LOCK, KEYCODE_FUNCTION)) {
            assertTrue(send(code, char = 65))
            assertTrue(send(code, down = false))
        }
        for (c in listOf('!'.code, 'ñ'.code, 0x1f600)) {
            send(KEYCODE_UNKNOWN, char = c)
            send(KEYCODE_UNKNOWN, char = c, down = false)
        }
        send(KEYCODE_DEL)
        send(KEYCODE_FORWARD_DEL)
        send(KEYCODE_ENTER, char = 10)
        assertEquals(listOf("1/0/0/!", "1/0/0/ñ", "1/0/0/😀", "5/1/0/", "4/0/1/",
            "2/0/0/", "1/0/0/\n"), events)
        for ((key, code) in listOf(KEYCODE_TAB to 15, KEYCODE_ESCAPE to 1,
            KEYCODE_DPAD_LEFT to 105, KEYCODE_DPAD_RIGHT to 106, KEYCODE_DPAD_UP to 103,
            KEYCODE_DPAD_DOWN to 108)) {
            events.clear()
            assertTrue(send(key, repeat = 1))
            assertEquals(listOf("2/0/0/", "key $code"), events)
        }
    }
}
