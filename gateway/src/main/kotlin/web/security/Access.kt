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

object Limits {
    /** Nobody needs more than a handful of tabs, and each one is a UDP socket plus a thread. */
    const val PER_IP = 4
    const val TOTAL = 96

    /** A TeamSpeak host name, IPv4 or bracketed IPv6: nothing clever gets past this. */
    val HOST = Regex("""^[A-Za-z0-9._-]{1,253}$|^\[[0-9A-Fa-f:.]{2,45}]$|^\d{1,3}(\.\d{1,3}){3}$""")

    /** The most a tab may send in one frame: a text message or one voice frame, nothing larger. */
    const val FRAME = 64 * 1024

    /** How long a new socket may stay unauthenticated before it is dropped. */
    const val AUTH_MS = 5_000L
}

/**
 * Who may use this gateway at all.
 *
 * Two checks, and they stop different people:
 *
 * · **Origin.** A browser sets this header itself and page script cannot change it, so an allow-list keeps every
 *   other site from opening a socket here inside its visitors' browsers. WebSocket has no same-origin policy of
 *   its own, so without this check any page on the internet could borrow a visitor's network to reach this box.
 *
 * · **Token.** An origin check does nothing against `curl`. A shared password does. It is compared in constant
 *   time and it lives in the server's environment, never in the bundle, so reading the front end does not reveal it.
 *
 * Neither is a login. Anyone who has the token may use the gateway as themselves; if it needs to be per-person,
 * that is an account system, not a token.
 */
class Access(
    val origins: Set<String>,
    val token: String?,
    allowedInternalHosts: Set<String> = emptySet(),
) {

    /**
     * 默认把解析到内网/回环的 TeamSpeak 主机当成 SSRF 拒绝；这里只保存显式放行的确切主机名。
     * 配置和入参都做首尾去空白、转小写；不做任何通配或后缀匹配。
     */
    val allowedInternalHosts: Set<String> = allowedInternalHosts
        .map(::normalizeInternalHost)
        .filter { it.isNotEmpty() }
        .toSet()

    /** Same-origin requests and non-browser clients (no `Origin` at all) reach the token check instead. */
    fun originAllowed(call: ApplicationCall): Boolean {
        val origin = call.request.headers[HttpHeaders.Origin]?.trim()?.trimEnd('/') ?: return true
        if (origins.contains(origin)) return true
        val host = call.request.headers[HttpHeaders.Host]?.substringBefore(':') ?: return false
        return try {
            URI(origin).host?.equals(host, ignoreCase = true) == true
        } catch (e: Exception) {
            false
        }
    }

    /** SSRF 白名单：只有规范化后精确命中的主机才跳过 isInternal 的内网拒绝。 */
    fun allowsInternalHost(host: String): Boolean =
        normalizeInternalHost(host) in allowedInternalHosts

    /** Constant-time, so a wrong guess costs the same as a right one right up to the last byte. */
    fun tokenMatches(given: String?): Boolean {
        val want = token ?: return true
        if (given == null) return false
        return MessageDigest.isEqual(given.toByteArray(), want.toByteArray())
    }

    companion object {
        fun fromEnvironment(): Access = Access(
            origins = (System.getenv("ALLOWED_ORIGINS") ?: "")
                .split(',').map { it.trim().trimEnd('/') }.filter { it.isNotEmpty() }.toSet(),
            token = System.getenv("ACCESS_TOKEN")?.takeIf { it.isNotBlank() },
            allowedInternalHosts = parseAllowedInternalHosts(System.getenv("ALLOWED_INTERNAL_HOSTS")),
        )

        internal fun parseAllowedInternalHosts(raw: String?): Set<String> =
            raw.orEmpty().split(',').map(::normalizeInternalHost).filter { it.isNotEmpty() }.toSet()
    }
}

private fun normalizeInternalHost(host: String): String = host.trim().lowercase()
/**
 * The person's own address, not the proxy's.
 *
 * `wss` means something in front terminates TLS, so every socket would arrive from the proxy and the per-IP cap
 * would apply to the whole internet at once. `X-Forwarded-For` is believed only when the connection really did
 * come from this machine or a private network; trusting it from anyone would let a client name its own address
 * and walk past the cap.
 */
