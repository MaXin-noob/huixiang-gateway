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
import web.gatewayLog as log
import web.security.*
import web.routes.*

internal fun Route.webSocketRoute(access: Access, history: ChannelHistory, authStore: AuthStore?) {
    webSocket("/ws") {
        val ip = clientIp(call)
        if (!access.originAllowed(call)) {
            log.info("[$ip] refused: origin ${call.request.headers[HttpHeaders.Origin]}")
            close(CloseReason(CloseReason.Codes.VIOLATED_POLICY, "origin not allowed"))
            return@webSocket
        }
        if (!ConnectionLimiter.acquire(ip)) {
            close(CloseReason(CloseReason.Codes.TRY_AGAIN_LATER, "too many connections"))
            return@webSocket
        }
        val out = Channel<Frame>(capacity = 256)
        val sender = launch { for (f in out) send(f) }
        // 浏览器若带着「记住我」cookie，就在这里把它换成账号快照；过期或未知的 id 当没带处理。
        val cookieId = call.request.cookies[ACCOUNT_COOKIE]
        val remembered = cookieId
            ?.takeIf { RememberedAccounts.enabled }
            ?.let { id -> RememberedAccounts.get(id)?.let { id to it } }
        if (cookieId != null) {
            log.info("[$ip] account cookie ${if (remembered != null) "accepted" else "unknown/expired"}")
        }
        val session = WebSession(
            sink = object : WebSession.Sink {
                override fun text(json: String) {
                    out.trySend(Frame.Text(json))
                }

                override fun binary(bytes: ByteArray) {
                    // A full queue means this tab is not keeping up: dropping a voice frame is better than
                    // letting the delay grow.
                    out.trySend(Frame.Binary(true, bytes))
                }
            },
            // info 而不是 debug：连接、出错、每次串流的开合都在这里，出问题时这是唯一的现场
            log = { log.info("[$ip] $it") },
            history = history,
            remembered = remembered,
            isAccountBound = { username -> authStore.hasThirdPartyBinding(username) },
        )
        try {
            // The password travels in a message, not in the URL, so it stays out of proxy and server logs.
            if (access.token != null) {
                val first = withTimeoutOrNull(Limits.AUTH_MS) { incoming.receive() }
                if (first == null || !access.tokenMatches(tokenOf(first))) {
                    log.info("[$ip] refused: no valid token")
                    close(CloseReason(CloseReason.Codes.VIOLATED_POLICY, "unauthorized"))
                    return@webSocket
                }
                out.trySend(Frame.Text("""{"t":"ready"}"""))
            }
            // 口令这一关过了，才把 cookie 记住的登录接上。
            session.resumeRemembered()
            for (frame in incoming) {
                when (frame) {
                    is Frame.Text -> onText(session, frame.readText(), ip, access)
                    is Frame.Binary -> onBinary(session, frame.readBytes())
                    else -> {}
                }
            }
        } catch (e: Exception) {
            log.debug("[$ip] socket ended: ${e.message}")
        } finally {
            session.close()
            sender.cancel()
            ConnectionLimiter.release(ip)
        }
    }
}

/** The `token` field of an `auth` message, or null for anything else. */
private fun tokenOf(frame: Frame): String? {    val text = (frame as? Frame.Text)?.readText() ?: return null
    return try {
        val m = Json.parse(text) as? Map<*, *> ?: return null
        if (m["t"] != "auth") return null
        m["token"] as? String
    } catch (e: Exception) {
        null
    }
}
