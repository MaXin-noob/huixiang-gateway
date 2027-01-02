//! Session/token registration and generation-scoped leases. HTTP business routes remain stage 8.
use rand_core::{OsRng, RngCore};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SessionId(u64);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Generation(pub u64);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectionLease {
    pub session: SessionId,
    pub generation: Generation,
}
struct Entry {
    generation: Generation,
    file_token: String,
    avatar_token: String,
    connected: bool,
    requests: Option<tokio::sync::mpsc::Sender<super::server_settings::HttpCommand>>,
    files: Option<super::files::FileAccess>,
}
#[derive(Clone)]
pub struct Registry(
    Arc<Mutex<HashMap<SessionId, Entry>>>,
    Arc<tokio::sync::Semaphore>,
    (std::time::Duration, std::time::Duration),
);
impl Default for Registry {
    fn default() -> Self {
        Self(
            Default::default(),
            Arc::new(tokio::sync::Semaphore::new(32)),
            (
                std::time::Duration::from_secs(15),
                std::time::Duration::from_secs(120),
            ),
        )
    }
}
pub struct SessionHandle {
    registry: Registry,
    id: SessionId,
    generation: Generation,
    file_token: String,
    avatar_token: String,
}
impl Registry {
    /// Explicit fixture constructor; normal gateway always uses Default (15/120 seconds).
    pub fn with_file_timeouts(answer: std::time::Duration, step: std::time::Duration) -> Self {
        Self(
            Default::default(),
            Arc::new(tokio::sync::Semaphore::new(32)),
            (answer, step),
        )
    }
    pub fn transfer(
        &self,
        ip: std::net::IpAddr,
        send: impl Fn(String) -> bool + Send + Sync + 'static,
    ) -> tsproto::file_transfer::FileTransfer {
        tsproto::file_transfer::FileTransfer::with_timeouts(
            ip,
            send,
            self.file_global(),
            self.2.0,
            self.2.1,
        )
    }
    pub fn register(&self) -> SessionHandle {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let id = loop {
            let id = SessionId(OsRng.next_u64());
            if !map.contains_key(&id) {
                break id;
            }
        };
        let file_token = token();
        let avatar_token = token();
        map.insert(
            id,
            Entry {
                generation: Generation(0),
                file_token: file_token.clone(),
                avatar_token: avatar_token.clone(),
                connected: false,
                requests: None,
                files: None,
            },
        );
        SessionHandle {
            registry: self.clone(),
            id,
            generation: Generation(0),
            file_token,
            avatar_token,
        }
    }
    pub fn lease_connected(&self, lease: ConnectionLease) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&lease.session)
            .is_some_and(|e| e.generation == lease.generation && e.connected)
    }
    pub fn send_http(
        &self,
        lease: ConnectionLease,
        command: super::server_settings::HttpCommand,
    ) -> bool {
        let tx = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&lease.session)
            .filter(|e| e.generation == lease.generation)
            .and_then(|e| e.requests.clone());
        tx.is_some_and(|tx| tx.try_send(command).is_ok())
    }
    pub fn files(&self, lease: ConnectionLease) -> Option<super::files::FileAccess> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&lease.session)
            .filter(|e| e.connected && e.generation == lease.generation)?
            .files
            .clone()
    }
    pub fn file_global(&self) -> Arc<tokio::sync::Semaphore> {
        self.1.clone()
    }
    pub fn active(&self) -> usize {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
    pub fn current(&self, lease: ConnectionLease) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&lease.session)
            .is_some_and(|e| e.generation == lease.generation)
    }
    pub fn file_session(&self, token: &str) -> Option<ConnectionLease> {
        self.find(token, false, false)
    }
    pub fn avatar_session(&self, token: &str) -> Option<ConnectionLease> {
        self.find(token, true, false)
    }
    pub fn file_connection(&self, token: &str) -> Option<ConnectionLease> {
        self.find(token, false, true)
    }
    fn find(&self, token: &str, avatar: bool, connected: bool) -> Option<ConnectionLease> {
        if token.len() != 32 {
            return None;
        }
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(_, e)| {
                (!connected || e.connected)
                    && if avatar {
                        e.avatar_token == token
                    } else {
                        e.file_token == token
                    }
            })
            .map(|(id, e)| ConnectionLease {
                session: *id,
                generation: e.generation,
            })
    }
}
impl SessionHandle {
    pub fn attach_requests(
        &self,
        tx: tokio::sync::mpsc::Sender<super::server_settings::HttpCommand>,
    ) {
        if let Some(e) = self
            .registry
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&self.id)
        {
            e.requests = Some(tx);
        }
    }
    pub fn lease(&self) -> ConnectionLease {
        ConnectionLease {
            session: self.id,
            generation: self.generation,
        }
    }
    pub fn file_token(&self) -> &str {
        &self.file_token
    }
    pub fn avatar_token(&self) -> &str {
        &self.avatar_token
    }
    pub fn attach_files(&self, files: super::files::FileAccess) {
        if let Some(e) = self
            .registry
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&self.id)
        {
            e.files = Some(files);
        }
    }
    pub fn connected(&self) {
        if let Some(e) = self
            .registry
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&self.id)
        {
            e.connected = true;
        }
    }
    pub fn unregister(&self) {
        self.registry
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
    pub fn invalidate(&mut self) {
        self.generation.0 = self
            .generation
            .0
            .checked_add(1)
            .expect("generation overflow");
        if let Some(e) = self
            .registry
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&self.id)
        {
            e.generation = self.generation;
            e.connected = false;
            e.files = None;
        }
    }
}
impl Drop for SessionHandle {
    fn drop(&mut self) {
        self.registry
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}
fn token() -> String {
    let mut bytes = [0; 16];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
