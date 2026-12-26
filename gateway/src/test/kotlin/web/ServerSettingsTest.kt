package web

import tsproto.Pictures
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

class ServerSettingsTest {

    @Test
    fun `banner target 解析当前配置，解析不到回落到频道 1 根目录`() {
        val parsed = serverBannerTarget("ts3image://old-cover.png?channel=7&path=/PocketTS")
        assertEquals(ServerBannerTarget(7, "/PocketTS"), parsed)

        for (bad in listOf(null, "", "https://example.com/cover.png", "not-a-url", "ts3image://x.png?channel=0&path=/")) {
            assertEquals(ServerBannerTarget(1, "/"), serverBannerTarget(bad))
        }
    }

    @Test
    fun `banner URL 编码目录并能被 Pictures 原样解析回来`() {
        val name = "server-cover-123-abc123.png"
        assertEquals(
            "ts3image://$name?channel=1&path=/",
            serverBannerUrl(name, ServerBannerTarget(1, "/")),
        )

        val target = ServerBannerTarget(7, "/PocketTS/Cover Pics")
        val url = serverBannerUrl(name, target)
        assertTrue(url.contains("channel=7"))
        assertTrue(url.contains("path=%2FPocketTS%2FCover%20Pics"))
        assertEquals(target, serverBannerTarget(url))
    }

    @Test
    fun `banner 文件名与路径是安全的简单名`() {
        val name = serverBannerFileName(Pictures.Type.PNG, 123456789L, "aZ09-!")
        assertEquals("server-cover-123456789-aZ09.png", name)
        assertEquals("/$name", serverBannerPath("/", name))
        assertEquals("/PocketTS/$name", serverBannerPath("/PocketTS/", name))

        assertFailsWith<IllegalArgumentException> { serverBannerPath("/../etc", name) }
        assertFailsWith<IllegalArgumentException> { serverBannerPath("/", "../evil.png") }
        assertFailsWith<IllegalArgumentException> { serverBannerUrl("../evil.png", ServerBannerTarget(1, "/")) }
        assertFailsWith<IllegalArgumentException> { serverBannerUrl(name, ServerBannerTarget(1, "/../etc")) }
        assertFailsWith<IllegalArgumentException> { serverBannerFileName(Pictures.Type.SVG, 1L, "abc") }
    }

    @Test
    fun `Content-Type 规范化与文件魔数校验`() {
        assertEquals("image/png", bannerContentType("image/PNG; charset=binary"))
        assertEquals("image/jpeg", bannerContentType("image/jpeg"))
        assertEquals("image/jpeg", bannerContentType("image/jpg"))
        assertEquals("image/webp", bannerContentType("image/webp"))
        assertEquals("image/gif", bannerContentType("image/gif"))
        assertNull(bannerContentType("image/svg+xml"))
        assertNull(bannerContentType(null))

        assertTrue(bannerImageType(byteArrayOf(0x89.toByte(), 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a)) == Pictures.Type.PNG)
        assertTrue(bannerImageType(byteArrayOf(0xff.toByte(), 0xd8.toByte(), 0xff.toByte(), 0x00)) == Pictures.Type.JPG)
        assertTrue(bannerImageType("GIF89a".toByteArray()) == Pictures.Type.GIF)
        assertTrue(bannerImageType("RIFF0000WEBPVP8 ".toByteArray()) == Pictures.Type.WEBP)
        assertNull(bannerImageType("<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>".toByteArray()))
        assertNull(bannerImageType("not an image".toByteArray()))
    }

    @Test
    fun `serverInfo 的密码状态只给布尔值或 null`() {
        assertNull(passwordRequiredOf(emptyMap()))
        assertFalse(passwordRequiredOf(mapOf("virtualserver_password" to "")) == true)
        assertEquals(false, passwordRequiredOf(mapOf("virtualserver_password" to "")))
        assertEquals(true, passwordRequiredOf(mapOf("virtualserver_password" to "super-secret")))
    }

    @Test
    fun `serveredit 错误转成可读中文且密码错误不依赖回显`() {
        assertEquals("没有权限修改服务器设置", serverEditErrorMessage("2568", "insufficient client permissions (failed on b_server_edit_power)"))
        assertEquals("修改服务器设置失败：invalid parameter", serverEditErrorMessage("1", "invalid parameter"))
        assertEquals("修改服务器设置失败（服务器错误 99）", serverEditErrorMessage("99", ""))
        assertEquals("", serverEditErrorMessage("0", "ok"))

        assertEquals("没有权限修改服务器设置", serverPasswordErrorMessage("2568"))
        assertEquals("修改服务器密码失败（服务器错误 99）", serverPasswordErrorMessage("99"))
        assertEquals("", serverPasswordErrorMessage("0"))
    }
}
