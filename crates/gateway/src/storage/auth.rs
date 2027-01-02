//! Existing SQLite schema and opaque account blobs; account code owns OAuth state and encryption.
use rand_core::{OsRng, RngCore};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use std::{path::Path, time::Duration};
#[derive(Clone, PartialEq, Eq)]
pub struct Binding {
    pub github_user_id: i64,
    pub github_login: String,
    pub myts_username: String,
    pub myts_email: Option<String>,
    pub myts_session: Vec<u8>,
    pub created_at: i64,
    pub updated_at: i64,
}
#[derive(Clone, PartialEq, Eq)]
pub struct MapayBinding {
    pub provider: String,
    pub social_uid: String,
    pub provider_nickname: Option<String>,
    pub myts_username: String,
    pub myts_email: Option<String>,
    pub myts_session: Vec<u8>,
    pub created_at: i64,
    pub updated_at: i64,
}
#[derive(Clone, PartialEq, Eq)]
pub struct StateRow {
    pub state: String,
    pub mode: String,
    pub account_ref: Option<String>,
    pub redirect_to: Option<String>,
    pub expires_at: i64,
}
pub struct AuthStore {
    conn: Connection,
}
const GH: &str =
    "github_user_id,github_login,myts_username,myts_email,myts_session,created_at,updated_at";
