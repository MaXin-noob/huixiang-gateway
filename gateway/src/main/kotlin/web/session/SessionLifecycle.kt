package web.session

import tsproto.FileTransfer
import tsproto.TsClient
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong

/** Per-tab connection identity and resource cleanup coordinator. Mutations are under the WebSession monitor. */
internal class SessionLifecycle(private val log: (String) -> Unit) {
    data class Lease(val generation: Long, val client: TsClient?, val transfer: FileTransfer?)
    @Volatile var generation = 0L
        private set
    @Volatile var closed = false
        private set
    val staleResults = AtomicLong()
    val releaseFailures = AtomicLong()
    val operationTimeouts = AtomicLong()

    fun invalidate() { generation++ }
    fun beginClose(): Boolean {
        if (closed) return false
        closed = true
        return true
    }
    fun lease(client: TsClient?, transfer: FileTransfer?) = Lease(generation, client, transfer)
    fun matches(lease: Lease, client: TsClient?, transfer: FileTransfer?): Boolean =
        !closed && lease.generation == generation && lease.client === client && lease.transfer === transfer

    /** A failed cleanup step cannot prevent later steps. Never log potentially sensitive exception messages. */
    fun release(stage: String, block: () -> Unit) {
        try { block() } catch (e: Exception) {
            val count = releaseFailures.incrementAndGet()
            if (count == 1L || count % 100L == 0L) log("cleanup stage=$stage error=${e.javaClass.simpleName} count=$count")
        }
    }
    fun releaseConnection(client: TsClient?, transfer: FileTransfer?) {
        release("file-transfer") { transfer?.onDisconnected() }
        release("ts-client") { client?.close() }
    }

    companion object {
        fun pool(threads: Int, capacity: Int, name: String): ThreadPoolExecutor =
            ThreadPoolExecutor(threads, threads, 0L, TimeUnit.MILLISECONDS, ArrayBlockingQueue(capacity),
                { r -> Thread(r, name).apply { isDaemon = true } }, ThreadPoolExecutor.AbortPolicy())
    }
}

