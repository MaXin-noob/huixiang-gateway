package web.routes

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
import web.security.*
import web.routes.*

internal fun Route.rtcRoutes(access: Access) {
    /**
     * Web-only 直播：给这个标签页签一个只能进「本频道房间」的直播 token（厂商由 LIVE_PROVIDER 决定）。
     * LiveKit 返回 wss 地址 + JWT；火山引擎返回 appId + roomId + userId + AccessToken。
     * 密钥都只在服务端；观众和主播拿到的权限不同（主播可发布）。
     */
    post("/rtc/token") {
        if (!access.originAllowed(call)) {
            call.respond(HttpStatusCode.Forbidden, "origin not allowed")
            return@post
        }
        val session = call.fileSession()
        if (session == null) {
            call.respondText(
                """{"ok":false,"error":"会话已结束，刷新页面再连一次"}""",
                io.ktor.http.ContentType.Application.Json,
                HttpStatusCode.Unauthorized,
            )
            return@post
        }
        val body = try {
            Json.parse(call.receiveText()) as? Map<*, *>
        } catch (_: Exception) {
            null
        }
        val result = session.liveToken(body?.get("publish") == true)
        val json = if (result.ok) {
            // provider 决定前端用哪套 SDK：livekit 给 url，volcengine 给 appId/room/userId。
            val payload = linkedMapOf<String, Any?>("ok" to true, "provider" to result.provider)
            result.url?.let { payload["url"] = it }
            result.appId?.let { payload["appId"] = it }
            result.room?.let { payload["room"] = it }
            result.userId?.let { payload["userId"] = it }
            payload["token"] = result.token
            Json.write(payload)
        } else {
            Json.write(mapOf("ok" to false, "error" to result.error))
        }
        call.respondText(json, io.ktor.http.ContentType.Application.Json, HttpStatusCode.fromValue(result.status))
    }

    /**
     * 主播开始/停止推流的通知（媒体本身走 LiveKit，不经过这里）。
     * 网关只记下「谁在这个频道直播」，并广播给同频道的其他网页。
     */
    post("/rtc/state") {
        if (!access.originAllowed(call)) {
            call.respond(HttpStatusCode.Forbidden, "origin not allowed")
            return@post
        }
        val session = call.fileSession()
        if (session == null) {
            call.respondText(
                """{"ok":false,"error":"会话已结束，刷新页面再连一次"}""",
                io.ktor.http.ContentType.Application.Json,
                HttpStatusCode.Unauthorized,
            )
            return@post
        }
        val body = try {
            Json.parse(call.receiveText()) as? Map<*, *>
        } catch (_: Exception) {
            null
        }
        val active = body?.get("active") == true
        val error = if (active) session.webLiveStart() else {
            session.webLiveStop()
            null
        }
        if (error == null) {
            call.respondText("""{"ok":true}""", io.ktor.http.ContentType.Application.Json, HttpStatusCode.OK)
        } else {
            call.respondText(
                Json.write(mapOf("ok" to false, "error" to error)),
                io.ktor.http.ContentType.Application.Json,
                HttpStatusCode.Conflict,
            )
        }
    }
}
