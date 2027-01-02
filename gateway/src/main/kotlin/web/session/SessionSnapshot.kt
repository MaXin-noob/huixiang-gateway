package web.session

import tsproto.Json
import tsproto.ServerModel
import web.*


internal fun WebSession.snapshotText(): String = Json.write(
    linkedMapOf(
        "t" to "state",
        "phase" to phase.name.lowercase(),
        "recovery" to attempt,
        "voiceUid" to voiceUid,
        "disconnect" to disconnect,
        "joinError" to joinError,
        "error" to error,
        "address" to address,
        "nickname" to nickname,
        "serverName" to model.serverName,
        "welcome" to model.welcomeMessage,
        "ownId" to model.ownClientId,
        "ownChannel" to (model.ownChannel?.id ?: 0),
        "inputMuted" to inputMuted,
        "outputMuted" to outputMuted,
        "away" to (model.clients[model.ownClientId]?.away ?: false),
        "awayMessage" to (model.clients[model.ownClientId]?.awayMessage ?: ""),
        "clientCount" to model.clients.values.count { it.type == 0 },
        "fileToken" to fileId,
        "avatarToken" to avatarId,
        // 同频道里正在网页直播的人：新打开的标签页靠它显示「直播中」，不用等广播。
        "webLive" to (liveRoomKey()?.let { room -> LiveKit.list(room).map { mapOf("from" to it.clientId, "name" to it.name) } } ?: emptyList()),
        "server" to serverInfo(),
        "tree" to model.tree().map { node(it) },
    )
)

/**
 * The details the server told about itself, for the tab's info panel. Everything comes from the
 * `virtualserver_*` variables [ServerModel] already collected (initserver / servergetvariables), so a server
 * that keeps them quiet just leaves the fields out and the panel shows less.
 */
private fun WebSession.serverInfo(): Map<String, Any?> {
    val v = model.serverVars
    val gfx = v["virtualserver_hostbanner_gfx_url"]?.trim().orEmpty()
    // https 的浏览器自己加载；ts3image 的走共享缓存（按横幅地址的稳定键），还没到就先不给
    val bytes = banner
    val key = currentBannerKey
    val bannerUrl = when {
        gfx.startsWith("https://", ignoreCase = true) -> gfx
        // 地址带上内容的版本号：内容不变则地址不变，浏览器与反代才能命中缓存。
        bytes != null && key != null -> "/server-banner/$key?v=${bytes.contentHashCode().toUInt().toString(16)}"
        else -> null
    }
    return linkedMapOf(
        "maxClients" to v["virtualserver_maxclients"]?.toIntOrNull(),
        "clientsOnline" to v["virtualserver_clientsonline"]?.toIntOrNull(),
        "channelsOnline" to v["virtualserver_channelsonline"]?.toIntOrNull(),
        "uptime" to v["virtualserver_uptime"]?.toLongOrNull(),
        "receivedAt" to v["received_at"]?.toLongOrNull(),
        "createdAt" to v["virtualserver_created"]?.toLongOrNull(),
        "platform" to v["virtualserver_platform"],
        "version" to v["virtualserver_version"],
        // 只暴露“是否需要密码”，实际密码永远不离开网关；拿不到变量就是 null（老服务器可能不提供）。
        "passwordRequired" to passwordRequiredOf(v),
        "bannerUrl" to bannerUrl,
        "bannerLink" to v["virtualserver_hostbanner_url"]?.takeIf { it.startsWith("https://", true) },
        "hostbuttonUrl" to v["virtualserver_hostbutton_url"]?.takeIf { it.startsWith("http") },
        "hostbuttonTooltip" to v["virtualserver_hostbutton_tooltip"]?.takeIf { it.isNotBlank() },
    )
}

private fun WebSession.node(n: ServerModel.Node): Map<String, Any?> = linkedMapOf(
    "id" to n.channel.id,
    "parent" to n.channel.parent,
    "name" to n.channel.name,
    "display" to n.channel.displayName,
    "spacer" to (n.channel.spacer != null),
    "password" to n.channel.hasPassword,
    "topic" to n.channel.topic,
    "codec" to n.channel.codec,
    "quality" to n.channel.codecQuality,
    "description" to n.channel.description,
    "kind" to when {
        n.channel.permanent -> "permanent"
        n.channel.semiPermanent -> "semi"
        else -> "temporary"
    },
    "order" to n.channel.order,
    "iconId" to n.channel.iconId,
    "neededTalkPower" to n.channel.neededTalkPower,
    "maxClients" to n.channel.maxClients,
    "clients" to n.clients.map { client(it) },
    "children" to n.children.map { node(it) },
)

private fun WebSession.client(c: ServerModel.Client): Map<String, Any?> = linkedMapOf(
    "id" to c.id,
    "nickname" to c.nickname,
    "uid" to c.uid,
    "talking" to c.talking,
    "away" to c.away,
    "awayMessage" to c.awayMessage,
    "inputMuted" to c.inputMuted,
    "outputMuted" to c.outputMuted,
    "talkPower" to c.talkPower,
    "isTalker" to c.isTalker,
    "priority" to c.prioritySpeaker,
    "streaming" to c.streaming,
    "avatar" to c.avatar,
    "avatarName" to c.avatarName,
    "myTeamSpeakAvatar" to c.myTeamSpeakAvatar,
    "userTag" to userTagText(c.userTag),
    "description" to c.description,
    "country" to c.country,
    "platform" to c.platform,
    "version" to c.version,
    "connectionTime" to c.connectionStart,
    "channelGroup" to (model.channelGroups[c.channelGroup]?.name ?: ""),
    "serverGroups" to c.serverGroups.mapNotNull { model.serverGroups[it]?.name },
    "badges" to model.badges(c),
)

/**
 * client_user_tag 是官方签名的 JSON（{myts_token, tag, updated}）；网页只展示公开的 tag 文本，
 * 不把签名令牌带进前端。解析失败或没有 tag 时返回空串。
 */
internal fun WebSession.userTagText(raw: String?): String {
    val text = raw?.trim().orEmpty()
    if (text.isEmpty()) return ""
    return try {
        val parsed = Json.parse(text)
        val tag = (parsed as? Map<*, *>)?.get("tag") as? String
        tag?.trim().orEmpty()
    } catch (_: Exception) {
        ""
    }
}
