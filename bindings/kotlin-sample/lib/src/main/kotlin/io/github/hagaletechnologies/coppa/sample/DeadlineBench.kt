package io.github.hagaletechnologies.coppa.sample

import java.io.ByteArrayOutputStream
import java.io.File
import java.util.Locale
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import java.util.concurrent.locks.LockSupport

/** The bench's one printed line, and whether it says `verdict=PASS`. */
data class DeadlineReport(val line: String, val passed: Boolean, val fields: Map<String, String>)

/**
 * The ticket's scenario: two ModemPumps, a clock thread that calls each
 * pump's audio callback with 960 samples (20 ms at 48 kHz) every 20 ms of
 * real time, and a 2048-byte transfer at level 4 from N0AAA to N0BBB.
 */
object DeadlineBench {
    /** The fields of the bench line, in order. Swift's `benchFields` is the same list. */
    val BENCH_FIELDS: List<String> = listOf(
        "platform", "device", "os", "cpu", "level", "bytes", "delivered", "intact", "paced",
        "callback_frames", "prefill_blocks", "callbacks", "callback_avg_us", "callback_worst_us",
        "late_callbacks", "dropped_callbacks", "worker_calls", "worker_avg_us", "worker_p99_us",
        "worker_worst_us", "worker_over_20ms", "clock_late_worst_us", "airtime_s", "verdict",
    )

    const val PREFIX = "coppa-deadline-bench v1 "
    private const val FRAMES = 960
    private const val PERIOD_NS = 20_000_000L
    private const val DEADLINE_US = 20_000.0

    private fun token(s: String): String = s.trim().replace(Regex("\\s+"), "_").ifEmpty { "unknown" }

    /** The CPU model from /proc/cpuinfo, or "unknown". */
    fun cpuModel(): String = runCatching {
        File("/proc/cpuinfo").useLines { lines ->
            lines.firstOrNull { it.startsWith("model name") }?.substringAfter(':')?.trim()
        }
    }.getOrNull() ?: "unknown"

    private fun us(ns: Double): String = String.format(Locale.ROOT, "%.1f", ns / 1000.0)

