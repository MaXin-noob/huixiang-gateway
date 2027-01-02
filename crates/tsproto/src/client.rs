//! One bounded, cancellable UDP actor per TeamSpeak connection.
use crate::{
    command::{
        codec::{self, Command},
        pacer::CommandPacer,
    },
    error::{ProtocolError as E, Result},
    handshake::{crypto, identity::Identity, init, license::TempKey},
    transport::{
        fragment::{self, Assembler},
        heartbeat::Heartbeat,
        packet::{self, Direction, Header, PacketCrypto, PacketType as P, Sequence},
        reliable::{Part, ReceiveWindow, ReliableSend, ReplayWindow},
        udp::Transport,
        uplink::{Uplink, UplinkStats, VoiceRequest},
        voice::{OpusCodec, client_voice_body, parse_server_voice},
    },
};
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use rand_core::{OsRng, RngCore};
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, mpsc},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

pub type AccountProof = Arc<dyn Fn(&[u8]) -> Option<String> + Send + Sync>;
pub struct Options {
    pub proof: Option<AccountProof>,
    pub identity: Arc<Identity>,
    pub nickname: String,
    pub server_password: String,
    pub default_channel: String,
    pub default_channel_password: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    NoAnswer,
    NoSuchHost,
    CantConnect,
    Network,
    ServerSilent,
    ServerStopped,
    Lost,
    Handshake,
    Refused { code: String, detail: String },
    ByServer { reason: String, detail: String },
    Capacity,
    Left,
}

