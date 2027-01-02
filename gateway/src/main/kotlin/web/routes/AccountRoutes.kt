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

internal fun Route.accountRoutes(access: Access) {
    /** Upload the signed-in account's online avatar. The browser already made it a <=320 px PNG. */
    post("/account/avatar") {
        if (!access.originAllowed(call)) {
            call.respond(HttpStatusCode.Forbidden, "origin not allowed")
            return@post
        }
        val session = call.fileSession()
        if (session == null) {
            call.respond(HttpStatusCode.Unauthorized, "会话已结束，刷新页面再连一次")
            return@post
        }
        val length = call.request.contentLength()
        if (length == null || length <= 0) {
            call.respond(HttpStatusCode.LengthRequired, "缺少图片内容")
            return@post
        }
        if (length > AccountSession.MAX_AVATAR_BYTES) {
            call.respond(HttpStatusCode.PayloadTooLarge, "头像文件太大")
            return@post
        }
        val bytes = call.receive<ByteArray>()
        if (bytes.size > AccountSession.MAX_AVATAR_BYTES) {
            call.respond(HttpStatusCode.PayloadTooLarge, "头像文件太大")
            return@post
        }
        val error = withContext(Dispatchers.IO) { session.accountSetAvatar(bytes) }
        if (error == null) call.respondText("ok")
        else call.respond(HttpStatusCode.BadRequest, AccountSession.avatarErrorText(error))
    }

    delete("/account/avatar") {
        if (!access.originAllowed(call)) {
            call.respond(HttpStatusCode.Forbidden, "origin not allowed")
            return@delete
        }
        val session = call.fileSession()
        if (session == null) {
            call.respond(HttpStatusCode.Unauthorized, "会话已结束，刷新页面再连一次")
            return@delete
        }
        val error = withContext(Dispatchers.IO) { session.accountRemoveAvatar() }
        if (error == null) call.respond(HttpStatusCode.NoContent)
        else call.respond(HttpStatusCode.BadRequest, AccountSession.avatarErrorText(error))
    }

    /**
     * 把「记住我」的 id 换成 HttpOnly cookie。只认网关自己刚发出去、还没过期的 id，其余一概拒绝：
     * 这个端点不能让任何人凭空拿到一个登录 cookie。
     */
    post("/account/resume") {
        if (!access.originAllowed(call)) {
            call.respond(HttpStatusCode.Forbidden, "origin not allowed")
            return@post
        }
        if (!RememberedAccounts.enabled) {
            call.respond(HttpStatusCode.NotFound, "登录记忆已关闭")
            return@post
        }
        val id = call.receiveText().trim()
        if (!validResumeId(id) || !RememberedAccounts.contains(id)) {
            call.respond(HttpStatusCode.NotFound, "登录已过期")
            return@post
        }
        call.response.headers.append(
            HttpHeaders.SetCookie,
            accountCookie(call, id, RememberedAccounts.ttlSeconds),
        )
        call.respond(HttpStatusCode.NoContent)
    }

    /** 显式退出登录：忘掉 cookie 指向的会话，并让浏览器删掉 cookie。 */
    delete("/account/resume") {
        if (!access.originAllowed(call)) {
            call.respond(HttpStatusCode.Forbidden, "origin not allowed")
            return@delete
        }
        call.request.cookies[ACCOUNT_COOKIE]?.let { RememberedAccounts.drop(it) }
        call.response.headers.append(HttpHeaders.SetCookie, forgottenAccountCookie(call))
        call.respond(HttpStatusCode.NoContent)
    }
}