const MAPAY: &str = "provider,social_uid,provider_nickname,myts_username,myts_email,myts_session,created_at,updated_at";
const STATE: &str = "state,mode,account_ref,redirect_to,expires_at";
fn binding(r: &Row<'_>) -> rusqlite::Result<Binding> {
    Ok(Binding {
        github_user_id: r.get(0)?,
        github_login: r.get(1)?,
        myts_username: r.get(2)?,
        myts_email: r.get(3)?,
        myts_session: r.get(4)?,
        created_at: r.get(5)?,
        updated_at: r.get(6)?,
    })
}
fn mapay(r: &Row<'_>) -> rusqlite::Result<MapayBinding> {
    Ok(MapayBinding {
        provider: r.get(0)?,
        social_uid: r.get(1)?,
        provider_nickname: r.get(2)?,
        myts_username: r.get(3)?,
        myts_email: r.get(4)?,
        myts_session: r.get(5)?,
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
    })
}
fn state(r: &Row<'_>) -> rusqlite::Result<StateRow> {
    Ok(StateRow {
        state: r.get(0)?,
        mode: r.get(1)?,
        account_ref: r.get(2)?,
        redirect_to: r.get(3)?,
        expires_at: r.get(4)?,
    })
}
impl AuthStore {
    pub fn open(path: &Path) -> std::io::Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        if std::fs::symlink_metadata(path).is_ok_and(|m| !m.is_file() || m.file_type().is_symlink())
        {
            return Err(std::io::Error::other("invalid database file"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let f = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .mode(0o600)
                .open(path)?;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        let mut conn = Connection::open(path).map_err(std::io::Error::other)?;
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(std::io::Error::other)?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(std::io::Error::other)?;
        tx.execute_batch("
            CREATE TABLE IF NOT EXISTS github_bindings (github_user_id INTEGER PRIMARY KEY,github_login TEXT NOT NULL,myts_username TEXT NOT NULL,myts_email TEXT,myts_session BLOB NOT NULL,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS oauth_states (state TEXT PRIMARY KEY,mode TEXT NOT NULL,account_ref TEXT,redirect_to TEXT,expires_at INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS mapay_bindings (provider TEXT NOT NULL,social_uid TEXT NOT NULL,provider_nickname TEXT,myts_username TEXT NOT NULL,myts_email TEXT,myts_session BLOB NOT NULL,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL,PRIMARY KEY(provider,social_uid));
            CREATE INDEX IF NOT EXISTS idx_github_bindings_myts ON github_bindings(myts_username);
            CREATE INDEX IF NOT EXISTS idx_mapay_bindings_myts ON mapay_bindings(myts_username);").map_err(std::io::Error::other)?;
        tx.commit().map_err(std::io::Error::other)?;
        Ok(Self { conn })
    }
    pub fn get_binding(&self, id: i64) -> rusqlite::Result<Option<Binding>> {
        self.conn
            .query_row(
                &format!("SELECT {GH} FROM github_bindings WHERE github_user_id=?"),
                [id],
                binding,
            )
            .optional()
    }
    pub fn find_binding(&self, user: &str) -> rusqlite::Result<Option<Binding>> {
        self.conn.query_row(&format!("SELECT {GH} FROM github_bindings WHERE myts_username=? ORDER BY updated_at DESC LIMIT 1"),[user],binding).optional()
    }
    pub fn upsert_binding(&self, b: &Binding) -> rusqlite::Result<usize> {
        self.conn.execute("INSERT INTO github_bindings (github_user_id,github_login,myts_username,myts_email,myts_session,created_at,updated_at) VALUES (?,?,?,?,?,?,?) ON CONFLICT(github_user_id) DO UPDATE SET github_login=excluded.github_login,myts_username=excluded.myts_username,myts_email=excluded.myts_email,myts_session=excluded.myts_session,updated_at=excluded.updated_at",params![b.github_user_id,b.github_login,b.myts_username,b.myts_email,b.myts_session,b.created_at,b.updated_at])
    }
    pub fn delete_binding(&self, id: i64) -> rusqlite::Result<usize> {
        self.conn
            .execute("DELETE FROM github_bindings WHERE github_user_id=?", [id])
    }
    pub fn delete_bindings(&self, user: &str) -> rusqlite::Result<usize> {
        self.conn
            .execute("DELETE FROM github_bindings WHERE myts_username=?", [user])
    }
    pub fn get_mapay(&self, provider: &str, uid: &str) -> rusqlite::Result<Option<MapayBinding>> {
        self.conn
            .query_row(
                &format!("SELECT {MAPAY} FROM mapay_bindings WHERE provider=? AND social_uid=?"),
                params![provider, uid],
                mapay,
            )
            .optional()
    }
    pub fn find_mapay(&self, user: &str) -> rusqlite::Result<Vec<MapayBinding>> {
        self.conn
            .prepare(&format!(
                "SELECT {MAPAY} FROM mapay_bindings WHERE myts_username=? ORDER BY updated_at DESC"
            ))?
            .query_map([user], mapay)?
            .collect()
    }
    pub fn upsert_mapay(&self, b: &MapayBinding) -> rusqlite::Result<usize> {
        let nickname = b
            .provider_nickname
            .as_deref()
            .filter(|s| !s.trim().is_empty());
        self.conn.execute("INSERT INTO mapay_bindings (provider,social_uid,provider_nickname,myts_username,myts_email,myts_session,created_at,updated_at) VALUES (?,?,?,?,?,?,?,?) ON CONFLICT(provider,social_uid) DO UPDATE SET provider_nickname=excluded.provider_nickname,myts_username=excluded.myts_username,myts_email=excluded.myts_email,myts_session=excluded.myts_session,updated_at=excluded.updated_at",params![b.provider,b.social_uid,nickname,b.myts_username,b.myts_email,b.myts_session,b.created_at,b.updated_at])
    }
    pub fn delete_mapay(&self, user: &str, provider: &str) -> rusqlite::Result<usize> {
        self.conn.execute(
            "DELETE FROM mapay_bindings WHERE myts_username=? AND provider=?",
            params![user, provider],
        )
    }
    pub fn put_state(&mut self, s: &StateRow, now: i64) -> rusqlite::Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM oauth_states WHERE expires_at<=?", [now])?;
        tx.execute("INSERT OR REPLACE INTO oauth_states (state,mode,account_ref,redirect_to,expires_at) VALUES (?,?,?,?,?)",params![s.state,s.mode,s.account_ref,s.redirect_to,s.expires_at])?;
        tx.commit()
    }
    pub fn find_state(&mut self, token: &str, now: i64) -> rusqlite::Result<Option<StateRow>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM oauth_states WHERE expires_at<=?", [now])?;
        let row = tx
            .query_row(
                &format!("SELECT {STATE} FROM oauth_states WHERE state=?"),
                [token],
                state,
            )
            .optional()?;
        tx.commit()?;
        Ok(row)
    }
    pub fn delete_state(&self, token: &str) -> rusqlite::Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM oauth_states WHERE state=?", [token])?
            > 0)
    }
    pub fn take_state(&mut self, token: &str, now: i64) -> rusqlite::Result<Option<StateRow>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM oauth_states WHERE expires_at<=?", [now])?;
        let row = tx
            .query_row(
                &format!("SELECT {STATE} FROM oauth_states WHERE state=?"),
                [token],
                state,
            )
            .optional()?;
        if row.is_some() {
            tx.execute("DELETE FROM oauth_states WHERE state=?", [token])?;
        }
        tx.commit()?;
        Ok(row)
    }
}
pub fn new_state_token() -> String {
    let mut b = [0u8; 32];
    OsRng.fill_bytes(&mut b);
    b.iter().map(|v| format!("{v:02x}")).collect()
}
