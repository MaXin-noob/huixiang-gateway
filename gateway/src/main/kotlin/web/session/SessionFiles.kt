package web.session

import tsproto.FileTransfer
import tsproto.Json
import java.util.concurrent.RejectedExecutionException
import web.*
import web.WebSession.ChannelDownload
import web.WebSession.Companion.NO_PERMISSION

internal fun WebSession.listFilesImpl(cid: Int, path: String) {
    val f = ft
    if (f == null) {
        sink.text(filesMessage(cid, path, emptyList(), "还没连上服务器"))
        return
    }
    try {
        listPool.execute {
            val body = try {
                filesMessage(cid, path, f.list(cid, path, filePassword(cid)), null)
            } catch (e: Exception) {
                log("$address: file list of $path in $cid failed: ${e.message}")
                filesMessage(cid, path, emptyList(), fileError(e))
            }
            sink.text(body)
        }
    } catch (e: RejectedExecutionException) {
        // 会话已经关掉了，没人在等这份列表
    }
}

internal fun WebSession.channelDownloadImpl(cid: Int, path: String): ChannelDownload? =
    ft?.let { ChannelDownload(it, cid, path, filePassword(cid)) }

internal fun WebSession.uploadFileImpl(cid: Int, path: String, input: java.io.InputStream, size: Long, overwrite: Boolean) {
    val f = ft ?: throw FileTransfer.Error("还没连上服务器")
    f.upload(cid, path, input, size, filePassword(cid), overwrite)
}

internal fun WebSession.deleteFileImpl(cid: Int, path: String) {
    val f = ft ?: throw FileTransfer.Error("还没连上服务器")
    f.delete(cid, path, filePassword(cid))
}

internal fun WebSession.createFolderImpl(cid: Int, path: String) {
    val f = ft ?: throw FileTransfer.Error("还没连上服务器")
    f.createDirectory(cid, path, filePassword(cid))
}

internal fun WebSession.renameFileImpl(cid: Int, path: String, newName: String): String {
    val f = ft ?: throw FileTransfer.Error("还没连上服务器")
    val parent = path.substringBeforeLast('/', "").ifEmpty { "/" }
    val to = if (parent == "/") "/$newName" else "$parent/$newName"
    // 服务器会静默覆盖同名目标，所以先查一次，免得一声不响吞掉别人的文件
    if (f.list(cid, parent, filePassword(cid)).any { it.name == newName }) {
        throw FileTransfer.Error("同名文件已存在", FileTransfer.FILE_EXISTS)
    }
    f.rename(cid, path, to, filePassword(cid))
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
