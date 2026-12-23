package app.vano

import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.os.PersistableBundle
import org.junit.Assert.*
import org.junit.Test
import org.mockito.Mockito.*

class ClipboardTest {
    private val board = mock(ClipboardManager::class.java)

    @Test fun neverOverwriteANewerOrPendingSelection() {
        assertTrue(canReplace(true, false, 42, 42))
        assertFalse(canReplace(true, false, 43, 42))
        assertFalse(canReplace(true, true, 42, 42))
        assertFalse(canReplace(false, false, 42, 42))
        assertFalse(canReplace(true, false, 42, null))
    }

    private fun description(time: Long, secret: Boolean): ClipDescription {
        val extras = mock(PersistableBundle::class.java)
        `when`(extras.getBoolean(ClipDescription.EXTRA_IS_SENSITIVE)).thenReturn(secret)
        return mock(ClipDescription::class.java).also {
            `when`(it.extras).thenReturn(extras)
            `when`(it.timestamp).thenReturn(time)
        }
    }

    @Test fun sensitiveSelectionNeverRequestsContent() {
        assertNull(board.publicItem(null))
        assertNull(board.publicItem(description(1, true)))
        verify(board, never()).primaryClip
    }

    @Test fun validateTheSelectionAgainBeforeExtractingTheItem() {
        val clip = mock(ClipData::class.java)
        val initial = description(1, false)
        val newer = description(2, false)
        val secret = description(1, true)
        `when`(board.primaryClip).thenReturn(clip)
        `when`(clip.itemCount).thenReturn(1)
        for (desc in listOf(newer, secret)) {
            `when`(clip.description).thenReturn(desc)
            assertNull(board.publicItem(initial))
        }
        verify(clip, never()).getItemAt(0)
        val item = mock(ClipData.Item::class.java)
        `when`(clip.description).thenReturn(initial)
        `when`(clip.getItemAt(0)).thenReturn(item)
        assertSame(item, board.publicItem(initial))
    }
}
