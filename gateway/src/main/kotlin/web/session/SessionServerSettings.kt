package web.session

import tsproto.Commands
import tsproto.FileTransfer
import tsproto.Pictures
import tsproto.TsClient
import java.util.concurrent.CompletableFuture
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException
import web.*
import web.WebSession.Phase
import web.WebSession.ServerOpResult
import web.WebSession.Companion.NO_PERMISSION
import web.WebSession.Companion.bannerCacheKey
import web.WebSession.Companion.rememberBanner

internal fun WebSession.updateServerBannerImpl(bytes: ByteArray, type: Pictures.Type) {
    if (type == Pictures.Type.SVG) throw ServerSettingError("服务器封面只支持 PNG、JPEG、WebP 或 GIF")
    if (bytes.isEmpty()) throw ServerSettingError("封面图片为空")
    if (bytes.size > MAX_SERVER_BANNER_BYTES) throw ServerSettingError("封面图片不能超过 5MB")
    val c = client
    if (c == null || c.state != TsClient.State.CONNECTED || phase != Phase.CONNECTED) {
        throw ServerSettingError("还没有连上服务器")
    }
    val transfer = ft ?: throw ServerSettingError("还没有连上服务器")
    val target = currentBannerTarget(c)
    val name = serverBannerFileName(type)
    val path = serverBannerPath(target.folder, name)
    try {
        transfer.upload(target.cid, path, bytes, filePassword(target.cid), false)
    } catch (e: Exception) {
        throw ServerSettingError(bannerUploadError(e))
    }
    val url = serverBannerUrl(name, target)
    val key = bannerCacheKey(url)
    // 先填缓存：notifyserverupdated 可能比 serveredit 的应答先到，maybeFetchBanner 会立刻命中，不再重复下载。
    rememberBanner(key, bytes, type.mime)
    val result = awaitServerEdit(c, "virtualserver_hostbanner_gfx_url", url)
    if (result.errorId != "0") {
        throw ServerSettingError(serverEditErrorMessage(result.errorId, result.message))
    }
    c.post {
        if (client === c) {
            model.serverVars["virtualserver_hostbanner_gfx_url"] = url
            banner = bytes
            bannerType = type.mime
            currentBannerKey = key
            lastBannerUrl = url
            dirty.set(true)
        }
    }
}

internal fun WebSession.updateServerPasswordImpl(password: String) {
    val c = client
    if (c == null || c.state != TsClient.State.CONNECTED || phase != Phase.CONNECTED) {
        throw ServerSettingError("还没有连上服务器")
    }
    val hasPassword = password.isNotEmpty()
    val result = awaitServerEdit(c, "virtualserver_password", password)
    if (result.errorId != "0") {
        throw ServerSettingError(serverPasswordErrorMessage(result.errorId))
    }
    c.post {
        if (client === c) {
            // 只保留“有密码”这个事实，别把密码本身继续留在 serverVars 里。
            model.serverVars["virtualserver_password"] = if (hasPassword) "1" else ""
            dirty.set(true)
        }
    }
}

private fun WebSession.currentBannerTarget(c: TsClient): ServerBannerTarget {
    val answer = CompletableFuture<ServerBannerTarget>()
    try {
        c.post { answer.complete(serverBannerTarget(model.serverVars["virtualserver_hostbanner_gfx_url"])) }
    } catch (_: RejectedExecutionException) {
        throw ServerSettingError("还没有连上服务器")
    }
    return try {
        answer.get(5, TimeUnit.SECONDS)
    } catch (e: TimeoutException) {
        throw ServerSettingError("读取服务器设置超时")
    } catch (e: InterruptedException) {
        Thread.currentThread().interrupt()
        throw ServerSettingError("操作已中断")
    } catch (e: Exception) {
        throw ServerSettingError("还没有连上服务器")
    }
}

private fun WebSession.awaitServerEdit(c: TsClient, key: String, value: String): ServerOpResult {
    val rc = "server-set-" + serverOpSeq.incrementAndGet()
    val future = CompletableFuture<ServerOpResult>()
    pendingServerOps[rc] = future
    try {
        c.sendCommand(Commands.build("serveredit", key to value, "return_code" to rc))
        return future.get(15, TimeUnit.SECONDS)
    } catch (e: TimeoutException) {
        throw ServerSettingError("等待服务器回应超时，请确认是否有权限修改服务器设置")
    } catch (e: java.util.concurrent.ExecutionException) {
        throw ServerSettingError(e.cause?.message?.takeIf { it.isNotBlank() } ?: "连接已断开")
    } catch (e: InterruptedException) {
        Thread.currentThread().interrupt()
        throw ServerSettingError("操作已中断")
    } catch (e: RejectedExecutionException) {
        throw ServerSettingError("连接已断开")
    } finally {
        pendingServerOps.remove(rc)
    }
}

internal fun WebSession.failPendingServerOps(message: String) {
    val pending = pendingServerOps.values.toList()
    pendingServerOps.clear()
    for (future in pending) future.completeExceptionally(ServerSettingError(message))
}

private fun WebSession.bannerUploadError(e: Throwable): String = when ((e as? FileTransfer.Error)?.code) {
    FileTransfer.NO_PERMISSION -> "没有权限上传服务器封面"
    FileTransfer.WRONG_PASSWORD -> "频道文件区有密码保护，无法上传服务器封面"
    FileTransfer.FILE_EXISTS -> "同名封面文件已存在，请重试"
    else -> fileError(e)
}

internal fun WebSession.handleServerSettingResult(rc: String, id: String?, message: String, extra: String?): Boolean {
    val pending = pendingServerOps.remove(rc) ?: return false
    pending.complete(ServerOpResult(id.orEmpty(), message, extra))
    return true
}
