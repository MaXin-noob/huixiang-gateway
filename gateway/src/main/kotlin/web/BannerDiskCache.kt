package web

import org.slf4j.LoggerFactory
import tsproto.Pictures
import java.io.IOException
import java.nio.file.AtomicMoveNotSupportedException
import java.nio.file.Files
import java.nio.file.InvalidPathException
import java.nio.file.Path
import java.nio.file.Paths
import java.nio.file.StandardCopyOption
import java.nio.file.StandardOpenOption
import java.nio.file.attribute.FileTime

/**
 * 服务器 ts3image 横幅（banner）的磁盘持久化缓存。
 *
 * 内存缓存（WebSession.bannerCache）进程重启就没了，这里把下载成功的字节落到容器 /data 卷内，
 * 重启后内存未命中时再读盘回填。每个条目一个 `<32 位小写十六进制 key>.banner` 文件：
 * 首行是魔数 `HXB1`，第二行是内容类型，其后是原始图片字节；写入先写临时文件再原子改名。
 *
 * key 只接受 [WebSession.bannerCacheKey] 产出的 32 位小写十六进制，避免路径穿越；
 * 磁盘容量上限 64 条 / 256MB，超出时按最后访问/修改时间从旧到新淘汰。
 */
internal object BannerDiskCache {
    private val log = LoggerFactory.getLogger("web-banner-cache")

    const val MAX_ENTRIES = 64
    const val MAX_BYTES = 256L * 1024 * 1024

    private const val SUFFIX = ".banner"
    private const val MAGIC = "HXB1"
    private val MAGIC_BYTES = "$MAGIC\n".toByteArray(Charsets.US_ASCII)
    private const val MAX_HEADER_BYTES = 128
    private const val MAX_FILE_BYTES = Pictures.PICTURE_MAX_BYTES + MAX_HEADER_BYTES
    private val KEY_PATTERN = Regex("^[0-9a-f]{32}$")
    private val TYPE_PATTERN = Regex("^image/[A-Za-z0-9.+-]{1,64}$")

    /** 磁盘条目锁：读写、淘汰串行执行；与内存缓存锁分开，避免磁盘慢 IO 挡住内存命中。 */
    private val lock = Any()

    data class Entry(val bytes: ByteArray, val type: String)

    private data class Candidate(val path: Path, val modified: Long, val size: Long)

    fun isValidKey(key: String): Boolean = KEY_PATTERN.matches(key)

    fun isValidType(type: String): Boolean = type.length <= 80 && TYPE_PATTERN.matches(type)

    /**
     * 缓存目录：优先 `BANNER_CACHE_DIR`（trim 后非空）；否则取 `CHAT_HISTORY_DIR` 同级的 `banner-cache`。
     * `CHAT_HISTORY_DIR` 默认 `chat-history`；容器里通常设为 `/data/chat-history`，于是缓存落在 `/data/banner-cache`。
     */
    fun cacheDir(env: (String) -> String? = { System.getenv(it) }): Path {
        val explicit = env("BANNER_CACHE_DIR")?.trim().orEmpty()
        if (explicit.isNotEmpty()) {
            try {
                return Paths.get(explicit)
            } catch (e: InvalidPathException) {
                log.warn("Banner cache: invalid BANNER_CACHE_DIR (${e.message}); falling back to CHAT_HISTORY_DIR sibling")
            }
        }
        val history = env("CHAT_HISTORY_DIR")?.trim().orEmpty().ifEmpty { "chat-history" }
        return try {
            Paths.get(history).resolveSibling("banner-cache")
        } catch (e: InvalidPathException) {
            log.warn("Banner cache: invalid CHAT_HISTORY_DIR (${e.message}); using banner-cache")
            Paths.get("banner-cache")
        }
    }

    /** 内存未命中时读盘；读不到或文件损坏返回 null，不影响调用方的内存回退。 */
    fun read(dir: Path, key: String): Entry? {
        if (!isValidKey(key)) {
            log.warn("Banner cache: rejected invalid key on read")
            return null
        }
        val file = dir.resolve(fileName(key))
        synchronized(lock) {
            try {
                if (!Files.isRegularFile(file)) return null
                if (Files.size(file) > MAX_FILE_BYTES) {
                    log.warn("Banner cache: entry too large, ignored: ${file.fileName}")
                    return null
                }
                val entry = parse(Files.readAllBytes(file))
                if (entry == null) {
                    log.warn("Banner cache: corrupt entry ignored: ${file.fileName}")
                    runCatching { Files.deleteIfExists(file) }
                    return null
                }
                // 命中即刷新修改时间，淘汰时相当于按最后访问时间淘汰。
                runCatching { Files.setLastModifiedTime(file, FileTime.fromMillis(System.currentTimeMillis())) }
                return entry
            } catch (e: Exception) {
                log.warn("Banner cache: read failed for ${file.fileName}: ${e.message}")
                return null
            }
        }
    }

