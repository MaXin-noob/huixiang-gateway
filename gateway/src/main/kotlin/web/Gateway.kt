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

        /** Upload the signed-in account's online avatar. The browser already made it a <=320 px PNG. */
        post("/account/avatar") {
            if (!access.originAllowed(call)) {
                call.respond(HttpStatusCode.Forbidden, "origin not allowed")
                return@post
            }
            val session = call.fileSession()
            if (session == null) {
                call.respond(HttpStatusCode.Unauthorized, "会话已结束，刷新页面再连一次")
                return@post
            }
            val length = call.request.contentLength()
            if (length == null || length <= 0) {
                call.respond(HttpStatusCode.LengthRequired, "缺少图片内容")
                return@post
            }
            if (length > AccountSession.MAX_AVATAR_BYTES) {
                call.respond(HttpStatusCode.PayloadTooLarge, "头像文件太大")
                return@post
            }
            val bytes = call.receive<ByteArray>()
            if (bytes.size > AccountSession.MAX_AVATAR_BYTES) {
                call.respond(HttpStatusCode.PayloadTooLarge, "头像文件太大")
                return@post
            }
            val error = withContext(Dispatchers.IO) { session.accountSetAvatar(bytes) }
            if (error == null) call.respondText("ok")
            else call.respond(HttpStatusCode.BadRequest, AccountSession.avatarErrorText(error))
        }

        delete("/account/avatar") {
            if (!access.originAllowed(call)) {
                call.respond(HttpStatusCode.Forbidden, "origin not allowed")
                return@delete
            }
            val session = call.fileSession()
            if (session == null) {
                call.respond(HttpStatusCode.Unauthorized, "会话已结束，刷新页面再连一次")
                return@delete
            }
            val error = withContext(Dispatchers.IO) { session.accountRemoveAvatar() }
            if (error == null) call.respond(HttpStatusCode.NoContent)
            else call.respond(HttpStatusCode.BadRequest, AccountSession.avatarErrorText(error))
        }

        /**
         * 把「记住我」的 id 换成 HttpOnly cookie。只认网关自己刚发出去、还没过期的 id，其余一概拒绝：
         * 这个端点不能让任何人凭空拿到一个登录 cookie。
         */
        post("/account/resume") {
            if (!access.originAllowed(call)) {
                call.respond(HttpStatusCode.Forbidden, "origin not allowed")
                return@post
            }
            if (!RememberedAccounts.enabled) {
                call.respond(HttpStatusCode.NotFound, "登录记忆已关闭")
                return@post
            }
            val id = call.receiveText().trim()
            if (!validResumeId(id) || !RememberedAccounts.contains(id)) {
                call.respond(HttpStatusCode.NotFound, "登录已过期")
                return@post
            }
            call.response.headers.append(
                HttpHeaders.SetCookie,
                accountCookie(call, id, RememberedAccounts.ttlSeconds),
            )
            call.respond(HttpStatusCode.NoContent)
        }

        /** 显式退出登录：忘掉 cookie 指向的会话，并让浏览器删掉 cookie。 */
        delete("/account/resume") {
            if (!access.originAllowed(call)) {
                call.respond(HttpStatusCode.Forbidden, "origin not allowed")
                return@delete
            }
            call.request.cookies[ACCOUNT_COOKIE]?.let { RememberedAccounts.drop(it) }
            call.response.headers.append(HttpHeaders.SetCookie, forgottenAccountCookie(call))
            call.respond(HttpStatusCode.NoContent)
        }

        /** What a front end needs to know before it asks for a token: whether one is needed at all. */
        get("/auth") {
            call.respondText(
                Json.write(mapOf("required" to (access.token != null))),
                io.ktor.http.ContentType.Application.Json,
            )
        }

        /**
         * GitHub OAuth：登录（未登录态 → 已绑定则恢复 myTS 会话）、绑定（已登录 myTS 设置页发起）与解绑。
         * secret 与加密密钥只在网关；state 一次性、短时；跳回地址只从 WEB_APP_ORIGIN 拼装。
         */
        get("/auth/github/start") {
            val gh = gitHubAuth
            val store = authStore
            val origin = AuthEnv.webAppOrigin()
            if (gh == null || store == null) {
                call.respond(HttpStatusCode.ServiceUnavailable, "GitHub 登录未配置")
                return@get
            }
            val state = AuthStore.newStateToken()
            val expiresAt = System.currentTimeMillis() + AuthEnv.stateTtlSeconds() * 1000
            try {
                store.putState(state, "login", null, null, expiresAt)
            } catch (e: Exception) {
                log.info("github login state store failed: ${e.javaClass.simpleName}")
                call.redirectTo("$origin/?github_login=error")
                return@get
            }
            call.redirectTo(gh.authorizeUrl(state))
        }

        get("/auth/github/callback") {
            call.handleGitHubCallback(authStore, gitHubAuth, requiredMode = null)
        }

        get("/auth/github/bind/start") {
            val origin = AuthEnv.webAppOrigin()
            val gh = gitHubAuth
            val store = authStore
            if (gh == null || store == null) {
                call.redirectTo("$origin/?github_bind=error")
                return@get
            }
            if (!RememberedAccounts.enabled) {
                call.redirectTo("$origin/?github_bind=disabled")
                return@get
            }
            val cookieId = call.request.cookies[ACCOUNT_COOKIE]
            if (cookieId == null || !validResumeId(cookieId) || RememberedAccounts.get(cookieId) == null) {
                call.redirectTo("$origin/?github_bind=login")
                return@get
            }
            val state = AuthStore.newStateToken()
            val expiresAt = System.currentTimeMillis() + AuthEnv.stateTtlSeconds() * 1000
            try {
                store.putState(state, "bind", cookieId, null, expiresAt)
            } catch (e: Exception) {
                log.info("github bind state store failed: ${e.javaClass.simpleName}")
                call.redirectTo("$origin/?github_bind=error")
                return@get
            }
            call.redirectTo(gh.authorizeUrl(state))
        }

        get("/auth/github/bind/callback") {
            call.handleGitHubCallback(authStore, gitHubAuth, requiredMode = "bind")
        }

        get("/auth/github/status") {
            val username = call.currentMytsUsername()
            val binding = if (authStore != null && username != null) {
                try {
                    authStore.findBindingByMytsUsername(username)
                } catch (e: Exception) {
                    log.info("github binding lookup failed: ${e.javaClass.simpleName}")
                    null
                }
            } else null
            val payload = linkedMapOf<String, Any?>(
                "bound" to (binding != null),
                "login" to binding?.githubLogin,
                "rememberEnabled" to RememberedAccounts.enabled,
            )
            call.respondText(Json.write(payload), io.ktor.http.ContentType.Application.Json)
        }

        post("/auth/github/unbind") {
            if (!access.originAllowed(call)) {
                call.respond(HttpStatusCode.Forbidden, "origin not allowed")
                return@post
            }
            val store = authStore
            if (store == null) {
                call.respond(HttpStatusCode.ServiceUnavailable, "GitHub 绑定未配置")
                return@post
            }
            val username = call.currentMytsUsername()
            if (username == null) {
                call.respond(HttpStatusCode.Unauthorized, "会话已结束，刷新页面再连一次")
                return@post
            }
            try {
                store.deleteBindingsByMytsUsername(username)
            } catch (e: Exception) {
                log.info("github unbind failed: ${e.javaClass.simpleName}")
                call.respond(HttpStatusCode.InternalServerError, "解绑失败，请稍后重试")
                return@post
            }
            call.respond(HttpStatusCode.NoContent)
        }

        /**
         * 聚合登录（QQ / 微信）：与 GitHub 相同的 登录 / 绑定 / 解绑 状态机。
         * appkey 只在网关服务端调用 connect.php，绝不下发前端；state 一次性存放在 oauth_states。
         */
        get("/auth/mapay/start") {
            val origin = AuthEnv.webAppOrigin()
            val provider = MapayAuth.normalizeProvider(call.request.queryParameters["type"])
            val mapay = mapayAuth
            val store = authStore
            if (provider == null) {
                call.redirectTo("$origin/?mapay_login=error")
                return@get
            }
            if (mapay == null || store == null) {
                call.redirectTo("$origin/?mapay_login=error&mapay_type=$provider")
                return@get
            }
            val state = AuthStore.newStateToken()
            val expiresAt = System.currentTimeMillis() + maxOf(AuthEnv.stateTtlSeconds(), 600L) * 1000
            try {
                store.putState(state, "mapay_login", null, provider, expiresAt)
            } catch (e: Exception) {
                log.info("mapay login state store failed: ${e.javaClass.simpleName}")
                call.redirectTo("$origin/?mapay_login=error&mapay_type=$provider")
                return@get
            }
            val callback = MapayAuth.callbackWithState(mapay.config.redirectUri, state)
            val url = try {
                withContext(Dispatchers.IO) { mapay.loginUrl(provider, callback) }
            } catch (_: Exception) {
                null
            }
            if (url == null) {
                call.redirectTo("$origin/?mapay_login=error&mapay_type=$provider")
                return@get
            }
            call.redirectTo(url)
        }

        get("/auth/mapay/bind/start") {
            val origin = AuthEnv.webAppOrigin()
            val provider = MapayAuth.normalizeProvider(call.request.queryParameters["type"])
            val mapay = mapayAuth
            val store = authStore
            if (provider == null) {
                call.redirectTo("$origin/?mapay_bind=error")
                return@get
            }
            if (mapay == null || store == null) {
                call.redirectTo("$origin/?mapay_bind=error&mapay_type=$provider")
                return@get
            }
            if (!RememberedAccounts.enabled) {
                call.redirectTo("$origin/?mapay_bind=disabled&mapay_type=$provider")
                return@get
            }
            val cookieId = call.request.cookies[ACCOUNT_COOKIE]
            if (cookieId == null || !validResumeId(cookieId) || RememberedAccounts.get(cookieId) == null) {
                call.redirectTo("$origin/?mapay_bind=login&mapay_type=$provider")
                return@get
            }
            val state = AuthStore.newStateToken()
            val expiresAt = System.currentTimeMillis() + maxOf(AuthEnv.stateTtlSeconds(), 600L) * 1000
            try {
                store.putState(state, "mapay_bind", cookieId, provider, expiresAt)
            } catch (e: Exception) {
                log.info("mapay bind state store failed: ${e.javaClass.simpleName}")
                call.redirectTo("$origin/?mapay_bind=error&mapay_type=$provider")
                return@get
            }
            val callback = MapayAuth.callbackWithState(mapay.config.redirectUri, state)
            val url = try {
                withContext(Dispatchers.IO) { mapay.loginUrl(provider, callback) }
            } catch (_: Exception) {
                null
            }
            if (url == null) {
                call.redirectTo("$origin/?mapay_bind=error&mapay_type=$provider")
                return@get
            }
            call.redirectTo(url)
        }

        // 路由参数不能叫 state：微信回调会带空查询参数 `&state=`，Ktor 的 call.parameters 会被查询参数覆盖，
        // 导致拿不到路径里的 state。换成独立名字后 query 里的 state 不再冲突。
        get("/auth/mapay/callback/{mapayState}") {
            call.handleMapayCallback(authStore, mapayAuth, call.parameters["mapayState"])
        }

        get("/auth/mapay/status") {
            val username = call.currentMytsUsername()
            val rows = if (authStore != null && username != null) {
                try {
                    authStore.findMapayBindingsByMytsUsername(username)
                } catch (e: Exception) {
                    log.info("mapay binding lookup failed: ${e.javaClass.simpleName}")
                    emptyList()
                }
            } else emptyList()
            val latest = rows.groupBy { it.provider }.mapValues { (_, list) ->
                list.maxByOrNull { it.updatedAt }
            }
            fun item(provider: String): Map<String, Any?> {
                val binding = latest[provider]
                return linkedMapOf(
                    "bound" to (binding != null),
                    "login" to binding?.providerNickname?.takeIf { it.isNotBlank() },
                )
            }
            val payload = linkedMapOf<String, Any?>(
                "bindings" to linkedMapOf(
                    "qq" to item("qq"),
                    "wx" to item("wx"),
                ),
                "rememberEnabled" to RememberedAccounts.enabled,
            )
            call.respondText(Json.write(payload), io.ktor.http.ContentType.Application.Json)
        }

        post("/auth/mapay/unbind") {
            if (!access.originAllowed(call)) {
                call.respond(HttpStatusCode.Forbidden, "origin not allowed")
                return@post
            }
            val provider = MapayAuth.normalizeProvider(call.request.queryParameters["type"])
            if (provider == null) {
                call.respond(HttpStatusCode.BadRequest, "不支持的登录方式")
                return@post
            }
            val store = authStore
            if (store == null) {
                call.respond(HttpStatusCode.ServiceUnavailable, "聚合登录未配置")
                return@post
            }
            val username = call.currentMytsUsername()
            if (username == null) {
                call.respond(HttpStatusCode.Unauthorized, "会话已结束，刷新页面再连一次")
                return@post
            }
            try {
                store.deleteMapayBindingsByMytsUsernameAndProvider(username, provider)
            } catch (e: Exception) {
                log.info("mapay unbind failed: ${e.javaClass.simpleName}")
                call.respond(HttpStatusCode.InternalServerError, "解绑失败，请稍后重试")
                return@post
            }
            call.respond(HttpStatusCode.NoContent)
        }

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




