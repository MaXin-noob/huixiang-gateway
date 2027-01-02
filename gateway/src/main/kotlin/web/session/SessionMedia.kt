package web.session

import tsproto.Pictures
import java.io.ByteArrayOutputStream
import java.util.concurrent.CompletableFuture
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException
import web.*
import java.nio.file.Path
import java.security.MessageDigest
import web.WebSession.AvatarInfo
import web.WebSession.CachedAvatar
import web.WebSession.Companion.MAX_BANNER_BYTES
import web.WebSession.Companion.AVATAR_CACHE_ENTRIES
import web.WebSession.Companion.AVATAR_CACHE_BYTES
import web.WebSession.Companion.bannerCacheKey
import web.WebSession.Companion.cachedBanner
import web.WebSession.Companion.rememberBanner

internal fun WebSession.avatarImpl(clientId: Int): Pair<ByteArray, String>? {
    val lease = connectionLease()
    val transfer = lease.transfer ?: return null
    val info = avatarInfo(lease, clientId) ?: return null
    val key = "${info.uid}|${info.flag}"
    synchronized(this) {
        if (!isCurrent(lease)) return null
        synchronized(avatarCache) { avatarCache[key] }?.let { return it.bytes to it.type }
    }
    for (path in Pictures.avatarFileNames(info.uid, info.avatarName)) {
        if (!isCurrent(lease)) return null
        try {
            val bytes = transfer.download(0, path, Pictures.AVATAR_MAX_BYTES)
            val type = Pictures.type(bytes) ?: continue
            if (!commitCurrent(lease) { rememberAvatar(key, CachedAvatar(bytes, type.mime)) }) return null
            return bytes to type.mime
        } catch (_: Exception) {
            // Try the next server-provided avatar filename while the same connection is valid.
        }
    }
    return null
}

