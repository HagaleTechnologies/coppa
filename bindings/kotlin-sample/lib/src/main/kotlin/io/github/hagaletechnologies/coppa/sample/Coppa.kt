// A small Kotlin API over coppa's C library: the ABI gate, an engine for
// encode/decode and a connected link. bindings/kotlin-sample/README.md has the rules.
package io.github.hagaletechnologies.coppa.sample

import com.sun.jna.Memory
import com.sun.jna.Pointer
import io.github.hagaletechnologies.coppa.sample.CoppaConstants.COPPA_LINK_EVENT_CONNECTED
import io.github.hagaletechnologies.coppa.sample.CoppaConstants.COPPA_LINK_EVENT_DISCONNECTED
import io.github.hagaletechnologies.coppa.sample.CoppaConstants.COPPA_NONE_PENDING
import io.github.hagaletechnologies.coppa.sample.CoppaConstants.COPPA_OK

/** A coppa call failed, or the library is not one this sample can use. */
class CoppaException(message: String) : RuntimeException(message)

/**
 * The oldest C ABI this sample was tested against: 1.3. A library with the
 * same major and an equal or higher minor is accepted
 * (docs/DECISIONS/2026-11-03-c-abi-versioning.md, item 4).
 */
val REQUIRED_ABI: Pair<Int, Int> = 1 to 3

/**
 * Check the process and the loaded library's C ABI. Returns (major, minor);
 * throws CoppaException for a 32-bit process, a library that does not load,
 * or another ABI.
 */
fun checkAbi(): Pair<Int, Int> {
    checkPointerSize(com.sun.jna.Native.POINTER_SIZE)
    val packed = try {
        CoppaNative.coppa_abi_version()
    } catch (e: LinkageError) {
        throw CoppaException("coppa: cannot load libcoppa_ffi: ${e.cause?.message ?: e.message}")
    }
    return checkAbi(packed)
}

/** The test seam for the 64-bit guard: [CoppaNative] maps `uintptr_t` to Long. */
internal fun checkPointerSize(bytes: Int) {
    if (bytes != 8) throw CoppaException(CoppaNative.SIXTY_FOUR_BIT_ONLY)
}

/** The test seam: check a packed `(MAJOR << 16) | MINOR` value. */
internal fun checkAbi(packed: Int): Pair<Int, Int> {
    val major = (packed ushr 16) and 0xFFFF
    val minor = packed and 0xFFFF
    val (needMajor, needMinor) = REQUIRED_ABI
    if (major != needMajor || minor < needMinor) {
        throw CoppaException(
            "coppa: libcoppa_ffi reports C ABI $major.$minor; " +
                "this sample needs $needMajor.x with x >= $needMinor",
        )
    }
    return major to minor
}

/** The library's version string, for example "0.21.0". */
fun coppaVersion(): String = CoppaNative.coppa_version() ?: "?"

private fun fail(call: String, code: Int): Nothing {
    val detail = CoppaNative.coppa_last_error() ?: CoppaNative.coppa_strerror(code) ?: "error $code"
    throw CoppaException("$call failed ($code): $detail")
}

private fun check(call: String, code: Int) {
    if (code != COPPA_OK) fail(call, code)
}

/**
 * [speedLevel] as the C struct's `uint8_t speed_level`. A value outside
 * 0..255 is refused here instead of wrapping to another level; the library
 * decides which of 0..255 are levels (0 is the profile default).
 */
internal fun speedLevelByte(speedLevel: Int): Byte {
    require(speedLevel in 0..255) { "speedLevel $speedLevel outside 0..255" }
    return speedLevel.toByte()
}

/** Encode and decode on one engine handle. Not for the audio thread. */
class CoppaEngine(speedLevel: Int = 0) : AutoCloseable {
    private var handle: Pointer?

    init {
        val level = speedLevelByte(speedLevel)
        checkAbi()
        val cfg = CoppaConfig()
        cfg.sample_rate = 48_000
        cfg.speed_level = level
        handle = CoppaNative.coppa_engine_new_with(cfg)
            ?: throw CoppaException("coppa_engine_new_with failed: ${CoppaNative.coppa_last_error()}")
    }

    private fun live(): Pointer = handle ?: throw CoppaException("engine is closed")

    /** Encode [data] to 48 kHz mono samples. */
    fun encode(data: ByteArray): FloatArray {
        val outSamples = Memory(8)
        val outLen = Memory(8)
        check("coppa_encode_bytes", CoppaNative.coppa_encode_bytes(live(), data, data.size.toLong(), outSamples, outLen))
        val len = outLen.getLong(0)
        val p = outSamples.getPointer(0) ?: return FloatArray(0)
        try {
            return p.getFloatArray(0, len.toInt())
        } finally {
            CoppaNative.coppa_free_samples(p, len)
        }
    }

    /** Feed received samples to the decoder. */
    fun feed(samples: FloatArray) {
        check("coppa_engine_feed_samples", CoppaNative.coppa_engine_feed_samples(live(), samples, samples.size.toLong()))
    }

    /** The next decoded frame's payload, or null when none is pending. */
    fun nextFrame(): ByteArray? {
        val frame = CoppaFrame()
        val rc = CoppaNative.coppa_next_frame(live(), frame)
        if (rc == COPPA_NONE_PENDING) return null
        check("coppa_next_frame", rc)
        val p = frame.payload ?: return ByteArray(0)
        try {
            return p.getByteArray(0, frame.payload_len.toInt())
        } finally {
            CoppaNative.coppa_free_frame_payload(p, frame.payload_len)
        }
    }

    override fun close() {
        val h = handle ?: return
        handle = null
        val slot = Memory(8)
        slot.setPointer(0, h)
        CoppaNative.coppa_engine_destroy(slot)
    }
}

