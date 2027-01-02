package web.routes

import tsproto.Json
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpStatusCode
import io.ktor.server.application.Application
import io.ktor.server.application.ApplicationCall
import io.ktor.server.request.contentLength
import io.ktor.server.request.receiveStream
import io.ktor.server.request.receiveText
import io.ktor.server.response.respondText
import io.ktor.server.routing.get
import io.ktor.server.routing.post
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import io.ktor.server.routing.Route
import web.*
import web.gatewayLog as log
import web.security.*
import web.routes.*

internal fun Route.serverRoutes(access: Access) {
    /**
     * 上传服务器封面：原始图片字节，复用文件会话令牌，并额外校验页面来源。
     * 只接受 PNG / JPEG / WebP / GIF，大小上限 5MB；上传到当前 banner 配置指向的频道文件区，再用 serveredit
     * 把 `virtualserver_hostbanner_gfx_url` 指过去。成功时立即更新会话的 serverVars 与 banner 缓存。
     */
    post("/server/banner") {
        if (!access.originAllowed(call)) {
            call.respondSettingError(HttpStatusCode.Forbidden, "请求来源不在允许列表")
            return@post
        }
        val session = call.fileSession()
        if (session == null) {
            call.respondSettingError(HttpStatusCode.Unauthorized, "会话已结束，刷新页面再连一次")
            return@post
        }
        val declared = bannerContentType(call.request.headers[HttpHeaders.ContentType])
        if (declared == null) {
            call.respondSettingError(HttpStatusCode.UnsupportedMediaType, "服务器封面只支持 PNG、JPEG、WebP 或 GIF")
            return@post
        }
        val length = call.request.contentLength()
        if (length != null && length > MAX_SERVER_BANNER_BYTES) {
            call.respondSettingError(HttpStatusCode.PayloadTooLarge, "封面图片不能超过 5MB")
            return@post
        }
        val bytes = withContext(Dispatchers.IO) {
            try {
                call.receiveStream().use { it.readNBytes((MAX_SERVER_BANNER_BYTES + 1).toInt()) }
            } catch (e: Exception) {
                log.info("server banner upload read failed: ${e.javaClass.simpleName}")
                null
            }
        }
        if (bytes == null) {
            call.respondSettingError(HttpStatusCode.BadRequest, "读取封面图片失败")
            return@post
        }
        if (bytes.isEmpty()) {
            call.respondSettingError(HttpStatusCode.BadRequest, "封面图片为空")
            return@post
        }
        if (bytes.size > MAX_SERVER_BANNER_BYTES) {
            call.respondSettingError(HttpStatusCode.PayloadTooLarge, "封面图片不能超过 5MB")
            return@post
        }
        val type = bannerImageType(bytes)
        if (type == null) {
            call.respondSettingError(HttpStatusCode.UnsupportedMediaType, "封面图片格式不受支持")
            return@post
        }
        if (type.mime != declared) {
            call.respondSettingError(HttpStatusCode.UnsupportedMediaType, "封面图片格式与 Content-Type 不一致")
            return@post
        }
        try {
            withContext(Dispatchers.IO) { session.updateServerBanner(bytes, type) }
            call.respondText("""{"ok":true}""", io.ktor.http.ContentType.Application.Json, HttpStatusCode.OK)
        } catch (e: ServerSettingError) {
            log.info("server banner update refused: ${e.message}")
            call.respondSettingError(HttpStatusCode.Conflict, e.message ?: "保存封面失败")
        } catch (e: Exception) {
            log.info("server banner update failed: ${e.javaClass.simpleName}")
            call.respondSettingError(HttpStatusCode.BadGateway, "保存封面失败")
        }
    }

    /**
     * 修改服务器密码：`{"password":"..."}`，空串清除。只复用会话令牌 + 来源校验，不记录、不回显密码。
     */
    post("/server/password") {
        if (!access.originAllowed(call)) {
            call.respondSettingError(HttpStatusCode.Forbidden, "请求来源不在允许列表")
            return@post
        }
        val session = call.fileSession()
        if (session == null) {
            call.respondSettingError(HttpStatusCode.Unauthorized, "会话已结束，刷新页面再连一次")
            return@post
        }
        val length = call.request.contentLength()
        if (length != null && length > 64 * 1024) {
            call.respondSettingError(HttpStatusCode.PayloadTooLarge, "请求内容太大")
            return@post
        }
        val body = try {
            Json.parse(call.receiveText()) as? Map<*, *>
        } catch (_: Exception) {
            null
        }
        val password = body?.get("password") as? String
        if (password == null) {
            call.respondSettingError(HttpStatusCode.BadRequest, "缺少 password 字段")
            return@post
        }
        try {
            withContext(Dispatchers.IO) { session.updateServerPassword(password) }
            call.respondText("""{"ok":true}""", io.ktor.http.ContentType.Application.Json, HttpStatusCode.OK)
        } catch (e: ServerSettingError) {
            // 这里只记录固定含义，绝不把 password 或可能包含它的服务器回显写进日志。
            log.info("server password update refused")
            call.respondSettingError(HttpStatusCode.Conflict, e.message ?: "保存服务器密码失败")
        } catch (e: Exception) {
            log.info("server password update failed: ${e.javaClass.simpleName}")
            call.respondSettingError(HttpStatusCode.BadGateway, "保存服务器密码失败")
        }
    }
}

private suspend fun ApplicationCall.respondSettingError(status: HttpStatusCode, message: String) {
    respondText(
        Json.write(mapOf("ok" to false, "error" to message)),
        io.ktor.http.ContentType.Application.Json,
        status,
    )
}
