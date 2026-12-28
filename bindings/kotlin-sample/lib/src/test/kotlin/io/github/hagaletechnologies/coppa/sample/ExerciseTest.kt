package io.github.hagaletechnologies.coppa.sample

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertTrue

class ExerciseTest {
    @Test
    fun encodeDecodeRoundTrip() {
        assertEquals(LinkExercise.MESSAGE, LinkExercise.encodeDecode())
    }

    @Test
    fun linkExercisePrintsTheExpectedLines() {
        val lines = LinkExercise.runAll()
        assertTrue(Regex("""^coppa \d+\.\d+\.\d+, C ABI 1\.\d+$""").matches(lines[0]), lines[0])
        assertTrue(
            Regex("""^encode: 23 bytes -> \d+ samples \(\d+\.\d\d s at 48 kHz\) at level 4$""").matches(lines[1]),
            lines[1],
        )
        val expected = listOf(
            "decode: hello over a coppa link",
            "N0AAA state connecting",
            "N0BBB state connecting",
            "N0AAA state connected",
            "N0AAA connected to N0BBB",
            "N0BBB state connected",
            "N0BBB connected to N0AAA",
            "N0BBB received 23 bytes: hello over a coppa link",
            "N0AAA state disconnecting",
            "N0AAA state idle",
            "N0AAA disconnected (local)",
            "N0BBB state idle",
            "N0BBB disconnected (remote)",
        )
        assertEquals(expected, lines.drop(2))
    }

    @Test
    fun abiCheckAcceptsThisLibrary() {
        val (major, minor) = checkAbi()
        assertEquals(1, major)
        assertTrue(minor >= 3, "minor $minor")
    }

    @Test
    fun abiCheckRefusesA32BitProcess() {
        val e = assertFailsWith<CoppaException> { checkPointerSize(4) }
        assertEquals("coppa: this sample supports 64-bit processes only (arm64-v8a, x86_64)", e.message)
        checkPointerSize(8)
    }

    @Test
    fun abiCheckRefusesAnotherMajor() {
        val e = assertFailsWith<CoppaException> { checkAbi(2 shl 16) }
        assertEquals("coppa: libcoppa_ffi reports C ABI 2.0; this sample needs 1.x with x >= 3", e.message)
        val older = assertFailsWith<CoppaException> { checkAbi((1 shl 16) or 2) }
        assertEquals("coppa: libcoppa_ffi reports C ABI 1.2; this sample needs 1.x with x >= 3", older.message)
        assertEquals(1 to 9, checkAbi((1 shl 16) or 9))
    }
}
