package web.session

import tsproto.ChannelEdits
import tsproto.Commands
import tsproto.Crypto
import tsproto.Json
import tsproto.ServerModel
import tsproto.TsClient
import web.*
import web.WebSession.OpState

internal fun WebSession.joinChannelImpl(channelId: Int, password: String = "", recovery: Long? = null) {
    if (recovery != null && recovery != attempt) return
    // 切频道等于离开这个房间：先把自己的网页直播停掉，免得别人还看到「直播中」。
    webLiveStop()
    val c = client ?: return
    val own = model.ownClientId
    if (own == 0) return
    // 频道密码不只用来进去：这个频道的文件区也要它，所以记下哈希，之后传文件时带上
    val hash = password.takeIf { it.isNotEmpty() }?.let { Crypto.hashPassword(it) }
    if (hash != null) channelPasswords[channelId] = hash
    c.sendCommand(
        Commands.build("clientmove", "clid" to own, "cid" to channelId, "cpw" to hash,
            "return_code" to recovery?.let { "recover-$it" })
    )
}

internal fun WebSession.createChannelImpl(
    name: String,
    description: String,
    kind: String,
    password: Boolean,
    newPassword: String,
    codec: Int,
    quality: Int,
    maxClients: Int,
    parent: Int,
    after: Int,
    iconId: Long?,
) {
    val c = client ?: return
    if (name.isBlank()) return
    val s = ChannelEdits.Settings(
        name = name,
        description = description,
        kind = kindOf(kind, ChannelEdits.Kind.PERMANENT),
        password = password,
        newPassword = newPassword,
        codec = codec,
        quality = quality,
        maxClients = maxClients,
        parent = parent,
        after = after,
        iconId = iconId ?: 0,
    )
    val create = ChannelEdits.create(s)
    if (iconId == null || iconId <= 0) {
        sendOp(c, "创建频道", listOf(create))
        return
    }
    // 图标是频道权限 `i_icon_id`：先建频道，等应答带回服务器分配的新 cid，再补 channeladdperm。
    val id = "chop-" + opSeq.incrementAndGet()
    pendingOps[id] = OpState("创建频道", 1)
    pendingCreateIcons[id] = iconId
    c.sendCommand(Commands.build(create.name, *(create.params + ("return_code" to id)).toTypedArray()))
}

internal fun WebSession.editChannelImpl(
    cid: Int,
    name: String?,
    description: String?,
    kind: String?,
    password: Boolean?,
    newPassword: String?,
    codec: Int?,
    quality: Int?,
    maxClients: Int?,
    parent: Int?,
    after: Int?,
    iconId: Long?,
) {
    val c = client ?: return
    // 读 model 必须在连接自己的线程上（ServerModel 不是线程安全的）
    c.post { commitClient(c) {
        val ch = model.channels[cid] ?: return@commitClient
        val cur = ChannelEdits.settingsOf(ch)
        val s = cur.copy(
            name = name ?: cur.name,
            description = description ?: cur.description,
            kind = if (kind != null) kindOf(kind, cur.kind) else cur.kind,
            password = password ?: cur.password,
            newPassword = newPassword ?: "",
            codec = codec ?: cur.codec,
            quality = quality ?: cur.quality,
            maxClients = maxClients ?: cur.maxClients,
            parent = parent ?: cur.parent,
            after = after ?: cur.after,
            iconId = iconId ?: cur.iconId,
        )
        val edits = ChannelEdits.edit(ch, s).toMutableList()
        // edit() 只在换父级时才带 order；同一父级下的排序要单独发一次 channel_order。
        if (s.parent == ch.parent && s.after != cur.after) edits += ChannelEdits.reorder(ch, s.after)
        sendOp(c, "修改频道", edits)
    } }
}

internal fun WebSession.deleteChannelImpl(cid: Int) {
    val c = client ?: return
    c.post { commitClient(c) {
        val ch = model.channels[cid] ?: return@commitClient
        sendOp(c, "删除频道", listOf(ChannelEdits.delete(ch)))
    } }
}

private fun WebSession.kindOf(value: String, fallback: ChannelEdits.Kind): ChannelEdits.Kind = when (value) {
    "permanent" -> ChannelEdits.Kind.PERMANENT
    "semi" -> ChannelEdits.Kind.SEMI_PERMANENT
    "temporary" -> ChannelEdits.Kind.TEMPORARY
    else -> fallback
}

/** 一批频道管理命令共用一个 return_code：全部成功、或任意一条失败时，回页面一条 chanOp。 */
internal fun WebSession.sendOp(c: TsClient, label: String, edits: List<ChannelEdits.Edit>) {
    if (edits.isEmpty()) return
    val id = "chop-" + opSeq.incrementAndGet()
    pendingOps[id] = OpState(label, edits.size)
    for (e in edits) {
        c.sendCommand(Commands.build(e.name, *(e.params + ("return_code" to id)).toTypedArray()))
    }
}

/** 频道管理命令的应答（带 return_code 的 error 帧）。[cid] 是 channelcreate 之类命令应答里带回的新频道 id。 */
internal fun WebSession.handleOpResult(returnCode: String, errorId: String?, message: String, extra: String?, cid: Int? = null) {
    val op = pendingOps[returnCode] ?: return
    if (errorId == null || errorId == "0") {
        // 新建频道且带了头像：拿到新 cid 后补一条 channeladdperm，仍用同一个 return_code，等它的应答再收尾。
        val icon = pendingCreateIcons.remove(returnCode)
        if (icon != null && icon > 0 && cid != null && cid > 0 && !op.failed) {
            val e = ChannelEdits.iconPerm(cid, icon)
            client?.sendCommand(Commands.build(e.name, *(e.params + ("return_code" to returnCode)).toTypedArray()))
            return
        }
        op.remaining -= 1
        if (op.remaining <= 0 && !op.failed) {
            pendingOps.remove(returnCode)
            pushOp(returnCode, op.label, true, null)
        }
    } else {
        op.failed = true
        pendingOps.remove(returnCode)
        pendingCreateIcons.remove(returnCode)
        pushOp(returnCode, op.label, false, errorText(errorId, message, extra))
    }
}

private fun WebSession.pushOp(id: String, label: String, ok: Boolean, err: String?) {
    sink.text(Json.write(mapOf("t" to "chanOp", "id" to id, "label" to label, "ok" to ok, "error" to err)))
}
