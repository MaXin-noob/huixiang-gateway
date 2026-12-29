package web

import java.nio.file.Files
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class AuthStoreTest {
    private fun <T> withStore(pathSuffix: String, block: (AuthStore, java.nio.file.Path) -> T): T {
        val dir = Files.createTempDirectory("huixiang-auth-test-")
        val store = AuthStore(dir.resolve(pathSuffix).toString())
        try {
            return block(store, dir)
        } finally {
            store.close()
        }
    }

    @Test fun createsTablesAndPersistsBindings() = withStore("auth.db") { store, _ ->
        assertNull(store.getBinding(42L))

        val blob = byteArrayOf(1, 2, 3, 4)
        store.upsertBinding(42L, "octocat", "alice", "alice@example.com", blob, now = 1000L)
        val first = assertNotNull(store.getBinding(42L))
        assertEquals("octocat", first.githubLogin)
        assertEquals("alice", first.mytsUsername)
        assertEquals("alice@example.com", first.mytsEmail)
        assertTrue(blob.contentEquals(first.mytsSession))
        assertEquals(1000L, first.createdAt)
        assertEquals(1000L, first.updatedAt)
        assertEquals(42L, store.findBindingByMytsUsername("alice")?.githubUserId)

        // Re-binding the same GitHub identity overwrites the snapshot but keeps created_at.
        val updatedBlob = byteArrayOf(9, 8, 7)
        store.upsertBinding(42L, "octocat-renamed", "alice", null, updatedBlob, now = 2000L)
        val second = assertNotNull(store.getBinding(42L))
        assertEquals("octocat-renamed", second.githubLogin)
        assertNull(second.mytsEmail)
        assertTrue(updatedBlob.contentEquals(second.mytsSession))
        assertEquals(1000L, second.createdAt)
        assertEquals(2000L, second.updatedAt)

        store.upsertBinding(7L, "other", "alice", null, byteArrayOf(1), now = 3000L)
        // Most recently updated binding is reported for the account (multiple GitHub identities allowed).
        assertEquals("other", store.findBindingByMytsUsername("alice")?.githubLogin)
        assertEquals(2, store.deleteBindingsByMytsUsername("alice"))
        assertNull(store.getBinding(42L))
        assertNull(store.findBindingByMytsUsername("alice"))
        assertEquals(0, store.deleteBindingsByMytsUsername("alice"))
    }

    @Test fun stateIsOneTimeAndExpires() = withStore("auth.db") { store, _ ->
        val state = AuthStore.newStateToken()
        assertEquals(64, state.length)
        store.putState(state, "login", null, null, expiresAt = 5000L, now = 1000L)
        val row = assertNotNull(store.takeState(state, now = 2000L))
        assertEquals("login", row.mode)
        assertNull(row.accountRef)
        // Second read must fail: state is consumed once.
        assertNull(store.takeState(state, now = 2000L))

        val bindState = AuthStore.newStateToken()
        store.putState(bindState, "bind", "cookie-id", null, expiresAt = 9000L, now = 1000L)
        assertEquals("cookie-id", assertNotNull(store.takeState(bindState, now = 2000L)).accountRef)

        val expired = AuthStore.newStateToken()
        store.putState(expired, "login", null, null, expiresAt = 5000L, now = 1000L)
        assertNull(store.takeState(expired, now = 5000L))
        // Put also sweeps expired rows.
        val stale = AuthStore.newStateToken()
        store.putState(stale, "login", null, null, expiresAt = 1000L, now = 1000L)
        store.putState(AuthStore.newStateToken(), "login", null, null, expiresAt = 9000L, now = 2000L)
        assertNull(store.takeState(stale, now = 2000L))
    }

    @Test fun differentStateTokensAreUnique() {
        val tokens = (1..100).map { AuthStore.newStateToken() }.toSet()
        assertEquals(100, tokens.size)
        assertTrue(tokens.all { it.length == 64 && it.all { c -> c in '0'..'9' || c in 'a'..'f' } })
    }

    @Test fun storesMapayBindingsPerProviderAndSocialUid() = withStore("auth.db") { store, _ ->
        assertNull(store.getMapayBinding("qq", "uid-1"))
        val blob = byteArrayOf(4, 5, 6)
        store.upsertMapayBinding(
            provider = "qq",
            socialUid = "uid-1",
            providerNickname = "大白",
            mytsUsername = "alice",
            mytsEmail = "alice@example.com",
            encryptedSession = blob,
            now = 1000L,
        )
        store.upsertMapayBinding("wx", "uid-2", null, "alice", null, byteArrayOf(7), now = 2000L)
        val first = assertNotNull(store.getMapayBinding("qq", "uid-1"))
        assertEquals("大白", first.providerNickname)
        assertEquals("alice", first.mytsUsername)
        assertTrue(blob.contentEquals(first.mytsSession))
        assertEquals(1000L, first.createdAt)
        assertEquals(1000L, first.updatedAt)

        val updated = byteArrayOf(8, 9)
        store.upsertMapayBinding("qq", "uid-1", null, "alice", null, updated, now = 3000L)
        val second = assertNotNull(store.getMapayBinding("qq", "uid-1"))
        assertNull(second.providerNickname)
        assertTrue(updated.contentEquals(second.mytsSession))
        assertEquals(1000L, second.createdAt)
        assertEquals(3000L, second.updatedAt)

        val all = store.findMapayBindingsByMytsUsername("alice")
        assertEquals(2, all.size)
        assertEquals(setOf("qq", "wx"), all.map { it.provider }.toSet())
        // Deleting one provider leaves the other binding intact.
        assertEquals(1, store.deleteMapayBindingsByMytsUsernameAndProvider("alice", "qq"))
        assertNull(store.getMapayBinding("qq", "uid-1"))
        assertNotNull(store.getMapayBinding("wx", "uid-2"))
        assertEquals(0, store.deleteMapayBindingsByMytsUsernameAndProvider("alice", "qq"))
    }
}
