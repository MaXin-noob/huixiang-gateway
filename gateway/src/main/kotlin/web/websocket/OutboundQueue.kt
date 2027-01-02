package web.websocket

import io.ktor.websocket.Frame
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/** One bounded FIFO, with protected control/stop frames and evictable ordinary voice. Producers never suspend. */
internal class OutboundQueue(
    private val capacity: Int = 256,
    private val clock: () -> Long = System::nanoTime,
) {
    private data class Entry(val frame: Frame, val ordinary: Boolean, val speaker: Int?, val at: Long)
    enum class Offer { ACCEPTED, DROPPED_VOICE, SLOW, CLOSED }
    data class Stats(
        val size: Int, val peak: Int, val ordinary: Int, val capacityDrops: Long,
        val clearedVoice: Long, val protectedFailures: Long, val slowDisconnects: Long,
        val voiceEnqueued: Long, val voiceDequeued: Long, val maximumWaitNanos: Long,
    )

    private val entries = ArrayDeque<Entry>()
    private val wake = Channel<Unit>(Channel.CONFLATED)
    private val slow = CompletableDeferred<Unit>()
    private var closed = false
    private var peak = 0
    private var capacityDrops = 0L
    private var clearedVoice = 0L
    private var protectedFailures = 0L
    private var slowDisconnects = 0L
    private var voiceEnqueued = 0L
    private var voiceDequeued = 0L
    private var maximumWaitNanos = 0L

    fun text(json: String): Offer = offer(Entry(Frame.Text(json), false, null, clock()))

    fun binary(bytes: ByteArray): Offer {
        val speaker = if (bytes.size >= 4 && bytes[0].toInt() == 2)
            ((bytes[2].toInt() and 255) shl 8) or (bytes[3].toInt() and 255) else null
        // A stop frame (exactly 4 bytes) is protected, even when its speaker has no queued ordinary audio.
        return offer(Entry(Frame.Binary(true, bytes), speaker != null && bytes.size > 4, speaker, clock()))
    }

    @Synchronized
    private fun offer(entry: Entry): Offer {
        if (closed) return Offer.CLOSED
        if (entries.size >= capacity && !evictOldestVoice()) {
            if (entry.ordinary) {
                capacityDrops++
                return Offer.DROPPED_VOICE
            }
            // No protected frame can safely be discarded. Abort this connection, rather than pretend it is healthy.
            protectedFailures++
            slowDisconnects++
            closed = true
            entries.clear()
            slow.complete(Unit)
            wake.close()
            return Offer.SLOW
        }
        entries.addLast(entry)
        if (entry.speaker != null) voiceEnqueued++
        peak = maxOf(peak, entries.size)
        wake.trySend(Unit)
        return Offer.ACCEPTED
    }

    private fun evictOldestVoice(): Boolean {
        val index = entries.indexOfFirst { it.ordinary }
        if (index < 0) return false
        entries.removeAt(index)
        capacityDrops++
        return true
    }

    @Synchronized
    private fun poll(): Frame? {
        if (closed || entries.isEmpty()) return null
        val first = entries.removeFirst()
        if (first.speaker != null) {
            voiceDequeued++
            maximumWaitNanos = maxOf(maximumWaitNanos, (clock() - first.at).coerceAtLeast(0))
        }
        return first.frame
    }

    suspend fun take(): Frame? {
        while (true) {
            poll()?.let { return it }
            if (wake.receiveCatching().isClosed) return null
        }
    }

    suspend fun awaitSlow() { slow.await() }

    /** Invalidate voice and stop frames from the old TS connection, never discard protected control messages. */
    @Synchronized
    fun resetVoice() {
        val before = entries.size
        entries.removeAll { it.speaker != null }
        clearedVoice += before - entries.size
    }

    @Synchronized
    fun close() {
        closed = true
        entries.clear()
        wake.close()
    }

    @Synchronized
    fun stats() = Stats(entries.size, peak, entries.count { it.ordinary }, capacityDrops,
        clearedVoice, protectedFailures, slowDisconnects, voiceEnqueued, voiceDequeued, maximumWaitNanos)
}

/** Single writer. Slow overflow wakes a separate cancellation watcher even if send is suspended. */
internal class OutboundPump(private val sender: Job, private val watcher: Job) {
    fun cancel() { watcher.cancel(); sender.cancel() }
}

internal fun CoroutineScope.startOutbound(
    out: OutboundQueue,
    send: suspend (Frame) -> Unit,
    closeSlow: suspend (writerStopped: Boolean) -> Unit,
): OutboundPump {
    val sender = launch { while (true) send(out.take() ?: break) }
    val watcher = launch {
        out.awaitSlow()
        sender.cancel()
        val stopped = withTimeoutOrNull(1000) { sender.join(); true } ?: false
        closeSlow(stopped)
    }
    return OutboundPump(sender,watcher)
}