private data class GitHubCallbackResult(val result: String, val account: RememberedAccount? = null)

private data class MapayCallbackOutcome(
    val mode: String,
    val provider: String,
    val result: String,
    val rememberedId: String? = null,
    val expiresAt: Long,
)

/** 聚合登录回调结果短期缓存：微信扫码时手机端与 PC 端可能先后回调同一 state。 */
private val mapayCallbackCache = ConcurrentHashMap<String, MapayCallbackOutcome>()

private fun cacheMapayOutcome(state: String, outcome: MapayCallbackOutcome) {
    val now = System.currentTimeMillis()
    if (mapayCallbackCache.size > 512) {
        mapayCallbackCache.entries.removeIf { it.value.expiresAt <= now }
    }
    mapayCallbackCache[state] = outcome
}

private suspend fun ApplicationCall.deliverMapayOutcome(outcome: MapayCallbackOutcome) {
    val origin = AuthEnv.webAppOrigin()
    if (outcome.mode == "mapay_bind") {
        redirectTo("$origin/?mapay_bind=${outcome.result}&mapay_type=${outcome.provider}")
        return
    }
    if (outcome.result == "ok" && outcome.rememberedId != null) {
        response.headers.append(
            HttpHeaders.SetCookie,
            accountCookie(this, outcome.rememberedId, RememberedAccounts.ttlSeconds),
        )
    }
    redirectTo("$origin/?mapay_login=${outcome.result}&mapay_type=${outcome.provider}")
}