internal fun clientIp(call: ApplicationCall): String {
    val direct = call.request.origin.remoteHost
    if (!isLocalPeer(direct)) return direct
    val forwarded = call.request.headers["X-Forwarded-For"]
        ?.split(',')?.firstOrNull()?.trim()
    return forwarded?.takeIf { it.isNotEmpty() && it.length <= 45 } ?: direct
}

/** Whether [host] is this machine or the private network a proxy would sit on. Names are not resolved. */
private fun isLocalPeer(host: String): Boolean {
    val literal = host.matches(Regex("""^\d{1,3}(\.\d{1,3}){3}$""")) || host.contains(':')
    if (!literal) return false
    return try {
        val addr = InetAddress.getByName(host.trim('[', ']'))
        addr.isLoopbackAddress || addr.isSiteLocalAddress
    } catch (e: Exception) {
        false
    }
}

/**
 * A gateway that connects anywhere is an open proxy: it would let a stranger on the internet have this machine
 * reach addresses it can reach and the stranger cannot. Loopback and private ranges are refused for that reason.
 * Exact hostnames in `ALLOWED_INTERNAL_HOSTS` are allowed to resolve internally; see [isInternalHostBlocked].
 */
internal fun isInternal(
    host: String,
    resolve: (String) -> InetAddress = { InetAddress.getByName(it) },
): Boolean = try {
    val addr = resolve(host.trim('[', ']'))
    addr.isLoopbackAddress || addr.isSiteLocalAddress || addr.isLinkLocalAddress || addr.isAnyLocalAddress ||
        addr.isMulticastAddress
} catch (e: Exception) {
    // A name that does not resolve is not a proxy risk; the connection will say so to the person trying.
    false
}

/**
 * 只有 `ALLOWED_INTERNAL_HOSTS` 里精确列出的主机才跳过内网拒绝；其余主机仍走 [isInternal] 的 SSRF 规则。
 * 白名单不作用于其它地址，也不做通配/后缀匹配。
 */
internal fun isInternalHostBlocked(
    host: String,
    access: Access,
    resolve: (String) -> InetAddress = { InetAddress.getByName(it) },
): Boolean = !access.allowsInternalHost(host) && isInternal(host, resolve)

/** connect 的完整拒绝条件：保留主机名校验和端口范围校验，只有内网判定部分接受精确白名单。 */
internal fun connectTargetRejected(
    host: String,
    port: Int,
    access: Access,
    resolve: (String) -> InetAddress = { InetAddress.getByName(it) },
): Boolean = !Limits.HOST.matches(host) || port !in 1..65535 || isInternalHostBlocked(host, access, resolve)
/**
 * The header a transfer request names its session by.
 *
 * A header rather than a path segment, so the token never lands in a proxy's access log. A header rather than a
 * cookie, because a cookie would follow the person into every other tab of this site and outlive the session it
 * names; this one dies with the tab, in [WebSession.fileSessions].
 */
internal const val FILE_TOKEN = "X-File-Token"
/** Which tab's session this request belongs to; null when the token names nothing alive. */
internal fun ApplicationCall.fileSession(): WebSession? =
    request.headers[FILE_TOKEN]?.takeIf { it.length in 16..64 }?.let { WebSession.byFile(it) }
/**
 * A virtual path in a channel's file area: `/` or `/dir/file`. Anything that could climb out of it or is
 * absurdly long is refused here — TeamSpeak would refuse it too, but a door is cheaper shut at this end.
 */
internal fun filePath(raw: String?): String? {
    val p = raw?.trim().orEmpty()
    if (p.isEmpty()) return "/"
    if (!p.startsWith('/') || p.length > 512) return null
    if (p.split('/').any { it == ".." }) return null
    return p
}
/** A single path segment: no '/', no "..", not blank, not absurdly long. */
internal fun isPlainName(name: String): Boolean =
    name.isNotEmpty() && name.length <= 255 && name != "." && name != ".." && '/' !in name
