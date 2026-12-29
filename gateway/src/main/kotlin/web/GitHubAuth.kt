package web

import tsproto.CloudTransport
import tsproto.HttpsCloudTransport
import tsproto.Json
import java.io.ByteArrayOutputStream
import java.net.URLEncoder
import java.security.SecureRandom
import java.util.Base64
import javax.crypto.Cipher
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec

/** 认证相关的环境变量读取；不记录任何密钥值。 */
object AuthEnv {
    const val DEFAULT_WEB_APP_ORIGIN = "https://ts.xinmouren.cn"
    const val DEFAULT_DB_PATH = "/opt/huixiang/data/auth.db"
    const val DEFAULT_STATE_TTL_SECONDS = 300L

    fun webAppOrigin(): String =
        (System.getenv("WEB_APP_ORIGIN")?.trim()?.trimEnd('/')).takeUnless { it.isNullOrEmpty() } ?: DEFAULT_WEB_APP_ORIGIN

    fun dbPath(): String =
        System.getenv("AUTH_DB_PATH")?.trim()?.takeIf { it.isNotEmpty() } ?: DEFAULT_DB_PATH

    fun stateTtlSeconds(): Long =
        (System.getenv("AUTH_STATE_TTL_SECONDS")?.trim()?.toLongOrNull() ?: DEFAULT_STATE_TTL_SECONDS)
            .coerceIn(30L, 3600L)

    /** AUTH_ENCRYPTION_KEY：base64 编码的 32 字节 AES-256 密钥；缺失或格式不对返回 null。 */
    fun encryptionKey(): ByteArray? {
        val raw = System.getenv("AUTH_ENCRYPTION_KEY")?.trim().orEmpty()
        if (raw.isEmpty()) return null
        return try {
            Base64.getDecoder().decode(raw).takeIf { it.size == 32 }
        } catch (_: Exception) {
            null
        }
    }
}

/** AES-256-GCM：BLOB = nonce(12) || ciphertext || tag(16)。GitHub 与聚合登录共用同一把密钥。 */
class AuthCrypto(key: ByteArray) {
    private val keySpec = SecretKeySpec(key, "AES")
    private val random = SecureRandom()

    companion object {
        private const val GCM_NONCE_BYTES = 12
        private const val GCM_TAG_BITS = 128
        private const val GCM_TAG_BYTES = GCM_TAG_BITS / 8
    }

    fun encrypt(plain: ByteArray): ByteArray {
        val nonce = ByteArray(GCM_NONCE_BYTES)
        random.nextBytes(nonce)
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, keySpec, GCMParameterSpec(GCM_TAG_BITS, nonce))
        val sealed = cipher.doFinal(plain)
        return ByteArrayOutputStream(nonce.size + sealed.size).apply {
            write(nonce)
            write(sealed)
        }.toByteArray()
    }

    /** 解密失败（格式不对、密钥不匹配、被篡改）返回 null。 */
    fun decrypt(blob: ByteArray): ByteArray? {
        if (blob.size < GCM_NONCE_BYTES + GCM_TAG_BYTES) return null
        return try {
            val nonce = blob.copyOfRange(0, GCM_NONCE_BYTES)
            val body = blob.copyOfRange(GCM_NONCE_BYTES, blob.size)
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.DECRYPT_MODE, keySpec, GCMParameterSpec(GCM_TAG_BITS, nonce))
            cipher.doFinal(body)
        } catch (_: Exception) {
            null
        }
    }
}

data class GitHubConfig(
    val clientId: String,
    val clientSecret: String,
    val redirectUri: String,
    /** AES-256 的 32 字节原始密钥。 */
    val encryptionKey: ByteArray,
    val webAppOrigin: String = AuthEnv.webAppOrigin(),
) {
    override fun toString(): String = "GitHubConfig(clientId=***, redirectUri=$redirectUri)"
}

data class GitHubUser(val id: Long, val login: String)

/**
 * GitHub OAuth 适配与 myTS 快照加解密。
 *
 * secret 与加密密钥只存在于网关进程内，任何日志、异常文本和响应都不会带出它们。
 */
