package web.websocket

import tsproto.FileTransfer
import tsproto.Json
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpMethod
import io.ktor.http.HttpStatusCode
import io.ktor.server.application.Application
import io.ktor.server.application.ApplicationCall
import io.ktor.server.application.install
import io.ktor.server.engine.embeddedServer
import io.ktor.server.netty.Netty
import io.ktor.server.plugins.cors.routing.CORS
import io.ktor.server.plugins.origin
import io.ktor.server.request.contentLength
import io.ktor.server.request.path
import io.ktor.server.request.receive
import io.ktor.server.request.receiveStream
import io.ktor.server.request.receiveText
import io.ktor.server.response.header
import io.ktor.server.response.respond
import io.ktor.server.response.respondBytes
import io.ktor.server.response.respondFile
import io.ktor.server.response.respondText
import io.ktor.server.routing.delete
import io.ktor.server.routing.get
import io.ktor.server.routing.post
import io.ktor.server.routing.routing
import io.ktor.server.websocket.WebSockets
import io.ktor.server.websocket.webSocket
import io.ktor.websocket.CloseReason
import io.ktor.websocket.Frame
import io.ktor.websocket.close
import io.ktor.websocket.readBytes
import io.ktor.websocket.readText
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import org.slf4j.LoggerFactory
import java.io.File
import java.net.InetAddress
import java.net.URI
import java.security.MessageDigest
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicInteger
import io.ktor.server.routing.Route
import web.*
import web.gatewayLog as log
import web.security.*
import web.routes.*

/** Text frames: what the tab wants. Anything unknown is ignored, so an older tab keeps working. */
internal fun onText(session: WebSession, text: String, ip: String, access: Access) {
    val m = try {
        Json.parse(text) as? Map<*, *> ?: return
    } catch (e: Exception) {
        log.debug("[$ip] unreadable message: ${e.message}")
        return
    }
    when (m["t"]) {
        "connect" -> {
            val host = (m["host"] as? String)?.trim().orEmpty()
            val port = (m["port"] as? Number)?.toInt() ?: 9987
            if (connectTargetRejected(host, port, access)) {
                session.reject("这个服务器地址不被允许", (m["recovery"] as? Number)?.toLong())
                return
            }
            session.connect(
                host = host,
                port = port,
                nickname = (m["nickname"] as? String).orEmpty(),
                password = (m["password"] as? String).orEmpty(),
                identityText = m["identity"] as? String,
                channel = (m["channel"] as? String).orEmpty(),
                channelPassword = (m["channelPassword"] as? String).orEmpty(),
                guest = m["guest"] == true,
                cloudIdentityId = m["cloudIdentityId"] as? String,
                recovery = (m["recovery"] as? Number)?.toLong(),
                expectedUid = m["expectedUid"] as? String,
            )
        }
        "leave" -> session.leave()
        "ping" -> session.pong(m["v"])
        "join" -> session.joinChannel((m["cid"] as? Number)?.toInt() ?: return, (m["password"] as? String).orEmpty(), (m["recovery"] as? Number)?.toLong())
        "say" -> session.sendMessage(
            (m["text"] as? String).orEmpty(),
            (m["channel"] as? Number)?.toInt() ?: 0,
            (m["client"] as? Number)?.toInt() ?: 0,
        )
        // 频道历史：只读。before 是上一页最早一条的时间，往上翻时带上；不给就是最近一屏。
        "history" -> session.requestHistory(
            channel = (m["channel"] as? Number)?.toInt() ?: return,
            before = (m["before"] as? Number)?.toLong() ?: 0L,
            limit = (m["limit"] as? Number)?.toInt() ?: 0,
        )
        "rename" -> session.rename((m["name"] as? String).orEmpty())
        "mute" -> {
            session.setInputMuted(m["input"] == true)
            session.setOutputMuted(m["output"] == true)
        }
        "away" -> session.setAway(m["away"] == true, (m["message"] as? String).orEmpty())
        "person" -> session.personDetails((m["clid"] as? Number)?.toInt() ?: return)
        // 「服务器事件」面板：把本会话最近的进出/切换事件补一份。
        "events" -> session.requestServerEvents()
        // 戳一戳：给某个在线成员发一条 clientpoke，结果以 chanOp 回页面（成功/失败提示）。
        "poke" -> session.poke((m["clid"] as? Number)?.toInt() ?: return, (m["msg"] as? String).orEmpty())
        "channel" -> onChannel(session, m)
        "stream" -> onStream(session, m)
        "file" -> onFile(session, m)
        "account" -> onAccount(session, m)
        "cloud" -> onCloud(session, m)
    }
}

/**
 * The myTeamSpeak account, which is independent of the voice connection: signing in does not join a server, and
 * leaving one does not sign out. The password and one-time code go over this socket only and are never logged.
 */
/**
 * 频道管理：建 / 删 / 改 / 踢 / 封。谁有权限由服务器判定，失败会以 chanOp 的中文错误回到页面。
 */
