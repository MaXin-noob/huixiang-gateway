package web.session

import tsproto.Command
import tsproto.Commands
import tsproto.Crypto
import tsproto.FileTransfer
import tsproto.Json
import tsproto.TsClient
import web.*
import web.WebSession.Phase
import web.WebSession.Companion.NO_PERMISSION
import web.WebSession.Companion.WRONG_CHANNEL_PASSWORD
import web.WebSession.Companion.LEVEL_TOO_LOW
import web.WebSession.Companion.IDENTITY_ONLINE
import web.WebSession.Companion.CONNECT_FAILED_BANNED
import web.WebSession.Companion.BAN_FLOODING

internal fun WebSession.requestServerEventsImpl() {
    sink.text(Json.write(mapOf("t" to "serverEvents", "items" to recentEvents.toList())))
}

private fun WebSession.channelLabel(id: Int): String = model.channels[id]?.name ?: if (id > 0) "#$id" else ""

/** 记一条服务器事件并实时推给页面；[recentEvents] 保留最近 100 条给面板补历史。 */
private fun WebSession.pushServerEvent(
    ev: String,
    name: String,
    channel: String = "",
    from: String = "",
    to: String = "",
    reason: Int = 0,
    reasonMsg: String = "",
    invoker: String = "",
) {
    val item = linkedMapOf<String, Any>(
        "t" to "serverEvent",
        "ev" to ev,
        "name" to name,
        "channel" to channel,
        "from" to from,
        "to" to to,
        "reason" to reason,
        "reasonMsg" to reasonMsg,
        "invoker" to invoker,
        "time" to System.currentTimeMillis(),
    )
    recentEvents.addLast(item)
    while (recentEvents.size > 100) recentEvents.removeFirst()
    sink.text(Json.write(item))
}

internal fun WebSession.onConnectedImpl(clientId: Int) {
    phase = Phase.CONNECTED
    error = null
    val c = client
    // The groups (for their icons) and the rest of the server's own details; a refusal just leaves them out.
    listOf("servergrouplist", "channelgrouplist", "servergetvariables").forEachIndexed { i, cmd ->
        c?.sendCommand(Commands.build(cmd, "return_code" to "quiet-$i"))
    }
    syncMutes()
    dirty.set(true)

    // Both optional identity publications are fetched off the TeamSpeak thread. Capture the exact MyTS
    // identity used in this connection so a delayed response can never publish a different account's data.
    val myTsIdentity = voiceIdentityForClient
    if (c != null && myTsIdentity != null) {
        val lease = connectionLease()
        account.sendVoiceData { data ->
            commitCurrent(lease) {
                if (c.state == TsClient.State.CONNECTED && voiceIdentityForClient === myTsIdentity && account.voiceIdentity() === myTsIdentity) {
                    c.sendMyTsData(data)
                }
            }
        }
        account.sendVoiceChatTag { payload ->
            commitCurrent(lease) {
                if (c.state == TsClient.State.CONNECTED && voiceIdentityForClient === myTsIdentity && account.voiceIdentity() === myTsIdentity) {
                    c.sendMyTsChatTag(payload)
                }
            }
        }
    } else {
        log("$address: myTeamSpeak chat tag sync skipped (NO_VOICE_IDENTITY)")
    }
}