/** 302 跳转：Location 由调用方按固定来源拼装，不接受用户可控地址。 */
private suspend fun ApplicationCall.redirectTo(url: String) {
    response.header(HttpHeaders.Location, url)
    respond(HttpStatusCode.Found)
}

/**
 * GitHub 授权回调的公共处理：一次性 state → 换 token → 取用户 → 按 mode 分派到登录或绑定。
 * 任何失败都只把固定结果码带回前端，不泄露内部细节。
 */
private suspend fun ApplicationCall.handleGitHubCallback(
    store: AuthStore?,
    gh: GitHubAuth?,
    requiredMode: String?,
) {
    val origin = AuthEnv.webAppOrigin()
    val state = request.queryParameters["state"]
    val row = if (store != null && !state.isNullOrBlank()) {
        try {
            store.takeState(state)
        } catch (_: Exception) {
            null
        }
    } else null
    if (store == null || gh == null || row == null) {
        redirectTo("$origin/?github_login=error")
        return
    }
    val mode = row.mode
    if (requiredMode != null && mode != requiredMode) {
        redirectTo("$origin/?github_login=error")
        return
    }
    val paramPrefix = if (mode == "bind") "github_bind" else "github_login"
    val error = request.queryParameters["error"]
    val code = request.queryParameters["code"]
    if (!error.isNullOrBlank() || code.isNullOrBlank()) {
        redirectTo("$origin/?$paramPrefix=error")
        return
    }
    val outcome = try {
        withContext(Dispatchers.IO) {
            val token = gh.exchangeCode(code) ?: return@withContext GitHubCallbackResult("error")
            val user = gh.fetchUser(token) ?: return@withContext GitHubCallbackResult("error")
            if (mode == "bind") {
                val ref = row.accountRef
                val saved = if (ref.isNullOrBlank()) null else RememberedAccounts.get(ref)
                if (saved == null) return@withContext GitHubCallbackResult("expired")
                val encrypted = gh.encrypt(GitHubAuth.encodeSnapshot(saved))
                store.upsertBinding(
                    githubUserId = user.id,
                    githubLogin = user.login,
                    mytsUsername = saved.username,
                    mytsEmail = saved.email.ifBlank { null },
                    encryptedSession = encrypted,
                )
                GitHubCallbackResult("ok")
            } else {
                val binding = store.getBinding(user.id) ?: return@withContext GitHubCallbackResult("unbound")
                val plain = gh.decrypt(binding.mytsSession) ?: return@withContext GitHubCallbackResult("expired")
                val saved = GitHubAuth.decodeSnapshot(plain) ?: return@withContext GitHubCallbackResult("expired")
                when (AccountSession.snapshotValid(saved)) {
                    true -> GitHubCallbackResult("ok", saved)
                    false -> GitHubCallbackResult("expired")
                    null -> GitHubCallbackResult("error")
                }
            }
        }
    } catch (e: Exception) {
        log.info("github ${if (mode == "bind") "bind" else "login"} callback failed: ${e.javaClass.simpleName}")
        GitHubCallbackResult("error")
    }
    if (mode == "bind") {
        redirectTo("$origin/?github_bind=${outcome.result}")
        return
    }
    if (outcome.result == "ok") {
        val saved = outcome.account
        val id = if (saved == null) null else RememberedAccounts.put(saved)
        if (saved == null || id == null) {
            redirectTo("$origin/?github_login=error")
            return
        }
        response.headers.append(
            HttpHeaders.SetCookie,
            accountCookie(this, id, RememberedAccounts.ttlSeconds),
        )
        redirectTo("$origin/?github_login=ok")
    } else {
        redirectTo("$origin/?github_login=${outcome.result}")
    }
}