pub struct VoiceFrame {
    pub packet_id: u16,
    pub client_id: u16,
    pub codec: u8,
    pub data: Bytes,
    pub whisper: bool,
    pub received_at: Instant,
}
pub type VoiceSink = Arc<dyn Fn(VoiceFrame) -> Result<()> + Send + Sync>;
pub enum Event {
    Connected(u16),
    Command(Command),
    Ping(u32),
    Disconnected(End),
}
const MAX_EVENT_BYTES: u32 = 4 * 1024 * 1024;
struct QueuedEvent {
    event: Event,
    _budget: OwnedSemaphorePermit,
}
#[derive(Clone)]
struct EventSender {
    tx: mpsc::Sender<QueuedEvent>,
    budget: Arc<Semaphore>,
}
pub struct EventReceiver(mpsc::Receiver<QueuedEvent>);
impl EventReceiver {
    pub async fn recv(&mut self) -> Option<Event> {
        self.0.recv().await.map(|q| q.event)
    }
}
impl EventSender {
    fn channel() -> (Self, EventReceiver) {
        let (tx, rx) = mpsc::channel(256);
        (
            Self {
                tx,
                budget: Arc::new(Semaphore::new(MAX_EVENT_BYTES as usize)),
            },
            EventReceiver(rx),
        )
    }
    fn send(&self, event: Event) -> Result<()> {
        let bytes = match &event {
            Event::Command(c) => {
                c.name.len()
                    + c.groups
                        .iter()
                        .map(|g| 24 + g.iter().map(|(k, v)| k.len() + v.len() + 64).sum::<usize>())
                        .sum::<usize>()
            }
            _ => 128,
        };
        let count = u32::try_from(bytes).map_err(|_| E::Capacity)?;
        let permit = self
            .budget
            .clone()
            .try_acquire_many_owned(count)
            .map_err(|_| E::Capacity)?;
        self.tx
            .try_send(QueuedEvent {
                event,
                _budget: permit,
            })
            .map_err(|_| E::Capacity)
    }
}
enum Request {
    Command(Vec<u8>),
    Disconnect,
}
pub struct TsClient {
    commands: mpsc::Sender<Request>,
    uplink: Uplink,
    cancel: CancellationToken,
    task: JoinHandle<()>,
}
impl TsClient {
    pub fn connect(
        peer: SocketAddr,
        allowed: impl Fn(IpAddr) -> bool + Send + 'static,
        options: Options,
        parent: &CancellationToken,
    ) -> (Self, EventReceiver) {
        Self::connect_with_voice(peer, allowed, options, parent, false, None)
    }
    pub fn connect_with_voice(
        peer: SocketAddr,
        allowed: impl Fn(IpAddr) -> bool + Send + 'static,
        options: Options,
        parent: &CancellationToken,
        muted: bool,
        voice_sink: Option<VoiceSink>,
    ) -> (Self, EventReceiver) {
        let uplink = Uplink::new(muted);
        let actor_uplink = uplink.clone();
        let (commands, rx) = mpsc::channel(256);
        let (events, events_rx) = EventSender::channel();
        let cancel = parent.child_token();
        let child = cancel.clone();
        let task = tokio::spawn(async move {
            let end = match Transport::connect(peer, allowed).await {
                Ok(transport) => {
                    {
                        let mut actor =
                            Actor::new(transport, options, child.clone(), events.clone());
                        actor.uplink = actor_uplink;
                        actor.voice_sink = voice_sink;
                        actor
                    }
                    .run(rx)
                    .await
                }
                Err(_) => End::CantConnect,
            };
            // If the receiver is full or closed the caller still observes channel termination.
            let _ = events.send(Event::Disconnected(end));
            child.cancel();
        });
        (
            Self {
                commands,
                uplink,
                cancel,
                task,
            },
            events_rx,
        )
    }
    /// Clone only the bounded command mailbox, never the UDP actor owner.
    pub fn file_command_sender(&self) -> impl Fn(String) -> bool + Send + Sync + 'static {
        let commands = self.commands.clone();
        let cancel = self.cancel.clone();
        move |cmd| {
            let stop = cmd.starts_with("ftstop ");
            let ok = !cancel.is_cancelled()
                && cmd.len() <= 64 * 1024
                && commands
                    .try_send(Request::Command(cmd.into_bytes()))
                    .is_ok();
            if stop && !ok {
                cancel.cancel();
            } // A protected cleanup must not silently leave remote work behind.
            ok
        }
    }
    pub fn account_command_sender(&self) -> impl Fn(Vec<u8>) -> bool + Send + Sync + 'static {
        let commands = self.commands.clone();
        let cancel = self.cancel.clone();
        move |v| {
            !cancel.is_cancelled()
                && v.len() <= 64 * 1024
                && commands.try_send(Request::Command(v)).is_ok()
        }
    }
    pub fn send_command(&self, cmd: impl Into<Vec<u8>>) -> Result<()> {
        let bytes = cmd.into();
        if bytes.len() > 64 * 1024 {
            return Err(E::Capacity);
        }
        self.commands
            .try_send(Request::Command(bytes))
            .map_err(|_| E::Capacity)
    }
    pub fn send_commands(&self, commands: Vec<Vec<u8>>) -> Result<()> {
        if commands.is_empty() || commands.iter().any(|c| c.len() > 64 * 1024) {
            return Err(E::Capacity);
        }
        let permits = self
            .commands
            .try_reserve_many(commands.len())
            .map_err(|_| E::Capacity)?;
        for (permit, cmd) in permits.zip(commands) {
            permit.send(Request::Command(cmd));
        }
        Ok(())
    }
    pub fn send_voice(&self, codec: OpusCodec, data: Bytes) -> Result<bool> {
        self.uplink.offer(codec, data)
    }
    pub fn set_input_muted(&self, muted: bool) -> Result<()> {
        let result = self.uplink.mute(muted);
        if result.is_err() {
            self.cancel.cancel();
        }
        result
    }
    pub fn voice_stats(&self) -> UplinkStats {
        self.uplink.stats()
    }
    pub fn disconnect(&self) {
        self.uplink.clear();
        if self.commands.try_send(Request::Disconnect).is_err() {
            self.cancel.cancel();
        }
    }
    pub async fn close_gracefully(mut self) -> UplinkStats {
        self.disconnect();
        if tokio::time::timeout(Duration::from_secs(2), &mut self.task)
            .await
            .is_err()
        {
            self.cancel.cancel();
            self.task.abort();
            let _ = (&mut self.task).await;
        }
        self.uplink.stats()
    }
    pub async fn close(mut self) -> UplinkStats {
        self.uplink.clear();
        self.cancel.cancel();
        if tokio::time::timeout(Duration::from_secs(2), &mut self.task)
            .await
            .is_err()
        {
            self.task.abort();
            let _ = (&mut self.task).await;
        }
        self.uplink.stats()
    }
}
impl Drop for TsClient {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn map_error(error: E, heard: bool) -> End {
    match error {
        E::Timeout if !heard => End::NoAnswer,
        E::Timeout => End::Lost,
        E::Network if !heard => End::NoAnswer,
        E::Network => End::Network,
        E::Cancelled => End::Left,
        E::Capacity => End::Capacity,
        _ => End::Handshake,
    }
}
struct Actor {
    udp: Transport,
    options: Options,
    cancel: CancellationToken,
    events: EventSender,
    uplink: Uplink,
    voice_sink: Option<VoiceSink>,
    crypto: PacketCrypto,
    seq: Sequence,
    pending: ReliableSend,
    windows: [ReceiveWindow; 2],
    assemblies: [Assembler; 2],
    replay: [ReplayWindow; 9],
    heartbeat: Heartbeat,
    pacer: CommandPacer,
    start: Instant,
    last_ping: Instant,
    init_pending: Option<(Vec<u8>, Instant)>,
    alpha: [u8; 10],
    step: u8,
    client_id: u16,
    leaving: Option<Instant>,
    #[cfg(test)]
    temp_seed: Option<[u8; 32]>,
}
impl Actor {
    fn new(
        udp: Transport,
        options: Options,
        cancel: CancellationToken,
        events: EventSender,
    ) -> Self {
        let now = Instant::now();
        let mut alpha = [0; 10];
        OsRng.fill_bytes(&mut alpha);
        Self {
            udp,
            options,
            cancel,
            events,
            uplink: Uplink::new(false),
            voice_sink: None,
            crypto: Default::default(),
            seq: Default::default(),
            pending: Default::default(),
            windows: Default::default(),
            assemblies: Default::default(),
            replay: Default::default(),
            heartbeat: Heartbeat::new(now),
            pacer: Default::default(),
            start: now,
            last_ping: now,
            init_pending: None,
            alpha,
            step: 0,
            client_id: 0,
            leaving: None,
            #[cfg(test)]
            temp_seed: None,
        }
    }
    fn temporary_key(&self) -> Result<TempKey> {
        #[cfg(test)]
        if let Some(seed) = self.temp_seed {
            return TempKey::from_seed(seed);
        }
        TempKey::generate()
    }
    fn emit(&self, event: Event) -> Result<()> {
        self.events.send(event)
    }
    fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }
    async fn run(mut self, mut requests: mpsc::Receiver<Request>) -> End {
        let result = self.process(&mut requests).await;
        match result {
            Ok(end) => end,
            Err(e) => map_error(e, self.heartbeat.ever_heard()),
        }
    }
    async fn process(&mut self, requests: &mut mpsc::Receiver<Request>) -> Result<End> {
        self.seq.take(P::Command)?; // clientinitiv consumes command sequence 0.
        self.start_init().await?;
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut buf = [0; packet::MAX_RECEIVED + 1];
        loop {
            tokio::select! {
                _ = self.cancel.cancelled() => return Ok(End::Left),
                _ = tick.tick() => {
                    if self.leaving.is_some_and(|t| t.elapsed() >= Duration::from_millis(1500)) { return Ok(End::Left); }
                    if self.heartbeat.silent(Instant::now()) { return Ok(if self.heartbeat.ever_heard(){End::Lost}else{End::NoAnswer}); }
                    if self.client_id==0 && self.start.elapsed()>=Duration::from_secs(30){return Ok(if self.heartbeat.ever_heard(){End::ServerSilent}else{End::NoAnswer});}
                    if let Some((raw, last)) = &mut self.init_pending && last.elapsed() >= Duration::from_secs(1) {
                        *last = Instant::now(); self.udp.send(raw).await?;
                    }
                    let due = match self.pending.due(Instant::now()) { Ok(due)=>due,Err(E::Timeout)=>return Ok(End::ServerStopped),Err(e)=>return Err(e) };
                    for packet in due { self.udp.send(&packet).await?; }
                    if self.client_id != 0 && self.leaving.is_none() {
                        if self.last_ping.elapsed() >= Duration::from_secs(1) {
                            self.last_ping = Instant::now(); self.heartbeat.ping(self.last_ping);
                            self.send(P::Ping, 0, &[]).await?;
                        }
                        for cmd in self.pacer.take(self.now_ms()) { self.send_command(&cmd).await?; }
                    }
                }
                req = requests.recv() => match req {
                    None => return Ok(End::Left),
                    Some(Request::Disconnect) => {
                        if self.client_id == 0 { return Ok(End::Left); }
                        if self.leaving.is_none() {
                            self.leaving = Some(Instant::now());
                            self.pacer.clear();
                            self.send_command(b"clientdisconnect reasonid=8 reasonmsg=leaving").await?;
                        }
                    }
                    Some(Request::Command(cmd)) if self.client_id != 0 && self.leaving.is_none() => self.pacer.add(&cmd)?,
                    _ => {}
                },
                voice = self.uplink.next(), if self.client_id!=0 && self.leaving.is_none() => {
                    if self.uplink.allowed_now(&voice){self.send_voice(voice).await?;}
                }
                packet = self.udp.receive_into(&mut buf) => {
                    let raw = match packet { Ok(raw) => raw, Err(E::InvalidLength) => continue, Err(e) => return Err(e) };
                    if let Some(end) = self.receive(raw).await? { return Ok(end); }
                }
            }
        }
    }
    async fn start_init(&mut self) -> Result<()> {
        let mut nonce = [0; 4];
        OsRng.fill_bytes(&mut nonce);
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as u32;
        self.step = 0;
        self.send_init(&init::init0(time, nonce)).await
    }
    async fn send_init(&mut self, body: &[u8]) -> Result<()> {
        let raw = self.crypto.encode(
            Direction::ClientToServer,
            Header {
                packet_id: 101,
                client_id: Some(0),
                kind: P::Init,
                flags: packet::UNENCRYPTED,
            },
            0,
            body,
        )?;
        self.udp.send(&raw).await?;
        self.init_pending = Some((raw, Instant::now()));
        Ok(())
    }
    async fn send(&mut self, kind: P, mut flags: u8, body: &[u8]) -> Result<()> {
        if kind.reliable() {
            flags |= packet::NEW_PROTOCOL;
        }
        if matches!(kind, P::Ping | P::Pong) {
            flags |= packet::UNENCRYPTED;
        }
        let (id, generation) = self.seq.take(kind)?;
        let raw = self.crypto.encode(
            Direction::ClientToServer,
            Header {
                packet_id: id,
                client_id: Some(self.client_id),
                kind,
                flags,
            },
            generation,
            body,
        )?;
        if kind.reliable() {
            self.pending.track(kind, id, raw.clone(), Instant::now())?;
        }
        self.udp.send(&raw).await
    }
    async fn send_voice(&mut self, frame: VoiceRequest) -> Result<()> {
        let (id, generation) = self.seq.take(P::Voice)?;
        let body = client_voice_body(id, frame.codec, &frame.data)?;
        let raw = self.crypto.encode(
            Direction::ClientToServer,
            Header {
                packet_id: id,
                client_id: Some(self.client_id),
                kind: P::Voice,
                flags: 0,
            },
            generation,
            &body,
        )?;
        let stop = frame.data.is_empty();
        let remaining = frame.remaining();
        if remaining.is_zero() {
            self.uplink.expired();
            return Ok(());
        }
        match tokio::time::timeout(remaining, self.udp.send(&raw)).await {
            Ok(result) => result?,
            Err(_) if stop => return Err(E::Network),
            Err(_) => {
                self.uplink.expired();
                return Ok(());
            }
        }
        self.uplink.sent(stop);
        Ok(())
    }
    async fn send_command(&mut self, cmd: &[u8]) -> Result<()> {
        for part in fragment::split(cmd)? {
            self.send(P::Command, part.flags, &part.data).await?;
        }
        Ok(())
    }
    async fn receive(&mut self, raw: &[u8]) -> Result<Option<End>> {
        let Ok(p) = self.crypto.decode(Direction::ServerToClient, raw) else {
            return Ok(None);
        };
        let kind = p.header.kind;
        if (kind.reliable() || matches!(kind, P::Ack | P::AckLow))
            && p.header.flags & packet::UNENCRYPTED != 0
        {
            return Ok(None);
        }
        if self.step < 4 && kind != P::Init {
            return Ok(None);
        }
        if self.step >= 5 && kind == P::Init {
            return Ok(None);
        }
        let seq = (u64::from(p.generation) << 16) | u64::from(p.header.packet_id);
        if kind != P::Init && !kind.reliable() {
            let replay = &mut self.replay[kind as usize];
            let accepted = if p.header.flags & packet::UNENCRYPTED != 0 {
                replay.accept_wrapping(p.header.packet_id)
            } else {
                replay.accept(seq)
            };
            if !accepted {
                return Ok(None);
            }
        }
        self.heartbeat.heard(Instant::now());
        match kind {
            P::Init => match (self.step, p.body.first()) {
                (0, Some(1)) => {
                    self.step = 2;
                    self.send_init(&init::init2(&p.body)?).await?;
                }
                (2, Some(3)) => {
                    let identity = self.options.identity.clone();
                    let alpha = self.alpha;
                    let cancel = self.cancel.clone();
                    let data = p.body;
                    let mut task = tokio::task::spawn_blocking(move || {
                        init::init4(&data, &identity, &alpha, || cancel.is_cancelled())
                    });
                    let body = tokio::select! {
                        _ = self.cancel.cancelled() => { let _ = task.await; return Err(E::Cancelled); }
                        result = &mut task => result.map_err(|_| E::InvalidPacket)??,
                    };
                    self.step = 4;
                    self.send_init(&body).await?;
                }
                (_, Some(0x7f)) => {
                    self.start_init().await?;
                }
                _ => {}
            },
            P::Command | P::CommandLow => {
                self.send(
                    kind.ack_type().ok_or(E::InvalidPacket)?,
                    0,
                    &p.header.packet_id.to_be_bytes(),
                )
                .await?;
                if self.step >= 5 && p.used_dummy {
                    return Ok(None);
                }
                let i = usize::from(kind == P::CommandLow);
                for part in self.windows[i].push(
                    seq,
                    Part {
                        data: p.body,
                        flags: p.header.flags | u8::from(p.used_dummy),
                    },
                )? {
                    let dummy = part.flags & 1 != 0;
                    if self.step >= 5 && dummy {
                        return Err(E::Authentication);
                    }
                    if let Some(data) = self.assemblies[i].push(part, Instant::now())? {
                        let cmd =
                            codec::parse(std::str::from_utf8(&data).map_err(|_| E::InvalidPacket)?)
                                .map_err(|_| E::InvalidPacket)?;
                        if let Some(end) = self.command(cmd, dummy).await? {
                            return Ok(Some(end));
                        }
                    }
                }
            }
            P::Ack | P::AckLow if p.body.len() >= 2 => {
                self.pending.ack(
                    if kind == P::Ack {
                        P::Command
                    } else {
                        P::CommandLow
                    },
                    u16::from_be_bytes([p.body[0], p.body[1]]),
                );
            }
            P::Ping => {
                self.send(P::Pong, 0, &p.header.packet_id.to_be_bytes())
                    .await?
            }
            P::Pong if self.client_id != 0 => {
                if let Some(rtt) = self.heartbeat.pong(Instant::now()) {
                    self.emit(Event::Ping(rtt.as_millis().min(u32::MAX as u128) as u32))?;
                }
            }
            P::Voice | P::VoiceWhisper if self.client_id != 0 && self.leaving.is_none() => {
                if let Some(sink) = &self.voice_sink
                    && let Some(v) = parse_server_voice(kind, &p.body)
                {
                    let frame = VoiceFrame {
                        packet_id: v.packet_id,
                        client_id: v.client_id,
                        codec: v.codec,
                        whisper: v.whisper,
                        data: Bytes::from(p.body).slice(5..),
                        received_at: Instant::now(),
                    };
                    sink(frame)?;
                }
            }
            _ => {}
        }
        Ok(None)
    }
    async fn command(&mut self, cmd: Command, dummy: bool) -> Result<Option<End>> {
        match cmd.name.as_str() {
            "initivexpand" | "initivexpand2" if self.step == 4 => {
                let decode = |key| {
                    STANDARD
                        .decode(cmd.get(key).ok_or(E::InvalidPacket)?)
                        .map_err(|_| E::InvalidPacket)
                };
                let iv = if cmd.name == "initivexpand" {
                    let beta = decode("beta")?.try_into().map_err(|_| E::InvalidLength)?;
                    init::legacy_iv(
                        &self.options.identity,
                        &decode("omega")?,
                        &self.alpha,
                        &beta,
                    )?
                    .to_vec()
                } else {
                    if cmd.get("omega").is_none_or(str::is_empty) {
                        return Err(E::InvalidPacket);
                    }
                    let beta = decode("beta")?.try_into().map_err(|_| E::InvalidLength)?;
                    let modern = init::modern_iv(
                        &self.options.identity,
                        &decode("l")?,
                        &self.alpha,
                        &beta,
                        &self.temporary_key()?,
                    )?;
                    self.send_command(modern.clientek.as_bytes()).await?;
                    modern.iv.to_vec()
                };
                self.crypto.install(&iv)?;
                self.init_pending = None;
                self.step = 5;
                let mut cmd = clientinit(&self.options);
                if let Some(fields) = self.options.proof.as_ref().and_then(|f| f(&iv)) {
                    cmd.push_str(&fields);
                }
                self.send_command(cmd.as_bytes()).await?;
            }
            "initserver" if self.step == 5 && !dummy => {
                self.client_id = cmd
                    .get("aclid")
                    .and_then(|v| v.parse().ok())
                    .filter(|id| *id > 0)
                    .ok_or(E::InvalidPacket)?;
                self.crypto.finish_transition();
                self.step = 6;
                self.emit(Event::Command(cmd))?;
                self.emit(Event::Connected(self.client_id))?;
            }
            "error" if self.client_id == 0 && cmd.get("id") != Some("0") => {
                return Ok(Some(End::Refused {
                    code: cmd.get("id").unwrap_or("").into(),
                    detail: cmd.get("msg").unwrap_or("").into(),
                }));
            }
            "notifyclientleftview"
                if self.client_id != 0
                    && cmd.groups.iter().any(|g| {
                        g.iter().any(|(k, v)| {
                            k == "clid" && v.parse::<u16>().ok() == Some(self.client_id)
                        })
                    }) =>
            {
                return Ok(Some(if self.leaving.is_some() {
                    End::Left
                } else {
                    End::ByServer {
                        reason: cmd.get("reasonid").unwrap_or("").into(),
                        detail: cmd.get("reasonmsg").unwrap_or("").into(),
                    }
                }));
            }
            "error" if self.client_id != 0 && self.pacer.on_error(&cmd, self.now_ms()) => {}
            _ if self.client_id != 0 => self.emit(Event::Command(cmd))?,
            _ => {}
        }
        Ok(None)
    }
}
fn clientinit(o: &Options) -> String {
    codec::build(
        "clientinit",
        &[
            ("client_nickname", Some(&o.nickname)),
            ("client_version", Some("3.?.? [Build: 5680278000]")),
            ("client_platform", Some("Linux")),
            ("client_input_hardware", Some("1")),
            ("client_output_hardware", Some("1")),
            ("client_default_channel", Some(&o.default_channel)),
            (
                "client_default_channel_password",
                Some(&crypto::hash_password(&o.default_channel_password)),
            ),
            (
                "client_server_password",
                Some(&crypto::hash_password(&o.server_password)),
            ),
            ("client_meta_data", Some("")),
            (
                "client_version_sign",
                Some(
                    "Hjd+N58Gv3ENhoKmGYy2bNRBsNNgm5kpiaQWxOj5HN2DXttG6REjymSwJtpJ8muC2gSwRuZi0R+8Laan5ts5CQ==",
                ),
            ),
            (
                "client_key_offset",
                Some(&o.identity.key_offset.to_string()),
            ),
            ("client_nickname_phonetic", Some("")),
            ("client_default_token", Some("")),
            ("hwid", Some(&o.identity.hwid)),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::{Signature, VerifyingKey, signature::Verifier};
    use tokio::{net::UdpSocket, time::timeout};
    const VECTORS: &str = include_str!("../../../tests/fixtures/tsproto/kotlin-vectors.txt");
    fn bytes(key: &str) -> Vec<u8> {
        let hex = VECTORS
            .lines()
            .filter_map(|l| l.split_once('='))
            .find(|(k, _)| *k == key)
            .unwrap()
            .1;
        hex.as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| u8::from_str_radix(std::str::from_utf8(b).unwrap(), 16).unwrap())
            .collect()
    }
    fn identity() -> Arc<Identity> {
        let mut x = [0; 32];
        x[31] = 1;
        Arc::new(Identity::from_scalar(&x, 42).unwrap())
    }
    fn options(identity: Arc<Identity>) -> Options {
        Options {
            proof: None,
            identity,
            nickname: "fixture".into(),
            server_password: "secret".into(),
            default_channel: "".into(),
            default_channel_password: "".into(),
        }
    }
    async fn s2c(
        socket: &UdpSocket,
        peer: SocketAddr,
        crypto: &PacketCrypto,
        kind: P,
        id: u16,
        body: &[u8],
    ) {
        let flags = if kind == P::Init {
            packet::UNENCRYPTED
        } else if kind.reliable() {
            packet::NEW_PROTOCOL
        } else {
            0
        };
        let raw = crypto
            .encode(
                Direction::ServerToClient,
                Header {
                    packet_id: id,
                    client_id: None,
                    kind,
                    flags,
                },
                0,
                body,
            )
            .unwrap();
        socket.send_to(&raw, peer).await.unwrap();
    }
    async fn recv(socket: &UdpSocket, crypto: &mut PacketCrypto) -> (SocketAddr, packet::Decoded) {
        let mut b = [0; 4096];
        let (n, peer) = timeout(Duration::from_secs(3), socket.recv_from(&mut b))
            .await
            .unwrap()
            .unwrap();
        (
            peer,
            crypto.decode(Direction::ClientToServer, &b[..n]).unwrap(),
        )
    }
    #[tokio::test]
    async fn actual_modern_actor_proof_and_encrypted_login_with_kotlin_vector() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let transport = Transport::connect(server.local_addr().unwrap(), |ip| ip.is_loopback())
            .await
            .unwrap();
        let id = identity();
        let cancel = CancellationToken::new();
        let (sender, mut events) = EventSender::channel();
        let mut actor = Actor::new(transport, options(id.clone()), cancel.clone(), sender);
        actor.temp_seed = Some(bytes("license.temp").try_into().unwrap());
        let (_requests, rx) = mpsc::channel(4);
        let task = tokio::spawn(actor.run(rx));
        let mut codec = PacketCrypto::default();
        let (peer, first) = recv(&server, &mut codec).await;
        assert_eq!(first.body[4], 0);
        s2c(&server, peer, &codec, P::Init, 101, &[1; 21]).await;
        assert_eq!(recv(&server, &mut codec).await.1.body[4], 2);
        let mut puzzle = [0; 233];
        puzzle[0] = 3;
        puzzle[64] = 2;
        puzzle[128] = 7;
        puzzle[129..133].copy_from_slice(&3u32.to_be_bytes());
        s2c(&server, peer, &codec, P::Init, 101, &puzzle).await;
        let p = recv(&server, &mut codec).await.1;
        let command = codec::parse(std::str::from_utf8(&p.body[301..]).unwrap()).unwrap();
        let alpha = STANDARD.decode(command.get("alpha").unwrap()).unwrap();
        let beta = [3; 54];
        let license = STANDARD.encode(bytes("license.bytes"));
        let expand = codec::build(
            "initivexpand2",
            &[
                ("l", Some(&license)),
                ("beta", Some(&STANDARD.encode(beta))),
                ("omega", Some(&id.public_key_string)),
            ],
        );
        s2c(&server, peer, &codec, P::Command, 0, expand.as_bytes()).await;
        assert_eq!(recv(&server, &mut codec).await.1.header.kind, P::Ack);
        let key = recv(&server, &mut codec).await.1;
        assert_eq!(key.header.kind, P::Command);
        assert!(key.used_dummy);
        let proof = codec::parse(std::str::from_utf8(&key.body).unwrap()).unwrap();
        assert_eq!(proof.name, "clientek");
        let mut payload = STANDARD.decode(proof.get("ek").unwrap()).unwrap();
        payload.extend(beta);
        let signature =
            Signature::from_der(&STANDARD.decode(proof.get("proof").unwrap()).unwrap()).unwrap();
        VerifyingKey::from(id.public_key())
            .verify(&payload, &signature)
            .unwrap();
        // Kotlin fixture contains the shared secret for the synthetic temporary key; no real license private key used.
        let mut iv = bytes("license.shared");
        for (x, a) in iv[..10].iter_mut().zip(alpha) {
            *x ^= a;
        }
        for x in &mut iv[10..] {
            *x ^= 3;
        }
        codec.install(&iv).unwrap();
        let mut assembler = Assembler::default();
        loop {
            let p = recv(&server, &mut codec).await.1;
            assert_eq!(p.header.kind, P::Command);
            assert!(!p.used_dummy);
            if let Some(d) = assembler
                .push(
                    Part {
                        data: p.body,
                        flags: p.header.flags,
                    },
                    Instant::now(),
                )
                .unwrap()
            {
                let c = codec::parse(std::str::from_utf8(&d).unwrap()).unwrap();
                assert_eq!(c.name, "clientinit");
                assert_eq!(c.get("client_nickname"), Some("fixture"));
                break;
            }
        }
        s2c(
            &server,
            peer,
            &PacketCrypto::default(),
            P::Command,
            1,
            b"initserver aclid=999",
        )
        .await;
        assert!(
            timeout(Duration::from_millis(100), events.recv())
                .await
                .is_err()
        );
        s2c(
            &server,
            peer,
            &codec,
            P::Command,
            1,
            b"initserver aclid=7 virtualserver_name=Modern",
        )
        .await;
        assert!(
            matches!(timeout(Duration::from_secs(2),events.recv()).await.unwrap(),Some(Event::Command(c)) if c.get("aclid")==Some("7"))
        );
        assert!(matches!(
            timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap(),
            Some(Event::Connected(7))
        ));
        cancel.cancel();
        assert_eq!(
            timeout(Duration::from_secs(2), task)
                .await
                .unwrap()
                .unwrap(),
            End::Left
        );
    }
    #[tokio::test]
    async fn init_retransmits_and_silent_server_has_no_answer() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let (client, mut rx) = TsClient::connect(
            server.local_addr().unwrap(),
            |ip| ip.is_loopback(),
            options(identity()),
            &CancellationToken::new(),
        );
        let mut codec = PacketCrypto::default();
        let (_, p) = recv(&server, &mut codec).await;
        let (_, retry) = recv(&server, &mut codec).await;
        assert_eq!(p.body, retry.body);
        assert_eq!(p.header, retry.header);
        assert!(matches!(
            timeout(Duration::from_secs(12), rx.recv()).await.unwrap(),
            Some(Event::Disconnected(End::NoAnswer))
        ));
        client.close().await;
    }
    #[tokio::test]
    async fn event_budget_bounds_queue_and_releases_on_receive() {
        let (tx, mut rx) = EventSender::channel();
        let make = || {
            Event::Command(Command {
                name: "fixture".into(),
                groups: vec![vec![("x".into(), "a".repeat(1024 * 1024))]],
            })
        };
        for _ in 0..3 {
            tx.send(make()).unwrap();
        }
        assert_eq!(tx.send(make()).unwrap_err(), E::Capacity);
        assert!(matches!(rx.recv().await, Some(Event::Command(_))));
        tx.send(make()).unwrap();
    }
}
