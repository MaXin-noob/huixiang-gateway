package web

import tsproto.TsClient.End

internal fun disconnectInfo(end: End?, refusal: String?, recovering: Boolean): Map<String, Any?> {
    val retry = when (end) {
        End.NO_ANSWER, End.NO_SUCH_HOST, End.CANT_CONNECT, End.NETWORK_ERROR, End.NETWORK_GONE,
        End.SERVER_SILENT, End.SERVER_STOPPED, End.LOST, End.SHUT_DOWN -> true
        End.REFUSED -> recovering && refusal == "521" // client_too_many_clones_connected
        else -> false
    }
    return mapOf("reason" to end?.name, "refusal" to refusal, "retryable" to retry)
}

internal fun channelFailure(id: String) = when (id) {
    "777", "778" -> "原频道人数已满"
    "768" -> "原频道不存在"
    "781" -> "频道密码不正确"
    "2568" -> "没有进入原频道的权限"
    else -> "未能返回原频道"
}
