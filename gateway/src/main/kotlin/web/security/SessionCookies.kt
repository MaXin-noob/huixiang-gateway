package web.security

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

/**
 * The cookie that lets a browser come back to a signed-in account.
 *
 * It holds a random id, never a myTeamSpeak token, and it is HttpOnly so no script — not this app's, not an
 * injected one — can read it. The session it names lives in [RememberedAccounts], in this process's memory.
 *
 * 分域部署后它由网关域（ts.server.xinmouren.cn）种下、host-only；ts.xinmouren.cn 与 ts.server.xinmouren.cn
 * 同属 xinmouren.cn（same-site），SameSite=Lax 下仍会随 credentials: 'include' 的跨域请求带上。
 */
internal const val ACCOUNT_COOKIE = "huixiang_account"

/** Cookie syntax is strict; an id is 48 hex characters, so anything outside this alphabet is not ours. */
internal fun validResumeId(id: String): Boolean =
    id.length in 8..64 && id.all { it in '0'..'9' || it in 'a'..'z' || it in 'A'..'Z' }

/** Behind Nginx the socket is plain HTTP; the header is what says the browser saw HTTPS. */
private fun isSecure(call: ApplicationCall): Boolean =
    call.request.origin.scheme == "https" ||
        call.request.headers["X-Forwarded-Proto"]?.equals("https", ignoreCase = true) == true

internal fun accountCookie(call: ApplicationCall, id: String, maxAgeSeconds: Long): String =
    "$ACCOUNT_COOKIE=$id; Path=/; HttpOnly; SameSite=Lax; Max-Age=$maxAgeSeconds" +
        if (isSecure(call)) "; Secure" else ""

internal fun forgottenAccountCookie(call: ApplicationCall): String =
    "$ACCOUNT_COOKIE=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0" + if (isSecure(call)) "; Secure" else ""
/**
 * 当前请求对应的 myTS 账号名：带了 X-File-Token 就只认该标签页会话（与头像接口一致），
 * 否则退回 huixiang_account cookie 背后的记住登录快照。
 */
internal fun ApplicationCall.currentMytsUsername(): String? {
    val fileToken = request.headers[FILE_TOKEN]
    if (fileToken != null) {
        val session = fileToken.takeIf { it.length in 16..64 }?.let { WebSession.byFile(it) } ?: return null
        return session.accountUsername()
    }
    val cookie = request.cookies[ACCOUNT_COOKIE] ?: return null
    if (!validResumeId(cookie)) return null
    return RememberedAccounts.get(cookie)?.username?.takeIf { it.isNotBlank() }
}

/**
 * 当前 myTS 账号名是否已存在 GitHub 或 QQ/微信绑定；用于 logout 时决定是否保留 myTS token，
 * 避免绑定快照里的 token 被主动吊销。
 */
internal fun AuthStore?.hasThirdPartyBinding(username: String): Boolean {
    val store = this ?: return false
    if (username.isBlank()) return false
    return try {
        store.findBindingByMytsUsername(username) != null ||
            store.findMapayBindingsByMytsUsername(username).isNotEmpty()
    } catch (_: Exception) {
        false
    }
}
