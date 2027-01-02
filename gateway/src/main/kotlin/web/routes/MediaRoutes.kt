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

internal fun Route.mediaRoutes() {
    /**
     * A server's ts3image banner, addressed by the stable hash of its gfx url (see WebSession.bannerCacheKey).
     * Same banner = same address across tabs and refreshes, so the browser and proxies can keep it; the bytes
     * live in a shared gateway cache (memory + disk) instead of each session downloading its own copy.
     */
    get("/server-banner/{key}") {
        val key = call.parameters["key"].orEmpty()
        val data = if (WebSession.isValidBannerKey(key)) {
            withContext(Dispatchers.IO) { WebSession.cachedBanner(key) }
        } else {
            null
        }
        if (data == null) {
            call.respond(HttpStatusCode.NotFound, "no banner")
        } else {
            // 内容哈希做 ETag；允许浏览器与反代缓存一小时，刷新时不必重下这张（可达数 MB 的）图。
            val etag = "\"${data.first.contentHashCode().toUInt().toString(16)}\""
            call.response.header("Cache-Control", "public, max-age=3600")
            call.response.header("ETag", etag)
            if (call.request.headers["If-None-Match"] == etag) {
                call.respond(HttpStatusCode.NotModified)
            } else {
                call.respondBytes(data.first, io.ktor.http.ContentType.parse(data.second))
            }
        }
    }

    /**
     * A member's server avatar. `<img>` cannot send the file token as a header, so the address carries the
     * session's avatar token instead; it opens avatars only, not the channel file area.
     */
    get("/avatar/{token}/{id}") {
        val session = call.parameters["token"]?.takeIf { it.length in 16..64 }?.let { WebSession.byAvatar(it) }
        if (session == null) {
            call.respond(HttpStatusCode.NotFound, "no avatar")
            return@get
        }
        val id = call.parameters["id"]?.toIntOrNull()
        val avatar = if (id == null) null else withContext(Dispatchers.IO) { session.avatar(id) }
        if (avatar == null) {
            call.respond(HttpStatusCode.NotFound, "no avatar")
            return@get
        }
        // The address includes the avatar flag, so a changed picture is a different address.
        call.response.header("Cache-Control", "public, max-age=86400, immutable")
        call.respondBytes(avatar.first, io.ktor.http.ContentType.parse(avatar.second))
    }

    /**
     * 频道 / 身份组 / 服务器的图标。地址里带本标签页的 avatar 令牌（和头像共用），只读图标文件。
     * 内置图标（1..999）没有文件，前端自己画，不会走到这里。
     */
    get("/icon/{token}/{id}") {
        val session = call.parameters["token"]?.takeIf { it.length in 16..64 }?.let { WebSession.byAvatar(it) }
        if (session == null) {
            call.respond(HttpStatusCode.NotFound, "no icon")
            return@get
        }
        val id = call.parameters["id"]?.toLongOrNull()
        val icon = if (id == null) null else withContext(Dispatchers.IO) { session.icon(id) }
        if (icon == null) {
            call.respond(HttpStatusCode.NotFound, "no icon")
            return@get
        }
        call.response.header("Cache-Control", "public, max-age=86400, immutable")
        call.respondBytes(icon.first, io.ktor.http.ContentType.parse(icon.second))
    }

    /**
     * Best-effort friend avatar: the browser passes the friend's Matrix id and gets a small thumbnail, or
     * 404 when that friend never set a Matrix avatar (the panel then shows the name's initial).
     */
    get("/cloud-avatar/{userId}") {
        val avatar = withContext(Dispatchers.IO) { fetchMatrixAvatar(call.parameters["userId"].orEmpty()) }
        if (avatar == null) {
            call.respond(HttpStatusCode.NotFound, "no avatar")
            return@get
        }
        call.response.header("Cache-Control", "public, max-age=86400")
        call.respondBytes(avatar.first, io.ktor.http.ContentType.parse(avatar.second))
    }
}

private val matrixAvatarCache = ConcurrentHashMap<String, Pair<ByteArray, String>>()

/** Sniff a thumbnail's real type from magic bytes; Matrix media replies carry no header through CloudTransport. */
private fun imageTypeOf(bytes: ByteArray): String = when {
    bytes.size >= 4 && bytes[0] == 0x89.toByte() && bytes[1] == 0x50.toByte() && bytes[2] == 0x4E.toByte() && bytes[3] == 0x47.toByte() -> "image/png"
    bytes.size >= 3 && bytes[0] == 0xFF.toByte() && bytes[1] == 0xD8.toByte() && bytes[2] == 0xFF.toByte() -> "image/jpeg"
    bytes.size >= 6 && bytes[0] == 0x47.toByte() && bytes[1] == 0x49.toByte() && bytes[2] == 0x46.toByte() -> "image/gif"
    bytes.size >= 12 && bytes[0] == 0x52.toByte() && bytes[8] == 0x57.toByte() && bytes[9] == 0x45.toByte() -> "image/webp"
    else -> "application/octet-stream"
}

/**
 * Best-effort fetch of a friend's Matrix avatar thumbnail. Matrix profiles and the legacy media endpoint are
 * anonymously readable, so no chat token is needed — but not everyone set a Matrix avatar, so this often
 * returns null and the client falls back to the name's initial.
 */
private fun fetchMatrixAvatar(matrixId: String): Pair<ByteArray, String>? {
    if (matrixId.length !in 4..512 || !matrixId.startsWith('@') || matrixId.indexOf(':') < 2 ||
        matrixId.any { it.isWhitespace() || it.isISOControl() }) return null
    val domain = matrixId.substringAfter(':')
    if (!tsproto.CloudAccountTransfer.officialDomain(domain)) return null
    matrixAvatarCache[matrixId]?.let { return it }
    return try {
        val http = tsproto.HttpsCloudTransport
        val enc = java.net.URLEncoder.encode(matrixId, "UTF-8").replace("+", "%20")
        val profile = http.request("GET", "https://$domain/_matrix/client/r0/profile/$enc/avatar_url", emptyMap(), null)
        if (profile.status != 200) return null
        val data = Json.parse(profile.body.toString(Charsets.UTF_8)) as? Map<*, *> ?: return null
        val mxc = data["avatar_url"] as? String ?: return null
        if (!mxc.startsWith("mxc://")) return null
        val rest = mxc.removePrefix("mxc://")
        val slash = rest.indexOf('/')
        if (slash <= 0 || slash >= rest.length - 1) return null
        val serverName = rest.substring(0, slash).take(255)
        val mediaId = rest.substring(slash + 1).take(512)
        val path = "https://$domain/_matrix/media/r0/thumbnail/" +
            java.net.URLEncoder.encode(serverName, "UTF-8").replace("+", "%20") + "/" +
            java.net.URLEncoder.encode(mediaId, "UTF-8").replace("+", "%20") + "?width=96&height=96&method=crop"
        val media = http.request("GET", path, emptyMap(), null)
        if (media.status != 200 || media.body.isEmpty() || media.body.size > 2 * 1024 * 1024) return null
        val pair = media.body to imageTypeOf(media.body)
        if (matrixAvatarCache.size > 512) matrixAvatarCache.clear()
        matrixAvatarCache[matrixId] = pair
        pair
    } catch (_: Exception) { null }
}
