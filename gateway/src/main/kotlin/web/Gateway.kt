package web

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
import web.security.*
import web.websocket.ConnectionLimiter
import web.routes.*


internal val gatewayLog = LoggerFactory.getLogger("web-gateway")
private val log = gatewayLog


fun main() {
    val port = System.getenv("PORT")?.toIntOrNull() ?: 8080
    // 默认只监听本机：对外应该走 Nginx 的 443（wss），把 8080 直接暴露出去等于绕过 TLS。
    // 确实需要直连时再设 HOST=0.0.0.0。
    val host = System.getenv("HOST")?.takeIf { it.isNotBlank() } ?: "127.0.0.1"
    val dist = File(System.getenv("WEB_DIST") ?: "web/client/dist")
    val access = Access.fromEnvironment()
    // 直播厂商互斥校验：两套密钥同时出现、或 LIVE_PROVIDER 与实际配置不一致，直接拒绝启动。
    LiveProvider.validate()
    when {
        LiveProvider.enabled -> log.info("Live provider: ${LiveProvider.name}")
        else -> log.info("Live provider: 未配置（网页直播不可用，可只配 LIVEKIT_* 或 VOLC_RTC_* 之一）")
    }
    log.info("Listening on $host:$port, serving ${dist.absolutePath} ${if (dist.isDirectory) "" else "(not built yet: run npm run build in web/client)"}")
    when {
        access.token == null -> log.warn("ACCESS_TOKEN is not set: anyone who finds this address can connect through it")
        else -> log.info("A shared access token is required to open a socket")
    }
    if (access.origins.isEmpty()) log.warn("ALLOWED_ORIGINS is not set: only same-origin pages are accepted")
    else log.info("Origins accepted: ${access.origins.joinToString(", ")}")
    if (access.allowedInternalHosts.isNotEmpty()) {
        log.info("Internal hosts allowed explicitly: ${access.allowedInternalHosts.sorted().joinToString(", ")}")
    }
    log.info("Banner disk cache: ${BannerDiskCache.cacheDir()}")
    // 频道聊天历史：要跨重启，所以落盘。默认在工作目录下的 chat-history，可用 CHAT_HISTORY_DIR 挪走。
    val history = ChannelHistory(File(System.getenv("CHAT_HISTORY_DIR")?.takeIf { it.isNotBlank() } ?: "chat-history")) {
        log.info("chat history: $it")
    }
    val authStore = try {
        AuthStore(AuthEnv.dbPath()).also { log.info("Auth database: ${it.dbPath}") }
    } catch (e: Exception) {
        log.error("Failed to open auth database: ${e.javaClass.simpleName}")
        null
    }
    val gitHubAuth = GitHubAuth.fromEnvironment()
    if (gitHubAuth == null) log.warn("GitHub OAuth is not configured: /auth/github/* login and bind are disabled")
    else log.info("GitHub OAuth configured (callback ${gitHubAuth.config.redirectUri})")
    val mapayAuth = MapayAuth.fromEnvironment()
    if (mapayAuth == null) log.warn("Mapay login is not configured: /auth/mapay/* login and bind are disabled")
    else log.info("Mapay login configured (callback ${mapayAuth.config.redirectUri})")
    embeddedServer(Netty, port = port, host = host) {
        gateway(dist, access, history, authStore, gitHubAuth, mapayAuth)
    }.start(wait = true)
}

