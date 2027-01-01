package web

import io.ktor.http.ContentType
import io.ktor.http.HttpStatusCode
import io.ktor.server.application.ApplicationCall
import io.ktor.server.response.respond
import io.ktor.server.response.respondBytes
import io.ktor.server.response.respondOutputStream
import io.ktor.server.netty.NettyApplicationCall
import io.ktor.server.routing.RoutingCall
import io.netty.channel.ChannelFutureListener
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.launch
import kotlinx.coroutines.runInterruptible
import org.slf4j.LoggerFactory
import tsproto.FileTransfer
import java.net.SocketTimeoutException
import java.util.UUID
import java.util.concurrent.atomic.AtomicBoolean

private val downloadLog = LoggerFactory.getLogger("web.Download")
internal const val SMALL_DOWNLOAD_BYTES = 65536L

/** Cancellation must close the socket even while its blocking read is stuck on an IO thread. */
private fun nettyCall(call: ApplicationCall): NettyApplicationCall? =
    ((call as? RoutingCall)?.pipelineCall?.engineCall ?: call) as? NettyApplicationCall

private suspend fun <T> downloadIo(call: ApplicationCall, control: FileTransfer.DownloadControl, block: () -> T): T = coroutineScope {
    val channel = nettyCall(call)?.context?.channel()
    val closed = ChannelFutureListener { control.cancel() }
    channel?.closeFuture()?.addListener(closed)
    val finished = AtomicBoolean(false)
    val watcher = launch(Dispatchers.IO, start = CoroutineStart.UNDISPATCHED) {
        try { awaitCancellation() } finally { if (!finished.get()) control.cancel() }
    }
    try { runInterruptible(Dispatchers.IO) { block() } }
    finally { finished.set(true); watcher.cancel(); channel?.closeFuture()?.removeListener(closed) }
}

internal suspend fun respondChannelDownload(call: ApplicationCall, download: WebSession.ChannelDownload, permissionError: (Throwable) -> String) {
    val requestId = UUID.randomUUID().toString()
    val start = System.nanoTime()
    val control = FileTransfer.DownloadControl()
    var stage = "directory"
    var expected: Long? = null
    var received = 0L
    val logged = AtomicBoolean(false)
    fun classify(e: Throwable): Pair<String, HttpStatusCode> = when (e) {
        is CancellationException -> "cancelled" to HttpStatusCode.BadGateway
        is FileTransfer.Cancelled -> (if (e.disconnected) "session_closed" else "cancelled") to HttpStatusCode.BadGateway
        is SocketTimeoutException -> "timeout" to HttpStatusCode.GatewayTimeout
        is java.net.ConnectException -> "connect_failed" to HttpStatusCode.BadGateway
        is FileTransfer.DownloadFailure -> e.kind to HttpStatusCode.BadGateway
        is FileTransfer.Error -> (if (stage == "directory") "directory_failed" else "initialization_failed") to
            (if (e.code in setOf(FileTransfer.FILE_NOT_FOUND,FileTransfer.INVALID_PATH)) HttpStatusCode.NotFound else HttpStatusCode.BadGateway)
        is java.io.IOException -> "transfer_io" to HttpStatusCode.BadGateway
        else -> "unexpected" to HttpStatusCode.BadGateway
    }
    fun logFailure(e: Throwable) {
        if (!logged.compareAndSet(false, true)) return
        val (reason, _) = classify(e)
        val msg = "download id=$requestId stage=$stage expected=$expected actual=$received elapsedMs=${(System.nanoTime()-start)/1000000} reason=$reason committed=${call.response.isCommitted}"
        when (reason) {
            "cancelled", "http_write" -> downloadLog.debug(msg)
            "session_closed" -> downloadLog.info(msg)
            "unexpected" -> downloadLog.error("$msg type=${e.javaClass.simpleName}")
            else -> downloadLog.warn(msg)
        }
    }
    try {
        val entry = downloadIo(call, control) { download.find(control) }
        when {
            entry == null -> { call.respond(HttpStatusCode.NotFound, "文件不存在"); return }
            entry.folder -> { call.respond(HttpStatusCode.BadRequest, "这是个文件夹"); return }
            !entry.sizeValid || entry.size < 0 -> throw FileTransfer.DownloadFailure("invalid_metadata")
            entry.size > WebSession.MAX_FILE_BYTES -> { call.respond(HttpStatusCode.PayloadTooLarge, "文件太大"); return }
        }
        expected = entry.size
        stage = "initialization"
        if (entry.size <= SMALL_DOWNLOAD_BYTES) {
            val bytes = downloadIo(call, control) { download.readSmall(entry.size, control) { stage = "reading"; received = it } }
            received = bytes.size.toLong()
            if (received != entry.size) throw FileTransfer.DownloadFailure("early_eof", received)
            stage = "http_response"
            call.respondBytes(bytes, ContentType.Application.OctetStream, HttpStatusCode.OK)
        } else {
            call.respondOutputStream(ContentType.Application.OctetStream, HttpStatusCode.OK, entry.size) {
                val out = this
                try {
                    downloadIo(call, control) { download.writeLarge(out, entry.size, control) { stage = "reading"; received = it } }
                    if (received != entry.size) throw FileTransfer.DownloadFailure("early_eof", received)
                } catch (e: Exception) {
                    logFailure(e)
                    // A truncated fixed-length response must close its transport; throwing alone can leave the client waiting.
                    if (call.response.isCommitted) {
                        nettyCall(call)?.context?.close()
                        if (e is CancellationException) throw e
                        throw CancellationException("download response aborted: ${classify(e).first}")
                    }
                    throw e
                }
            }
        }
    } catch (e: Exception) {
        if (e is FileTransfer.DownloadFailure && e.actual != null && e.kind == "early_eof") received = e.actual
        logFailure(e)
        val (reason, status) = classify(e)
        if (e is CancellationException) throw e
        if (reason == "cancelled" || reason == "http_write") {
            nettyCall(call)?.context?.close()
            return // The peer has gone; there is no response to send.
        }
        if (call.response.isCommitted) {
            nettyCall(call)?.context?.close()
            throw CancellationException("download response aborted: $reason")
        }
        val message = when (reason) {
            "timeout" -> "传输超时"
            "connect_failed" -> "连不上服务器的文件端口（通常是 30033）"
            "invalid_metadata", "size_changed", "size_limit" -> "文件大小异常或文件已变化，请刷新后重试"
            "early_eof" -> "文件传输中断，收到的数据不完整"
            "transfer_io" -> "文件传输中断，请稍后重试"
            "session_closed" -> "会话已结束，刷新页面再连一次"
            else -> if (e is FileTransfer.Error && e.code in setOf(FileTransfer.WRONG_PASSWORD,FileTransfer.NO_PERMISSION,FileTransfer.FILE_NOT_FOUND,FileTransfer.INVALID_PATH)) permissionError(e) else "文件传输失败，请稍后重试"
        }
        call.respond(status, message)
    }
}
