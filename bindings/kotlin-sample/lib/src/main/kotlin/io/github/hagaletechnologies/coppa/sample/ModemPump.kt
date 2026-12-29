package io.github.hagaletechnologies.coppa.sample

import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.Semaphore
import java.util.concurrent.TimeUnit

/**
 * Keeps coppa off the audio thread. Call [stop] before closing the link: the
 * worker may be inside `coppa_link_process` until then.
 *
 * - [audioCallback] never calls coppa. It copies the captured samples into
 *   the RX ring, signals the worker and copies the TX ring into the output.
 *   Ring overflow and underflow are counted, never waited on.
 * - The worker thread is the only caller of the link's `process`,
 *   `connect` and `disconnect`. Its clock is the audio clock: blocks
 *   processed times 20 ms, so the `now_ms` a link receives never decreases.
 * - [connect] and [disconnect] queue their call for the worker.
 * - `send`, `recv`, `nextEvent`, `state` and `pending` take no clock: call
 *   them on the [CoppaLink] directly, from any thread but the audio thread.
 * - The TX ring starts with [prefillBlocks] silent blocks (120 ms by
 *   default), so the worker may stall that long before a callback finds no
 *   audio. Each block adds 20 ms of delay each way.
 */
class ModemPump(
    private val link: LinkDriver,
    val prefillBlocks: Int = 6,
    capacityBlocks: Int = 16,
    val blockFrames: Int = 960,
    maxRecordedCalls: Int = 1 shl 16,
) {
    init {
        require(prefillBlocks in 0 until capacityBlocks) { "prefillBlocks must be below capacityBlocks" }
    }

    private sealed class Command {
        class Connect(val remote: String) : Command()

        object Disconnect : Command()
    }

    private val rxRing = SpscRing(capacityBlocks * blockFrames)
    private val txRing = SpscRing(capacityBlocks * blockFrames)
    private val wake = Semaphore(0)
    private val commands = ConcurrentLinkedQueue<Command>()
    private val rxBlock = FloatArray(blockFrames)
    private val txBlock = FloatArray(blockFrames)
    private var samplesProcessed = 0L

    @Volatile private var running = false
    private var worker: Thread? = null

    /** The audio clock in ms: blocks processed times 20 ms. Written by the worker. */
    @Volatile var clockMs: Long = 0
        private set

    /** Callbacks so far. Written by the audio thread only. */
    @Volatile var callbacks: Long = 0
        private set

    /** Callbacks that found fewer TX samples than they needed. */
    @Volatile var lateCallbacks: Long = 0
        private set

    /** Callbacks whose input did not fit in the RX ring (input dropped). */
    @Volatile var droppedCallbacks: Long = 0
        private set

    /** Blocks whose TX output did not fit in the TX ring. Written by the worker. */
    @Volatile var txOverflows: Long = 0
        private set

    /** The worker's failure, if a link call threw; the worker stops then. */
    @Volatile var failure: Throwable? = null
        private set

    /** Duration of each `process` call, ns, for the first [maxRecordedCalls] calls. */
    val workerNanos = LongArray(maxRecordedCalls)

    /** `process` calls made. */
    @Volatile var workerCalls: Long = 0
        private set

    init {
        txRing.writeSilence(prefillBlocks * blockFrames)
    }

    /** Start the worker thread. */
    fun start() {
        check(worker == null) { "already started" }
        running = true
        val t = Thread(::workerLoop, "coppa-modem-worker")
        t.isDaemon = true
        t.priority = Thread.MAX_PRIORITY
        worker = t
        t.start()
    }

    /**
     * Stop the worker and wait for it to end. It waits even if the calling
     * thread is interrupted, because until the worker ends it may be inside
     * `coppa_link_process`; the interrupt stays set for the caller.
     */
    fun stop() {
        running = false
        wake.release()
        worker?.let(::joinUninterruptibly)
        worker = null
    }

    /** Queue a connect; the worker runs it with its audio clock before its next block. */
    fun connect(remote: String) {
        commands.add(Command.Connect(remote))
    }

    /** Queue a disconnect; the worker runs it with its audio clock before its next block. */
    fun disconnect() {
        commands.add(Command.Disconnect)
    }

    /**
     * The audio I/O callback: 48 kHz mono float, any [frames] count. Makes no
     * coppa call, takes no lock and allocates nothing. Returns true while the
     * transmitter should be keyed.
     */
    fun audioCallback(input: FloatArray, output: FloatArray, frames: Int): Boolean {
        callbacks++
        if (rxRing.writable() >= frames) {
            rxRing.write(input, 0, frames)
        } else {
            droppedCallbacks++
        }
        wake.release()
        val got = txRing.read(output, 0, frames)
        val key = txRing.lastReadFlagged
        if (got < frames) {
            lateCallbacks++
            output.fill(0f, got, frames)
        }
        return key
    }

    private fun runCommands() {
        while (true) {
            when (val c = commands.poll() ?: return) {
                is Command.Connect -> link.connect(c.remote, clockMs)
                Command.Disconnect -> link.disconnect(clockMs)
            }
        }
    }

    private fun workerLoop() {
        try {
            while (running) {
                wake.tryAcquire(50, TimeUnit.MILLISECONDS)
                while (running && rxRing.readable() >= blockFrames) {
                    runCommands()
                    rxRing.read(rxBlock, 0, blockFrames)
                    val t0 = System.nanoTime()
                    val active = link.process(clockMs, rxBlock, txBlock, blockFrames)
                    val dt = System.nanoTime() - t0
                    val n = workerCalls
                    if (n < workerNanos.size) workerNanos[n.toInt()] = dt
                    workerCalls = n + 1
                    if (txRing.writable() >= blockFrames) {
                        txRing.write(txBlock, 0, blockFrames, active)
                    } else {
                        txOverflows++
                    }
                    // From the sample count, not a rounded per-block step, so a
                    // block length that is not a whole number of ms keeps time.
                    samplesProcessed += blockFrames
                    clockMs = samplesProcessed * 1000 / 48_000
                }
            }
        } catch (e: InterruptedException) {
            Thread.currentThread().interrupt()
        } catch (e: Throwable) {
            failure = e
        }
    }
}

/**
 * Wait for [thread] to end, even if the calling thread is interrupted
 * meanwhile. The interrupt stays set for the caller.
 */
internal fun joinUninterruptibly(thread: Thread) {
    var interrupted = false
    while (true) {
        try {
            thread.join()
            break
        } catch (e: InterruptedException) {
            interrupted = true
        }
    }
    if (interrupted) Thread.currentThread().interrupt()
}
