package web.websocket

import web.security.Limits

/** One atomic decision for global + per-IP limits, with an idempotent connection lease. */
internal object ConnectionLimiter {
    private val byIp = mutableMapOf<String, Int>()
    private var total = 0
    class Lease internal constructor(private val ip: String) : AutoCloseable {
        private var released = false
        override fun close(): Unit = synchronized(ConnectionLimiter) {
            if (released) return@synchronized
            released = true
            val remaining = (byIp[ip] ?: 1) - 1
            if (remaining == 0) byIp.remove(ip) else byIp[ip] = remaining
            total--
        }
    }
    @Synchronized fun acquire(ip: String): Lease? {
        val count = byIp[ip] ?: 0
        if (total >= Limits.TOTAL || count >= Limits.PER_IP) return null
        byIp[ip] = count + 1
        total++
        return Lease(ip)
    }
    @Synchronized fun active(): Int = total
}
