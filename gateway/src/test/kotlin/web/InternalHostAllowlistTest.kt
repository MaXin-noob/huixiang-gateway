package web

import web.security.*

import java.net.InetAddress
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class InternalHostAllowlistTest {

    @Test
    fun `ALLOWED_INTERNAL_HOSTS 解析为去空白、小写、去重的集合，未设置时为空`() {
        assertEquals(emptySet(), Access.parseAllowedInternalHosts(null))
        assertEquals(emptySet(), Access.parseAllowedInternalHosts(""))
        assertEquals(emptySet(), Access.parseAllowedInternalHosts("  ,  , "))
        assertEquals(
            setOf("ts6.xinmouren.cn", "ts.example.com"),
            Access.parseAllowedInternalHosts(" TS6.XINMOUREN.CN , ts.example.com,ts6.xinmouren.cn ,, "),
        )
    }

    @Test
    fun `白名单只做规范化后的精确匹配`() {
        val access = Access(emptySet(), null, setOf(" TS6.XINMOUREN.CN "))
        assertTrue(access.allowsInternalHost("ts6.xinmouren.cn"))
        assertTrue(access.allowsInternalHost("TS6.XINMOUREN.CN"))
        assertFalse(access.allowsInternalHost("evil.ts6.xinmouren.cn"))
        assertFalse(access.allowsInternalHost("ts6.xinmouren.cn.evil"))
        assertFalse(access.allowsInternalHost("ts6.xinmouren.cn."))
    }

    @Test
    fun `默认仍拒绝内网地址，白名单只放行精确命中的域名`() {
        val resolvesToDockerBridge = { _: String -> InetAddress.getByName("172.17.0.1") }
        val defaultAccess = Access(emptySet(), null)
        val allowTs6 = Access(emptySet(), null, setOf("ts6.xinmouren.cn"))

        // 不设变量时行为不变：172.17.0.1 仍被拒绝
        assertTrue(isInternalHostBlocked("172.17.0.1", defaultAccess, resolvesToDockerBridge))
        // 白名单 hostname 解析到内网是预期行为：默认拒绝，精确列入白名单后放行
        assertTrue(isInternalHostBlocked("ts6.xinmouren.cn", defaultAccess, resolvesToDockerBridge))
        assertFalse(isInternalHostBlocked("ts6.xinmouren.cn", allowTs6, resolvesToDockerBridge))
        assertFalse(isInternalHostBlocked("TS6.XINMOUREN.CN", allowTs6, resolvesToDockerBridge))
        // 其它内网/回环地址仍被拒绝
        assertTrue(isInternalHostBlocked("172.17.0.1", allowTs6, resolvesToDockerBridge))
        assertTrue(isInternalHostBlocked("127.0.0.1", allowTs6, resolvesToDockerBridge))
        assertTrue(isInternalHostBlocked("10.0.0.1", allowTs6, resolvesToDockerBridge))
        // 子域名、后缀伪装都不能借白名单通过
        assertTrue(isInternalHostBlocked("evil.ts6.xinmouren.cn", allowTs6, resolvesToDockerBridge))
        assertTrue(isInternalHostBlocked("ts6.xinmouren.cn.evil", allowTs6, resolvesToDockerBridge))
    }

    @Test
    fun `白名单不绕过 Limits HOST 与端口范围校验`() {
        val resolvesToDockerBridge = { _: String -> InetAddress.getByName("172.17.0.1") }
        val allowTs6 = Access(emptySet(), null, setOf("ts6.xinmouren.cn"))

        assertTrue(connectTargetRejected("bad host", 9987, allowTs6, resolvesToDockerBridge))
        assertTrue(connectTargetRejected("ts6.xinmouren.cn", 0, allowTs6, resolvesToDockerBridge))
        assertTrue(connectTargetRejected("ts6.xinmouren.cn", 65536, allowTs6, resolvesToDockerBridge))
        assertFalse(connectTargetRejected("ts6.xinmouren.cn", 9987, allowTs6, resolvesToDockerBridge))
        assertTrue(connectTargetRejected("172.17.0.1", 9987, allowTs6, resolvesToDockerBridge))
    }
}