    /** 下载成功后写盘：临时文件 + 原子改名，写失败只记警告。 */
    fun write(dir: Path, key: String, bytes: ByteArray, type: String) {
        if (!isValidKey(key)) {
            log.warn("Banner cache: rejected invalid key on write")
            return
        }
        if (!isValidType(type)) {
            log.warn("Banner cache: rejected invalid content type on write")
            return
        }
        if (bytes.isEmpty()) return
        val file = dir.resolve(fileName(key))
        synchronized(lock) {
            var tmp: Path? = null
            try {
                Files.createDirectories(dir)
                tmp = Files.createTempFile(dir, ".banner-", ".tmp")
                val header = MAGIC_BYTES + "$type\n".toByteArray(Charsets.US_ASCII)
                Files.newOutputStream(tmp, StandardOpenOption.WRITE, StandardOpenOption.TRUNCATE_EXISTING).use { out ->
                    out.write(header)
                    out.write(bytes)
                }
                try {
                    Files.move(tmp, file, StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING)
                } catch (e: AtomicMoveNotSupportedException) {
                    Files.move(tmp, file, StandardCopyOption.REPLACE_EXISTING)
                }
                tmp = null
                evictLocked(dir, MAX_ENTRIES, MAX_BYTES)
            } catch (e: Exception) {
                log.warn("Banner cache: write failed for ${file.fileName}: ${e.message}")
            } finally {
                if (tmp != null) runCatching { Files.deleteIfExists(tmp) }
            }
        }
    }

    /** 按最后修改时间（读命中会刷新）淘汰最旧的条目，直到同时满足条数与字节上限。 */
    fun evict(dir: Path, maxEntries: Int = MAX_ENTRIES, maxBytes: Long = MAX_BYTES) {
        synchronized(lock) { evictLocked(dir, maxEntries, maxBytes) }
    }

    private fun evictLocked(dir: Path, maxEntries: Int, maxBytes: Long) {
        val candidates = ArrayList<Candidate>()
        var total = 0L
        try {
            Files.newDirectoryStream(dir).use { stream ->
                for (path in stream) {
                    val name = path.fileName?.toString() ?: continue
                    if (!name.endsWith(SUFFIX)) continue
                    if (!isValidKey(name.removeSuffix(SUFFIX))) continue
                    if (!Files.isRegularFile(path)) continue
                    val size = try { Files.size(path) } catch (e: IOException) { continue }
                    val modified = try { Files.getLastModifiedTime(path).toMillis() } catch (e: IOException) { 0L }
                    candidates.add(Candidate(path, modified, size))
                    total += size
                }
            }
        } catch (e: Exception) {
            log.warn("Banner cache: scan failed for eviction: ${e.message}")
            return
        }
        if (candidates.size <= maxEntries && total <= maxBytes) return
        candidates.sortBy { it.modified }
        var count = candidates.size
        for (candidate in candidates) {
            if (count <= maxEntries && total <= maxBytes) break
            try {
                if (Files.deleteIfExists(candidate.path)) {
                    count -= 1
                    total -= candidate.size
                }
            } catch (e: Exception) {
                log.warn("Banner cache: eviction failed for ${candidate.path.fileName}: ${e.message}")
            }
        }
    }

    private fun fileName(key: String): String = "$key$SUFFIX"

    private fun parse(raw: ByteArray): Entry? {
        if (raw.size < MAGIC_BYTES.size + 2) return null
        for (i in MAGIC_BYTES.indices) {
            if (raw[i] != MAGIC_BYTES[i]) return null
        }
        val typeStart = MAGIC_BYTES.size
        val typeEndLimit = minOf(raw.size, typeStart + MAX_HEADER_BYTES)
        var newline = -1
        for (i in typeStart until typeEndLimit) {
            if (raw[i] == '\n'.code.toByte()) {
                newline = i
                break
            }
        }
        if (newline <= typeStart) return null
        val type = String(raw, typeStart, newline - typeStart, Charsets.US_ASCII)
        if (!isValidType(type)) return null
        if (newline + 1 >= raw.size) return null
        return Entry(raw.copyOfRange(newline + 1, raw.size), type)
    }
}
