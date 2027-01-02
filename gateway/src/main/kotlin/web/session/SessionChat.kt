package web.session

import tsproto.Commands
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
    val server = serverKey
    if (channel <= 0 || server.isEmpty()) return
    val page = history.page(server, channel, before, limit)
    sink.text(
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
    )
}