class GitHubAuth(
    val config: GitHubConfig,
    private val http: CloudTransport = HttpsCloudTransport,
) {
    private val crypto = AuthCrypto(config.encryptionKey)

    companion object {
        private const val AUTHORIZE_ENDPOINT = "https://github.com/login/oauth/authorize"
        private const val TOKEN_ENDPOINT = "https://github.com/login/oauth/access_token"
        private const val USER_ENDPOINT = "https://api.github.com/user"

        /**
         * 从环境变量构造；缺少必填配置或密钥长度不是 32 字节时返回 null（路由会按未配置处理）。
         */
        fun fromEnvironment(): GitHubAuth? {
            val clientId = System.getenv("GITHUB_CLIENT_ID")?.trim().orEmpty()
            val clientSecret = System.getenv("GITHUB_CLIENT_SECRET")?.trim().orEmpty()
            val redirectUri = System.getenv("GITHUB_REDIRECT_URI")?.trim().orEmpty()
            if (clientId.isEmpty() || clientSecret.isEmpty() || redirectUri.isEmpty()) return null
            val key = AuthEnv.encryptionKey() ?: return null
            return GitHubAuth(
                GitHubConfig(
                    clientId = clientId,
                    clientSecret = clientSecret,
                    redirectUri = redirectUri,
                    encryptionKey = key,
                    webAppOrigin = AuthEnv.webAppOrigin(),
                )
            )
        }

        private fun encode(value: String): String = URLEncoder.encode(value, "UTF-8")

        /** JSON 序列化 [RememberedAccount]，syncKey 用 Base64；禁止把结果写进日志。 */
        fun encodeSnapshot(account: RememberedAccount): ByteArray = Json.write(
            linkedMapOf(
                "token" to account.token,
                "username" to account.username,
                "email" to account.email,
                "syncKey" to account.syncKey?.let { Base64.getEncoder().encodeToString(it) },
                "bookmarkKeyError" to account.bookmarkKeyError,
                "voiceMaterial" to account.voiceMaterial,
                "voiceMaterialError" to account.voiceMaterialError,
            )
        ).toByteArray(Charsets.UTF_8)

        /** 反序列化失败返回 null（调用方按失效处理）。 */
        fun decodeSnapshot(bytes: ByteArray): RememberedAccount? = try {
            val m = Json.parse(bytes.toString(Charsets.UTF_8)) as? Map<*, *> ?: return null
            val token = m["token"] as? String
            val username = m["username"] as? String
            if (token.isNullOrBlank() || username == null) return null
            val email = (m["email"] as? String).orEmpty()
            val syncKeyText = m["syncKey"] as? String
            val syncKey = if (syncKeyText.isNullOrBlank()) null else Base64.getDecoder().decode(syncKeyText)
            RememberedAccount(
                token = token,
                username = username,
                email = email,
                syncKey = syncKey,
                bookmarkKeyError = m["bookmarkKeyError"] as? String,
                voiceMaterial = m["voiceMaterial"] as? String,
                voiceMaterialError = m["voiceMaterialError"] as? String,
            )
        } catch (_: Exception) {
            null
        }
    }

    fun authorizeUrl(state: String): String =
        "$AUTHORIZE_ENDPOINT?client_id=${encode(config.clientId)}" +
            "&redirect_uri=${encode(config.redirectUri)}" +
            "&scope=read%3Auser" +
            "&state=${encode(state)}"

    /** 用授权码换访问令牌；GitHub 返回 error 或没有 token 时返回 null。 */
    fun exchangeCode(code: String): String? {
        val form = listOf(
            "client_id" to config.clientId,
            "client_secret" to config.clientSecret,
            "code" to code,
            "redirect_uri" to config.redirectUri,
        ).joinToString("&") { (k, v) -> "$k=${encode(v)}" }
        return try {
            val reply = http.request(
                "POST",
                TOKEN_ENDPOINT,
                mapOf(
                    "Accept" to "application/json",
                    "Content-Type" to "application/x-www-form-urlencoded",
                    "User-Agent" to "huixiang-gateway",
                ),
                form.toByteArray(Charsets.UTF_8),
            )
            if (reply.status !in 200..299) return null
            val parsed = Json.parse(reply.body.toString(Charsets.UTF_8)) as? Map<*, *> ?: return null
            if (!(parsed["error"] as? String).isNullOrBlank()) return null
            (parsed["access_token"] as? String)?.takeIf { it.isNotBlank() }
        } catch (_: Exception) {
            null
        }
    }

    /** 拉取 GitHub 用户数字 id 与 login；失败返回 null。 */
    fun fetchUser(token: String): GitHubUser? {
        return try {
            val reply = http.request(
                "GET",
                USER_ENDPOINT,
                mapOf(
                    "Authorization" to "Bearer $token",
                    "Accept" to "application/vnd.github+json",
                    "User-Agent" to "huixiang-gateway",
                ),
                null,
            )
            if (reply.status !in 200..299) return null
            val parsed = Json.parse(reply.body.toString(Charsets.UTF_8)) as? Map<*, *> ?: return null
            val id = (parsed["id"] as? Number)?.toLong() ?: return null
            val login = (parsed["login"] as? String)?.takeIf { it.isNotBlank() } ?: return null
            GitHubUser(id, login)
        } catch (_: Exception) {
            null
        }
    }

    /** AES-256-GCM：BLOB = nonce(12) || ciphertext || tag(16)。 */
    fun encrypt(plain: ByteArray): ByteArray = crypto.encrypt(plain)

    /** 解密失败（格式不对、密钥不匹配、被篡改）返回 null。 */
    fun decrypt(blob: ByteArray): ByteArray? = crypto.decrypt(blob)
}
