package io.github.hagaletechnologies.coppa.sample

import org.junit.jupiter.api.Assumptions.assumeTrue
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertIs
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

    /** COP-342 finding 3: an interrupt during shutdown still stops both pumps before the links close. */
    @Test
    fun interruptDuringShutdownStillStopsBothPumps() {
        val before = liveWorkers()
        val release = CountDownLatch(1)
        var thrown: Throwable? = null
        var leaked = -1
        val bench = Thread({
            try {
                // The clock thread waits in clockSetup, so the finally block's clock join blocks.
                DeadlineBench.run(timeoutMs = 60_000, clockSetup = { release.await(30, TimeUnit.SECONDS) }, log = {})
            } catch (t: Throwable) {
                thrown = t
            }
            leaked = (liveWorkers() - before).size
        }, "bench")
        bench.start()
        waitUntil("both pumps") { (liveWorkers() - before).size == 2 && bench.state == Thread.State.TIMED_WAITING }
        bench.interrupt() // ends the poll loop's sleep: the finally block starts
        waitUntil("the clock join") { bench.state == Thread.State.WAITING }
        bench.interrupt() // lands in the clock join
        release.countDown()
        bench.join(30_000)
        assertTrue(!bench.isAlive, "the bench did not end")
        assertIs<InterruptedException>(thrown)
        assertEquals(0, leaked, "modem workers alive after run() ended")
    }

    @Test
    fun clockSetupFailureIsReportedAfterPollingTimesOut() {
        val before = liveWorkers()
        // A zero timeout bypasses polling while still starting and joining the clock.
        val e = assertFailsWith<CoppaException> {
            DeadlineBench.run(timeoutMs = 0, clockSetup = { throw IllegalStateException("boom") }, log = {})
        }
        assertEquals("clock thread failed: java.lang.IllegalStateException: boom", e.message)
        assertEquals(0, (liveWorkers() - before).size)
    }

    /** COP-342, next to finding 3: a clockSetup failure ends the run with its cause, not a silent timeout. */
    @Test
    fun clockSetupFailureEndsTheRunWithItsCause() {
        val before = liveWorkers()
        val t0 = System.nanoTime()
        val e = assertFailsWith<CoppaException> {
            DeadlineBench.run(timeoutMs = 60_000, clockSetup = { throw IllegalStateException("boom") }, log = {})
        }
        val ms = (System.nanoTime() - t0) / 1_000_000
        assertEquals("clock thread failed: java.lang.IllegalStateException: boom", e.message)
        assertTrue(ms < 10_000, "took $ms ms")
        assertEquals(0, (liveWorkers() - before).size)
    }
}
