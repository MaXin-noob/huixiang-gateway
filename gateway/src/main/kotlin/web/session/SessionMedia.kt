package web.session

import tsproto.Pictures
import java.util.concurrent.CompletableFuture
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException
import web.*
import web.WebSession.AvatarInfo
import web.WebSession.CachedAvatar
import web.WebSession.Companion.MAX_BANNER_BYTES
import web.WebSession.Companion.AVATAR_CACHE_ENTRIES
import web.WebSession.Companion.AVATAR_CACHE_BYTES
import web.WebSession.Companion.bannerCacheKey
import web.WebSession.Companion.cachedBanner
import web.WebSession.Companion.rememberBanner

internal fun WebSession.avatarImpl(clientId: Int): Pair<ByteArray, String>? {
    val info = avatarInfo(clientId) ?: return null
    val key = "${info.uid}|${info.flag}"
    synchronized(avatarCache) { avatarCache[key] }?.let { return it.bytes to it.type }
    val transfer = ft ?: return null
    for (path in Pictures.avatarFileNames(info.uid, info.avatarName)) {
        try {
            val bytes = transfer.download(0, path, Pictures.AVATAR_MAX_BYTES)
            val type = Pictures.type(bytes) ?: continue
            rememberAvatar(key, CachedAvatar(bytes, type.mime))
            return bytes to type.mime
        } catch (e: Exception) {
            // Try the next name: the server does not tell which of them it has.
        }
    }
    return null
}

/** The model is only safe to read on the connection's own thread, so ask it there and wait a moment. */
private fun WebSession.avatarInfo(clientId: Int): AvatarInfo? {
    val c = client ?: return null
    val answer = CompletableFuture<AvatarInfo?>()
    try {
        c.post {
            val person = model.clients[clientId]
            answer.complete(
                if (person == null || person.avatar.isBlank()) null
                else AvatarInfo(person.uid, person.avatarName, person.avatar)
            )
        }
    } catch (_: RejectedExecutionException) {
        return null
    }
    return try {
        answer.get(2, TimeUnit.SECONDS)
    } catch (e: TimeoutException) {
        null
    } catch (e: Exception) {
        null
    }
}

private fun WebSession.rememberAvatar(key: String, avatar: CachedAvatar) {
    synchronized(avatarCache) {
        avatarCache[key]?.let { avatarCacheBytes -= it.bytes.size }
        avatarCache[key] = avatar
        avatarCacheBytes += avatar.bytes.size
        val oldest = avatarCache.entries.iterator()
        while ((avatarCache.size > AVATAR_CACHE_ENTRIES || avatarCacheBytes > AVATAR_CACHE_BYTES) && oldest.hasNext()) {
            val entry = oldest.next()
            avatarCacheBytes -= entry.value.bytes.size
            oldest.remove()
        }
    }
}

/** 服务器换了横幅地址（或刚连上）：https 的直接给浏览器，ts3image 的走共享缓存，缓存缺失才后台拉字节。 */
internal fun WebSession.maybeFetchBanner() {
    val url = model.serverVars["virtualserver_hostbanner_gfx_url"]?.trim().orEmpty()
    if (url.isEmpty() || url == lastBannerUrl) return
    lastBannerUrl = url
    val f = ft ?: return
    if (url.startsWith("https://", ignoreCase = true)) {
        banner = null
        currentBannerKey = null
        dirty.set(true)
        return
    }
    val pic = Pictures.channelPicture(url) ?: return
    val key = bannerCacheKey(url)
    // 其它标签页 / 上一次刷新已经下过同一张横幅：直接复用，省掉这次传输，也能立刻给浏览器地址。
    cachedBanner(key)?.let { (bytes, type) ->
        banner = bytes
        bannerType = type
        currentBannerKey = key
        dirty.set(true)
        log("$address: banner cache hit (key=$key, ${bytes.size} bytes)")
        return
    }
    banner = null
    currentBannerKey = null
    Thread {
        try {
            val bytes = f.download(pic.cid, pic.path, MAX_BANNER_BYTES)
            val type = bannerContentType(pic.name)
            rememberBanner(key, bytes, type)
            banner = bytes
            bannerType = type
            currentBannerKey = key
            dirty.set(true)
            log("$address: banner ${bytes.size} bytes (key=$key)")
        } catch (e: Exception) {
            log("$address: banner download failed: ${e.message}")
        }
    }.apply { isDaemon = true; name = "web-banner" }.start()
}

private fun WebSession.bannerContentType(name: String): String = when {
    name.endsWith(".png", true) -> "image/png"
    name.endsWith(".gif", true) -> "image/gif"
    name.endsWith(".webp", true) -> "image/webp"
    name.endsWith(".svg", true) -> "image/svg+xml"
    else -> "image/jpeg"
}

internal fun WebSession.iconImpl(id: Long): Pair<ByteArray, String>? {
    val path = Pictures.iconFileName(id) ?: return null
    val key = "icon:$path"
    synchronized(avatarCache) { avatarCache[key] }?.let { return it.bytes to it.type }
    val transfer = ft ?: return null
    val bytes = try {
        transfer.download(0, path, Pictures.ICON_MAX_BYTES)
    } catch (e: Exception) {
        return null
    }
    val type = Pictures.type(bytes, svgAllowed = true) ?: return null
    rememberAvatar(key, CachedAvatar(bytes, type.mime))
    return bytes to type.mime
}