internal fun WebSession.onCommandImpl(cmd: Command) {
    // 文件传输的应答也走这条命令流，先让 FileTransfer 挑走它的，剩下的才进模型
    ft?.onCommand(cmd)
    when (cmd.name) {
        // 服务器事件：记录谁进来 / 离开 / 切换频道（在 model.apply 之前读，才能拿到移动前的旧频道）。
        "notifycliententerview" -> for (g in cmd.groups) {
            if (g["client_type"] == "1") continue
            val id = g["clid"]?.toIntOrNull() ?: continue
            val ctid = g["ctid"]?.toIntOrNull() ?: continue
            val cfid = g["cfid"]?.toIntOrNull() ?: 0
            if (cfid > 0) continue // 换频道由 notifyclientleftview 记成 move，避免重复
            val who = g["client_nickname"] ?: model.clients[id]?.nickname ?: "Client $id"
            pushServerEvent("enter", who, channel = channelLabel(ctid))
        }
        "notifyclientmoved" -> for (g in cmd.groups) {
            if (g["client_type"] == "1") continue
            val id = g["clid"]?.toIntOrNull() ?: continue
            val to = g["ctid"]?.toIntOrNull() ?: continue
            val who = if (id == model.ownClientId) nickname
            else (model.clients[id]?.nickname ?: g["client_nickname"] ?: "Client $id")
            val fromCh = model.clients[id]?.channel ?: 0
            pushServerEvent(
                "move", who,
                from = channelLabel(fromCh), to = channelLabel(to),
                reason = g["reasonid"]?.toIntOrNull() ?: 0, invoker = g["invokername"] ?: "",
            )
        }
        "notifyclientleftview" -> for (g in cmd.groups) {
            if (g["client_type"] == "1") continue
            val id = g["clid"]?.toIntOrNull() ?: continue
            val target = g["ctid"]?.toIntOrNull() ?: 0
            val reason = g["reasonid"]?.toIntOrNull() ?: 0
            val who = if (id == model.ownClientId) nickname
            else (model.clients[id]?.nickname ?: g["client_nickname"] ?: "Client $id")
            val invoker = g["invokername"] ?: ""
            if (target > 0 && reason in listOf(0, 1, 4)) {
                val fromCh = model.clients[id]?.channel ?: 0
                pushServerEvent(
                    "move", who,
                    from = channelLabel(fromCh), to = channelLabel(target),
                    reason = reason, invoker = invoker,
                )
            } else {
                pushServerEvent(
                    "leave", who,
                    reason = reason, reasonMsg = g["reasonmsg"] ?: "", invoker = invoker,
                )
            }
        }
        // Everyone on the server, not only the people in our own channel.
        "channellistfinished" -> {
            client?.sendCommand("channelsubscribeall")
            if (!ownEnterLogged && model.ownClientId > 0) {
                val ch = model.clients[model.ownClientId]?.channel ?: 0
                if (ch > 0) {
                    ownEnterLogged = true
                    pushServerEvent("enter", nickname, channel = channelLabel(ch))
                }
            }
            // The server's plain channellist carries no channel_description, so ask for each channel's
            // description once; it comes back as notifychanneledited and the model stores it.
            for (ch in model.channels.values) {
                if (!descRequested.add(ch.id)) continue
                client?.sendCommand(Commands.build("channelgetdescription", "cid" to ch.id))
            }
        }
        "notifychannelcreated" -> client?.sendCommand(Commands.build("channelsubscribe", "cid" to cmd["cid"]))
        "notifytextmessage" -> handleChatEvent(cmd)
        // 有人戳了戳我：把发起人转给页面弹提示（不进聊天记录，和官方客户端一致）。
        "notifyclientpoke" -> {
            sink.text(
                Json.write(
                    mapOf(
                        "t" to "poke",
                        "from" to (cmd["invokerid"]?.toIntOrNull() ?: 0),
                        "name" to cmd["invokername"].orEmpty(),
                        "uid" to cmd["invokeruid"].orEmpty(),
                        "msg" to cmd["msg"].orEmpty(),
                    )
                )
            )
        }
        "error" -> {
            val id = cmd["id"]
            val rc = cmd["return_code"]
            // 带 return_code 的是某一条命令的应答（文件传输、静默查询、频道管理），该由发命令的那一方处理：
            // 空文件夹的 1281、没权限的 2568 都会这样回来，报到会话级就成了莫名其妙的红条
            if (rc != null) {
                if (attempt != null && rc == "recover-$attempt" && id != null && id != "0") {
                    joinError = channelFailure(id)
                    dirty.set(true)
                }
                if (!handleServerSettingResult(rc, id, cmd["msg"].orEmpty(), cmd["extra_msg"])) {
                    handleOpResult(rc, id, cmd["msg"].orEmpty(), cmd["extra_msg"], cmd["cid"]?.toIntOrNull())
                }
            } else if (id != null && id != "0") {
                error = errorText(id, cmd["msg"].orEmpty(), cmd["extra_msg"])
                dirty.set(true)
                log("$address: server error $id ${cmd["msg"]}")
            }
        }
        // 某人的资料卡：只认我们主动问过的那条应答（return_code=person-<clid>），
        // 把服务器愿意公开的字段转给前端补全（版本、平台、地区、在线时长、描述）。
        "clientinfo", "clientvariables" -> {
            val rc = cmd["return_code"].orEmpty()
            if (rc.startsWith("person-")) {
                for (g in cmd.groups) {
                    val id = g["clid"]?.toIntOrNull() ?: continue
                    sink.text(
                        Json.write(
                            mapOf(
                                "t" to "person",
                                "id" to id,
                                "description" to g["client_description"].orEmpty(),
                                "country" to g["client_country"].orEmpty(),
                                "platform" to g["client_platform"].orEmpty(),
                                "version" to g["client_version"].orEmpty(),
                                "connectionTime" to (g["client_connection_start_time"]?.toLongOrNull() ?: 0L),
                                "userTag" to userTagText(g["client_user_tag"]),
                            )
                        )
                    )
                }
            }
        }
    }
    if (model.apply(cmd)) {
        refreshLiveRoom()
        dirty.set(true)
    }
    // 连上时被直接丢进某个频道的话，密码到这里才有频道 id 可挂
    if (pendingChannelPassword.isNotEmpty()) {
        val own = model.ownChannel?.id ?: 0
        if (own > 0) {
            channelPasswords.putIfAbsent(own, Crypto.hashPassword(pendingChannelPassword))
            pendingChannelPassword = ""
        }
    }
    maybeFetchBanner()
    // After the model, which also reads these (the streaming flag): the bridge only relays, it hides nothing.
    streams.onCommand(cmd)
}

internal fun WebSession.errorText(id: String, msg: String, extra: String?): String {
    // 519 的 extra_msg 是「需要的安全等级」这个数字，已在下面用掉，不再当补充说明重复显示。
    val hint = extra?.trim()?.takeIf { it.isNotEmpty() && id != LEVEL_TOO_LOW }
    val base = when (id) {
        WRONG_CHANNEL_PASSWORD -> "频道密码不正确"
        NO_PERMISSION -> if (msg.isBlank()) "没有权限执行这个操作" else "没有权限执行这个操作（$msg）"
        // The server wants a stronger identity than the one this tab has: it has to be raised, which takes a while.
        LEVEL_TOO_LOW -> {
            val level = extra?.toIntOrNull() ?: 0
            "该服务器要求身份安全等级 $level，当前身份等级不够。请让本站在服务端提升身份后重试"
        }
        IDENTITY_ONLINE -> "这个身份已经在服务器上登录了（同一个身份不能同时在线两次）"
        CONNECT_FAILED_BANNED -> "你已被该服务器封禁，连接被拒绝。常见原因是本站共享的出口 IP 或本机匿名身份触发了服务器风控"
        BAN_FLOODING -> "连接被该服务器按「洪泛」临时封禁（flood ban），通常是连接或查询过于频繁，请稍等一段时间再试"
        else -> msg.ifBlank { "服务器返回错误 $id" }
    }
    // 服务器在错误里附带的额外说明（例如「N 秒后可重试」）也展示出来，不让用户猜。
    return if (hint != null) "$base（服务器提示：$hint）" else base
}
