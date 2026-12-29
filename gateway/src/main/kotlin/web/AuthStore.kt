package web

import java.io.File
import java.nio.file.Files
import java.nio.file.attribute.PosixFilePermissions
import java.security.SecureRandom
import java.sql.Connection
import java.sql.DriverManager
import java.sql.ResultSet

/**
 * GitHub 登录/绑定关系的 SQLite 持久化。
 *
 * 一个连接在进程内复用，所有读写都在同一把锁里串行执行：网关对这张表的访问量很小，串行换来的
 * 一致性远比并发重要。表结构按开发文档幂等创建；`auth.db` 在 POSIX 上尽力收紧到 600。
 */
class AuthStore(val dbPath: String) : AutoCloseable {
    data class Binding(
        val githubUserId: Long,
        val githubLogin: String,
        val mytsUsername: String,
        val mytsEmail: String?,
        /** AES-GCM(nonce||ciphertext||tag) 加密后的 myTS 快照。 */
        val mytsSession: ByteArray,
        val createdAt: Long,
        val updatedAt: Long,
    )

    data class MapayBinding(
        val provider: String,
        val socialUid: String,
        val providerNickname: String?,
        val mytsUsername: String,
        val mytsEmail: String?,
        val mytsSession: ByteArray,
        val createdAt: Long,
        val updatedAt: Long,
    )

    data class StateRow(
        val state: String,
        val mode: String,
        val accountRef: String?,
        val redirectTo: String?,
        val expiresAt: Long,
    )

    private val lock = Any()
    private val connection: Connection

    init {
        val file = File(dbPath)
        file.absoluteFile.parentFile?.let { parent ->
            if (!parent.exists() && !parent.mkdirs() && !parent.isDirectory) {
                throw IllegalStateException("无法创建认证数据目录: ${parent.absolutePath}")
            }
        }
        // sqlite-jdbc 通过 ServiceLoader 注册驱动；显式加载一次，避免容器里类加载顺序的差异。
        Class.forName("org.sqlite.JDBC")
        connection = DriverManager.getConnection("jdbc:sqlite:${file.absolutePath}")
        connection.createStatement().use { it.execute("PRAGMA busy_timeout = 5000") }
        createTables()
        restrictPermissions(file)
    }

    private fun createTables() {
        connection.createStatement().use { st ->
            st.executeUpdate(
                """
                CREATE TABLE IF NOT EXISTS github_bindings (
                  github_user_id INTEGER PRIMARY KEY,
                  github_login   TEXT NOT NULL,
                  myts_username  TEXT NOT NULL,
                  myts_email     TEXT,
                  myts_session   BLOB NOT NULL,
                  created_at     INTEGER NOT NULL,
                  updated_at     INTEGER NOT NULL
                )
                """.trimIndent()
            )
            st.executeUpdate(
                """
                CREATE TABLE IF NOT EXISTS oauth_states (
                  state         TEXT PRIMARY KEY,
                  mode          TEXT NOT NULL,
                  account_ref   TEXT,
                  redirect_to   TEXT,
                  expires_at    INTEGER NOT NULL
                )
                """.trimIndent()
            )
            st.executeUpdate(
                """
                CREATE TABLE IF NOT EXISTS mapay_bindings (
                  provider          TEXT NOT NULL,
                  social_uid        TEXT NOT NULL,
                  provider_nickname TEXT,
                  myts_username     TEXT NOT NULL,
                  myts_email        TEXT,
                  myts_session      BLOB NOT NULL,
                  created_at        INTEGER NOT NULL,
                  updated_at        INTEGER NOT NULL,
                  PRIMARY KEY (provider, social_uid)
                )
                """.trimIndent()
            )
            st.executeUpdate("CREATE INDEX IF NOT EXISTS idx_github_bindings_myts ON github_bindings(myts_username)")
            st.executeUpdate("CREATE INDEX IF NOT EXISTS idx_mapay_bindings_myts ON mapay_bindings(myts_username)")
        }
    }

    private fun restrictPermissions(file: File) {
        try {
            if (file.exists() && Files.getFileAttributeView(file.toPath(), java.nio.file.attribute.PosixFileAttributeView::class.java) != null) {
                Files.setPosixFilePermissions(file.toPath(), PosixFilePermissions.fromString("rw-------"))
            }
        } catch (_: Exception) {
            // 非 POSIX 文件系统（本地 Windows 开发）忽略即可，生产 Linux 上会生效。
        }
    }

    fun getBinding(githubUserId: Long): Binding? = synchronized(lock) {
        connection.prepareStatement(
            "SELECT github_user_id, github_login, myts_username, myts_email, myts_session, created_at, updated_at " +
                "FROM github_bindings WHERE github_user_id = ?"
        ).use { ps ->
            ps.setLong(1, githubUserId)
            ps.executeQuery().use { rs -> if (rs.next()) rs.toBinding() else null }
        }
    }

