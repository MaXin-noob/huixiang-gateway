package web

import tsproto.CloudReply
import tsproto.CloudTransport
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class GitHubAuthTest {
    private val key = ByteArray(32) { (it + 1).toByte() }

    private fun auth(transport: CloudTransport? = null): GitHubAuth {
        val config = GitHubConfig(
            clientId = "client-id-123",
            clientSecret = "top-secret",
            redirectUri = "https://ts.server.xinmouren.cn/auth/github/callback",
            encryptionKey = key,
            webAppOrigin = "https://ts.xinmouren.cn",
        )
        return if (transport == null) GitHubAuth(config) else GitHubAuth(config, transport)
    }

    private fun snapshot(): RememberedAccount = RememberedAccount(
        token = "myts-token-value",
        username = "alice",
        email = "alice@example.com",
        syncKey = byteArrayOf(1.toByte(), 2.toByte(), 3.toByte(), 127.toByte(), (-128).toByte()),
        bookmarkKeyError = null,
        voiceMaterial = "dm9pY2U=",
        voiceMaterialError = null,
    )

    @Test fun encryptDecryptRoundTripsAndRejectsTampering() {
        val gh = auth()
        val plain = GitHubAuth.encodeSnapshot(snapshot())
        val blob = gh.encrypt(plain)
        assertTrue(blob.size > plain.size)
        // Random nonce: encrypting twice gives different blobs.
        assertFalse(blob.contentEquals(gh.encrypt(plain)))
        val decrypted = assertNotNull(gh.decrypt(blob))
        val restored = assertNotNull(GitHubAuth.decodeSnapshot(decrypted))
        assertEquals("myts-token-value", restored.token)
        assertEquals("alice", restored.username)
        assertEquals("alice@example.com", restored.email)
        assertTrue(byteArrayOf(1.toByte(), 2.toByte(), 3.toByte(), 127.toByte(), (-128).toByte()).contentEquals(restored.syncKey))
        assertEquals("dm9pY2U=", restored.voiceMaterial)
        assertNull(restored.bookmarkKeyError)

        val tampered = blob.copyOf().also { it[it.size - 1] = (it[it.size - 1].toInt() xor 1).toByte() }
        assertNull(gh.decrypt(tampered))
        assertNull(gh.decrypt(ByteArray(5)))
        // Wrong key cannot decrypt.
        val other = GitHubAuth(
            GitHubConfig("id", "secret", "https://example.com/cb", ByteArray(32) { 9 }, "https://ts.xinmouren.cn")
        )
        assertNull(other.decrypt(blob))
    }

    @Test fun snapshotToleratesMissingOptionalFieldsAndRejectsBrokenOnes() {
        val minimal = RememberedAccount("t", "u", "", null, null, null, null)
        val decoded = assertNotNull(GitHubAuth.decodeSnapshot(GitHubAuth.encodeSnapshot(minimal)))
        assertEquals("t", decoded.token)
        assertEquals("u", decoded.username)
        assertEquals("", decoded.email)
        assertNull(decoded.syncKey)
        assertNull(GitHubAuth.decodeSnapshot("not json".toByteArray()))
        assertNull(GitHubAuth.decodeSnapshot("{\"username\":\"u\"}".toByteArray()))
        assertNull(GitHubAuth.decodeSnapshot("{\"token\":\"t\"}".toByteArray()))
    }

    @Test fun authorizeUrlCarriesRequiredParameters() {
        val url = auth().authorizeUrl("abc123")
        assertTrue(url.startsWith("https://github.com/login/oauth/authorize?"))
        assertTrue(url.contains("client_id=client-id-123"))
        assertTrue(url.contains("redirect_uri=https%3A%2F%2Fts.server.xinmouren.cn%2Fauth%2Fgithub%2Fcallback"))
        assertTrue(url.contains("scope=read%3Auser"))
        assertTrue(url.contains("state=abc123"))
        assertFalse(url.contains("top-secret"))
    }

    @Test fun exchangeCodeHandlesSuccessAndErrors() {
        var capturedBody = ""
        val ok = auth { _, url, headers, body ->
            assertEquals("https://github.com/login/oauth/access_token", url)
            assertEquals("application/json", headers["Accept"])
            capturedBody = body?.toString(Charsets.UTF_8).orEmpty()
            CloudReply(200, "{\"access_token\":\"gho_token\",\"token_type\":\"bearer\"}".toByteArray())
        }
        assertEquals("gho_token", ok.exchangeCode("the-code"))
        assertTrue(capturedBody.contains("client_id=client-id-123"))
        assertTrue(capturedBody.contains("code=the-code"))
        assertTrue(capturedBody.contains("redirect_uri=https%3A%2F%2Fts.server.xinmouren.cn%2Fauth%2Fgithub%2Fcallback"))

        val oauthError = auth { _, _, _, _ -> CloudReply(200, "{\"error\":\"bad_verification_code\"}".toByteArray()) }
        assertNull(oauthError.exchangeCode("bad"))
        val httpError = auth { _, _, _, _ -> CloudReply(500, "{\"access_token\":\"never\"}".toByteArray()) }
        assertNull(httpError.exchangeCode("bad"))
        val throwing = auth { _, _, _, _ -> throw RuntimeException("network") }
        assertNull(throwing.exchangeCode("bad"))
    }

    @Test fun fetchUserParsesIdAndLogin() {
        val ok = auth { _, url, headers, _ ->
            assertEquals("https://api.github.com/user", url)
            assertTrue(headers["Authorization"]?.startsWith("Bearer ") == true)
            assertEquals("huixiang-gateway", headers["User-Agent"])
            CloudReply(200, "{\"id\":42,\"login\":\"octocat\",\"email\":null}".toByteArray())
        }
        val user = assertNotNull(ok.fetchUser("gho_token"))
        assertEquals(42L, user.id)
        assertEquals("octocat", user.login)

        val unauthorized = auth { _, _, _, _ -> CloudReply(401, "{\"message\":\"Bad credentials\"}".toByteArray()) }
        assertNull(unauthorized.fetchUser("bad"))
        val missingLogin = auth { _, _, _, _ -> CloudReply(200, "{\"id\":42}".toByteArray()) }
        assertNull(missingLogin.fetchUser("t"))
    }
}
