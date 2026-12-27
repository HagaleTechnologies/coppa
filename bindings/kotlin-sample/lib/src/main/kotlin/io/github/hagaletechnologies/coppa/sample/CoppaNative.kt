// JNA direct mapping of the parts of coppa.h the sample uses (C ABI 1.3).
//
// Every type below mirrors crates/coppa-ffi/coppa.h on a 64-bit process:
// uintptr_t maps to Long and pointers to Pointer. HeaderConstantsTest checks
// the constants against the header and the struct sizes against the 64-bit
// layout, so an ABI bump that adds a COPPA_* constant fails that test until
// the constant is mirrored here.
@file:Suppress("FunctionName", "LocalVariableName")

package io.github.hagaletechnologies.coppa.sample

import com.sun.jna.Native
import com.sun.jna.Pointer
import com.sun.jna.Structure

/**
 * The result, state, event and reason constants of coppa.h (`COPPA_OK`,
 * `COPPA_NONE_PENDING`, `COPPA_ERR_*`, `COPPA_LINK_*`). The ABI version is
 * read at run time with `coppa_abi_version` instead (see [REQUIRED_ABI]).
 */
object CoppaConstants {
    const val COPPA_OK = 0
    const val COPPA_ERR_NULL_ARG = -1
    const val COPPA_ERR_INVALID_UTF8 = -2
    const val COPPA_ERR_CODEC = -3
    const val COPPA_ERR_POISONED = -4
    const val COPPA_ERR_PANIC = -5
    const val COPPA_ERR_INVALID_PARAM = -6
    const val COPPA_ERR_INVALID_STATE = -7
    const val COPPA_NONE_PENDING = 1
    const val COPPA_LINK_STATE_IDLE = 0
    const val COPPA_LINK_STATE_CONNECTING = 1
    const val COPPA_LINK_STATE_CONNECTED = 2
    const val COPPA_LINK_STATE_DISCONNECTING = 3
    const val COPPA_LINK_EVENT_CONNECTED = 1
    const val COPPA_LINK_EVENT_DISCONNECTED = 2
    const val COPPA_LINK_REASON_NONE = 0
    const val COPPA_LINK_REASON_LOCAL = 1
    const val COPPA_LINK_REASON_REMOTE = 2
    const val COPPA_LINK_REASON_TIMEOUT = 3
    const val COPPA_LINK_REASON_RETRIES_EXHAUSTED = 4
    const val COPPA_LINK_REASON_HANDSHAKE_FAILED = 5
    const val COPPA_LINK_REASON_CHANNEL_BUSY = 6
}

/** `coppa_config_t`: 32 bytes on a 64-bit process. */
@Structure.FieldOrder("sample_rate", "profile", "speed_level", "callsign")
class CoppaConfig : Structure() {
    @JvmField var sample_rate: Int = 0
    @JvmField var profile: String? = null
    @JvmField var speed_level: Byte = 0
    @JvmField var callsign: String? = null
}

/** `coppa_link_config_t`: 32 bytes on a 64-bit process. */
@Structure.FieldOrder("struct_size", "callsign", "profile", "speed_level", "turnaround_ms")
class CoppaLinkConfig : Structure() {
    @JvmField var struct_size: Int = 0
    @JvmField var callsign: String? = null
    @JvmField var profile: String? = null
    @JvmField var speed_level: Byte = 0
    @JvmField var turnaround_ms: Int = 0

    init {
        struct_size = size()
    }
}

/** `coppa_link_event_t`: 24 bytes. `remote` is a NUL-terminated callsign. */
@Structure.FieldOrder("kind", "reason", "remote")
class CoppaLinkEvent : Structure() {
    @JvmField var kind: Int = 0
    @JvmField var reason: Int = 0
    @JvmField var remote: ByteArray = ByteArray(16)

    /** The remote callsign, up to the first NUL. */
    fun remoteCallsign(): String {
        var n = 0
        while (n < remote.size && remote[n] != 0.toByte()) n++
        return String(remote, 0, n, Charsets.US_ASCII)
    }
}

/** `coppa_frame_t`: 40 bytes on a 64-bit process. */
@Structure.FieldOrder("payload", "payload_len", "snr_db", "cfo_hz", "speed_level", "seq")
class CoppaFrame : Structure() {
    @JvmField var payload: Pointer? = null
    @JvmField var payload_len: Long = 0
    @JvmField var snr_db: Float = 0f
    @JvmField var cfo_hz: Float = 0f
    @JvmField var speed_level: Byte = 0
    @JvmField var seq: Long = 0
}

/**
 * The C functions, bound with JNA direct mapping. Loading this object
 * refuses a 32-bit process, because `uintptr_t` is mapped to `Long`.
 */
object CoppaNative {
    const val SIXTY_FOUR_BIT_ONLY =
        "coppa: this sample supports 64-bit processes only (arm64-v8a, x86_64)"

    init {
        if (Native.POINTER_SIZE != 8) throw CoppaException(SIXTY_FOUR_BIT_ONLY)
        Native.register(CoppaNative::class.java, "coppa_ffi")
    }

    @JvmStatic external fun coppa_abi_version(): Int
    @JvmStatic external fun coppa_version(): String?
    @JvmStatic external fun coppa_last_error(): String?
    @JvmStatic external fun coppa_strerror(code: Int): String?

    @JvmStatic external fun coppa_engine_new_with(cfg: CoppaConfig): Pointer?
    @JvmStatic external fun coppa_engine_destroy(handlePtr: Pointer)
    @JvmStatic external fun coppa_encode_bytes(
        handle: Pointer,
        data: ByteArray,
        len: Long,
        outSamples: Pointer,
        outLen: Pointer,
    ): Int
    @JvmStatic external fun coppa_free_samples(samples: Pointer, len: Long)
    @JvmStatic external fun coppa_engine_feed_samples(handle: Pointer, samples: FloatArray, len: Long): Int
    @JvmStatic external fun coppa_next_frame(handle: Pointer, out: CoppaFrame): Int
    @JvmStatic external fun coppa_free_frame_payload(payload: Pointer?, len: Long)

    @JvmStatic external fun coppa_link_new(cfg: CoppaLinkConfig): Pointer?
    @JvmStatic external fun coppa_link_destroy(linkPtr: Pointer)
    @JvmStatic external fun coppa_link_listen(link: Pointer, on: Boolean): Int
    @JvmStatic external fun coppa_link_connect(link: Pointer, remote: String, nowMs: Long): Int
    @JvmStatic external fun coppa_link_send(link: Pointer, data: ByteArray, len: Long): Int
    @JvmStatic external fun coppa_link_disconnect(link: Pointer, nowMs: Long): Int
    @JvmStatic external fun coppa_link_process(
        link: Pointer,
        nowMs: Long,
        rx: Pointer,
        rxLen: Long,
        tx: Pointer,
        txLen: Long,
        txActive: Pointer,
    ): Int
    @JvmStatic external fun coppa_link_recv(link: Pointer, buf: ByteArray, cap: Long, outLen: Pointer): Int
    @JvmStatic external fun coppa_link_next_event(link: Pointer, out: CoppaLinkEvent): Int
    @JvmStatic external fun coppa_link_state(link: Pointer): Int
    @JvmStatic external fun coppa_link_pending(link: Pointer, outBytes: Pointer): Int
}