    /** 当前 myTS 账号对应的绑定（同一账号允许多个 GitHub 时取最近更新的一条）。 */
    fun findBindingByMytsUsername(mytsUsername: String): Binding? = synchronized(lock) {
        connection.prepareStatement(
            "SELECT github_user_id, github_login, myts_username, myts_email, myts_session, created_at, updated_at " +
                "FROM github_bindings WHERE myts_username = ? ORDER BY updated_at DESC LIMIT 1"
        ).use { ps ->
            ps.setString(1, mytsUsername)
            ps.executeQuery().use { rs -> if (rs.next()) rs.toBinding() else null }
        }
    }

    private fun ResultSet.toBinding(): Binding = Binding(
        githubUserId = getLong("github_user_id"),
        githubLogin = getString("github_login"),
        mytsUsername = getString("myts_username"),
        mytsEmail = getString("myts_email"),
        mytsSession = getBytes("myts_session") ?: ByteArray(0),
        createdAt = getLong("created_at"),
        updatedAt = getLong("updated_at"),
    )

    /** 以 GitHub 数字 id 为主键写入；重复绑定覆盖快照与 updated_at，保留 created_at。 */
    fun upsertBinding(
        githubUserId: Long,
        githubLogin: String,
        mytsUsername: String,
        mytsEmail: String?,
        encryptedSession: ByteArray,
        now: Long = System.currentTimeMillis(),
    ) = synchronized(lock) {
        connection.prepareStatement(
            """
            INSERT INTO github_bindings
              (github_user_id, github_login, myts_username, myts_email, myts_session, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(github_user_id) DO UPDATE SET
              github_login = excluded.github_login,
              myts_username = excluded.myts_username,
              myts_email = excluded.myts_email,
              myts_session = excluded.myts_session,
              updated_at = excluded.updated_at
            """.trimIndent()
        ).use { ps ->
            ps.setLong(1, githubUserId)
            ps.setString(2, githubLogin)
            ps.setString(3, mytsUsername)
            if (mytsEmail == null) ps.setNull(4, java.sql.Types.VARCHAR) else ps.setString(4, mytsEmail)
            ps.setBytes(5, encryptedSession)
            ps.setLong(6, now)
            ps.setLong(7, now)
            ps.executeUpdate()
        }
    }

    fun deleteBinding(githubUserId: Long): Int = synchronized(lock) {
        connection.prepareStatement("DELETE FROM github_bindings WHERE github_user_id = ?").use { ps ->
            ps.setLong(1, githubUserId)
            ps.executeUpdate()
        }
    }

    /** 删除当前 myTS 账号名下的全部绑定。 */
    fun deleteBindingsByMytsUsername(mytsUsername: String): Int = synchronized(lock) {
        connection.prepareStatement("DELETE FROM github_bindings WHERE myts_username = ?").use { ps ->
            ps.setString(1, mytsUsername)
            ps.executeUpdate()
        }
    }

    fun getMapayBinding(provider: String, socialUid: String): MapayBinding? = synchronized(lock) {
        connection.prepareStatement(
            "SELECT provider, social_uid, provider_nickname, myts_username, myts_email, myts_session, created_at, updated_at " +
                "FROM mapay_bindings WHERE provider = ? AND social_uid = ?"
        ).use { ps ->
            ps.setString(1, provider)
            ps.setString(2, socialUid)
            ps.executeQuery().use { rs -> if (rs.next()) rs.toMapayBinding() else null }
        }
    }

    fun findMapayBindingsByMytsUsername(mytsUsername: String): List<MapayBinding> = synchronized(lock) {
        connection.prepareStatement(
            "SELECT provider, social_uid, provider_nickname, myts_username, myts_email, myts_session, created_at, updated_at " +
                "FROM mapay_bindings WHERE myts_username = ? ORDER BY updated_at DESC"
        ).use { ps ->
            ps.setString(1, mytsUsername)
            ps.executeQuery().use { rs ->
                buildList { while (rs.next()) add(rs.toMapayBinding()) }
            }
        }
    }

    private fun ResultSet.toMapayBinding(): MapayBinding = MapayBinding(
        provider = getString("provider"),
        socialUid = getString("social_uid"),
        providerNickname = getString("provider_nickname"),
        mytsUsername = getString("myts_username"),
        mytsEmail = getString("myts_email"),
        mytsSession = getBytes("myts_session") ?: ByteArray(0),
        createdAt = getLong("created_at"),
        updatedAt = getLong("updated_at"),
    )