private fun onChannel(session: WebSession, m: Map<*, *>) {
    when (m["act"]) {
        "create" -> session.createChannel(
            name = (m["name"] as? String).orEmpty(),
            description = (m["description"] as? String).orEmpty(),
            kind = (m["kind"] as? String).orEmpty(),
            password = m["password"] == true,
            newPassword = (m["newPassword"] as? String).orEmpty(),
            codec = (m["codec"] as? Number)?.toInt() ?: 4,
            quality = (m["quality"] as? Number)?.toInt() ?: 6,
            maxClients = (m["maxClients"] as? Number)?.toInt() ?: -1,
            parent = (m["parent"] as? Number)?.toInt() ?: 0,
            after = (m["after"] as? Number)?.toInt() ?: 0,
            iconId = (m["iconId"] as? Number)?.toLong(),
        )
        "edit" -> session.editChannel(
            cid = (m["cid"] as? Number)?.toInt() ?: return,
            name = m["name"] as? String,
            description = m["description"] as? String,
            kind = m["kind"] as? String,
            password = m["password"] as? Boolean,
            newPassword = m["newPassword"] as? String,
            codec = (m["codec"] as? Number)?.toInt(),
            quality = (m["quality"] as? Number)?.toInt(),
            maxClients = (m["maxClients"] as? Number)?.toInt(),
            parent = (m["parent"] as? Number)?.toInt(),
            after = (m["after"] as? Number)?.toInt(),
            iconId = (m["iconId"] as? Number)?.toLong(),
        )
        "delete" -> session.deleteChannel((m["cid"] as? Number)?.toInt() ?: return)
        "kick" -> session.kickClient(
            clid = (m["clid"] as? Number)?.toInt() ?: return,
            fromChannel = m["fromChannel"] == true,
            reason = (m["reason"] as? String).orEmpty(),
        )
        "ban" -> session.banClient(
            clid = (m["clid"] as? Number)?.toInt() ?: return,
            seconds = (m["seconds"] as? Number)?.toInt() ?: 0,
            reason = (m["reason"] as? String).orEmpty(),
        )
    }
}

private fun onAccount(session: WebSession, m: Map<*, *>) {
    when (m["act"]) {
        "login" -> session.accountLogin(
            email = (m["email"] as? String).orEmpty(),
            password = (m["password"] as? String).orEmpty(),
            otp = (m["otp"] as? String).orEmpty(),
        )
        "logout" -> session.accountLogout()
        "refresh" -> session.accountRefresh()
    }
}

/**
 * Cloud chat over Matrix, signed-in accounts only: a friend list and one-to-one messages. The Matrix session is
 * minted from the same myTeamSpeak login as [onAccount]; the browser opens it lazily the first time the friends
 * panel is shown, so no chat traffic touches this socket until then.
 */
private fun onCloud(session: WebSession, m: Map<*, *>) {
    when (m["act"]) {
        "connect" -> session.cloudConnect()
        "disconnect" -> session.cloudDisconnect()
        "open" -> session.cloudOpen((m["friendId"] as? String).orEmpty())
        "send" -> session.cloudSend(
            roomId = (m["roomId"] as? String).orEmpty(),
            text = (m["text"] as? String).orEmpty(),
        )
        "history" -> session.cloudHistory((m["roomId"] as? String).orEmpty())
        "read" -> session.cloudMarkRead(
            roomId = (m["roomId"] as? String).orEmpty(),
            eventId = (m["eventId"] as? String).orEmpty(),
        )
        "refresh" -> session.cloudRefresh()
    }
}

/**
 * 文件区：只读——这里只有一个「列一层目录」的命令，字节走上面那个 HTTP 端点。
 *
 * 分开的原因在 [WebSession.fileSessions] 上写着——一句话：WebSocket 一帧 64 KB，搬大文件要自己写分片、
 * 重组和流控，而 HTTP 这三样都是现成的。
 */
private fun onFile(session: WebSession, m: Map<*, *>) {
    if (m["act"] != "list") return
    val cid = (m["cid"] as? Number)?.toInt() ?: return
    val path = filePath(m["path"] as? String) ?: return
    session.listFiles(cid, path)
}

/**
 * Screen and camera streams: the tab's capture and WebRTC live there, so all it sends here is what the TeamSpeak
 * server has to be told, and the session descriptions it wants mended on the way.
 */
private fun onStream(session: WebSession, m: Map<*, *>) {
    val to = (m["to"] as? Number)?.toInt() ?: 0
    val sdp = (m["sdp"] as? String).orEmpty()
    when (m["act"]) {
        "share" -> session.streamShare(
            kind = (m["kind"] as? Number)?.toInt() ?: 2,
            name = (m["name"] as? String)?.take(64).orEmpty(),
            audio = m["audio"] == true,
        )
        "stop" -> session.streamStop()
        "watch" -> session.streamWatch((m["streamer"] as? Number)?.toInt() ?: 0)
        "unwatch" -> session.streamUnwatch()
        // A session description is a few kilobytes; anything much larger is not one, and the command frame has a
        // ceiling of its own.
        "offer" -> if (to > 0 && sdp.length in 1..48_000) session.streamShareOffer(to, sdp)
        "answer" -> if (to > 0 && sdp.length in 1..48_000) session.streamAnswer(to, sdp)
        "candidate" -> {
            val candidate = (m["candidate"] as? String).orEmpty()
            if (to > 0 && candidate.length in 1..2_000) {
                session.streamCandidate(to, candidate, (m["mid"] as? String), (m["mLine"] as? Number)?.toInt())
            }
        }
    }
}

/** Binary frames: voice only, up. */
internal fun onBinary(session: WebSession, bytes: ByteArray) {
    if (bytes.size < 2) return
    when (bytes[0].toInt()) {
        1 -> {
            val codec = bytes[1].toInt()
            if (codec != 4 && codec != 5) return
            session.voice(codec, bytes.copyOfRange(2, bytes.size))
        }
    }
}
