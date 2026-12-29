package io.github.hagaletechnologies.coppa.sample

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertTrue

/** COP-342 finding 1: `speed_level` is a `uint8_t`; a value that does not fit is refused, not wrapped. */
class SpeedLevelTest {
    private val outside = listOf(-1, 256, 257, 260, 512, Int.MAX_VALUE, Int.MIN_VALUE)

    @Test
    fun engineRefusesALevelThatDoesNotFitAByte() {
        for (level in outside) {
            val e = assertFailsWith<IllegalArgumentException>("CoppaEngine($level)") { CoppaEngine(level).close() }
            assertEquals("speedLevel $level outside 0..255", e.message)
        }
    }

    @Test
    fun linkRefusesALevelThatDoesNotFitAByte() {
        for (level in outside) {
            val e = assertFailsWith<IllegalArgumentException>("CoppaLink($level)") {
                CoppaLink("N0AAA", speedLevel = level).close()
            }
            assertEquals("speedLevel $level outside 0..255", e.message)
        }
    }

    @Test
    fun theLibraryStillJudgesLevelsThatFit() {
        CoppaEngine(0).close()
        CoppaEngine(9).close()
        CoppaLink("N0AAA", speedLevel = 9).close()
        for (level in listOf(10, 255)) {
            val e = assertFailsWith<CoppaException>("CoppaEngine($level)") { CoppaEngine(level).close() }
            assertTrue(e.message!!.contains("Invalid speed level: $level"), e.message)
        }
    }
}