fun Application.gateway(
    dist: File,
    access: Access,
    history: ChannelHistory,
    authStore: AuthStore? = null,
    gitHubAuth: GitHubAuth? = null,
    mapayAuth: MapayAuth? = null,
) {
    install(WebSockets) {
        pingPeriodMillis = 20_000
        timeoutMillis = 60_000
        maxFrameSize = Limits.FRAME.toLong()
        masking = false
    }
    // 前端静态页面（https://ts.xinmouren.cn）与网关（https://ts.server.xinmouren.cn）分域部署后：
    // 跨域请求必须 allowCredentials = true 才会拿到 Access-Control-Allow-Credentials: true，
    // 并用 allowHeader 放行 Content-Type 与 X-File-Token。
    if (access.origins.isNotEmpty()) {
        install(CORS) {
            allowMethod(HttpMethod.Get)
            allowMethod(HttpMethod.Post)
            allowMethod(HttpMethod.Delete)
            allowHeader(HttpHeaders.ContentType)
            // 两个文件端点靠这个头认会话（见 WebSession.fileSessions），跨域部署时不能让预检拦下来
            allowHeader(FILE_TOKEN)
            allowCredentials = true
            for (o in access.origins) {
                runCatching {
                    val u = URI(o)
                    allowHost(u.host, schemes = listOfNotNull(u.scheme))
                }
            }
        }
    }

    routing {
        get("/healthz") { call.respondText("ok") }

        rtcRoutes(access)

        serverRoutes(access)

        mediaRoutes()

        accountRoutes(access)

        authRoutes(access)

        githubRoutes(access, authStore, gitHubAuth)

        mapayRoutes(access, authStore, mapayAuth)

        fileRoutes()

        webSocket("/ws") {
            val ip = clientIp(call)
            if (!access.originAllowed(call)) {
                log.info("[$ip] refused: origin ${call.request.headers[HttpHeaders.Origin]}")
                close(CloseReason(CloseReason.Codes.VIOLATED_POLICY, "origin not allowed"))
                return@webSocket
            }
            if (!ConnectionLimiter.acquire(ip)) {
                close(CloseReason(CloseReason.Codes.TRY_AGAIN_LATER, "too many connections"))
                return@webSocket
            }
            val out = Channel<Frame>(capacity = 256)
            val sender = launch { for (f in out) send(f) }
            // 浏览器若带着「记住我」cookie，就在这里把它换成账号快照；过期或未知的 id 当没带处理。
            val cookieId = call.request.cookies[ACCOUNT_COOKIE]
            val remembered = cookieId
                ?.takeIf { RememberedAccounts.enabled }
                ?.let { id -> RememberedAccounts.get(id)?.let { id to it } }
            if (cookieId != null) {
                log.info("[$ip] account cookie ${if (remembered != null) "accepted" else "unknown/expired"}")
            }
            val session = WebSession(
                sink = object : WebSession.Sink {
                    override fun text(json: String) {
                        out.trySend(Frame.Text(json))
                    }

                    override fun binary(bytes: ByteArray) {
                        // A full queue means this tab is not keeping up: dropping a voice frame is better than
                        // letting the delay grow.
                        out.trySend(Frame.Binary(true, bytes))
                    }
                },
                // info 而不是 debug：连接、出错、每次串流的开合都在这里，出问题时这是唯一的现场
                log = { log.info("[$ip] $it") },
                history = history,
                remembered = remembered,
                isAccountBound = { username -> authStore.hasThirdPartyBinding(username) },
            )
            try {
                // The password travels in a message, not in the URL, so it stays out of proxy and server logs.
                if (access.token != null) {
                    val first = withTimeoutOrNull(Limits.AUTH_MS) { incoming.receive() }
                    if (first == null || !access.tokenMatches(tokenOf(first))) {
                        log.info("[$ip] refused: no valid token")
                        close(CloseReason(CloseReason.Codes.VIOLATED_POLICY, "unauthorized"))
                        return@webSocket
                    }
                    out.trySend(Frame.Text("""{"t":"ready"}"""))
                }
                // 口令这一关过了，才把 cookie 记住的登录接上。
                session.resumeRemembered()
                for (frame in incoming) {
                    when (frame) {
                        is Frame.Text -> onText(session, frame.readText(), ip, access)
                        is Frame.Binary -> onBinary(session, frame.readBytes())
                        else -> {}
                    }
                }
            } catch (e: Exception) {
                log.debug("[$ip] socket ended: ${e.message}")
            } finally {
                session.close()
                sender.cancel()
                ConnectionLimiter.release(ip)
            }
        }
        staticRoutes(dist)
    }

}


/** The `token` field of an `auth` message, or null for anything else. */
private fun tokenOf(frame: Frame): String? {    val text = (frame as? Frame.Text)?.readText() ?: return null
    return try {
        val m = Json.parse(text) as? Map<*, *> ?: return null
        if (m["t"] != "auth") return null
        m["token"] as? String
    } catch (e: Exception) {
        null
    }
}





/** Text frames: what the tab wants. Anything unknown is ignored, so an older tab keeps working. */
private fun onText(session: WebSession, text: String, ip: String, access: Access) {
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
private fun onBinary(session: WebSession, bytes: ByteArray) {
    if (bytes.size < 2) return
    when (bytes[0].toInt()) {
        1 -> {
            val codec = bytes[1].toInt()
            if (codec != 4 && codec != 5) return
            session.voice(codec, bytes.copyOfRange(2, bytes.size))
        }
    }
}
