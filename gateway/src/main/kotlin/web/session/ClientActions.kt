package web.session

import tsproto.ChannelEdits
import tsproto.Commands
import tsproto.TsClient
import web.*
import web.WebSession.OpState

internal fun WebSession.renameImpl(name: String) {
    val c = client ?: return
    if (name.isBlank()) return
    nickname = name
    c.sendCommand(Commands.build("clientupdate", "client_nickname" to name))
}

internal fun WebSession.personDetailsImpl(clid: Int) {
    val c = client ?: return
    c.sendCommand(Commands.build("clientinfo", "clid" to clid, "return_code" to "person-$clid"))
}

internal fun WebSession.pokeImpl(clid: Int, text: String = "") {
    val c = client ?: return
    if (clid <= 0) return
    val id = "poke-" + opSeq.incrementAndGet()
    pendingOps[id] = OpState("戳一戳", 1)
    c.sendCommand(
        Commands.build("clientpoke", "clid" to clid, "msg" to text.ifBlank { "戳了你一下" }, "return_code" to id)
    )
}

internal fun WebSession.setInputMutedImpl(muted: Boolean) {
    inputMuted = muted
    syncMutes()
    dirty.set(true)
}

internal fun WebSession.setOutputMutedImpl(muted: Boolean) {
    outputMuted = muted
    syncMutes()
    dirty.set(true)
}

internal fun WebSession.setAwayImpl(away: Boolean, message: String) {
    val c = client ?: return
    c.post { commitClient(c) {
        if (c.state != TsClient.State.CONNECTED) return@commitClient
        c.sendCommand(
            Commands.build("clientupdate", "client_away" to away, "client_away_message" to message)
        )
    } }
    dirty.set(true)
}

internal fun WebSession.kickClientImpl(clid: Int, fromChannel: Boolean, reason: String) {
    val c = client ?: return
    if (clid <= 0) return
    sendOp(
        c,
        "踢出成员",
        listOf(
            ChannelEdits.Edit(
                "clientkick",
                listOf(
                    "clid" to clid,
                    "reasonid" to if (fromChannel) 4 else 5,
                    "reasonmsg" to reason.trim().ifEmpty { null },
                ),
            )
        ),
    )
}

internal fun WebSession.banClientImpl(clid: Int, seconds: Int, reason: String) {
    val c = client ?: return
    if (clid <= 0) return
    sendOp(
        c,
        "封禁成员",
        listOf(
            ChannelEdits.Edit(
                "banclient",
                listOf(
                    "clid" to clid,
                    "time" to seconds.coerceAtLeast(0),
                    "banreason" to reason.trim().ifEmpty { null },
                ),
            )
        ),
    )
}

internal fun WebSession.syncMutes() {
    val c = client ?: return
    c.post { commitClient(c) {
        if (c.state != TsClient.State.CONNECTED) return@commitClient
        c.sendCommand(
            Commands.build("clientupdate", "client_input_muted" to inputMuted, "client_output_muted" to outputMuted)
        )
    } }
}
