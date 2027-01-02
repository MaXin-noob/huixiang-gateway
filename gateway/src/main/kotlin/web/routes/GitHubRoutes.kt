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

internal fun Route.githubRoutes(access: Access, authStore: AuthStore?, gitHubAuth: GitHubAuth?) {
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
