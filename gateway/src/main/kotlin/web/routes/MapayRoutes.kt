package web.routes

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

internal fun Route.mapayRoutes(access: Access, authStore: AuthStore?, mapayAuth: MapayAuth?) {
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
}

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
