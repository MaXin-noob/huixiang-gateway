package web

import tsproto.FileTransfer
import web.websocket.ConnectionLimiter
import web.websocket.OutboundQueue
import java.lang.management.ManagementFactory
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong

/** Process-local, aggregate counters only; no public HTTP endpoint and no per-frame logging. */
internal object GatewayDiagnostics {
    data class Resources(
        val webSockets: Int, val sessions: Int, val tsConnections: Int,
        val activeTransfers: Int, val transferWaiters: Int, val pendingOperations: Int,
        val queuedListTasks: Int, val queuedBannerTasks: Int,
        val configuredListThreads: Int, val configuredBannerThreads: Int, val configuredPushThreads: Int,
        val jvmThreads: Int, val jvmPeakThreads: Int, val businessThreads: Map<String, Int>,
        val heapBytes: Long, val processCpuNanos: Long?, val processCpuLoad: Double?,
    )
    data class Totals(
        val queuePeak: Long, val maxVoiceWaitNanos: Long, val maxOrdinarySentWaitNanos: Long,
        val voiceEnqueued: Long, val voiceDequeued: Long, val expiredVoice: Long, val capacityVoice: Long,
        val clearedVoice: Long, val protectedFailures: Long, val slowDisconnects: Long,
        val timeouts: Long, val staleResults: Long, val releaseFailures: Long,
    )
    private val peak = AtomicLong()
    private val maxWait = AtomicLong()
    private val maxSentWait = AtomicLong()
    private val voiceIn = AtomicLong()
    private val voiceOut = AtomicLong()
    private val expired = AtomicLong()
    private val capacity = AtomicLong()
    private val cleared = AtomicLong()
    private val protectedFailures = AtomicLong()
    private val slow = AtomicLong()
    private val timeouts = AtomicLong()
    private val stale = AtomicLong()
    private val failures = AtomicLong()
    private val lastSummary = AtomicLong(Long.MIN_VALUE)
    private val lastCleanup = AtomicLong(Long.MIN_VALUE)

    fun totals() = Totals(peak.get(),maxWait.get(),maxSentWait.get(),voiceIn.get(),voiceOut.get(),expired.get(),capacity.get(),
        cleared.get(),protectedFailures.get(),slow.get(),timeouts.get(),stale.get(),failures.get())

    fun resources(): Resources {
        val sessions = WebSession.allSessions.toList()
        val threadBean = ManagementFactory.getThreadMXBean()
        val names = threadBean.getThreadInfo(threadBean.allThreadIds).filterNotNull().map { it.threadName }
        val prefixes = listOf("web-push","web-file-list","web-banner","web-account","web-account-side",
            "web-cloud-chat","web-cloud-chat-tick","ts-connection","ts-receive")
        val counts = prefixes.associateWith { 0 }.toMutableMap()
        for (name in names) {
            val prefix = prefixes.filter { name == it || name.startsWith("$it-") }.maxByOrNull { it.length } ?: continue
            counts[prefix] = counts.getValue(prefix) + 1
        }
        val cpu = ManagementFactory.getOperatingSystemMXBean() as? com.sun.management.OperatingSystemMXBean
        return Resources(ConnectionLimiter.active(),sessions.size,sessions.count { it.client != null },
            FileTransfer.globalActiveTransfers(),FileTransfer.globalPendingWaiters(),
            sessions.sumOf { it.pendingOperations.count()+it.pendingServerOps.size },
            sessions.sumOf { it.listPool.queue.size },sessions.sumOf { it.bannerPool.queue.size },
            sessions.sumOf { it.listPool.maximumPoolSize },sessions.sumOf { it.bannerPool.maximumPoolSize },sessions.size,
            threadBean.threadCount,threadBean.peakThreadCount,counts,
            ManagementFactory.getMemoryMXBean().heapMemoryUsage.used,
            cpu?.processCpuTime?.takeIf { it >= 0L },cpu?.processCpuLoad?.takeIf { it >= 0.0 })
    }

    private fun allow(last: AtomicLong): Boolean {
        val now = System.nanoTime()
        while (true) {
            val old=last.get()
            if (old != Long.MIN_VALUE && now-old < TimeUnit.SECONDS.toNanos(10)) return false
            if (last.compareAndSet(old,now)) return true
        }
    }

    fun cleanupWarning(stage: String, kind: String) {
        if (allow(lastCleanup)) gatewayLog.warn("gateway cleanup failed: stage=$stage exception=$kind")
    }

    fun recordClosed(queue: OutboundQueue.Stats, operationTimeouts: Long, staleResults: Long, releaseFailures: Long) {
        peak.accumulateAndGet(queue.peak.toLong(), ::maxOf)
        maxWait.accumulateAndGet(queue.maximumWaitNanos, ::maxOf)
        maxSentWait.accumulateAndGet(queue.maximumOrdinarySentWaitNanos, ::maxOf)
        voiceIn.addAndGet(queue.voiceEnqueued); voiceOut.addAndGet(queue.voiceDequeued)
        expired.addAndGet(queue.expiredDrops); capacity.addAndGet(queue.capacityDrops)
        cleared.addAndGet(queue.clearedVoice)
        protectedFailures.addAndGet(queue.protectedFailures); slow.addAndGet(queue.slowDisconnects)
        timeouts.addAndGet(operationTimeouts); stale.addAndGet(staleResults); failures.addAndGet(releaseFailures)
        if (queue.expiredDrops + queue.capacityDrops + queue.protectedFailures + operationTimeouts + staleResults + releaseFailures > 0 && allow(lastSummary)) {
            gatewayLog.info("gateway session anomaly: queuePeak=${queue.peak} voiceWaitMs=${TimeUnit.NANOSECONDS.toMillis(queue.maximumWaitNanos)} " +
                "voiceEnqueued=${queue.voiceEnqueued} voiceDequeued=${queue.voiceDequeued} expired=${queue.expiredDrops} capacity=${queue.capacityDrops} " +
                "protectedFailures=${queue.protectedFailures} slow=${queue.slowDisconnects} opTimeouts=$operationTimeouts stale=$staleResults releasesFailed=$releaseFailures " +
                "activeWs=${ConnectionLimiter.active()} activeSessions=${WebSession.allSessions.size} totals=${totals()}")
        }
    }
}

