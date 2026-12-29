package io.github.hagaletechnologies.coppa.sample

import java.lang.management.ManagementFactory
import java.util.concurrent.ConcurrentLinkedQueue
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue
import kotlin.test.fail

/** A LinkDriver that records the thread and clock of every call. */
private class RecordingDriver : LinkDriver {
    data class Call(val name: String, val thread: Thread, val nowMs: Long)

    val calls = ConcurrentLinkedQueue<Call>()

    override fun process(nowMs: Long, rx: FloatArray, tx: FloatArray, frames: Int): Int {
        calls.add(Call("process", Thread.currentThread(), nowMs))
        tx.fill(0f, 0, frames)
        return 0
    }

    override fun connect(remote: String, nowMs: Long) {
        calls.add(Call("connect", Thread.currentThread(), nowMs))
    }

    override fun disconnect(nowMs: Long) {
        calls.add(Call("disconnect", Thread.currentThread(), nowMs))
    }
}

internal fun waitUntil(what: String, timeoutMs: Long = 10_000, cond: () -> Boolean) {
    val end = System.nanoTime() + timeoutMs * 1_000_000
    while (!cond()) {
        if (System.nanoTime() > end) fail("timed out waiting for $what")
        Thread.sleep(1)
    }
}

/** Run [body] on a thread named "audio" and rethrow its failure. */
private fun onAudioThread(body: () -> Unit): Thread {
    var error: Throwable? = null
    val t = Thread({ runCatching(body).onFailure { error = it } }, "audio")
    t.start()
    t.join()
    error?.let { throw it }
    return t
}

/**
 * Call the pump's audio callback [count] times with 960 frames, each time
 * waiting until the worker has processed the block, so the 16-block RX ring
 * never overflows however fast the test runs.
 */
private fun feedBlocks(pump: ModemPump, count: Int, input: FloatArray, output: FloatArray) {
    repeat(count) {
        val target = pump.workerCalls + 1
        pump.audioCallback(input, output, 960)
        waitUntil("block $target") { pump.workerCalls >= target }
    }
}

/** The live `coppa-modem-worker` threads. */
internal fun liveWorkers(): Set<Thread> =
    Thread.getAllStackTraces().keys.filter { it.name == "coppa-modem-worker" && it.isAlive }.toSet()

class ModemPumpTest {
    /** COP-342 finding 3: stop() waits for the worker even when its caller is interrupted. */
    @Test
    fun stopWaitsForTheWorkerWhenTheCallerIsInterrupted() {
        val before = liveWorkers()
        val pump = ModemPump(RecordingDriver())
        pump.start()
        val started = liveWorkers() - before
        assertEquals(1, started.size)
        Thread.currentThread().interrupt()
        val kept: Boolean
        try {
            pump.stop()
        } finally {
            kept = Thread.interrupted()
        }
        assertTrue(kept, "stop() must leave the caller's interrupt set")
        assertTrue(started.none { it.isAlive }, "the worker outlived stop()")
    }

    @Test
    fun audioCallbackNeverCallsTheLink() {
        val driver = RecordingDriver()
        val pump = ModemPump(driver)
        pump.start()
        val input = FloatArray(960)
        val output = FloatArray(960)
        pump.connect("N0BBB")
        val audio = onAudioThread { feedBlocks(pump, 50, input, output) }
        pump.disconnect()
        onAudioThread { feedBlocks(pump, 5, input, output) }
        waitUntil("the disconnect") { driver.calls.any { it.name == "disconnect" } }
        pump.stop()
        val threads = driver.calls.map { it.thread }.toSet()
        assertEquals(1, threads.size, "calls came from ${threads.map { it.name }}")
        assertTrue(threads.none { it === audio || it.name == "audio" })
        assertEquals("coppa-modem-worker", threads.single().name)
        assertEquals(listOf("connect", "disconnect"), driver.calls.map { it.name }.filter { it != "process" })
    }

    @Test
    fun audioCallbackAllocatesNothing() {
        val mx = ManagementFactory.getThreadMXBean() as com.sun.management.ThreadMXBean
        val pump = ModemPump(RecordingDriver())
        pump.start()
        val input = FloatArray(960)
        val output = FloatArray(960)
        var allocated = -1L
        onAudioThread {
            repeat(200) {
                pump.audioCallback(input, output, 960)
                Thread.sleep(0, 200_000)
            }
            mx.currentThreadAllocatedBytes
            val before = mx.currentThreadAllocatedBytes
            for (i in 0 until 1000) pump.audioCallback(input, output, 960)
            allocated = mx.currentThreadAllocatedBytes - before
        }
        pump.stop()
        assertEquals(0L, allocated, "bytes allocated by 1000 audio callbacks")
    }

