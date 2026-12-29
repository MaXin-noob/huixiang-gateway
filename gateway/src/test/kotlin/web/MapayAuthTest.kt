package web

import tsproto.CloudReply
import tsproto.CloudTransport
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class MapayAuthTest {
    private fun auth(transport: CloudTransport): MapayAuth {
        val crypto = AuthCrypto(ByteArray(32) { (it + 1).toByte() })
        return MapayAuth(
            MapayConfig(
                appId = "app-2273",
                appKey = "test-appkey",
                redirectUri = "https://ts.server.xinmouren.cn/auth/mapay/callback",
                apiBase = "https://login.mapay.cn",
            ),
            crypto,
            transport,
        )
    }

    @Test fun loginUrlCallsConnectLoginAndReturnsRedirectUrl() {
        var capturedUrl = ""
        val auth = auth { _, url, headers, _ ->
            capturedUrl = url
            assertEquals("application/json", headers["Accept"])
            CloudReply(
                200,
                "{\"code\":0,\"msg\":\"succ\",\"type\":\"qq\",\"url\":\"https://graph.qq.com/oauth2.0/authorize?x=1\"}"
                    .toByteArray(),
            )
        }
        val url = auth.loginUrl(
            "qq",
            MapayAuth.callbackWithState(auth.config.redirectUri, "state-123"),
        )
        assertEquals("https://graph.qq.com/oauth2.0/authorize?x=1", url)
        assertTrue(capturedUrl.startsWith("https://login.mapay.cn/connect.php?"))
        assertTrue(capturedUrl.contains("act=login"))
        assertTrue(capturedUrl.contains("appid=app-2273"))
        assertTrue(capturedUrl.contains("appkey=test-appkey"))
        assertTrue(capturedUrl.contains("type=qq"))
        assertTrue(capturedUrl.contains("redirect_uri=https%3A%2F%2Fts.server.xinmouren.cn%2Fauth%2Fmapay%2Fcallback%2Fstate-123"))
    }

    @Test fun loginUrlHandlesFailuresAndUnsupportedProvider() {
        val failed = auth { _, _, _, _ -> CloudReply(200, "{\"code\":1,\"msg\":\"bad appkey\"}".toByteArray()) }
        assertNull(failed.loginUrl("qq", "https://example.com/cb"))
        assertNull(failed.loginUrl("telegram", "https://example.com/cb"))

        val throwing = auth { _, _, _, _ -> throw RuntimeException("network") }
        assertNull(throwing.loginUrl("wx", "https://example.com/cb"))

        val missingUrl = auth { _, _, _, _ -> CloudReply(200, "{\"code\":0,\"msg\":\"succ\"}".toByteArray()) }
        assertNull(missingUrl.loginUrl("wx", "https://example.com/cb"))
    }

    @Test fun exchangeCodeMapsSocialUserAndHandlesErrors() {
        var capturedUrl = ""
        val ok = auth { _, url, _, _ ->
            capturedUrl = url
            CloudReply(
                200,
                (
                    "{\"code\":0,\"msg\":\"succ\",\"type\":\"qq\",\"social_uid\":\"UID-1\"," +
                        "\"access_token\":\"tok-1\",\"faceimg\":\"https://face/1\",\"nickname\":\"大白\"}"
                    ).toByteArray(),
            )
        }
        val user = assertNotNull(ok.exchangeCode("qq", "auth-code"))
        assertEquals("qq", user.provider)
        assertEquals("UID-1", user.socialUid)
        assertEquals("tok-1", user.accessToken)
        assertEquals("大白", user.nickname)
        assertEquals("https://face/1", user.avatar)
        assertTrue(capturedUrl.contains("act=callback"))
        assertTrue(capturedUrl.contains("code=auth-code"))
        assertTrue(capturedUrl.contains("type=qq"))

        val pending = auth { _, _, _, _ -> CloudReply(200, "{\"code\":2,\"msg\":\"未完成登录\"}".toByteArray()) }
        assertNull(pending.exchangeCode("qq", "code"))
        val missingUid = auth { _, _, _, _ -> CloudReply(200, "{\"code\":0,\"nickname\":\"x\"}".toByteArray()) }
        assertNull(missingUid.exchangeCode("qq", "code"))
        val non200 = auth { _, _, _, _ -> CloudReply(500, "{\"code\":0}".toByteArray()) }
        assertNull(non200.exchangeCode("qq", "code"))
        val throwing = auth { _, _, _, _ -> throw RuntimeException("network") }
        assertNull(throwing.exchangeCode("wx", "code"))
    }

    @Test fun providerNormalizationAndCallbackPath() {
        assertEquals("qq", MapayAuth.normalizeProvider(" QQ "))
        assertEquals("wx", MapayAuth.normalizeProvider("wx"))
        assertEquals("alipay", MapayAuth.normalizeProvider("alipay"))
        assertNull(MapayAuth.normalizeProvider(null))
        assertNull(MapayAuth.normalizeProvider("github"))
        assertEquals(
            "https://ts.server.xinmouren.cn/auth/mapay/callback/abc",
            MapayAuth.callbackWithState("https://ts.server.xinmouren.cn/auth/mapay/callback/", "abc"),
        )
    }
}
