package web.security

import io.ktor.server.application.ApplicationCall
import io.ktor.server.plugins.origin
import io.ktor.server.response.header
import io.ktor.server.routing.get
import java.io.File
import web.*

/**
 * The cookie that lets a browser come back to a signed-in account.
 *
 * It holds a random id, never a myTeamSpeak token, and it is HttpOnly so no script — not this app's, not an
 * injected one — can read it. The session it names lives in [RememberedAccounts], in this process's memory.
 *
 * 分域部署后它由网关域（ts.server.xinmouren.cn）种下、host-only；ts.xinmouren.cn 与 ts.server.xinmouren.cn
 * 同属 xinmouren.cn（same-site），SameSite=Lax 下仍会随 credentials: 'include' 的跨域请求带上。
 */
internal const val ACCOUNT_COOKIE = "huixiang_account"

/** Cookie syntax is strict; an id is 48 hex characters, so anything outside this alphabet is not ours. */
internal fun validResumeId(id: String): Boolean =
    id.length in 8..64 && id.all { it in '0'..'9' || it in 'a'..'z' || it in 'A'..'Z' }

/** Behind Nginx the socket is plain HTTP; the header is what says the browser saw HTTPS. */
private fun isSecure(call: ApplicationCall): Boolean =
    call.request.origin.scheme == "https" ||
        call.request.headers["X-Forwarded-Proto"]?.equals("https", ignoreCase = true) == true

internal fun accountCookie(call: ApplicationCall, id: String, maxAgeSeconds: Long): String =
    "$ACCOUNT_COOKIE=$id; Path=/; HttpOnly; SameSite=Lax; Max-Age=$maxAgeSeconds" +
        if (isSecure(call)) "; Secure" else ""

internal fun forgottenAccountCookie(call: ApplicationCall): String =
    "$ACCOUNT_COOKIE=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0" + if (isSecure(call)) "; Secure" else ""
/**
 * 当前请求对应的 myTS 账号名：带了 X-File-Token 就只认该标签页会话（与头像接口一致），
 * 否则退回 huixiang_account cookie 背后的记住登录快照。
 */
internal fun ApplicationCall.currentMytsUsername(): String? {
    val fileToken = request.headers[FILE_TOKEN]
    if (fileToken != null) {
        val session = fileToken.takeIf { it.length in 16..64 }?.let { WebSession.byFile(it) } ?: return null
        return session.accountUsername()
    }
    val cookie = request.cookies[ACCOUNT_COOKIE] ?: return null
    if (!validResumeId(cookie)) return null
    return RememberedAccounts.get(cookie)?.username?.takeIf { it.isNotBlank() }
}

/**
 * 当前 myTS 账号名是否已存在 GitHub 或 QQ/微信绑定；用于 logout 时决定是否保留 myTS token，
 * 避免绑定快照里的 token 被主动吊销。
 */
internal fun AuthStore?.hasThirdPartyBinding(username: String): Boolean {
    val store = this ?: return false
    if (username.isBlank()) return false
    return try {
        store.findBindingByMytsUsername(username) != null ||
            store.findMapayBindingsByMytsUsername(username).isNotEmpty()
    } catch (_: Exception) {
        false
    }
}
