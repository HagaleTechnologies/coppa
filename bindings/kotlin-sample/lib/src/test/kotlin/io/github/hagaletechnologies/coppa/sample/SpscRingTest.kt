package io.github.hagaletechnologies.coppa.sample

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class SpscRingTest {
    @Test
    fun twoThreadStressKeepsOrder() {
        val total = 10_000_000
        val ring = SpscRing(4096)
        val writer = Thread {
            val chunk = FloatArray(997)
            var next = 0
            while (next < total) {
                val n = minOf(chunk.size, total - next)
                for (i in 0 until n) chunk[i] = (next + i).toFloat()
                var off = 0
                while (off < n) {
                    val w = ring.write(chunk, off, n - off)
                    off += w
                    if (w == 0) Thread.onSpinWait()
                }
                next += n
            }
        }
        writer.start()
        val buf = FloatArray(613)
        var expected = 0
        var mismatches = 0
        while (expected < total) {
            val n = ring.read(buf, 0, buf.size)
            if (n == 0) {
                Thread.onSpinWait()
                continue
            }
            for (i in 0 until n) {
                if (buf[i] != (expected + i).toFloat()) mismatches++
            }
            expected += n
        }
        writer.join()
        assertEquals(0, mismatches)
        assertEquals(total, expected)
        assertEquals(0, ring.readable())
    }

    @Test
    fun flagsFollowTheirSamples() {
        val ring = SpscRing(8)
        assertEquals(4, ring.write(floatArrayOf(1f, 2f, 3f, 4f), 0, 4, flagged = 2))
        assertEquals(4, ring.writeSilence(6))
        assertEquals(0, ring.writable())
        val out = FloatArray(8)
        assertEquals(2, ring.read(out, 0, 2))
        assertTrue(ring.lastReadFlagged)
        assertEquals(6, ring.read(out, 0, 8))
        assertFalse(ring.lastReadFlagged)
    }
}
