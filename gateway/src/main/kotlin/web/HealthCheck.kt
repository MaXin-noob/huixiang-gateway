package web

import tsproto.Json
import java.net.URI
import java.net.http.HttpClient
import java.net.http.WebSocket
import java.time.Duration
import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.CompletionStage
import java.util.concurrent.TimeUnit
import kotlin.system.exitProcess

/** A lightweight business probe, not a restart mechanism. Three new connections sample event loops;
 * a successful probe cannot guarantee every event loop is healthy. */
fun main() {
    val port = System.getenv("PORT")?.takeIf { it.isNotBlank() } ?: "8080"
    val token = System.getenv("ACCESS_TOKEN")?.takeIf { it.isNotBlank() }
    val ok = checkGatewayHealth(URI.create("ws://127.0.0.1:$port/ws"), token)
    if (!ok) System.err.println("health check failed: websocket business probe")
    exitProcess(if (ok) 0 else 1)
}

internal fun checkGatewayHealth(uri: URI, token: String?, deadlineMillis: Long = 8000): Boolean {
    val deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(deadlineMillis)
    fun remaining() = (deadline - System.nanoTime()).coerceAtLeast(1L)
    val client = HttpClient.newBuilder().connectTimeout(Duration.ofNanos(remaining())).build()
    return try {
        repeat(3) {
            val id = UUID.randomUUID().toString()
            val result = CompletableFuture<Boolean>()
            val closed = CompletableFuture<Unit>()
            val listener = object : WebSocket.Listener {
                private val text = StringBuilder()
                private var authenticated = token == null
                private fun send(ws: WebSocket, value: Map<String, Any?>) {
                    ws.sendText(Json.write(value), true).whenComplete { _, error ->
                        if (error != null) result.complete(false)
                    }
                }
                private fun ping(ws: WebSocket) = send(ws, mapOf("t" to "ping", "v" to id))
                override fun onOpen(ws: WebSocket) {
                    ws.request(1)
                    if (authenticated) ping(ws) else send(ws, mapOf("t" to "auth", "token" to token))
                }
                override fun onText(ws: WebSocket, data: CharSequence, last: Boolean): CompletionStage<*>? {
                    if (text.length + data.length > 65536) { result.complete(false); return null }
                    text.append(data)
                    if (last) {
                        val message = runCatching { Json.parse(text.toString()) as? Map<*, *> }.getOrNull()
                        text.setLength(0)
                        when {
                            message == null -> result.complete(false)
                            !authenticated && message["t"] == "ready" -> { authenticated = true; ping(ws) }
                            !authenticated && message["t"] in setOf("error", "authError") -> result.complete(false)
                            authenticated && message["t"] == "pong" && message["v"] == id -> result.complete(true)
                        }
                    }
                    ws.request(1)
                    return null
                }
                override fun onError(ws: WebSocket, error: Throwable) {
                    result.complete(false)
                    closed.complete(Unit)
                }
                override fun onClose(ws: WebSocket, statusCode: Int, reason: String): CompletionStage<*>? {
                    result.complete(false)
                    closed.complete(Unit)
                    return null
                }
            }
            var ws: WebSocket? = null
            val opening = client.newWebSocketBuilder().connectTimeout(Duration.ofNanos(remaining())).buildAsync(uri, listener)
            try {
                ws = opening.get(remaining(), TimeUnit.NANOSECONDS)
                if (!result.get(remaining(), TimeUnit.NANOSECONDS)) return false
                ws.sendClose(WebSocket.NORMAL_CLOSURE, "health check").get(remaining(), TimeUnit.NANOSECONDS)
                closed.get(remaining(), TimeUnit.NANOSECONDS)
            } finally {
                if (ws == null) {
                    opening.whenComplete { late, _ -> late?.abort() }
                    opening.cancel(true)
                } else ws.abort()
            }
        }
        true
    } catch (_: Exception) {
        false
    }
}
