package io.github.hagaletechnologies.coppa.sample

import java.io.File
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

class HeaderConstantsTest {
    private val header = File(System.getProperty("coppa.header") ?: error("coppa.header is not set"))

    @Test
    fun constantsMirrorTheHeader() {
        val define = Regex("""^#define (COPPA_OK|COPPA_NONE_PENDING|COPPA_ERR_\w+|COPPA_LINK_\w+) (-?\d+)\s*$""")
        val fromHeader = header.readLines().mapNotNull { define.matchEntire(it) }
            .associate { it.groupValues[1] to it.groupValues[2].toInt() }
        assertTrue(fromHeader.size >= 20, "parsed only ${fromHeader.size} constants from $header")
        val mirrored = CoppaConstants::class.java.declaredFields
            .filter { java.lang.reflect.Modifier.isStatic(it.modifiers) && it.name.startsWith("COPPA_") }
            .associate { it.name to it.getInt(null) }
        assertEquals(fromHeader.toSortedMap(), mirrored.toSortedMap())
    }

    @Test
    fun structSizesMatchThe64BitLayout() {
        assertEquals(32, CoppaConfig().size())
        assertEquals(32, CoppaLinkConfig().size())
        assertEquals(32, CoppaLinkConfig().struct_size)
        assertEquals(24, CoppaLinkEvent().size())
        assertEquals(40, CoppaFrame().size())
    }
}