/**
 * 聚合登录回调：路径中的一次性 state 定位登录/绑定意图，服务端用 code 换 social_uid 后
 * 查 mapay_bindings。失败只回固定结果码，不泄露 appkey 或第三方响应细节。
 */
private suspend fun ApplicationCall.handleMapayCallback(
    store: AuthStore?,
    mapay: MapayAuth?,
    rawState: String?,
) {
    val origin = AuthEnv.webAppOrigin()
    val state = rawState?.trim().orEmpty()
    val queryProvider = MapayAuth.normalizeProvider(request.queryParameters["type"])
    val typeSuffix = queryProvider?.let { "&mapay_type=$it" }.orEmpty()

    // 微信扫码：手机端和 PC 轮询页可能先后带同一 state 回调；短时复用第一次的结果（含 cookie id），
    // 避免第二次因 state 已消费而误报登录失败。
    if (state.isNotEmpty()) {
        val cached = mapayCallbackCache[state]
        if (cached != null && cached.expiresAt > System.currentTimeMillis()) {
            deliverMapayOutcome(cached)
            return
        }
    }

    var row: AuthStore.StateRow? = null
    var takeError: String? = null
    if (store != null && state.isNotEmpty()) {
        try {
            row = store.takeState(state)
        } catch (e: Exception) {
            takeError = e.javaClass.simpleName
        }
        if (row == null) {
            val found = try {
                store.findState(state)
            } catch (_: Exception) {
                null
            }
            if (found != null) {
                row = found
                try {
                    store.deleteState(state)
                } catch (_: Exception) {
                    // 缓存会拦截短时间内的重复回调；残留行稍后由过期清理回收。
                }
                log.info("mapay state fallback: takeError=${takeError ?: "not_found"} prefix=${state.take(8)}")
            } else if (takeError != null) {
                log.info("mapay takeState failed: $takeError prefix=${state.take(8)}")
            }
        }
    }
    if (row == null && store != null && mapay != null && state.length == 64) {
        val deadline = System.currentTimeMillis() + 2500
        while (System.currentTimeMillis() < deadline) {
            val cached = mapayCallbackCache[state]
            if (cached != null && cached.expiresAt > System.currentTimeMillis()) {
                deliverMapayOutcome(cached)
                return
            }
            delay(50)
        }
    }
    val mode = row?.mode
    if (store == null || mapay == null || row == null || (mode != "mapay_login" && mode != "mapay_bind")) {
        log.info("mapay callback rejected: state missing/expired${if (mode != null) " mode=$mode" else ""}")
        redirectTo("$origin/?mapay_login=error$typeSuffix")
        return
    }
    val isBind = mode == "mapay_bind"
    val provider = MapayAuth.normalizeProvider(row.redirectTo) ?: queryProvider
    if (provider == null) {
        redirectTo("$origin/?mapay_login=error$typeSuffix")
        return
    }
    val code = request.queryParameters["code"]
    if (code.isNullOrBlank()) {
        log.info("mapay ${if (isBind) "bind" else "login"} callback missing code provider=$provider")
        val cached = MapayCallbackOutcome(mode, provider, "error", expiresAt = System.currentTimeMillis() + 180_000)
        cacheMapayOutcome(state, cached)
        deliverMapayOutcome(cached)
        return
    }
    val outcome = try {
        withContext(Dispatchers.IO) {
            val user = mapay.exchangeCode(provider, code) ?: return@withContext GitHubCallbackResult("error")
            if (isBind) {
                val ref = row.accountRef
                val saved = if (ref.isNullOrBlank()) null else RememberedAccounts.get(ref)
                if (saved == null) return@withContext GitHubCallbackResult("expired")
                val encrypted = mapay.encrypt(GitHubAuth.encodeSnapshot(saved))
                store.upsertMapayBinding(
                    provider = provider,
                    socialUid = user.socialUid,
                    providerNickname = user.nickname.ifBlank { null },
                    mytsUsername = saved.username,
                    mytsEmail = saved.email.ifBlank { null },
                    encryptedSession = encrypted,
                )
                GitHubCallbackResult("ok")
            } else {
                val binding = store.getMapayBinding(provider, user.socialUid)
                    ?: return@withContext GitHubCallbackResult("unbound")
                val plain = mapay.decrypt(binding.mytsSession)
                    ?: return@withContext GitHubCallbackResult("expired")
                val saved = GitHubAuth.decodeSnapshot(plain)
                    ?: return@withContext GitHubCallbackResult("expired")
                when (AccountSession.snapshotValid(saved)) {
                    true -> GitHubCallbackResult("ok", saved)
                    false -> GitHubCallbackResult("expired")
                    null -> GitHubCallbackResult("error")
                }
            }
        }
    } catch (e: Exception) {
        log.info("mapay ${if (isBind) "bind" else "login"} callback failed: ${e.javaClass.simpleName}")
        GitHubCallbackResult("error")
    }
    var result = outcome.result
    var rememberedId: String? = null
    if (!isBind && result == "ok") {
        val saved = outcome.account
        val id = if (saved == null) null else RememberedAccounts.put(saved)
        if (saved == null || id == null) result = "error" else rememberedId = id
    }
    log.info("mapay ${if (isBind) "bind" else "login"} callback result=$result provider=$provider")
    val cached = MapayCallbackOutcome(
        mode = mode,
        provider = provider,
        result = result,
        rememberedId = rememberedId,
        expiresAt = System.currentTimeMillis() + 180_000,
    )
    cacheMapayOutcome(state, cached)
    deliverMapayOutcome(cached)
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
