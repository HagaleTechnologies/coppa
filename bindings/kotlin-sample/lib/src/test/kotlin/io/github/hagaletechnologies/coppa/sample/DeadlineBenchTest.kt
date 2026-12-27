package io.github.hagaletechnologies.coppa.sample

import org.junit.jupiter.api.Assumptions.assumeTrue
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

class DeadlineBenchTest {
    @Test
    fun twoKilobyteTransferPaced() {
        assumeTrue(System.getProperty("coppa.bench") == "true", "run with -Pcoppa.bench=true")
        val report = DeadlineBench.run()
        assertTrue(report.line.startsWith(DeadlineBench.PREFIX), report.line)
        val keys = report.line.removePrefix(DeadlineBench.PREFIX).split(" ").map { it.substringBefore('=') }
        assertEquals(DeadlineBench.BENCH_FIELDS, keys)
        assertEquals("2048", report.fields["delivered"])
        assertEquals("true", report.fields["intact"])
        if (System.getProperty("coppa.requireDeadline") == "true") {
            assertTrue(report.passed, "the bench missed its deadline: ${report.line}")
        }
    }
}
