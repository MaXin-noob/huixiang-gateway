use crate::{security::Access, websocket::limiter::ConnectionLimiter};
use std::path::PathBuf;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

#[derive(Clone)]
pub struct AppState {
    pub rtc: crate::rtc::Hub,
    pub access: Access,
    pub web_dist: PathBuf,
    pub limiter: ConnectionLimiter,
    pub shutdown: CancellationToken,
    pub connections: TaskTracker,
    pub sessions: crate::session::registry::Registry,
    pub accounts: crate::account::runtime::Accounts,
    pub storage: crate::storage::Storage,
    pub voice_diagnostics: crate::diagnostics::voice::VoiceDiagnostics,
}

impl AppState {
    pub fn new(access: Access, web_dist: PathBuf) -> Self {
        Self {
            rtc: Default::default(),
            access,
            web_dist,
            limiter: ConnectionLimiter::default(),
            shutdown: CancellationToken::new(),
            connections: TaskTracker::new(),
            sessions: Default::default(),
            accounts: Default::default(),
            storage: crate::storage::Storage::open(None, None, None),
            voice_diagnostics: Default::default(),
        }
    }
}
