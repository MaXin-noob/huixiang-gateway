package web

import tsproto.CloudTransport
import tsproto.HttpsCloudTransport
import tsproto.Json
import java.net.URLEncoder

object MapayEnv {
    const val DEFAULT_API_BASE = "https://login.mapay.cn"
    const val DEFAULT_REDIRECT_URI = "https://ts.server.xinmouren.cn/auth/mapay/callback"

    fun apiBase(): String =
        System.getenv("MAPAY_API_BASE")?.trim()?.trimEnd('/')?.takeIf { it.isNotEmpty() } ?: DEFAULT_API_BASE

    fun redirectUri(): String =
        System.getenv("MAPAY_REDIRECT_URI")?.trim()?.takeIf { it.isNotEmpty() } ?: DEFAULT_REDIRECT_URI
}

data class MapayConfig(
    val appId: String,
    val appKey: String,
    val redirectUri: String,
    val apiBase: String = MapayEnv.apiBase(),
) {
    override fun toString(): String = "MapayConfig(appId=$appId, redirectUri=$redirectUri)"
}

data class MapayUser(
    val provider: String,
    val socialUid: String,
    val accessToken: String?,
    val nickname: String,
    val avatar: String?,
)

/**
 * 聚合登录（login.mapay.cn）适配：QQ / 微信 / 支付宝。
 *
 * appid / appkey 只存在于网关进程内；所有接口都由网关在服务端调用，日志和异常文本不回显请求 URL。
 */
class MapayAuth(
    val config: MapayConfig,
    val crypto: AuthCrypto,
    private val http: CloudTransport = HttpsCloudTransport,
) {
    companion object {
        val SUPPORTED_PROVIDERS = setOf("qq", "wx", "alipay")

        fun normalizeProvider(raw: String?): String? =
            raw?.trim()?.lowercase()?.takeIf { it in SUPPORTED_PROVIDERS }

        fun fromEnvironment(): MapayAuth? {
            val appId = System.getenv("MAPAY_APPID")?.trim().orEmpty()
            val appKey = System.getenv("MAPAY_APPKEY")?.trim().orEmpty()
            if (appId.isEmpty() || appKey.isEmpty()) return null
            val key = AuthEnv.encryptionKey() ?: return null
            return MapayAuth(
                MapayConfig(
                    appId = appId,
                    appKey = appKey,
                    redirectUri = MapayEnv.redirectUri(),
                    apiBase = MapayEnv.apiBase(),
                ),
                AuthCrypto(key),
            )
        }

        private fun encode(value: String): String = URLEncoder.encode(value, "UTF-8")

        /** 把状态写到回调路径中，避免聚合登录追加 `?type=&code=` 时与已有查询参数冲突。 */
        fun callbackWithState(baseRedirectUri: String, state: String): String =
            baseRedirectUri.trimEnd('/') + "/" + state
    }

    fun encrypt(plain: ByteArray): ByteArray = crypto.encrypt(plain)

    fun decrypt(blob: ByteArray): ByteArray? = crypto.decrypt(blob)

    private fun endpoint(query: String): String = "${config.apiBase.trimEnd('/')}/connect.php?$query"

    /** 获取第三方登录跳转地址；失败返回 null。 */
    fun loginUrl(provider: String, redirectUri: String): String? {
        if (provider !in SUPPORTED_PROVIDERS) return null
        val url = endpoint(
            "act=login&appid=${encode(config.appId)}&appkey=${encode(config.appKey)}" +
                "&type=${encode(provider)}&redirect_uri=${encode(redirectUri)}"
        )
        return try {
            val reply = http.request(
                "GET",
                url,
                mapOf("Accept" to "application/json", "User-Agent" to "huixiang-gateway"),
                null,
            )
            if (reply.status !in 200..299) return null
            val parsed = Json.parse(reply.body.toString(Charsets.UTF_8)) as? Map<*, *> ?: return null
            if ((parsed["code"] as? Number)?.toInt() != 0) return null
            (parsed["url"] as? String)?.takeIf { it.startsWith("https://") || it.startsWith("http://") }
        } catch (_: Exception) {
            null
        }
    }

    /** 用回调 authorization code 在服务端换取第三方用户信息；失败返回 null。 */
    fun exchangeCode(provider: String, code: String): MapayUser? {
        if (provider !in SUPPORTED_PROVIDERS || code.isBlank()) return null
        val url = endpoint(
            "act=callback&appid=${encode(config.appId)}&appkey=${encode(config.appKey)}" +
                "&type=${encode(provider)}&code=${encode(code)}"
        )
        return try {
            val reply = http.request(
                "GET",
                url,
                mapOf("Accept" to "application/json", "User-Agent" to "huixiang-gateway"),
                null,
            )
            if (reply.status !in 200..299) return null
            val parsed = Json.parse(reply.body.toString(Charsets.UTF_8)) as? Map<*, *> ?: return null
            if ((parsed["code"] as? Number)?.toInt() != 0) return null
            val socialUid = (parsed["social_uid"] as? String)?.trim().orEmpty()
            if (socialUid.isEmpty()) return null
            MapayUser(
                provider = provider,
                socialUid = socialUid,
                accessToken = (parsed["access_token"] as? String)?.takeIf { it.isNotBlank() },
                nickname = (parsed["nickname"] as? String)?.trim().orEmpty(),
                avatar = (parsed["faceimg"] as? String)?.takeIf { it.isNotBlank() },
            )
        } catch (_: Exception) {
            null
        }
    }
}
