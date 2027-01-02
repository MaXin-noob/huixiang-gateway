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
import web.gatewayLog as log
import web.security.*
import web.routes.*

internal fun Route.fileRoutes() {
    /**
     * 一个文件的字节：从频道文件区流到浏览器，一个字节都不落在这台机器上。
     *
     * 认 `X-File-Token`（状态快照里下发的会话令牌），它只对这一个标签页的这一个会话有效。开流之前先查
     * 一次目录：`respondOutputStream` 一旦起了头，200 就已经发了出去，此后再发现文件不存在，浏览器只能
     * 收到一个莫名其妙的半截下载。多一次往返，换一个说得清的 404 / 400 / 413。
     */
    get("/files/download") {
        val session = call.fileSession()
        if (session == null) {
            call.respond(HttpStatusCode.Unauthorized, "会话已结束，刷新页面再连一次")
            return@get
        }
        val cid = call.request.queryParameters["cid"]?.toIntOrNull()
        val path = filePath(call.request.queryParameters["path"])
        if (cid == null || path == null || path == "/") {
            call.respond(HttpStatusCode.BadRequest, "缺少文件路径")
            return@get
        }

        val download = session.channelDownload(cid, path)
        if (download == null) {
            call.respond(HttpStatusCode.Unauthorized, "会话已结束，刷新页面再连一次")
            return@get
        }
        respondChannelDownload(call, download, session::fileError)
    }

    /**
     * 上传到一个频道文件区：原始字节直接进来，不解析、不缓冲到磁盘（先 ftinitupload，再把字节写到服务器给的
     * TCP 端口）。认 X-File-Token，和下载同一个令牌。`overwrite=1` 覆盖同名文件；否则同名回 409，前端再确认重传。
     */
    post("/files/upload") {
        val session = call.fileSession()
        if (session == null) {
            call.respond(HttpStatusCode.Unauthorized, "会话已结束，刷新页面再连一次")
            return@post
        }
        val cid = call.request.queryParameters["cid"]?.toIntOrNull()
        val path = filePath(call.request.queryParameters["path"])
        if (cid == null || path == null || path == "/") {
            call.respond(HttpStatusCode.BadRequest, "缺少文件路径")
            return@post
        }
        val size = call.request.contentLength()
        if (size == null || size < 0) {
            call.respond(HttpStatusCode.LengthRequired, "缺少 Content-Length")
            return@post
        }
        if (size > WebSession.MAX_FILE_BYTES) {
            call.respond(HttpStatusCode.PayloadTooLarge, "文件太大")
            return@post
        }
        val overwrite = call.request.queryParameters["overwrite"] in setOf("1", "true")
        try {
            withContext(Dispatchers.IO) {
                call.receiveStream().use { session.uploadFile(cid, path, it, size, overwrite) }
            }
            call.respondText("ok")
        } catch (e: Exception) {
            log.info("upload $path of channel $cid failed: ${e.message}")
            val code = (e as? FileTransfer.Error)?.code
            call.respond(
                if (code == FileTransfer.FILE_EXISTS) HttpStatusCode.Conflict else HttpStatusCode.BadGateway,
                session.fileError(e),
            )
        }
    }

    /** 删除文件或整个目录。认 X-File-Token。 */
    delete("/files") {
        val session = call.fileSession()
        if (session == null) {
            call.respond(HttpStatusCode.Unauthorized, "会话已结束，刷新页面再连一次")
            return@delete
        }
        val cid = call.request.queryParameters["cid"]?.toIntOrNull()
        val path = filePath(call.request.queryParameters["path"])
        if (cid == null || path == null || path == "/") {
            call.respond(HttpStatusCode.BadRequest, "缺少文件路径")
            return@delete
        }
        try {
            withContext(Dispatchers.IO) { session.deleteFile(cid, path) }
            call.respondText("ok")
        } catch (e: Exception) {
            log.info("delete $path of channel $cid failed: ${e.message}")
            call.respond(HttpStatusCode.BadGateway, session.fileError(e))
        }
    }

    /** 新建文件夹：`path` 是完整目录路径。认 X-File-Token。 */
    post("/files/mkdir") {
        val session = call.fileSession()
        if (session == null) {
            call.respond(HttpStatusCode.Unauthorized, "会话已结束，刷新页面再连一次")
            return@post
        }
        val cid = call.request.queryParameters["cid"]?.toIntOrNull()
        val path = filePath(call.request.queryParameters["path"])
        if (cid == null || path == null || path == "/") {
            call.respond(HttpStatusCode.BadRequest, "缺少目录路径")
            return@post
        }
        try {
            withContext(Dispatchers.IO) { session.createFolder(cid, path) }
            call.respondText("ok")
        } catch (e: Exception) {
            log.info("mkdir $path of channel $cid failed: ${e.message}")
            call.respond(HttpStatusCode.BadGateway, session.fileError(e))
        }
    }

    /** 改名：`path` 是现有完整路径，`name` 是新文件名（同目录、不含 '/'）。认 X-File-Token。 */
    post("/files/rename") {
        val session = call.fileSession()
        if (session == null) {
            call.respond(HttpStatusCode.Unauthorized, "会话已结束，刷新页面再连一次")
            return@post
        }
        val cid = call.request.queryParameters["cid"]?.toIntOrNull()
        val path = filePath(call.request.queryParameters["path"])
        val name = call.request.queryParameters["name"]?.trim().orEmpty()
        if (cid == null || path == null || path == "/" || !isPlainName(name)) {
            call.respond(HttpStatusCode.BadRequest, "缺少文件路径或文件名不合法")
            return@post
        }
        try {
            withContext(Dispatchers.IO) { session.renameFile(cid, path, name) }
            call.respondText("ok")
        } catch (e: Exception) {
            log.info("rename $path of channel $cid failed: ${e.message}")
            val code = (e as? FileTransfer.Error)?.code
            call.respond(
                if (code == FileTransfer.FILE_EXISTS) HttpStatusCode.Conflict else HttpStatusCode.BadGateway,
                session.fileError(e),
            )
        }
    }
}
