package web.websocket

import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicInteger
import web.*
import web.security.Limits

internal object ConnectionLimiter {
    private val openTotal = AtomicInteger(0)
    private val openPerIp = ConcurrentHashMap<String, AtomicInteger>()
    
    fun acquire(ip: String): Boolean {
        if (openTotal.incrementAndGet() > Limits.TOTAL) {
            openTotal.decrementAndGet()
            return false
        }
        val n = openPerIp.computeIfAbsent(ip) { AtomicInteger(0) }
        if (n.incrementAndGet() > Limits.PER_IP) {
            n.decrementAndGet()
            openTotal.decrementAndGet()
            return false
        }
        return true
    }
    
    fun release(ip: String) {
        openTotal.decrementAndGet()
        openPerIp[ip]?.let { if (it.decrementAndGet() <= 0) openPerIp.remove(ip, it) }
    }
    
}
