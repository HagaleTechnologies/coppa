package io.github.hagaletechnologies.coppa.sample

import java.util.concurrent.atomic.AtomicLong

/**
 * A single-producer, single-consumer ring of float samples, each with a
 * transmit flag. One thread writes and one other thread reads; neither
 * blocks, locks or allocates. Positions are running counts, published with
 * release/acquire ordering (AtomicLong lazySet/get).
 */
class SpscRing(val capacity: Int) {
    init {
        require(capacity > 0) { "capacity must be positive" }
    }

    private val samples = FloatArray(capacity)
    private val flags = BooleanArray(capacity)
    private val head = AtomicLong(0) // next sample to read; written by the reader
    private val tail = AtomicLong(0) // next sample to write; written by the writer

    /** Set by [read]: whether any sample it returned carried the flag. Reader thread only. */
    @Volatile
    var lastReadFlagged: Boolean = false
        private set

    /** Samples the reader can take now. */
    fun readable(): Int = (tail.get() - head.get()).toInt()

    /** Free space the writer can fill now. */
    fun writable(): Int = capacity - readable()

    /**
     * Append up to [n] samples from [src] at [srcOff]; the first [flagged] of
     * them carry the flag. Returns how many were written (all or nothing is
     * not promised: the writer checks [writable] first when it needs that).
     */
    fun write(src: FloatArray, srcOff: Int, n: Int, flagged: Int = 0): Int {
        val t = tail.get()
        val free = capacity - (t - head.get()).toInt()
        val count = if (n < free) n else free
        var i = 0
        while (i < count) {
            val slot = ((t + i) % capacity).toInt()
            samples[slot] = src[srcOff + i]
            flags[slot] = i < flagged
            i++
        }
        tail.lazySet(t + count)
        return count
    }

    /** Append [n] silent, unflagged samples. Returns how many were written. */
    fun writeSilence(n: Int): Int {
        val t = tail.get()
        val free = capacity - (t - head.get()).toInt()
        val count = if (n < free) n else free
        var i = 0
        while (i < count) {
            val slot = ((t + i) % capacity).toInt()
            samples[slot] = 0f
            flags[slot] = false
            i++
        }
        tail.lazySet(t + count)
        return count
    }

    /** Take up to [n] samples into [dst] at [dstOff]. Returns how many were read. */
    fun read(dst: FloatArray, dstOff: Int, n: Int): Int {
        val h = head.get()
        val avail = (tail.get() - h).toInt()
        val count = if (n < avail) n else avail
        var any = false
        var i = 0
        while (i < count) {
            val slot = ((h + i) % capacity).toInt()
            dst[dstOff + i] = samples[slot]
            if (flags[slot]) any = true
            i++
        }
        head.lazySet(h + count)
        lastReadFlagged = any
        return count
    }
}