/** The model is only safe to read on the connection's own thread, so ask it there and wait a moment. */
private fun WebSession.avatarInfo(lease: SessionLifecycle.Lease, clientId: Int): AvatarInfo? {
    val c = lease.client ?: return null
    val answer = CompletableFuture<AvatarInfo?>()
    try {
        c.post {
            if (!commitCurrent(lease) {
                val person = model.clients[clientId]
                answer.complete(
                    if (person == null || person.avatar.isBlank()) null
                    else AvatarInfo(person.uid, person.avatarName, person.avatar)
                )
            }) answer.complete(null)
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
internal fun WebSession.maybeFetchBanner() = synchronized(this) {
    if (lifecycle.closed) return@synchronized
    val url = model.serverVars["virtualserver_hostbanner_gfx_url"]?.trim().orEmpty()
    if (url == lastBannerUrl) return@synchronized
    val request = beginBannerRequest(url)
    val transfer = request.lease.transfer ?: return@synchronized
    if (url.isEmpty() || url.startsWith("https://", ignoreCase = true)) return@synchronized
    val pic = Pictures.channelPicture(url) ?: return@synchronized
    val key = bannerCacheKey(url)
    try {
        bannerPool.execute {
            if (!isCurrentBanner(request)) {
                lifecycle.staleResults.incrementAndGet()
                return@execute
            }
            try {
                val cached = cachedBanner(key)
                if (cached != null) {
                    commitBanner(request, cached.first, cached.second, key)
                    return@execute
                }
                val body = ByteArrayOutputStream()
                transfer.download(pic.cid, pic.path, body, maxBytes = MAX_BANNER_BYTES, control = request.control)
                val bytes = body.toByteArray()
                val type = bannerContentType(pic.name)
                // State and in-memory publication share the lease check. Disk I/O occurs outside the lock.
                if (commitBanner(request, bytes, type, key, publish = true)) {
                    BannerDiskCache.write(BannerDiskCache.cacheDir(), key, bytes, type)
                }
            } catch (e: Exception) {
                if (isCurrentBanner(request)) log("banner download failed: ${e.javaClass.simpleName}")
            }
        }
    } catch (_: RejectedExecutionException) {
        // Closing or superseded; a later server update can request again.
    }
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
    val lease = connectionLease()
    val transfer = lease.transfer ?: return null
    synchronized(this) {
        if (!isCurrent(lease)) return null
        synchronized(avatarCache) { avatarCache[key] }?.let { return it.bytes to it.type }
    }
    val bytes = try {
        transfer.download(0, path, Pictures.ICON_MAX_BYTES)
    } catch (_: Exception) { return null }
    val type = Pictures.type(bytes, svgAllowed = true) ?: return null
    if (!commitCurrent(lease) { rememberAvatar(key, CachedAvatar(bytes, type.mime)) }) return null
    return bytes to type.mime
}

/** Existing process-wide banner memory/disk cache; one owner and unchanged cache limits. */
internal object SessionBannerCache {
    /**
     * 服务器横幅的共享缓存：键是横幅地址（gfx url）的稳定哈希，所以同一张横幅在不同标签页、不同刷新之间
     * 都是同一个地址——浏览器能命中缓存，网关也不必每次向 TeamSpeak 重下一遍（实测一张横幅可达 2.9MB）。
     */
    private data class CachedBanner(val bytes: ByteArray, val type: String)
    private const val BANNER_CACHE_BYTES = 64L * 1024 * 1024
    private val bannerCache = object : LinkedHashMap<String, CachedBanner>(16, 0.75f, true) {}
    private var bannerCacheBytes = 0L

    /** 横幅地址的稳定键：地址不变则键不变；服务器换图（地址变）自然就是新地址、新键。 */
    fun bannerCacheKey(gfx: String): String =
        MessageDigest.getInstance("SHA-256").digest(gfx.toByteArray()).joinToString("") { "%02x".format(it) }.take(32)

    /** 路由与磁盘缓存只接受 [bannerCacheKey] 产出的 32 位小写十六进制键。 */
    fun isValidBannerKey(key: String): Boolean = BannerDiskCache.isValidKey(key)

    /**
     * 路由取用：已缓存的横幅字节与内容类型（没有则 null）。
     * 内存未命中时读磁盘缓存并回填内存；磁盘读失败只记警告，返回 null。
     */
    fun cachedBanner(key: String): Pair<ByteArray, String>? = cachedBanner(key, BannerDiskCache.cacheDir())

    internal fun cachedBanner(key: String, cacheDir: Path): Pair<ByteArray, String>? {
        if (!isValidBannerKey(key)) return null
        synchronized(bannerCache) { bannerCache[key] }?.let { return it.bytes to it.type }
        val disk = BannerDiskCache.read(cacheDir, key) ?: return null
        putBannerInMemory(key, CachedBanner(disk.bytes, disk.type))
        return disk.bytes to disk.type
    }

    private fun putBannerInMemory(key: String, b: CachedBanner) {
        synchronized(bannerCache) {
            bannerCache[key]?.let { bannerCacheBytes -= it.bytes.size }
            bannerCache[key] = b
            bannerCacheBytes += b.bytes.size
            val entries = bannerCache.entries.iterator()
            while ((bannerCache.size > 32 || bannerCacheBytes > BANNER_CACHE_BYTES) && entries.hasNext()) {
                val entry = entries.next()
                bannerCacheBytes -= entry.value.bytes.size
                entries.remove()
            }
        }
    }

    internal fun rememberMemory(key: String, bytes: ByteArray, type: String) {
        if (isValidBannerKey(key)) putBannerInMemory(key, CachedBanner(bytes, type))
    }

    /** 下载成功后同时写内存与磁盘；磁盘写失败只记警告，不影响内存缓存。 */
    internal fun rememberBanner(
        key: String,
        bytes: ByteArray,
        type: String,
        cacheDir: Path = BannerDiskCache.cacheDir(),
    ) {
        if (!isValidBannerKey(key)) return
        putBannerInMemory(key, CachedBanner(bytes, type))
        BannerDiskCache.write(cacheDir, key, bytes, type)
    }

}
