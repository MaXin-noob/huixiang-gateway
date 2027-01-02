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
    val lease = connectionLease()
    val c = lease.client
    if (c == null || !isCurrent(lease) || c.state != TsClient.State.CONNECTED || phase != Phase.CONNECTED) {
        throw ServerSettingError("还没有连上服务器")
    }
    val transfer = lease.transfer ?: throw ServerSettingError("还没有连上服务器")
    val (target, previousUrl) = currentBannerTarget(lease)
    val password = synchronized(this) {
        if (!isCurrent(lease)) throw ServerSettingError("连接已断开")
        filePassword(target.cid)
    }
    val name = serverBannerFileName(type)
    val path = serverBannerPath(target.folder, name)
    try {
        transfer.upload(target.cid, path, bytes, password, false)
    } catch (e: Exception) {
        throw ServerSettingError(bannerUploadError(e))
    }
    val url = serverBannerUrl(name, target)
    val key = bannerCacheKey(url)
    // 先填缓存：notifyserverupdated 可能比 serveredit 的应答先到，maybeFetchBanner 会立刻命中，不再重复下载。
    if (!commitCurrent(lease) { SessionBannerCache.rememberMemory(key, bytes, type.mime) }) throw ServerSettingError("连接已断开")
    BannerDiskCache.write(BannerDiskCache.cacheDir(), key, bytes, type.mime)
    val result = awaitServerEdit(lease, "virtualserver_hostbanner_gfx_url", url)
    if (result.errorId != "0") {
        throw ServerSettingError(serverEditErrorMessage(result.errorId, result.message))
    }
    if (!isCurrent(lease)) throw ServerSettingError("连接已断开")
    c.post { commitCurrent(lease) {
        // The server snapshot may have advanced before this HTTP worker received its acknowledgement.
        val current = model.serverVars["virtualserver_hostbanner_gfx_url"].orEmpty()
        if (current == url || current == previousUrl) {
            model.serverVars["virtualserver_hostbanner_gfx_url"] = url
            val request = beginBannerRequest(url)
            commitBanner(request, bytes, type.mime, key)
        }
    } }
}

internal fun WebSession.updateServerPasswordImpl(password: String) {
    val lease = connectionLease()
    val c = lease.client
    if (c == null || !isCurrent(lease) || c.state != TsClient.State.CONNECTED || phase != Phase.CONNECTED) {
        throw ServerSettingError("还没有连上服务器")
    }
    val hasPassword = password.isNotEmpty()
    val result = awaitServerEdit(lease, "virtualserver_password", password)
    if (result.errorId != "0") {
        throw ServerSettingError(serverPasswordErrorMessage(result.errorId))
    }
    if (!isCurrent(lease)) throw ServerSettingError("连接已断开")
    c.post { commitCurrent(lease) {
            // 只保留“有密码”这个事实，别把密码本身继续留在 serverVars 里。
            model.serverVars["virtualserver_password"] = if (hasPassword) "1" else ""
            dirty.set(true)
    } }
}

private fun WebSession.currentBannerTarget(lease: SessionLifecycle.Lease): Pair<ServerBannerTarget, String> {
    val c = lease.client ?: throw ServerSettingError("连接已断开")
    val answer = CompletableFuture<Pair<ServerBannerTarget, String>>()
    try {
        c.post {
            if (!commitCurrent(lease) {
                val old = model.serverVars["virtualserver_hostbanner_gfx_url"].orEmpty()
                answer.complete(serverBannerTarget(old) to old)
            }) answer.completeExceptionally(ServerSettingError("连接已断开"))
        }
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

private fun WebSession.awaitServerEdit(lease: SessionLifecycle.Lease, key: String, value: String): ServerOpResult {
    val c = lease.client ?: throw ServerSettingError("连接已断开")
    val rc = "server-set-" + serverOpSeq.incrementAndGet()
    val future = CompletableFuture<ServerOpResult>()
    try {
        if (!commitCurrent(lease) {
            pendingServerOps[rc] = future
            c.sendCommand(Commands.build("serveredit", key to value, "return_code" to rc))
        }) throw ServerSettingError("连接已断开")
        val result = future.get(15, TimeUnit.SECONDS)
        if (!isCurrent(lease)) throw ServerSettingError("连接已断开")
        return result
    } catch (e: TimeoutException) {
        lifecycle.operationTimeouts.incrementAndGet()
        throw ServerSettingError("等待服务器回应超时，请确认是否有权限修改服务器设置")
    } catch (e: java.util.concurrent.ExecutionException) {
        throw ServerSettingError(e.cause?.message?.takeIf { it.isNotBlank() } ?: "连接已断开")
    } catch (e: InterruptedException) {
        Thread.currentThread().interrupt()
        throw ServerSettingError("操作已中断")
    } catch (e: RejectedExecutionException) {
        throw ServerSettingError("连接已断开")
    } finally {
        pendingServerOps.remove(rc, future)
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
