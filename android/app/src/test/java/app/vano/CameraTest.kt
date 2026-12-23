package app.vano

import java.nio.ByteBuffer
import org.junit.Assert.*
import org.junit.Test

class CameraTest {
    @Test fun retryOnlyWhileTheFailedRequestIsActive() {
        val demand = CameraDemand()
        assertFalse(demand.update(0, 0))
        assertTrue(demand.update(5, 1))
        assertTrue(demand.failed(5, 2))
        assertFalse(demand.update(5, 1001))
        assertTrue(demand.update(5, 1002))
        assertFalse(demand.update(5, 5000))
        assertFalse(demand.failed(5, 5001))
        assertFalse(demand.update(5, 7000))
        assertTrue(demand.update(6, 7000))
        assertFalse(demand.failed(5, 7001))
        assertTrue(demand.failed(6, 7002))
        assertTrue(demand.update(0, 7003))
        assertFalse(demand.update(0, 20000))
    }

    private val headers = AvcHeaders()
    private val sps = byteArrayOf(0, 0, 0, 1, 0x67, 66, 0, 30)
    private val pps = byteArrayOf(0, 0, 1, 0x68, 12)
    private val idr = byteArrayOf(0, 0, 0, 1, 0x65, 22)

    @Test fun configBufferAppliesToEveryKeyFrame() {
        headers.configuration(sps + pps)
        repeat(2) { assertArrayEquals(sps + pps + idr, headers.keyFrame(idr)) }
    }

    @Test fun formatAloneSufficesAndDoesNotConsumeBuffers() {
        val csd = ByteBuffer.wrap(byteArrayOf(42) + sps).apply { position(1) }
        headers.format(csd, ByteBuffer.wrap(pps))
        assertEquals(1, csd.position())
        assertArrayEquals(sps + pps + idr, headers.keyFrame(idr))
    }

    @Test fun inlineHeadersAreReusedWithoutDuplication() {
        val frame = sps + pps + idr
        assertSame(frame, headers.keyFrame(frame))
        assertArrayEquals(frame, headers.keyFrame(idr))
        assertArrayEquals(frame, headers.keyFrame(sps + idr))
        assertArrayEquals(frame, headers.keyFrame(pps + idr))
    }

    @Test fun incompleteConfigurationWaitsForBothParameters() {
        assertNull(headers.keyFrame(idr))
        headers.format(ByteBuffer.wrap(sps.copyOfRange(4, sps.size)), null)
        assertNull(headers.keyFrame(idr))
        headers.configuration(pps)
        assertArrayEquals(sps + pps + idr, headers.keyFrame(idr))
        val replacement = pps + 1.toByte()
        headers.configuration(replacement)
        assertArrayEquals(sps + replacement + idr, headers.keyFrame(idr))
    }
}