    @Test
    fun connectRunsOnTheWorkerClock() {
        val driver = RecordingDriver()
        val pump = ModemPump(driver)
        pump.start()
        val input = FloatArray(960)
        val output = FloatArray(960)
        onAudioThread { feedBlocks(pump, 10, input, output) }
        pump.connect("N0BBB")
        onAudioThread { feedBlocks(pump, 10, input, output) }
        pump.disconnect()
        onAudioThread { feedBlocks(pump, 10, input, output) }
        pump.stop()
        val calls = driver.calls.toList()
        val clocks = calls.map { it.nowMs }
        assertEquals(clocks.sorted(), clocks, "now_ms decreased: $clocks")
        for (name in listOf("connect", "disconnect")) {
            val i = calls.indexOfFirst { it.name == name }
            assertTrue(i >= 0, "no $name call")
            assertEquals(200L, calls[i].nowMs - (if (name == "connect") 0 else 200), "$name ran at ${calls[i].nowMs} ms")
            assertEquals("process", calls[i + 1].name)
            assertEquals(calls[i].nowMs, calls[i + 1].nowMs, "$name and the next block disagree on the clock")
        }
    }

    @Test
    fun clockKeepsTimeForBlocksThatAreNotWholeMilliseconds() {
        val driver = RecordingDriver()
        val pump = ModemPump(driver, blockFrames = 32) // 0.667 ms per block
        pump.start()
        val input = FloatArray(32)
        val output = FloatArray(32)
        onAudioThread {
            repeat(150) {
                val target = pump.workerCalls + 1
                pump.audioCallback(input, output, 32)
                waitUntil("block $target") { pump.workerCalls >= target }
            }
        }
        pump.stop()
        assertEquals(100L, pump.clockMs, "150 blocks of 32 samples are 100 ms")
        val clocks = driver.calls.map { it.nowMs }
        assertEquals(clocks.sorted(), clocks)
    }

    @Test
    fun oddCallbackSizesStillDeliver() {
        for (frames in listOf(441, 1024)) deliverWithCallbacksOf(frames)
    }

    private fun deliverWithCallbacksOf(frames: Int) {
        val msg = LinkExercise.MESSAGE.toByteArray()
        CoppaLink("N0AAA", LinkExercise.LEVEL).use { a ->
            CoppaLink("N0BBB", LinkExercise.LEVEL).use { b ->
                b.listen(true)
                val pa = ModemPump(a)
                val pb = ModemPump(b)
                pa.start()
                pb.start()
                pa.connect("N0BBB")
                val aOut = FloatArray(frames)
                val bOut = FloatArray(frames)
                val aNext = FloatArray(frames)
                val bNext = FloatArray(frames)
                val got = java.io.ByteArrayOutputStream()
                var events = 0
                var sent = false
                var closing = false
                var fed = 0L
                val maxCallbacks = 120_000L * 48 / frames // 120 s of audio
                var n = 0L
                try {
                    while (events < 4 && n < maxCallbacks) {
                        pa.audioCallback(bOut, aNext, frames)
                        pb.audioCallback(aOut, bNext, frames)
                        aNext.copyInto(aOut)
                        bNext.copyInto(bOut)
                        n++
                        fed += frames
                        val blocks = fed / 960
                        waitUntil("worker blocks") {
                            pa.failure?.let { throw it }
                            pb.failure?.let { throw it }
                            pa.workerCalls >= blocks && pb.workerCalls >= blocks
                        }
                        while (a.nextEvent() != null) events++
                        while (b.nextEvent() != null) events++
                        if (events >= 2 && !sent) {
                            a.send(msg)
                            sent = true
                        }
                        got.write(b.recv())
                        if (sent && !closing && got.size() == msg.size && a.pending() == 0L) {
                            pa.disconnect()
                            closing = true
                        }
                    }
                } finally {
                    pa.stop()
                    pb.stop()
                }
                assertTrue(got.toByteArray().contentEquals(msg), "$frames-frame callbacks delivered ${got.size()} bytes")
                assertEquals(4, events, "$frames-frame callbacks raised $events events")
                assertEquals(0L, pa.droppedCallbacks + pb.droppedCallbacks)
            }
        }
    }
}
