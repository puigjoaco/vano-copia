package app.vano

import android.content.SharedPreferences
import org.junit.Assert.*
import org.junit.Test
import org.mockito.Mockito.*

class ComputerTest {
    private val tower = "a".repeat(64)
    private val book = "b".repeat(64)
    private val msi = "c".repeat(64)
    private val old = "$tower\tTorre\t192.168.1.10:48372\ttrue\ttrue\n"
    private val rows = old + "$book\tGalaxy Book\t192.168.1.11:48372\tfalse\tfalse\n" +
        "$msi\tMSI\t192.168.1.12:48372\tfalse\tfalse\n"

    @Test fun migratedTowerKeepsItsScaleKeyAndIsNotRequiredAsFirstPeer() {
        assertTrue(Computer.list("", null).isEmpty())
        val pc = Computer.list(old, null).single()
        assertEquals("scale:$tower", pc.scaleKey)
        assertEquals("192.168.1.10:48372", pc.address)
        assertTrue(pc.canWake)
        assertEquals("Galaxy Book", Computer.list(rows.removePrefix(old), tower).first().name)
    }

    @Test fun lastSelectionFollowsPinButKeepsOtherCardsInOrder() {
        val devices = Computer.list(rows, msi)
        assertEquals(listOf("MSI", "Torre", "Galaxy Book"), devices.map { it.name })
        assertEquals(listOf(false, true, false), devices.map { it.canWake })
        assertEquals(listOf(tower,book,msi), Computer.list(rows, "removed").map { it.pin })
        assertFalse(Computer.valid("msi", "192.168.1.22", devices))
        assertFalse(Computer.valid("Other", "192.168.1.10", devices))
        assertFalse(Computer.valid("Other", "192.168.1.11:48372", devices))
        assertFalse(Computer.valid("Other\nPC", "192.168.1.22", devices))
        assertTrue(Computer.valid("Work PC", "192.168.1.22", devices))
    }

    @Test fun offlineIsNotProofTheLaptopIsOff() {
        val (desktop, laptop) = Computer.list(rows, null)
        assertEquals(R.string.error, desktop.status(0, false))
        assertEquals(R.string.home_only, laptop.status(0, false))
        assertEquals(R.string.error, laptop.status(0, true))
        assertEquals(R.string.available, laptop.status(1, true))
        assertEquals(R.string.busy, desktop.status(2, true))
    }

    @Test fun forgettingOnlyRemovesThisComputersPositionScaleAndSelection() {
        val (desktop, laptop) = Computer.list(rows, null)
        val prefs = mock(SharedPreferences::class.java)
        val edit = mock(SharedPreferences.Editor::class.java, RETURNS_SELF)
        `when`(prefs.edit()).thenReturn(edit)
        `when`(prefs.getString("last", null)).thenReturn(tower)
        laptop.forget(prefs)
        verify(edit).remove("position:$book")
        verify(edit).remove("scale:$book")
        verify(edit, never()).remove("last")
        verify(edit, never()).remove(desktop.positionKey)
        desktop.forget(prefs)
        verify(edit).remove("last")
        verify(edit, times(2)).apply()
    }
}
