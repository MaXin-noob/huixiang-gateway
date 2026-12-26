package web

import tsproto.Pictures
import java.net.URLEncoder
import java.util.UUID

/** 服务器封面上传上限：与页面端一致，避免把任意大文件读进网关内存。 */
internal const val MAX_SERVER_BANNER_BYTES = 5L * 1024 * 1024

/** 解析当前 banner 配置后要上传到哪个频道文件区 / 哪个目录。 */
internal data class ServerBannerTarget(val cid: Int, val folder: String)

/** 从 `virtualserver_hostbanner_gfx_url` 解析上传目标；解析不到就回落到 TeamSpeak 默认的频道 1 根目录。 */
internal fun serverBannerTarget(gfxUrl: String?): ServerBannerTarget {
    val pic = gfxUrl?.let { Pictures.channelPicture(it) } ?: return ServerBannerTarget(1, "/")
    return ServerBannerTarget(pic.cid, pic.folder)
}

/** 只接受页面声明的图片类型；返回规范化后的 MIME，不支持则 null。 */
internal fun bannerContentType(raw: String?): String? = when (raw?.substringBefore(';')?.trim()?.lowercase()) {
    "image/png" -> "image/png"
    "image/jpeg", "image/jpg" -> "image/jpeg"
    "image/webp" -> "image/webp"
    "image/gif" -> "image/gif"
    else -> null
}

/** 用文件魔数确认真实类型；服务器封面不支持 SVG。 */
internal fun bannerImageType(bytes: ByteArray): Pictures.Type? =
    Pictures.type(bytes)?.takeIf { it != Pictures.Type.SVG }

/** 服务器封面文件名：带时间戳和少量随机字符，不含用户输入，杜绝路径穿越。 */
internal fun serverBannerFileName(
    type: Pictures.Type,
    now: Long = System.currentTimeMillis(),
    random: String = UUID.randomUUID().toString().replace("-", "").take(8),
): String {
    require(type != Pictures.Type.SVG) { "SVG is not supported" }
    val suffix = random.filter { it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' }
        .take(16)
        .ifEmpty { "cover" }
    return "server-cover-$now-$suffix.${type.ext}"
}

/** 上传到频道文件区的完整路径；目录来自解析后的配置，文件名必须是我们生成的简单名。 */
internal fun serverBannerPath(folder: String, name: String): String {
    require(isSafeBannerFileName(name)) { "invalid banner file name" }
    val dir = normalizedBannerFolder(folder)
    return if (dir == "/") "/$name" else "$dir/$name"
}

/** 回写给 TeamSpeak 的 ts3image 地址；目录参数按 URL 规则编码，根目录保持 `/`。 */
internal fun serverBannerUrl(name: String, target: ServerBannerTarget): String {
    require(isSafeBannerFileName(name)) { "invalid banner file name" }
    require(target.cid > 0) { "invalid banner channel" }
    val folder = normalizedBannerFolder(target.folder)
    val path = if (folder == "/") "/" else URLEncoder.encode(folder, "UTF-8").replace("+", "%20")
    return "ts3image://$name?channel=${target.cid}&path=$path"
}

private fun normalizedBannerFolder(folder: String): String {
    val trimmed = folder.trim()
    if (trimmed.isEmpty() || trimmed == "/") return "/"
    val normalized = trimmed.trimEnd('/')
    require(
        normalized.startsWith('/') &&
            normalized.length <= 200 &&
            '\\' !in normalized &&
            normalized.split('/').none { it == "." || it == ".." } &&
            normalized.none { it.code < 0x20 || it.code == 0x7f }
    ) { "invalid banner folder" }
    return normalized
}

private fun isSafeBannerFileName(name: String): Boolean =
    name.length in 1..150 &&
        name != "." &&
        name != ".." &&
        name.matches(Regex("[A-Za-z0-9._-]+"))

/** serverVars 里只判断是否设置了密码，绝不把实际密码带出模型层。 */
internal fun passwordRequiredOf(vars: Map<String, String>): Boolean? =
    vars["virtualserver_password"]?.let { it.isNotEmpty() }

/** serveredit 失败的页面提示；2568 是 TeamSpeak 的权限不足。 */
internal fun serverEditErrorMessage(errorId: String, message: String): String = when (errorId) {
    "0" -> ""
    "2568" -> "没有权限修改服务器设置"
    else -> message.trim().takeIf { it.isNotEmpty() }?.let { "修改服务器设置失败：$it" }
        ?: "修改服务器设置失败（服务器错误 $errorId）"
}

/** 修改服务器密码失败时只给出固定文案和错误码，避免任何服务器回显碰触密码。 */
internal fun serverPasswordErrorMessage(errorId: String): String = when (errorId) {
    "0" -> ""
    "2568" -> "没有权限修改服务器设置"
    else -> "修改服务器密码失败（服务器错误 $errorId）"
}

/** 等待 serveredit 应答时使用的可读异常。 */
internal class ServerSettingError(message: String) : Exception(message)
