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
import web.websocket.webSocketRoute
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

        webSocketRoute(access, history, authStore)
        staticRoutes(dist)
    }

}