/** A link's state, `coppa_link_state`. */
enum class LinkState(val code: Int, val label: String) {
    IDLE(0, "idle"),
    CONNECTING(1, "connecting"),
    CONNECTED(2, "connected"),
    DISCONNECTING(3, "disconnecting"),
    ;

    companion object {
        fun of(code: Int): LinkState = entries.firstOrNull { it.code == code } ?: throw CoppaException("unknown link state $code")
    }
}

/** A link event, `coppa_link_next_event`. */
sealed class LinkEvent {
    data class Connected(val remote: String) : LinkEvent() {
        override fun toString() = "connected to $remote"
    }

    data class Disconnected(val reason: String) : LinkEvent() {
        override fun toString() = "disconnected ($reason)"
    }

    companion object {
        /** The reason names link_loopback.c prints. */
        fun reasonName(reason: Int): String = when (reason) {
            1 -> "local"
            2 -> "remote"
            3 -> "timeout"
            4 -> "retries exhausted"
            5 -> "handshake failed"
            6 -> "channel busy"
            else -> "none"
        }
    }
}

/**
 * The three link calls that take a clock. ModemPump's worker is their only
 * caller; tests substitute a recording driver.
 */
interface LinkDriver {
    /** Run one block: [rx] in, [tx] out ([frames] samples each). Returns the transmit length. */
    fun process(nowMs: Long, rx: FloatArray, tx: FloatArray, frames: Int): Int

    fun connect(remote: String, nowMs: Long)

    fun disconnect(nowMs: Long)
}

/**
 * One connected-mode link (`coppa_link_t`). `send`, `recv`, `nextEvent`,
 * `state` and `pending` take no clock and may be called from any thread
 * except the audio thread. `process`, `connect` and `disconnect` belong to
 * one thread at a time (ModemPump's worker).
 */
class CoppaLink(
    val callsign: String,
    speedLevel: Int = 0,
    maxBlockFrames: Int = 4096,
) : LinkDriver, AutoCloseable {
    private var handle: Pointer?

    // Preallocated so process() allocates nothing per block.
    private val rxMem = Memory(4L * maxBlockFrames)
    private val txMem = Memory(4L * maxBlockFrames)
    private val txActive = Memory(8)
    private val maxFrames = maxBlockFrames

    // Used by the app thread only.
    private val outLen = Memory(8)
    private val event = CoppaLinkEvent()

    init {
        val level = speedLevelByte(speedLevel)
        checkAbi()
        val cfg = CoppaLinkConfig()
        cfg.callsign = callsign
        cfg.speed_level = level
        handle = CoppaNative.coppa_link_new(cfg)
            ?: throw CoppaException("coppa_link_new($callsign) failed: ${CoppaNative.coppa_last_error()}")
    }

    private fun live(): Pointer = handle ?: throw CoppaException("link is closed")

    fun listen(on: Boolean) = check("coppa_link_listen", CoppaNative.coppa_link_listen(live(), on))

    override fun connect(remote: String, nowMs: Long) =
        check("coppa_link_connect", CoppaNative.coppa_link_connect(live(), remote, nowMs))

    override fun disconnect(nowMs: Long) = check("coppa_link_disconnect", CoppaNative.coppa_link_disconnect(live(), nowMs))

    override fun process(nowMs: Long, rx: FloatArray, tx: FloatArray, frames: Int): Int {
        require(frames in 0..maxFrames) { "frames $frames outside 0..$maxFrames" }
        rxMem.write(0, rx, 0, frames)
        val n = frames.toLong()
        check("coppa_link_process", CoppaNative.coppa_link_process(live(), nowMs, rxMem, n, txMem, n, txActive))
        txMem.read(0, tx, 0, frames)
        return txActive.getLong(0).toInt()
    }

    fun send(data: ByteArray) = check("coppa_link_send", CoppaNative.coppa_link_send(live(), data, data.size.toLong()))

    /** Received bytes, or an empty array when none are waiting. */
    @Synchronized
    fun recv(capacity: Int = 4096): ByteArray {
        val buf = ByteArray(capacity)
        check("coppa_link_recv", CoppaNative.coppa_link_recv(live(), buf, capacity.toLong(), outLen))
        return buf.copyOf(outLen.getLong(0).toInt())
    }

    /** The next event, or null when none is pending. */
    @Synchronized
    fun nextEvent(): LinkEvent? {
        val rc = CoppaNative.coppa_link_next_event(live(), event)
        if (rc == COPPA_NONE_PENDING) return null
        check("coppa_link_next_event", rc)
        return when (event.kind) {
            COPPA_LINK_EVENT_CONNECTED -> LinkEvent.Connected(event.remoteCallsign())
            COPPA_LINK_EVENT_DISCONNECTED -> LinkEvent.Disconnected(LinkEvent.reasonName(event.reason))
            else -> throw CoppaException("unknown link event kind ${event.kind}")
        }
    }

    fun state(): LinkState {
        val code = CoppaNative.coppa_link_state(live())
        if (code < 0) fail("coppa_link_state", code)
        return LinkState.of(code)
    }

    /** Bytes queued but not yet acknowledged. */
    @Synchronized
    fun pending(): Long {
        check("coppa_link_pending", CoppaNative.coppa_link_pending(live(), outLen))
        return outLen.getLong(0)
    }

    /**
     * Destroy the link. No other call on it may be running: stop the
     * ModemPump that drives it first (`pump.stop()`), and stop calling
     * `send`, `recv`, `nextEvent`, `state` and `pending`.
     */
    override fun close() {
        val h = handle ?: return
        handle = null
        val slot = Memory(8)
        slot.setPointer(0, h)
        CoppaNative.coppa_link_destroy(slot)
    }
}
