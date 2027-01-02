//! The WebSocket owner is the sole session-state actor. TS and DNS results belong to one generation.
mod recovery;
pub mod registry;
mod snapshot;
mod streams;
use crate::{
    security::{Access, target},
    websocket::{
        outbound_queue::{Offer, OutboundQueue},
        voice_frame::parse_uplink,
    },
};
use bytes::Bytes;
use registry::{ConnectionLease, Registry, SessionHandle};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tsproto::transport::uplink::UplinkStats;
use tsproto::{
    address::resolver::{self, NetworkLookup, Typed},
    client::{End, Event, EventReceiver, Options, TsClient},
    command::codec::{Command, build},
    error::ProtocolError,
    handshake::{crypto, identity::Identity},
    model::ServerModel,
};

pub(crate) struct Prepared {
    peer: SocketAddr,
    options: Options,
    identity: Option<String>,
}
struct Connecting {
    task: JoinHandle<Result<Prepared, &'static str>>,
    cancel: CancellationToken,
    lease: ConnectionLease,
}
pub(crate) enum SessionEvent {
    Prepared(ConnectionLease, Result<Prepared, &'static str>),
    Ts(ConnectionLease, Option<Event>),
    Http(Option<server_settings::HttpCommand>),
    Storage(Option<chat::StorageReply>),
}
struct PendingJoin {
    code: String,
    recovery: Option<i64>,
    deadline: Instant,
}
pub struct Session {
    closed: bool,
    pub(crate) outcomes: crate::diagnostics::voice::SessionOutcomes,
    streams: streams::Bridge,
    pub(crate) rtc: crate::rtc::Hub,
    pub(crate) account: Option<Arc<crate::account::runtime::Tab>>,
    account_voice: Option<CancellationToken>,
    handle: SessionHandle,
    outbound: OutboundQueue,
    uplink_stats: UplinkStats,
    invalid_voice: u64,
    disconnected_voice: u64,
    registry: Registry,
    access: Access,
    cancel: CancellationToken,
    preparing: Option<Connecting>,
    client: Option<TsClient>,
    files: Option<files::FileAccess>,
    pending_file_password: Option<zeroize::Zeroizing<String>>,
    banner_cancel: Option<CancellationToken>,
    events: Option<EventReceiver>,
    phase: &'static str,
    recovery: Option<i64>,
    voice_uid: Option<String>,
    disconnect: Option<Value>,
    join_error: Option<String>,
    error: Option<String>,
    address: String,
    server_key: String,
    pending_history: usize,
    history: crate::storage::worker::Worker<crate::storage::history::History>,
    banner_cache: crate::storage::worker::Worker<crate::storage::banner::BannerCache>,
    storage_tx: tokio::sync::mpsc::Sender<chat::StorageReply>,
    storage_rx: tokio::sync::mpsc::Receiver<chat::StorageReply>,
    banner_key: Option<String>,
    banner_revision: u64,
    banner_url: Option<String>,
    nickname: String,
    model: ServerModel,
    input_muted: bool,
    output_muted: bool,
    dirty: bool,
    pending_join: Option<PendingJoin>,
    pending_ops: pending_operations::PendingOperations,
    server_password_pending: Option<server_settings::PendingPassword>,
    http_rx: tokio::sync::mpsc::Receiver<server_settings::HttpCommand>,
    person_queries: std::collections::BTreeMap<u32, Instant>,
    server_events: events::ServerEvents,
    descriptions: std::collections::BTreeSet<u32>,
    description_queue: std::collections::VecDeque<u32>,
    last_description: Instant,
}
impl Session {
    pub fn new(
        registry: Registry,
        access: Access,
        cancel: CancellationToken,
        outbound: OutboundQueue,
        storage: crate::storage::Storage,
    ) -> Self {
        let handle = registry.register();
        let (http_tx, http_rx) = tokio::sync::mpsc::channel(32);
        handle.attach_requests(http_tx);
        let (storage_tx, storage_rx) = tokio::sync::mpsc::channel(16);
        Self {
            closed: false,
            outcomes: Default::default(),
            streams: Default::default(),
            rtc: Default::default(),
            account: None,
            account_voice: None,
            handle,
            outbound,
            uplink_stats: Default::default(),
            invalid_voice: 0,
            disconnected_voice: 0,
            registry,
            access,
            cancel,
            preparing: None,
            client: None,
            files: None,
            pending_file_password: None,
            banner_cancel: None,
            events: None,
            phase: "idle",
            recovery: None,
            voice_uid: None,
            disconnect: None,
            join_error: None,
            error: None,
            address: String::new(),
            server_key: String::new(),
            pending_history: 0,
            history: storage.history,
            banner_cache: storage.banner,
            storage_tx,
            storage_rx,
            banner_key: None,
            banner_revision: 0,
            banner_url: None,
            nickname: String::new(),
            model: Default::default(),
            input_muted: false,
            output_muted: false,
            dirty: false,
            pending_join: None,
            pending_ops: Default::default(),
            server_password_pending: None,
            http_rx,
            person_queries: Default::default(),
            server_events: Default::default(),
            descriptions: Default::default(),
            description_queue: Default::default(),
            last_description: Instant::now(),
        }
    }
    pub fn file_token(&self) -> &str {
        self.handle.file_token()
    }
    pub fn voice_stats(&self) -> (UplinkStats, u64, u64) {
        (
            self.uplink_stats,
            self.invalid_voice,
            self.disconnected_voice,
        )
    }
    pub fn voice(&mut self, bytes: Bytes) {
        let Some(frame) = parse_uplink(&bytes) else {
            self.invalid_voice += 1;
            return;
        };
        if frame.opus.len() > tsproto::transport::packet::MAX_CONTENT - 3 {
            self.invalid_voice += 1;
            return;
        }
        if self.phase != "connected" {
            self.disconnected_voice += 1;
            return;
        }
        if let Some(client) = &self.client
            && client.send_voice(frame.codec, bytes.slice(2..)).is_err()
        {
            self.outbound.abort();
        }
    }
    pub fn state(&self) -> Value {
        snapshot::snapshot(self)
    }
    pub fn take_snapshot(&mut self) -> Option<Value> {
        if !self.dirty {
            return None;
        }
        self.dirty = false;
        Some(self.state())
    }
    pub fn expire(&mut self) {
        self.expire_operations();
        self.expire_server_password();
        if let Some(f) = &self.files {
            f.transfer.expire();
        }
        self.apply_banner_edit();
        for (id, talking) in self.outbound.talk_changes() {
            if self.model.set_talking(id, talking) {
                self.dirty = true;
            }
        }
        if self.phase == "connected"
            && self.last_description.elapsed() >= Duration::from_millis(500)
            && let Some(&cid) = self.description_queue.front()
        {
            self.last_description = Instant::now();
            if !self.model.channels.contains_key(&cid)
                || self.client.as_ref().is_some_and(|c| {
                    c.send_command(build(
                        "channelgetdescription",
                        &[("cid", Some(&cid.to_string()))],
                    ))
                    .is_ok()
                })
            {
                self.description_queue.pop_front();
            }
        }
        if self
            .pending_join
            .as_ref()
            .is_some_and(|p| Instant::now() >= p.deadline)
        {
            let p = self.pending_join.take().unwrap();
            self.outcomes.timeouts += 1;
            if p.recovery.is_some() {
                self.join_error = Some(pending_operations::TIMEOUT.into())
            } else {
                self.error = Some(pending_operations::TIMEOUT.into())
            }
            self.dirty = true;
        }
    }
    async fn release(&mut self, graceful: bool) {
        self.streams = Default::default();
        self.rtc.leave(self.handle.lease());
        if let Some(c) = self.account_voice.take() {
            c.cancel();
        }
        self.handle.invalidate();
        if let Some(cancel) = self.banner_cancel.take() {
            cancel.cancel();
        }
        if let Some(f) = self.files.take() {
            f.close().await;
        }
        self.pending_file_password = None;
        self.outbound.reset_voice(self.handle.lease().generation.0);
        self.events = None;
        self.pending_join = None;
        self.fail_server_password();
        self.pending_ops.clear();
        self.person_queries.clear();
        self.server_events.clear();
        self.server_key.clear();
        self.pending_history = 0;
        self.banner_key = None;
        self.banner_url = None;
        while self.storage_rx.try_recv().is_ok() {}
        if let Some(p) = self.preparing.take() {
            p.cancel.cancel();
            p.task.abort();
            if p.task.await.is_err_and(|e| !e.is_cancelled()) {
                self.outcomes.release_failures += 1;
            }
        }
        if let Some(client) = self.client.take() {
            let stats = if graceful {
                client.close_gracefully().await
            } else {
                client.close().await
            };
            self.uplink_stats.merge(stats);
        }
        self.model = Default::default();
        self.descriptions.clear();
        self.description_queue.clear();
        self.phase = "idle";
        self.dirty = true;
    }
    pub async fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.handle.unregister();
        self.release(!self.cancel.is_cancelled()).await;
        self.cancel.cancel();
    }
    fn fail(&mut self, message: &str) {
        self.phase = "idle";
        self.error = Some(message.into());
        self.dirty = true;
    }
    pub async fn request(&mut self, v: &Value) -> Option<Value> {
        if self.closed {
            return None;
        }
        match v.get("t").and_then(Value::as_str) {
            Some("connect") => {
                self.release(true).await;
                self.error = None;
                self.disconnect = None;
                self.join_error = None;
                self.voice_uid = None;
                self.recovery = v.get("recovery").and_then(Value::as_i64);
                let get = |key| v.get(key).and_then(Value::as_str).unwrap_or("");
                let host = get("host").trim().to_owned();
                let port = v
                    .get("port")
                    .map_or(Some(9987), Value::as_i64)
                    .and_then(|p| u16::try_from(p).ok())
                    .filter(|p| *p > 0);
                let Some(port) = port else {
                    self.fail("这个服务器地址不被允许");
                    return Some(self.state());
                };
                if !target::valid_target(&host, i32::from(port)) {
                    self.fail("这个服务器地址不被允许");
                    return Some(self.state());
                }
                let guest = v.get("guest") == Some(&Value::Bool(true));
                let tab = self.account.clone();
                if guest && let Some(t) = tab.as_ref().filter(|t| t.present()) {
                    t.logout();
                }
                let use_account = !guest && tab.as_ref().is_some_and(|t| t.present());
                let identity = if use_account {
                    let t = tab.as_ref().unwrap();
                    let Some(encoded) = t.synced(get("cloudIdentityId")) else {
                        self.fail("账号同步身份不可用；请检查同步状态，或选择一个账号同步身份。");
                        return Some(self.state());
                    };
                    self.account_voice = t
                        .snapshot()
                        .and_then(|s| crate::account::voice::Voice::read(&s).ok())
                        .map(|_| t.account_scope().child_token());
                    encoded
                } else {
                    if !guest && !get("cloudIdentityId").is_empty() {
                        self.fail("账号同步身份尚不可用");
                        return Some(self.state());
                    }
                    get("identity").to_owned()
                };
                let proof: Option<tsproto::client::AccountProof> =
                    self.account_voice.as_ref().and_then(|scope| {
                        let scope = scope.clone();
                        let t = Arc::downgrade(tab.as_ref()?);
                        Some(Arc::new(move |iv: &[u8]| {
                            if scope.is_cancelled() {
                                return None;
                            }
                            let saved = t.upgrade()?.snapshot()?;
                            let v = crate::account::voice::Voice::read(&saved).ok()?;
                            if scope.is_cancelled() {
                                return None;
                            }
                            v.proof(iv)
                        }) as tsproto::client::AccountProof)
                    });
                let identity = zeroize::Zeroizing::new(identity);
                let expected = get("expectedUid").to_owned();
                let recovering = self.recovery.is_some();
                if recovering && (identity.is_empty() || expected.is_empty()) {
                    self.fail("原身份不可用，请重新登录");
                    return Some(self.state());
                }
                if identity.len() > 8192
                    || get("nickname").len() > 256
                    || get("password").len() > 4096
                    || get("channelPassword").len() > 4096
                    || get("channel").len() > 4096
                {
                    self.fail("连接参数无效");
                    return Some(self.state());
                }
                self.server_key = crate::storage::history::server_key(&host, port);
                self.address = if port == 9987 {
                    host.clone()
                } else {
                    format!("{host}:{port}")
                };
                self.nickname = get("nickname").into();
                self.phase = "connecting";
                if recovering {
                    self.input_muted = true;
                }
                let nick = if self.nickname.trim().is_empty() {
                    "Web user".into()
                } else {
                    self.nickname.clone()
                };
                let password = get("password").to_owned();
                let channel = get("channel").to_owned();
                let channel_password = get("channelPassword").to_owned();
                self.pending_file_password = (!channel_password.is_empty())
                    .then(|| zeroize::Zeroizing::new(crypto::hash_password(&channel_password)));
                let access = self.access.clone();
                let cancel = self.cancel.child_token();
                let child = cancel.clone();
                let task = tokio::spawn(async move {
                    let identity = tokio::task::spawn_blocking(move || {
                        if identity.trim().is_empty() {
                            Identity::generate_with_level(8, 1_000_000, || child.is_cancelled())
                        } else {
                            Identity::import(&identity)
                        }
                    })
                    .await
                    .map_err(|_| "身份数据无法读取，请重新生成")?
                    .map_err(|_| "身份数据无法读取，请重新生成")?;
                    if recovering && identity.uid != expected {
                        return Err("原身份不可用，请重新登录");
                    }
                    let exported = if use_account {
                        None
                    } else {
                        Some(
                            identity
                                .export()
                                .map_err(|_| "身份数据无法读取，请重新生成")?,
                        )
                    };
                    let raw_host = host.clone();
                    let stripped = host
                        .trim_start_matches('[')
                        .trim_end_matches(']')
                        .to_owned();
                    let allow_internal = access.allows_internal_host(&raw_host);
                    // Internal IPs are only permitted for the explicitly listed original destination,
                    // never a different DNS/TSDNS target or a trailing-dot bypass.
                    let policy_host = stripped.clone();
                    let peer = if let Ok(ip) = stripped.parse::<std::net::IpAddr>() {
                        if target::is_internal(ip) && !allow_internal {
                            return Err("这个服务器地址不被允许");
                        }
                        SocketAddr::new(ip, port)
                    } else {
                        let lookup = NetworkLookup::new(move |resolved, ip| {
                            !target::is_internal(ip)
                                || (allow_internal && resolved.eq_ignore_ascii_case(&policy_host))
                        })
                        .map_err(|_| "无法解析服务器地址")?;
                        let typed = Typed {
                            host: stripped,
                            port: Some(port),
                        };
                        let resolved = resolver::resolve(&typed, &lookup)
                            .await
                            .map_err(|_| "无法解析服务器地址")?;
                        lookup
                            .resolved_sockets(&resolved.host, resolved.port)
                            .await
                            .map_err(|e| match e {
                                ProtocolError::InvalidAddress => "这个服务器地址不被允许",
                                _ => "无法解析服务器地址",
                            })?
                            .into_iter()
                            .next()
                            .ok_or("无法解析服务器地址")?
                    };
                    Ok(Prepared {
                        peer,
                        identity: exported,
                        options: Options {
                            proof,
                            identity: Arc::new(identity),
                            nickname: nick,
                            server_password: password,
                            default_channel: channel,
                            default_channel_password: channel_password,
                        },
                    })
                });
                self.preparing = Some(Connecting {
                    task,
                    cancel,
                    lease: self.handle.lease(),
                });
                self.dirty = false;
                Some(self.state())
            }
            Some("leave") => {
                self.release(true).await;
                self.disconnect = None;
                self.error = None;
                self.recovery = None;
                self.voice_uid = None;
                self.join_error = None;
                self.dirty = false;
                Some(self.state())
            }
            Some("join") => {
                let recovery = v.get("recovery").and_then(Value::as_i64);
                if recovery.is_some() && (recovery != self.recovery || self.pending_join.is_some())
                {
                    return None;
                }
                let cid = v
                    .get("cid")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .filter(|v| *v > 0)?;
                if self.model.own_id == 0 {
                    return None;
                }
                let pass = v.get("password").and_then(Value::as_str).unwrap_or("");
                if pass.len() > 4096 {
                    return None;
                }
                self.rtc.stop(self.handle.lease());
                let hash = crypto::hash_password(pass);
                let rc = recovery.map_or_else(
                    || self.pending_ops.next_id("join"),
                    |r| format!("recover-{r}"),
                );
                let cmd = build(
                    "clientmove",
                    &[
                        ("clid", Some(&self.model.own_id.to_string())),
                        ("cid", Some(&cid.to_string())),
                        ("cpw", (!pass.is_empty()).then_some(hash.as_str())),
                        ("return_code", Some(&rc)),
                    ],
                );
                if self.send(cmd) {
                    if !pass.is_empty()
                        && let Some(f) = &self.files
                    {
                        f.remember_password(cid, hash);
                    }
                    self.pending_join = Some(PendingJoin {
                        code: rc,
                        recovery,
                        deadline: Instant::now() + Duration::from_secs(15),
                    });
                    self.join_error = None;
                    if recovery.is_none() {
                        self.error = None;
                        self.dirty = true;
                    }
                }
                None
            }
            Some("mute") => {
                self.input_muted = v.get("input") == Some(&Value::Bool(true));
                self.output_muted = v.get("output") == Some(&Value::Bool(true));
                self.sync_mutes();
                self.dirty = true;
                None
            }
            Some("stream") => {
                self.stream_input(v);
                None
            }
            Some("file") => {
                self.file_list(v);
                None
            }
            Some("say") => {
                self.say(v);
                None
            }
            Some("history") => {
                self.history_request(v);
                None
            }
            _ => self.action(v),
        }
    }
    fn emit(&self, v: Value) {
        self.outbound
            .control(axum::extract::ws::Message::Text(v.to_string().into()));
    }
    fn send(&mut self, cmd: String) -> bool {
        if let Some(c) = &self.client {
            if c.send_command(cmd).is_ok() {
                return true;
            }
            self.error = Some("操作队列已满".into());
            self.dirty = true;
        }
        false
    }
    fn sync_mutes(&mut self) {
        if let Some(c) = &self.client
            && c.set_input_muted(self.input_muted).is_err()
        {
            self.outbound.abort();
        }
        self.send(build(
            "clientupdate",
            &[
                (
                    "client_input_muted",
                    Some(if self.input_muted { "1" } else { "0" }),
                ),
                (
                    "client_output_muted",
                    Some(if self.output_muted { "1" } else { "0" }),
                ),
            ],
        ));
    }
    pub(crate) async fn next(&mut self) -> SessionEvent {
        if let Some(p) = &mut self.preparing {
            let result = tokio::select! {result=&mut p.task=>result,cmd=self.http_rx.recv()=>return SessionEvent::Http(cmd),item=self.storage_rx.recv()=>return SessionEvent::Storage(item)};
            let lease = p.lease;
            self.preparing = None;
            return SessionEvent::Prepared(lease, result.unwrap_or(Err("连接准备失败")));
        }
        if let Some(rx) = &mut self.events {
            let lease = self.handle.lease();
            return tokio::select! {event=rx.recv()=>SessionEvent::Ts(lease,event),cmd=self.http_rx.recv()=>SessionEvent::Http(cmd),item=self.storage_rx.recv()=>SessionEvent::Storage(item)};
        }
        tokio::select! {cmd=self.http_rx.recv()=>SessionEvent::Http(cmd),item=self.storage_rx.recv()=>SessionEvent::Storage(item)}
    }
    pub(crate) async fn event(&mut self, next: SessionEvent) -> Option<Value> {
        match next {
            SessionEvent::Storage(Some(reply)) => self.storage_reply(reply),
            SessionEvent::Http(Some(cmd)) => {
                self.http_command(cmd);
                None
            }
            SessionEvent::Prepared(lease, result) if self.registry.current(lease) => match result {
                Ok(p) => {
                    self.voice_uid = Some(p.options.identity.uid.clone());
                    let allowed = p.peer.ip();
                    let (client, events) = TsClient::connect_with_voice(
                        p.peer,
                        move |ip| ip == allowed,
                        p.options,
                        &self.cancel,
                        self.input_muted,
                        Some({
                            let q = self.outbound.clone();
                            let generation = lease.generation.0;
                            Arc::new(move |frame| match q.voice(generation, frame) {
                                Offer::Accepted | Offer::DroppedVoice => Ok(()),
                                Offer::Slow | Offer::Closed => Err(ProtocolError::Capacity),
                            })
                        }),
                    );
                    let transfer = self
                        .registry
                        .transfer(allowed, client.file_command_sender());
                    let files = files::FileAccess::new(transfer, &self.server_key);
                    self.handle.attach_files(files.clone());
                    self.files = Some(files);
                    self.client = Some(client);
                    self.events = Some(events);
                    self.dirty = true;
                    p.identity.map(|v| json!({"t":"identity","v":v}))
                }
                Err(e) => {
                    if e == "无法解析服务器地址" {
                        self.ended(End::NoSuchHost).await;
                    } else {
                        self.fail(e);
                        self.dirty = false;
                    }
                    Some(self.state())
                }
            },
            SessionEvent::Ts(lease, event) if self.registry.current(lease) => match event {
                Some(Event::Connected(id)) => {
                    self.handle.connected();
                    if let (Some(tab), Some(scope), Some(client)) =
                        (&self.account, &self.account_voice, &self.client)
                        && !scope.is_cancelled()
                        && let Some(saved) = tab.snapshot()
                    {
                        let scope = scope.clone();
                        let net = tab.hub.net.clone();
                        let send = client.account_command_sender();
                        let _ = client.send_command(build(
                            "clientgetvariables",
                            &[
                                ("clid", Some(&id.to_string())),
                                ("return_code", Some("quiet-myts-verify")),
                            ],
                        ));
                        tab.tasks.spawn(async move {
                            let work = async {
                                tokio::join!(
                                    async {
                                        if let Ok(data) =
                                            crate::account::voice::metadata(&net, &saved).await
                                            && !scope.is_cancelled()
                                        {
                                            send(data);
                                        }
                                    },
                                    async {
                                        if let Ok(tag) =
                                            crate::account::voice::chat_tag(&net, &saved).await
                                            && !scope.is_cancelled()
                                        {
                                            send(tag.into_bytes());
                                        }
                                    }
                                );
                            };
                            tokio::select! {biased;_=scope.cancelled()=>{},_=work=>{}}
                        });
                    }
                    self.phase = "connected";
                    self.refresh_live_room();
                    self.update_file_view();
                    self.refresh_banner();
                    self.error = None;
                    self.dirty = true;
                    for (i, name) in ["servergrouplist", "channelgrouplist", "servergetvariables"]
                        .iter()
                        .enumerate()
                    {
                        self.send(build(name, &[("return_code", Some(&format!("quiet-{i}")))]));
                    }
                    self.sync_mutes();
                    None
                }
                Some(Event::Command(cmd)) => {
                    self.command(cmd);
                    if !self.model.bounded() {
                        self.ended(End::Capacity).await;
                        return Some(self.state());
                    }
                    None
                }
                Some(Event::Ping(v)) => Some(json!({"t":"serverPing","v":v})),
                Some(Event::Disconnected(e)) => {
                    self.ended(e).await;
                    Some(self.state())
                }
                None => {
                    self.ended(End::Capacity).await;
                    Some(self.state())
                }
            },
            SessionEvent::Ts(..) | SessionEvent::Prepared(..) => {
                self.outcomes.stale_results += 1;
                None
            }
            _ => None,
        }
    }
    fn refresh_live_room(&self) {
        if self.phase != "connected" {
            return;
        }
        let id = u32::from(self.model.own_id);
        let name = self
            .model
            .clients
            .get(&id)
            .and_then(|c| c.fields.get("client_nickname"))
            .cloned()
            .unwrap_or_else(|| format!("Client {id}"));
        self.rtc.member(
            self.handle.lease(),
            &self.server_key,
            {
                let cid = self.model.own_channel();
                if self.model.channels.contains_key(&cid) {
                    cid
                } else {
                    0
                }
            },
            id,
            &name,
            &self.outbound,
        );
    }
    fn command(&mut self, cmd: Command) {
        if let Some(f) = &self.files {
            f.transfer.on_command(&cmd);
        }
        self.before_model(&cmd);
        self.stream_command(&cmd);
        if cmd.name == "notifytextmessage" {
            self.chat_event(&cmd);
        }
        if cmd.name == "channellistfinished" {
            self.send("channelsubscribeall".into());
            for &cid in self.model.channels.keys() {
                if self.descriptions.insert(cid) {
                    self.description_queue.push_back(cid);
                }
            }
        }
        if cmd.name == "error" && !self.server_setting_result(&cmd) {
            let rc = cmd.get("return_code").unwrap_or("");
            let id = cmd.get("id").unwrap_or("");
            if self.pending_join.as_ref().is_some_and(|p| p.code == rc) {
                let p = self.pending_join.take().unwrap();
                if id != "0" {
                    if p.recovery.is_some() {
                        self.join_error = Some(recovery::channel_failure(id).into())
                    } else {
                        self.error = Some(events::error_text(
                            id,
                            cmd.get("msg").unwrap_or(""),
                            cmd.get("extra_msg"),
                        ))
                    }
                    self.dirty = true;
                }
            } else if rc.is_empty() && id != "0" {
                self.error = Some(if self.server_password_pending.is_some() {
                    server_settings::password_error(id)
                } else {
                    events::error_text(id, cmd.get("msg").unwrap_or(""), cmd.get("extra_msg"))
                });
                self.dirty = true;
            }
        }
        if cmd.name == "error" {
            self.handle_op_result(&cmd);
        }
        if self.model.apply(&cmd) {
            self.refresh_live_room();
            self.dirty = true;
            self.update_file_view();
            self.refresh_banner();
        }
        if cmd.name == "notifychannelcreated" || cmd.name == "notifychanneldeleted" {
            for group in &cmd.groups {
                if let Some(cid) = group
                    .iter()
                    .find(|(k, _)| k == "cid")
                    .and_then(|(_, v)| v.parse::<u32>().ok())
                {
                    if cmd.name == "notifychannelcreated" {
                        self.send(build(
                            "channelsubscribe",
                            &[("cid", Some(&cid.to_string()))],
                        ));
                        if self.descriptions.insert(cid) {
                            self.description_queue.push_back(cid);
                        }
                    } else {
                        self.descriptions.remove(&cid);
                        self.description_queue.retain(|c| *c != cid);
                    }
                }
            }
        }
    }
    async fn ended(&mut self, end: End) {
        let info = recovery::disconnect_info(&end, self.recovery.is_some());
        let detail = recovery::detail(&end);
        self.release(false).await;
        self.disconnect = (!info.is_null()).then_some(info);
        self.error = (!detail.is_empty()).then_some(detail);
        self.dirty = false;
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.rtc.leave(self.handle.lease());
        self.cancel.cancel();
        if let Some(f) = &self.files {
            f.transfer.close();
        }
        if let Some(p) = &self.preparing {
            p.cancel.cancel();
            p.task.abort();
        }
    }
}
mod actions;
mod events;
pub(crate) mod pending_operations;
pub(crate) mod server_settings;
#[cfg(test)]
mod stage11_tests;

mod chat;

pub mod files;
