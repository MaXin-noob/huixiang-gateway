package web.websocket

import tsproto.FileTransfer
import tsproto.Json
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpMethod
import io.ktor.http.HttpStatusCode
import io.ktor.server.application.Application
import io.ktor.server.application.ApplicationCall
import io.ktor.server.application.install
import io.ktor.server.engine.embeddedServer
import io.ktor.server.netty.Netty
import io.ktor.server.plugins.cors.routing.CORS
import io.ktor.server.plugins.origin
import io.ktor.server.request.contentLength
import io.ktor.server.request.path
import io.ktor.server.request.receive
import io.ktor.server.request.receiveStream
import io.ktor.server.request.receiveText
import io.ktor.server.response.header
import io.ktor.server.response.respond
import io.ktor.server.response.respondBytes
import io.ktor.server.response.respondFile
import io.ktor.server.response.respondText
import io.ktor.server.routing.delete
import io.ktor.server.routing.get
import io.ktor.server.routing.post
import io.ktor.server.routing.routing
import io.ktor.server.websocket.WebSockets
import io.ktor.server.websocket.webSocket
import io.ktor.websocket.CloseReason
import io.ktor.websocket.Frame
import io.ktor.websocket.close
import io.ktor.websocket.readBytes
import io.ktor.websocket.readText
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import org.slf4j.LoggerFactory
import java.io.File
import java.net.InetAddress
import java.net.URI
import java.security.MessageDigest
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicInteger
import io.ktor.server.routing.Route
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
