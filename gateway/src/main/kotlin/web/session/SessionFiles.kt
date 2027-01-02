package web.session

import tsproto.FileTransfer
import tsproto.Json
import java.util.concurrent.RejectedExecutionException
import web.*
import web.WebSession.ChannelDownload
import web.WebSession.Companion.NO_PERMISSION

private data class FileRequest(val lease: SessionLifecycle.Lease, val transfer: FileTransfer, val password: String)

private fun WebSession.fileRequest(cid: Int): FileRequest = synchronized(this) {
    val lease = connectionLease()
    val transfer = lease.transfer ?: throw FileTransfer.Error("还没连上服务器")
    if (!isCurrent(lease)) throw FileTransfer.Error("连接已断开")
    FileRequest(lease, transfer, filePassword(cid))
}

private fun WebSession.requireCurrent(request: FileRequest) {
    if (!isCurrent(request.lease)) {
        lifecycle.staleResults.incrementAndGet()
        throw FileTransfer.Error("连接已断开")
    }
}

internal fun WebSession.listFilesImpl(cid: Int, path: String) {
    val request = try { fileRequest(cid) } catch (e: FileTransfer.Error) {
        synchronized(this) { if (!lifecycle.closed) sink.text(filesMessage(cid, path, emptyList(), fileError(e))) }
        return
    }
    try {
        listPool.execute {
            if (!isCurrent(request.lease)) {
                lifecycle.staleResults.incrementAndGet()
                return@execute
            }
            val body = try {
                filesMessage(cid, path, request.transfer.list(cid, path, request.password), null)
            } catch (e: Exception) {
                filesMessage(cid, path, emptyList(), fileError(e))
            }
            commitCurrent(request.lease) { sink.text(body) }
        }
    } catch (_: RejectedExecutionException) {
        commitCurrent(request.lease) { sink.text(filesMessage(cid, path, emptyList(), "文件列表请求过多，请稍后重试")) }
    }
}

internal fun WebSession.channelDownloadImpl(cid: Int, path: String): ChannelDownload? =
    ft?.let { ChannelDownload(it, cid, path, filePassword(cid)) }

internal fun WebSession.uploadFileImpl(cid: Int, path: String, input: java.io.InputStream, size: Long, overwrite: Boolean) {
    val request = fileRequest(cid)
    request.transfer.upload(cid, path, input, size, request.password, overwrite)
    requireCurrent(request)
}

internal fun WebSession.deleteFileImpl(cid: Int, path: String) {
    val request = fileRequest(cid)
    request.transfer.delete(cid, path, request.password)
    requireCurrent(request)
}

internal fun WebSession.createFolderImpl(cid: Int, path: String) {
    val request = fileRequest(cid)
    request.transfer.createDirectory(cid, path, request.password)
    requireCurrent(request)
}

internal fun WebSession.renameFileImpl(cid: Int, path: String, newName: String): String {
    val request = fileRequest(cid)
    val f = request.transfer
    val parent = path.substringBeforeLast('/', "").ifEmpty { "/" }
    val to = if (parent == "/") "/$newName" else "$parent/$newName"
    // 服务器会静默覆盖同名目标，所以先查一次，免得一声不响吞掉别人的文件
    if (f.list(cid, parent, request.password).any { it.name == newName }) {
        throw FileTransfer.Error("同名文件已存在", FileTransfer.FILE_EXISTS)
    }
    requireCurrent(request)
    f.rename(cid, path, to, request.password)
    requireCurrent(request)
    return to
}

/** 密码频道的文件区要同一个密码，形态是哈希（进入频道时用的是明文，见 [joinChannel]）。 */
internal fun WebSession.filePassword(cid: Int): String = channelPasswords[cid].orEmpty()

internal fun WebSession.fileErrorImpl(e: Throwable): String = when ((e as? FileTransfer.Error)?.code) {
    FileTransfer.WRONG_PASSWORD -> "这个频道的文件需要频道密码"
    FileTransfer.NO_PERMISSION -> {
        // 服务器的原话里带着卡在哪一项（"insufficient client permissions (failed on i_…)"），
        // 那一项正是服务器管理员要改的东西，别把它吞掉
        val failedOn = e.message?.substringAfter("failed on ", "")?.trim(' ', '(', ')')?.takeIf { it.isNotEmpty() }
        if (failedOn != null) "没有权限操作这个频道的文件（服务器卡在 $failedOn）"
        else "没有权限操作这个频道的文件"
    }
    FileTransfer.FILE_EXISTS -> "同名文件已存在"
    FileTransfer.FILE_NOT_FOUND, FileTransfer.INVALID_PATH -> "文件不存在"
    else -> when (e) {
        is java.net.SocketTimeoutException -> "传输超时"
        is java.net.ConnectException -> "连不上服务器的文件端口（通常是 30033）"
        is java.io.IOException -> "传输中断：${e.message ?: "连接断了"}"
        else -> e.message?.takeIf { it.isNotBlank() } ?: "文件传输失败"
    }
}

private fun WebSession.filesMessage(cid: Int, path: String, entries: List<FileTransfer.Entry>, error: String?): String =
    Json.write(
        linkedMapOf(
            "t" to "files",
            "cid" to cid,
            "path" to path,
            "error" to error,
            "entries" to entries.map {
                linkedMapOf("name" to it.name, "folder" to it.folder, "size" to it.size, "time" to it.time)
            },
        )
    )