    /** 以 (provider, social_uid) 为主键写入；重复绑定覆盖快照与 updated_at，保留 created_at。 */
    fun upsertMapayBinding(
        provider: String,
        socialUid: String,
        providerNickname: String?,
        mytsUsername: String,
        mytsEmail: String?,
        encryptedSession: ByteArray,
        now: Long = System.currentTimeMillis(),
    ) = synchronized(lock) {
        connection.prepareStatement(
            """
            INSERT INTO mapay_bindings
              (provider, social_uid, provider_nickname, myts_username, myts_email, myts_session, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(provider, social_uid) DO UPDATE SET
              provider_nickname = excluded.provider_nickname,
              myts_username = excluded.myts_username,
              myts_email = excluded.myts_email,
              myts_session = excluded.myts_session,
              updated_at = excluded.updated_at
            """.trimIndent()
        ).use { ps ->
            ps.setString(1, provider)
            ps.setString(2, socialUid)
            if (providerNickname.isNullOrBlank()) ps.setNull(3, java.sql.Types.VARCHAR) else ps.setString(3, providerNickname)
            ps.setString(4, mytsUsername)
            if (mytsEmail == null) ps.setNull(5, java.sql.Types.VARCHAR) else ps.setString(5, mytsEmail)
            ps.setBytes(6, encryptedSession)
            ps.setLong(7, now)
            ps.setLong(8, now)
            ps.executeUpdate()
        }
    }

    /** 删除当前 myTS 账号指定渠道（qq/wx/alipay）的全部绑定。 */
    fun deleteMapayBindingsByMytsUsernameAndProvider(mytsUsername: String, provider: String): Int = synchronized(lock) {
        connection.prepareStatement(
            "DELETE FROM mapay_bindings WHERE myts_username = ? AND provider = ?"
        ).use { ps ->
            ps.setString(1, mytsUsername)
            ps.setString(2, provider)
            ps.executeUpdate()
        }
    }

    fun putState(
        state: String,
        mode: String,
        accountRef: String?,
        redirectTo: String?,
        expiresAt: Long,
        now: Long = System.currentTimeMillis(),
    ) = synchronized(lock) {
        cleanupExpiredStates(now)
        connection.prepareStatement(
            "INSERT OR REPLACE INTO oauth_states (state, mode, account_ref, redirect_to, expires_at) VALUES (?, ?, ?, ?, ?)"
        ).use { ps ->
            ps.setString(1, state)
            ps.setString(2, mode)
            if (accountRef == null) ps.setNull(3, java.sql.Types.VARCHAR) else ps.setString(3, accountRef)
            if (redirectTo == null) ps.setNull(4, java.sql.Types.VARCHAR) else ps.setString(4, redirectTo)
            ps.setLong(5, expiresAt)
            ps.executeUpdate()
        }
    }

    /** 只查不删，用于 takeState 异常时的兜底排查。 */
    fun findState(state: String, now: Long = System.currentTimeMillis()): StateRow? = synchronized(lock) {
        cleanupExpiredStates(now)
        connection.prepareStatement(
            "SELECT state, mode, account_ref, redirect_to, expires_at FROM oauth_states WHERE state = ?"
        ).use { ps ->
            ps.setString(1, state)
            ps.executeQuery().use { rs ->
                if (!rs.next()) null
                else StateRow(
                    state = rs.getString("state"),
                    mode = rs.getString("mode"),
                    accountRef = rs.getString("account_ref"),
                    redirectTo = rs.getString("redirect_to"),
                    expiresAt = rs.getLong("expires_at"),
                )
            }
        }
    }

    fun deleteState(state: String): Boolean = synchronized(lock) {
        connection.prepareStatement("DELETE FROM oauth_states WHERE state = ?").use { ps ->
            ps.setString(1, state)
            ps.executeUpdate() > 0
        }
    }

    /** 一次性消费 state：取出即删除；过期或不存在返回 null。 */
    fun takeState(state: String, now: Long = System.currentTimeMillis()): StateRow? = synchronized(lock) {
        cleanupExpiredStates(now)
        val row = connection.prepareStatement(
            "SELECT state, mode, account_ref, redirect_to, expires_at FROM oauth_states WHERE state = ?"
        ).use { ps ->
            ps.setString(1, state)
            ps.executeQuery().use { rs ->
                if (!rs.next()) null
                else StateRow(
                    state = rs.getString("state"),
                    mode = rs.getString("mode"),
                    accountRef = rs.getString("account_ref"),
                    redirectTo = rs.getString("redirect_to"),
                    expiresAt = rs.getLong("expires_at"),
                )
            }
        } ?: return@synchronized null
        connection.prepareStatement("DELETE FROM oauth_states WHERE state = ?").use { ps ->
            ps.setString(1, state)
            ps.executeUpdate()
        }
        row
    }

    private fun cleanupExpiredStates(now: Long) {
        connection.prepareStatement("DELETE FROM oauth_states WHERE expires_at <= ?").use { ps ->
            ps.setLong(1, now)
            ps.executeUpdate()
        }
    }

    override fun close() {
        synchronized(lock) {
            runCatching { connection.close() }
        }
    }

    companion object {
        private val random = SecureRandom()

        /** 32 字节随机 state 的十六进制串（64 字符）。 */
        fun newStateToken(): String {
            val bytes = ByteArray(32)
            random.nextBytes(bytes)
            return bytes.joinToString("") { "%02x".format(it) }
        }
    }
}