    /**
     * Run the bench and return its line. [clockSetup] runs on the clock
     * thread before the first tick (Android passes one that raises the
     * thread to audio priority). Gives up after [timeoutMs].
     */
    fun run(
        platform: String = "jvm",
        device: String = cpuModel(),
        os: String = "${System.getProperty("os.name")} ${System.getProperty("os.version")}",
        cpu: String = System.getProperty("os.arch") ?: "unknown",
        bytes: Int = 2048,
        level: Int = 4,
        prefillBlocks: Int = 6,
        timeoutMs: Long = 120_000,
        clockSetup: () -> Unit = {},
        log: (String) -> Unit = ::println,
    ): DeadlineReport {
        val payload = ByteArray(bytes) { ((it * 31 + 7) and 0xFF).toByte() }
        val received = ByteArrayOutputStream()
        var airtimeMs = 0L

        CoppaLink("N0AAA", level).use { a ->
            CoppaLink("N0BBB", level).use { b ->
                b.listen(true)
                val pa = ModemPump(a, prefillBlocks = prefillBlocks)
                val pb = ModemPump(b, prefillBlocks = prefillBlocks)
                val maxTicks = (timeoutMs / 20 + 100).toInt()
                val cbNanos = LongArray(2 * maxTicks)
                var cbCount = 0
                var clockLateWorstNs = 0L
                val stopClock = AtomicBoolean(false)
                val clockFailure = AtomicReference<Throwable?>(null)

                // The cable: each pump hears the other's previous output.
                val aOut = FloatArray(FRAMES)
                val bOut = FloatArray(FRAMES)
                val aNext = FloatArray(FRAMES)
                val bNext = FloatArray(FRAMES)
                val clock = Thread({
                    try {
                        clockSetup()
                        var deadline = System.nanoTime()
                        var ticks = 0
                        while (!stopClock.get() && ticks < maxTicks) {
                            val t0 = System.nanoTime()
                            pa.audioCallback(bOut, aNext, FRAMES)
                            val t1 = System.nanoTime()
                            pb.audioCallback(aOut, bNext, FRAMES)
                            val t2 = System.nanoTime()
                            cbNanos[cbCount++] = t1 - t0
                            cbNanos[cbCount++] = t2 - t1
                            aNext.copyInto(aOut)
                            bNext.copyInto(bOut)
                            ticks++
                            deadline += PERIOD_NS
                            var now = System.nanoTime()
                            while (now < deadline) {
                                LockSupport.parkNanos(deadline - now)
                                now = System.nanoTime()
                            }
                            val late = now - deadline
                            if (late > clockLateWorstNs) clockLateWorstNs = late
                        }
                    } catch (e: Throwable) {
                        clockFailure.set(e)
                    }
                }, "coppa-bench-clock")
                clock.priority = Thread.MAX_PRIORITY

                fun checkThreadFailures() {
                    clockFailure.get()?.let { throw CoppaException("clock thread failed: $it") }
                    pa.failure?.let { throw CoppaException("N0AAA worker failed: $it") }
                    pb.failure?.let { throw CoppaException("N0BBB worker failed: $it") }
                }

                var aConn = false
                var bConn = false
                var aDisc = false
                var bDisc = false
                var sent = false
                var closing = false
                val start = System.nanoTime()
                try {
                    pa.start()
                    pb.start()
                    clock.start()
                    pa.connect("N0BBB")
                    while (!(aDisc && bDisc) && (System.nanoTime() - start) / 1_000_000 < timeoutMs) {
                        checkThreadFailures()
                        while (true) {
                            val ev = a.nextEvent() ?: break
                            if (ev is LinkEvent.Connected) aConn = true else aDisc = true
                        }
                        while (true) {
                            val ev = b.nextEvent() ?: break
                            if (ev is LinkEvent.Connected) bConn = true else bDisc = true
                        }
                        if (aConn && bConn && !sent) {
                            a.send(payload)
                            sent = true
                        }
                        val chunk = b.recv()
                        if (chunk.isNotEmpty()) {
                            received.write(chunk)
                            if (received.size() >= bytes && airtimeMs == 0L) airtimeMs = pb.clockMs
                        }
                        if (sent && !closing && received.size() >= bytes && a.pending() == 0L) {
                            pa.disconnect()
                            closing = true
                        }
                        Thread.sleep(20)
                    }
                } finally {
                    stopClock.set(true)
                    joinUninterruptibly(clock)
                    pa.stop()
                    pb.stop()
                }

                // A thread can fail after the last poll and before its join finishes.
                checkThreadFailures()

                val cb = cbNanos.copyOf(cbCount)
                val cbWorst = cb.maxOrNull() ?: 0L
                val cbAvg = if (cb.isEmpty()) 0.0 else cb.average()
                val calls = (pa.workerNanos.copyOf(minOf(pa.workerCalls, pa.workerNanos.size.toLong()).toInt()) +
                    pb.workerNanos.copyOf(minOf(pb.workerCalls, pb.workerNanos.size.toLong()).toInt())).sortedArray()
                val wAvg = if (calls.isEmpty()) 0.0 else calls.average()
                val wP99 = if (calls.isEmpty()) 0L else calls[((calls.size - 1) * 99) / 100]
                val wWorst = calls.lastOrNull() ?: 0L
                val over20 = calls.count { it > PERIOD_NS }
                val late = pa.lateCallbacks + pb.lateCallbacks
                val dropped = pa.droppedCallbacks + pb.droppedCallbacks
                val got = received.toByteArray()
                val delivered = minOf(got.size, bytes)
                val intact = got.contentEquals(payload)
                val passed = intact && delivered == bytes && cbWorst / 1000.0 < DEADLINE_US && late == 0L && dropped == 0L

                val values = linkedMapOf(
                    "platform" to token(platform),
                    "device" to token(device),
                    "os" to token(os),
                    "cpu" to token(cpu),
                    "level" to level.toString(),
                    "bytes" to bytes.toString(),
                    "delivered" to delivered.toString(),
                    "intact" to intact.toString(),
                    "paced" to "true",
                    "callback_frames" to FRAMES.toString(),
                    "prefill_blocks" to prefillBlocks.toString(),
                    "callbacks" to cbCount.toString(),
                    "callback_avg_us" to us(cbAvg),
                    "callback_worst_us" to us(cbWorst.toDouble()),
                    "late_callbacks" to late.toString(),
                    "dropped_callbacks" to dropped.toString(),
                    "worker_calls" to (pa.workerCalls + pb.workerCalls).toString(),
                    "worker_avg_us" to us(wAvg),
                    "worker_p99_us" to us(wP99.toDouble()),
                    "worker_worst_us" to us(wWorst.toDouble()),
                    "worker_over_20ms" to over20.toString(),
                    "clock_late_worst_us" to us(clockLateWorstNs.toDouble()),
                    "airtime_s" to String.format(Locale.ROOT, "%.1f", airtimeMs / 1000.0),
                    "verdict" to if (passed) "PASS" else "FAIL",
                )
                check(values.keys.toList() == BENCH_FIELDS)
                val line = PREFIX + values.entries.joinToString(" ") { "${it.key}=${it.value}" }
                log(line)
                return DeadlineReport(line, passed, values)
            }
        }
    }
}
