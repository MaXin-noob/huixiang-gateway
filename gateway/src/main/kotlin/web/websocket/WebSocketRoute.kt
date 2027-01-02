package web.websocket

import tsproto.Json
import io.ktor.http.HttpHeaders
import io.ktor.server.plugins.origin
import io.ktor.server.request.receive
import io.ktor.server.routing.get
import io.ktor.server.websocket.webSocket
import io.ktor.websocket.CloseReason
import io.ktor.websocket.Frame
import io.ktor.websocket.close
import io.ktor.websocket.readBytes
import io.ktor.websocket.readText
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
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
        val lease = ConnectionLimiter.acquire(ip)
        if (lease == null) {
            close(CloseReason(CloseReason.Codes.TRY_AGAIN_LATER, "too many connections"))
            return@webSocket
        }
        val out = OutboundQueue()
        var pump: OutboundPump? = null
        var ownedSession: WebSession? = null
        try {
            pump = startOutbound(out, { frame -> send(frame) }) { writerStopped ->
                var closeSent = false
                try {
                    if (writerStopped) {
                        closeSent = withTimeoutOrNull(1000) {
                            close(CloseReason(CloseReason.Codes.TRY_AGAIN_LATER, "slow consumer"))
                            true
                        } ?: false
                    }
                } finally {
                    // If the network writer cannot even send a close frame, abort this session rather than wait.
                    incoming.cancel(CancellationException("slow consumer"))
                    if (!closeSent) this@webSocket.cancel(CancellationException("slow consumer"))
                }
            }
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
                        out.text(json)
                    }

                    override fun binary(bytes: ByteArray) { out.binary(bytes) }
                    override fun resetVoice() { out.resetVoice() }
                },
                // info 而不是 debug：连接、出错、每次串流的开合都在这里，出问题时这是唯一的现场
                log = { log.info("[$ip] $it") },
                history = history,
                remembered = remembered,
                isAccountBound = { username -> authStore.hasThirdPartyBinding(username) },
            ).also { ownedSession = it }
            // The password travels in a message, not in the URL, so it stays out of proxy and server logs.
            if (access.token != null) {
                val first = withTimeoutOrNull(Limits.AUTH_MS) { incoming.receive() }
                if (first == null || !access.tokenMatches(tokenOf(first))) {
                    log.info("[$ip] refused: no valid token")
                    close(CloseReason(CloseReason.Codes.VIOLATED_POLICY, "unauthorized"))
                    return@webSocket
                }
                out.text("""{"t":"ready"}""")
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
            log.debug("socket ended: ${e.javaClass.simpleName}")
        } finally {
            try { ownedSession?.close() } finally {
                out.close()
                pump?.cancel()
                lease.close()
                val lifecycle = ownedSession?.lifecycle
                GatewayDiagnostics.recordClosed(out.stats(), lifecycle?.operationTimeouts?.get() ?: 0,
                    lifecycle?.staleResults?.get() ?: 0, lifecycle?.releaseFailures?.get() ?: 0)
            }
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
