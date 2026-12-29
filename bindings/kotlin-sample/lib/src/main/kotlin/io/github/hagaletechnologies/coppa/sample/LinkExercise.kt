// The exercise both samples print and assert: an encode/decode round trip,
// then two links stepped in 960-sample ticks over an in-memory cable (the
// pattern of crates/coppa-ffi/examples/c/link_loopback.c).
package io.github.hagaletechnologies.coppa.sample

import java.util.Locale

object LinkExercise {
    const val MESSAGE = "hello over a coppa link"
    const val LEVEL = 4
    const val BLOCK = 960
    const val TICK_MS = 20L
    const val MAX_TICKS = 6000 // 120 s of audio

    /**
     * Encode [MESSAGE] at [LEVEL], decode it back and return the two lines
     * "encode: ..." and "decode: ...". At levels 1-4 the decoder returns the
     * frame only after 20 ms more audio follows it, so up to five silent
     * blocks are fed after the encoded samples.
     */
    fun encodeDecode(log: (String) -> Unit = ::println): String {
        val bytes = MESSAGE.toByteArray(Charsets.UTF_8)
        CoppaEngine(LEVEL).use { tx ->
            CoppaEngine(LEVEL).use { rx ->
                val samples = tx.encode(bytes)
                log(
                    String.format(
                        Locale.ROOT,
                        "encode: %d bytes -> %d samples (%.2f s at 48 kHz) at level %d",
                        bytes.size, samples.size, samples.size / 48_000.0, LEVEL,
                    ),
                )
                rx.feed(samples)
                var frame = rx.nextFrame()
                var silent = 0
                while (frame == null && silent < 5) {
                    rx.feed(FloatArray(BLOCK))
                    silent++
                    frame = rx.nextFrame()
                }
                val text = frame?.toString(Charsets.UTF_8)
                    ?: throw CoppaException("decode: no frame after $silent silent blocks")
                log("decode: $text")
                return text
            }
        }
    }

    /**
     * Run the link exercise: N0AAA connects to N0BBB, sends [MESSAGE] and
     * disconnects. Each tick prints the caller's state change, the
     * listener's state change, the caller's events, the listener's events,
     * then received data. Returns the printed lines.
     */
    fun run(log: (String) -> Unit = ::println): List<String> {
        val lines = ArrayList<String>()
        val out: (String) -> Unit = { lines.add(it); log(it) }
        val msg = MESSAGE.toByteArray(Charsets.UTF_8)
        CoppaLink("N0AAA", LEVEL).use { a ->
            CoppaLink("N0BBB", LEVEL).use { b ->
                b.listen(true)
                a.connect("N0BBB", 0)
                val aOut = FloatArray(BLOCK)
                val bOut = FloatArray(BLOCK)
                val aNext = FloatArray(BLOCK)
                val bNext = FloatArray(BLOCK)
                var aState = LinkState.IDLE
                var bState = LinkState.IDLE
                var aConn = false
                var bConn = false
                var aDisc = false
                var bDisc = false
                var sent = false
                var closing = false
                val got = java.io.ByteArrayOutputStream()
                var tick = 0
                while (tick < MAX_TICKS && !(aDisc && bDisc)) {
                    val now = tick * TICK_MS
                    a.process(now, bOut, aNext, BLOCK)
                    b.process(now, aOut, bNext, BLOCK)
                    aNext.copyInto(aOut)
                    bNext.copyInto(bOut)

                    val sa = a.state()
                    if (sa != aState) {
                        out("N0AAA state ${sa.label}")
                        aState = sa
                    }
                    val sb = b.state()
                    if (sb != bState) {
                        out("N0BBB state ${sb.label}")
                        bState = sb
                    }
                    while (true) {
                        val ev = a.nextEvent() ?: break
                        out("N0AAA $ev")
                        if (ev is LinkEvent.Connected) aConn = true else aDisc = true
                    }
                    while (true) {
                        val ev = b.nextEvent() ?: break
                        out("N0BBB $ev")
                        if (ev is LinkEvent.Connected) bConn = true else bDisc = true
                    }
                    if (aConn && bConn && !sent) {
                        a.send(msg)
                        sent = true
                    }
                    val chunk = b.recv()
                    if (chunk.isNotEmpty()) {
                        got.write(chunk)
                        if (got.size() == msg.size) {
                            out("N0BBB received ${got.size()} bytes: ${got.toByteArray().toString(Charsets.UTF_8)}")
                        }
                    }
                    if (sent && !closing && got.size() == msg.size && a.pending() == 0L) {
                        a.disconnect(now)
                        closing = true
                    }
                    tick++
                }
                if (!got.toByteArray().contentEquals(msg)) {
                    throw CoppaException("N0BBB received ${got.size()} of ${msg.size} bytes")
                }
                if (!(aConn && bConn && aDisc && bDisc)) {
                    throw CoppaException("missing link events after $tick ticks")
                }
            }
        }
        return lines
    }

    /** The whole exercise: version line, encode/decode, then the link lines. */
    fun runAll(log: (String) -> Unit = ::println): List<String> {
        val (major, minor) = checkAbi()
        val lines = ArrayList<String>()
        val out: (String) -> Unit = { lines.add(it); log(it) }
        out("coppa ${coppaVersion()}, C ABI $major.$minor")
        encodeDecode(out)
        run(out)
        return lines
    }
}
