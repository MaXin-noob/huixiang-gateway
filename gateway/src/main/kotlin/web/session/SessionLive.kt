package web.session

import tsproto.Json
import web.*
import web.WebSession.Phase
import web.WebSession.Companion.allSessions

/** Leaf lock: never acquires a WebSession lock during cross-session broadcast. */
internal class SessionLiveRoom {
    @Volatile private var room: String? = null
    fun current(): String? = room
    @Synchronized fun update(value: String?) { room = value }
    @Synchronized fun emit(expected: String, action: () -> Unit) {
        if (room == expected) action()
    }
}

internal fun WebSession.liveRoomKeyImpl(): String? = liveRoomState.current()

/** Called on the TS callback thread while it owns the session monitor. */
internal fun WebSession.refreshLiveRoom() {
    val ownChannel = model.ownChannel?.id ?: 0
    val next = if (serverKey.isNotEmpty() && ownChannel > 0) LiveKit.roomName(serverKey, ownChannel) else null
    if (next != liveRoomState.current()) {
        webLiveStop()
        liveRoomState.update(next)
    }
}

internal fun WebSession.liveEmitImpl(room: String, json: String) {
    liveRoomState.emit(room) { if (!lifecycle.closed) sink.text(json) }
}

internal fun WebSession.liveTokenImpl(publish: Boolean): LiveKit.TokenResult {
    if (!LiveProvider.enabled) {
        return LiveKit.TokenResult(false, error = "网关没有配置直播厂商", status = 503)
    }
    if (phase != Phase.CONNECTED) {
        return LiveKit.TokenResult(false, error = "还没有连上服务器", status = 409)
    }
    val room = liveRoomKey()?.takeIf { it.isNotEmpty() }
        ?: return LiveKit.TokenResult(false, error = "还没有加入频道", status = 409)
    val own = model.ownClient
        ?: return LiveKit.TokenResult(false, error = "还没有加入频道", status = 409)
    // identity 前缀区分角色：p 是主播、v 是观众，前端按 p<clientId> 只订阅某个人的画面。
    // 注意：火山 RTC 对 userId 有硬约束——长度 ≤128 字节，且只能含 a-z A-Z 0-9 @ - _ .
    // 所以这里只用服务端分配的数值 clientId（own.id），不再拼接 TeamSpeak UID（可能含 +/=/ 等非法字符）。
    val role = if (publish) "p" else "v"
    val identity = "$role${own.id}"
    return when (LiveProvider.name) {
        "livekit" -> LiveKit.TokenResult(
            ok = true,
            provider = "livekit",
            url = LiveKitConfig.url,
            token = LiveKit.sign(identity, own.nickname, room, publish),
        )
        "volcengine" -> LiveKit.TokenResult(
            ok = true,
            provider = "volcengine",
            appId = VolcRtcConfig.appId,
            room = room,
            userId = identity,
            token = VolcRtc.generate(room, identity, 6 * 3600, canPublish = publish),
        )
        else -> LiveKit.TokenResult(false, error = "未知的直播厂商", status = 503)
    }
}

internal fun WebSession.webLiveStartImpl(): String? {
    if (!LiveProvider.enabled) return "网关没有配置直播厂商"
    if (lifecycle.closed || phase != Phase.CONNECTED) return "还没有连上服务器"
    val room = liveRoomKey()?.takeIf { it.isNotEmpty() } ?: return "还没有加入频道"
    val own = model.ownClient ?: return "还没有加入频道"
    val publisher = LiveKit.Publisher(own.id, own.nickname, own.uid)
    LiveKit.add(room, publisher)
    liveRegistration = room to publisher
    broadcastLive(room, mapOf("t" to "weblive", "event" to "started", "from" to own.id, "name" to own.nickname))
    return null
}

internal fun WebSession.webLiveStopImpl() {
    val (room, registered) = liveRegistration ?: return
    liveRegistration = null
    val publisher = LiveKit.remove(room, registered.clientId, registered) ?: return
    broadcastLive(room, mapOf("t" to "weblive", "event" to "stopped", "from" to publisher.clientId))
}

private fun WebSession.broadcastLive(room: String, message: Map<String, Any?>) {
    val json = Json.write(message)
    for (session in allSessions) {
        session.liveEmit(room, json)
    }
}
