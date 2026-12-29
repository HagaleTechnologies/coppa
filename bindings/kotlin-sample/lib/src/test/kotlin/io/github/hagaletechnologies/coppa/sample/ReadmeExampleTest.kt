package io.github.hagaletechnologies.coppa.sample

import org.junit.jupiter.api.Timeout
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertTrue

/** README.md, "Keeping coppa off the audio thread" (COP-342 finding 4). */
class ReadmeExampleTest {
    /** Why the README waits: straight after pump.connect the link is still idle. */
    @Test
    fun sendStraightAfterConnectFails() {
        CoppaLink(callsign = "N0AAA", speedLevel = 4).use { caller ->
            val pump = ModemPump(caller)
            pump.start()
            try {
                pump.connect("N0BBB")
                val e = assertFailsWith<CoppaException> { caller.send("hello".toByteArray()) }
                assertTrue(e.message!!.contains("link is not connected"), e.message)
            } finally {
                pump.stop()
            }
        }
    }

    /** The README's lines from pump.connect to caller.send, run against a listening peer. */
    @Test
    @Timeout(120)
    fun theReadmeOrderDelivers() {
        CoppaLink(callsign = "N0AAA", speedLevel = 4).use { caller ->
            CoppaLink(callsign = "N0BBB", speedLevel = 4).use { listener ->
                listener.listen(true)
                val pump = ModemPump(caller)
                val peer = ModemPump(listener)
                val stop = AtomicBoolean(false)
                // The sound card: each pump hears the other's previous block, as fast as the workers keep up.
                val cable = Thread({
                    val aOut = FloatArray(960)
                    val bOut = FloatArray(960)
                    val aNext = FloatArray(960)
                    val bNext = FloatArray(960)
                    var blocks = 0L
                    while (!stop.get()) {
                        pump.audioCallback(bOut, aNext, 960)
                        peer.audioCallback(aOut, bNext, 960)
                        aNext.copyInto(aOut)
                        bNext.copyInto(bOut)
                        blocks++
                        while (!stop.get() && (pump.workerCalls < blocks || peer.workerCalls < blocks)) Thread.sleep(0, 100_000)
                    }
                }, "audio")
                pump.start()
                peer.start()
                cable.start()
                try {
                    pump.connect("N0BBB")
                    var event = caller.nextEvent()
                    while (event == null) {
                        Thread.sleep(20)
                        event = caller.nextEvent()
                    }
                    check(event is LinkEvent.Connected) { "no link: $event" }
                    caller.send("hello".toByteArray())
                    val got = java.io.ByteArrayOutputStream()
                    while (got.size() < 5) {
                        got.write(listener.recv())
                        Thread.sleep(5)
                    }
                    assertEquals("hello", got.toByteArray().toString(Charsets.UTF_8))
                } finally {
                    stop.set(true)
                    cable.join()
                    pump.stop()
                    peer.stop()
                }
            }
        }
    }
}
