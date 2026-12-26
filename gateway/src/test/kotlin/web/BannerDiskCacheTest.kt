package web

import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.Paths
import java.nio.file.attribute.FileTime
import java.util.UUID
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** banner 磁盘缓存的往返、坏 key 拒绝、内存未命中读盘和容量淘汰。 */
class BannerDiskCacheTest {

    private fun tempDir(): Path = Files.createTempDirectory("hx-banner-cache")

    private fun cleanup(dir: Path) {
        dir.toFile().deleteRecursively()
    }

    @Test
    fun `下载成功后写入磁盘，磁盘往返保留图片字节与内容类型`() {
        val dir = tempDir()
        try {
            val key = WebSession.bannerCacheKey("ts3image://secret-base-poster-${UUID.randomUUID()}.png?channel=1&path=/")
            val bytes = ByteArray(1024) { (it % 251).toByte() }

            WebSession.rememberBanner(key, bytes, "image/png", dir)

            assertTrue(Files.isRegularFile(dir.resolve("$key.banner")))
            val entry = BannerDiskCache.read(dir, key)
            assertNotNull(entry)
            assertContentEquals(bytes, entry.bytes)
            assertEquals("image/png", entry.type)
        } finally {
            cleanup(dir)
        }
    }

    @Test
    fun `坏 key 不读写磁盘也不解析成路径`() {
        val dir = tempDir()
        try {
            val invalid = listOf(
                "../evil",
                "a".repeat(31),
                "a".repeat(33),
                "A".repeat(32),
                "g".repeat(32),
                "../../../../etc/passwd",
                "",
            )
            for (key in invalid) {
                BannerDiskCache.write(dir, key, "not-a-banner".toByteArray(), "image/png")
                assertNull(BannerDiskCache.read(dir, key))
                assertNull(WebSession.cachedBanner(key, dir))
            }
            assertEquals(0, dir.toFile().listFiles()?.size ?: 0)
        } finally {
            cleanup(dir)
        }
    }

    @Test
    fun `内存未命中时读磁盘并回填内存`() {
        val dir = tempDir()
        try {
            val key = WebSession.bannerCacheKey("memory-miss-${UUID.randomUUID()}")
            val bytes = "banner-from-disk".toByteArray()
            BannerDiskCache.write(dir, key, bytes, "image/jpeg")

            val first = WebSession.cachedBanner(key, dir)
            assertNotNull(first)
            assertContentEquals(bytes, first.first)
            assertEquals("image/jpeg", first.second)

            // 删掉磁盘文件后仍能命中：说明第一次已经回填到内存。
            assertTrue(Files.deleteIfExists(dir.resolve("$key.banner")))
            val second = WebSession.cachedBanner(key, dir)
            assertNotNull(second)
            assertContentEquals(bytes, second.first)
            assertEquals("image/jpeg", second.second)
        } finally {
            cleanup(dir)
        }
    }

    @Test
    fun `缓存目录优先 BANNER_CACHE_DIR，否则取 CHAT_HISTORY_DIR 同级`() {
        assertEquals(
            Paths.get("/data/custom-banner"),
            BannerDiskCache.cacheDir { if (it == "BANNER_CACHE_DIR") "  /data/custom-banner  " else null },
        )
        assertEquals(
            Paths.get("/data/banner-cache"),
            BannerDiskCache.cacheDir { if (it == "CHAT_HISTORY_DIR") "/data/chat-history" else null },
        )
        assertEquals(
            Paths.get("banner-cache"),
            BannerDiskCache.cacheDir { if (it == "BANNER_CACHE_DIR") "   " else null },
        )
    }

    @Test
    fun `磁盘条目超过上限时淘汰最久未访问的条目`() {
        val dir = tempDir()
        try {
            val keys = (1..3).map { WebSession.bannerCacheKey("evict-$it-${UUID.randomUUID()}") }
            keys.forEachIndexed { i, key -> BannerDiskCache.write(dir, key, ByteArray(10) { i.toByte() }, "image/png") }
            val files = keys.map { dir.resolve("$it.banner") }
            val base = System.currentTimeMillis() - 10_000L
            files.forEachIndexed { i, file -> Files.setLastModifiedTime(file, FileTime.fromMillis(base + i * 1_000L)) }

            BannerDiskCache.evict(dir, maxEntries = 2, maxBytes = Long.MAX_VALUE)

            assertFalse(Files.exists(files[0]))
            assertTrue(Files.exists(files[1]))
            assertTrue(Files.exists(files[2]))
        } finally {
            cleanup(dir)
        }
    }
}
