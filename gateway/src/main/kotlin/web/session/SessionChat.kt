package web.session

import tsproto.Commands
import tsproto.Command
import tsproto.Json
import web.*

internal fun WebSession.sendMessageImpl(text: String, channelId: Int, clientId: Int) {
    val c = client ?: return
    if (text.isBlank()) return
    val targetMode = if (clientId > 0) 1 else 2
    val target = if (clientId > 0) clientId else channelId
    c.sendCommand(Commands.build("sendtextmessage", "targetmode" to targetMode, "target" to target, "msg" to text))
}

internal fun WebSession.requestHistoryImpl(channel: Int, before: Long, limit: Int) {
    val (lease, server) = synchronized(this) { connectionLease() to serverKey }
    if (channel <= 0 || server.isEmpty() || !isCurrent(lease)) return
    val page = history.page(server, channel, before, limit)
    commitCurrent(lease) { sink.text(
        Json.write(
            mapOf(
                "t" to "history",
                "channel" to channel,
                "lines" to page.lines.map {
                    mapOf(
                        "time" to it.time,
                        "from" to it.from,
                        "name" to it.name,
                        "uid" to it.uid,
                        "text" to it.text,
                    )
                },
                "more" to page.more,
            )
        )
    ) }
}

internal fun WebSession.handleChatEvent(cmd: Command) {
    val from = cmd["invokerid"]?.toIntOrNull() ?: 0
    val person = model.clients[from]
    val mode = cmd["targetmode"]?.toIntOrNull() ?: 2
    val ownId = model.ownClientId
    val targetId = cmd["target"]?.toIntOrNull() ?: 0
    // 频道消息（targetmode 2）的回显里没有 target：频道就是「己方当前频道」。
    // 协议层也是这么认定的（proto/Chat.kt 的 here = model.ownClient?.channel）。
    val channel = if (mode == 2) {
        model.ownClient?.channel ?: targetId
    } else {
        targetId
    }
    // 私聊双方按「对方 uid」配对：clientId 断线重连会变，uid 不会变。
    val fromUid = cmd["invokeruid"].orEmpty().ifEmpty { person?.uid.orEmpty() }
    val peerUid = if (mode == 1) {
        if (from == ownId) model.clients[targetId]?.uid.orEmpty() else fromUid
    } else ""
    val peerName = if (mode == 1) {
        if (from == ownId) model.clients[targetId]?.nickname.orEmpty() else cmd["invokername"].orEmpty()
    } else ""
    val text = cmd["msg"].orEmpty()
    val time = System.currentTimeMillis()
    // 频道消息进历史：网关订阅了所有频道，离线期间别人说的话这里收不到，所以它只是「网关看到过的那一段」
    if (mode == 2 && channel > 0 && serverKey.isNotEmpty()) {
        history.append(
            serverKey,
            channel,
            ChannelHistory.Line(time, from, cmd["invokername"].orEmpty(), cmd["invokeruid"].orEmpty(), text),
        )
    }
    sink.text(
        Json.write(
            mapOf(
                "t" to "chat",
                "from" to from,
                "name" to cmd["invokername"].orEmpty(),
                "channel" to channel,
                "mode" to mode,
                "text" to text,
                "time" to time,
                "avatar" to (person?.avatar ?: ""),
                "avatarName" to (person?.avatarName ?: ""),
                "myTeamSpeakAvatar" to (person?.myTeamSpeakAvatar ?: ""),
                "fromUid" to fromUid,
                "peerUid" to peerUid,
                "peerName" to peerName,
                "mine" to (ownId != 0 && from == ownId),
            )
        )
    )
}
