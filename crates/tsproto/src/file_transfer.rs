//! Command correlation and cancellable TCP data transfer for one pinned TeamSpeak connection.
use crate::command::codec::{Command, build};
use bytes::Bytes;
use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::{OwnedSemaphorePermit, Semaphore, oneshot},
};
use tokio_util::sync::CancellationToken;
pub const MAX_FILE: u64 = 1 << 30;
pub const SMALL_FILE: u64 = 65536;
pub const FILE_EXISTS: u32 = 2050;
pub const FILE_NOT_FOUND: u32 = 2051;
pub const INVALID_PATH: u32 = 2054;
pub const WRONG_PASSWORD: u32 = 781;
pub const NO_PERMISSION: u32 = 2568;
const EMPTY: u32 = 1281;
const ANSWER: Duration = Duration::from_secs(15);
const STEP: Duration = Duration::from_secs(120);
const MAX_PENDING: usize = 64;
const MAX_ENTRIES: usize = 4096;
const MAX_LIST_BYTES: usize = 1024 * 1024;
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Closed,
    Busy,
    Timeout,
    Connect,
    Io,
    EarlyEof,
    InvalidMetadata,
    SizeChanged,
    Limit,
    Folder,
    Refused(u32, String),
}
impl Error {
    pub fn message(&self) -> String {
        match self {
            Self::Closed => "会话已结束，刷新页面再连一次".into(),
            Self::Busy => "文件请求过多，请稍后重试".into(),
            Self::Timeout => "传输超时".into(),
            Self::Connect => "连不上服务器的文件端口（通常是 30033）".into(),
            Self::Io => "文件传输中断，请稍后重试".into(),
            Self::EarlyEof => "文件传输中断，收到的数据不完整".into(),
            Self::InvalidMetadata | Self::SizeChanged => {
                "文件大小异常或文件已变化，请刷新后重试".into()
            }
            Self::Limit => "文件太大".into(),
            Self::Folder => "这是个文件夹".into(),
            Self::Refused(WRONG_PASSWORD, _) => "这个频道的文件需要频道密码".into(),
            Self::Refused(NO_PERMISSION, msg) => {
                let hint = msg
                    .split_once("failed on ")
                    .map(|(_, h)| h.trim_matches(|c| c == ' ' || c == '(' || c == ')'))
                    .filter(|h| {
                        !h.is_empty()
                            && h.len() <= 128
                            && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    });
                hint.map_or("没有权限操作这个频道的文件".into(), |h| {
                    format!("没有权限操作这个频道的文件（服务器卡在 {h}）")
                })
            }
            Self::Refused(FILE_EXISTS, _) => "同名文件已存在".into(),
            Self::Refused(FILE_NOT_FOUND | INVALID_PATH, _) => "文件不存在".into(),
            Self::Refused(_, _) => "文件传输失败，请稍后重试".into(),
        }
    }
}
type Result<T> = std::result::Result<T, Error>;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub folder: bool,
    pub size: Option<u64>,
    pub time: i64,
}
type SendCommand = Arc<dyn Fn(String) -> bool + Send + Sync>;
#[derive(Clone)]
pub struct FileTransfer(Arc<Inner>);
struct Inner {
    send: SendCommand,
    peer: IpAddr,
    cancel: CancellationToken,
    slots: Arc<Semaphore>,
    list_slots: Arc<Semaphore>,
    global: Arc<Semaphore>,
    state: Mutex<State>,
    ids: Arc<Mutex<HashSet<u16>>>,
    answer: Duration,
    step: Duration,
}
#[derive(Default)]
struct State {
    seq: u64,
    ftid: u16,
    pending: HashMap<String, Pending>,
    list: Option<String>,
    list_poisoned: Option<(u32, String, String)>,
    tombstones: HashMap<u16, CancelledStart>,
}
struct CancelledStart {
    until: Instant,
    upload: bool,
}
struct Pending {
    deadline: Instant,
    kind: Kind,
    reply: oneshot::Sender<Result<Reply>>,
}
enum Kind {
    List {
        cid: u32,
        path: String,
        ours: bool,
        entries: Vec<Entry>,
        bytes: usize,
        _permit: OwnedSemaphorePermit,
    },
    Start {
        ftid: IdLease,
        upload: bool,
    },
    Ack {
        exists_ok: bool,
    },
}
enum Reply {
    List(Vec<Entry>),
    Start(Started),
    Ack,
}
struct IdLease {
    id: u16,
    ids: Arc<Mutex<HashSet<u16>>>,
}
impl Drop for IdLease {
    fn drop(&mut self) {
        self.ids.lock().unwrap().remove(&self.id);
    }
}
struct Started {
    _id: IdLease,
    send: SendCommand,
    cancel: CancellationToken,
    server_id: Option<u32>,
    key: zeroize::Zeroizing<String>,
    port: u16,
    size: Option<u64>,
    upload: bool,
    complete: bool,
}
impl Drop for Started {
    fn drop(&mut self) {
        if !self.complete
            && !self.cancel.is_cancelled()
            && let Some(id) = self.server_id
        {
            (self.send)(build(
                "ftstop",
                &[
                    ("serverftfid", Some(&id.to_string())),
                    ("delete", Some(if self.upload { "1" } else { "0" })),
                ],
            ));
        }
    }
}
struct Registration {
    manager: FileTransfer,
    rc: String,
}
impl Drop for Registration {
    fn drop(&mut self) {
        self.manager.abandon(&self.rc);
    }
}
struct Slot {
    _session: OwnedSemaphorePermit,
    _global: OwnedSemaphorePermit,
}
pub struct Download {
    state: Started,
    stream: Option<TcpStream>,
    remaining: u64,
    step: Duration,
    _slot: Slot,
}
pub struct Upload {
    state: Started,
    stream: TcpStream,
    remaining: u64,
    step: Duration,
    _slot: Slot,
}
impl FileTransfer {
    pub fn new(
        peer: IpAddr,
        send: impl Fn(String) -> bool + Send + Sync + 'static,
        global: Arc<Semaphore>,
    ) -> Self {
        Self::with_timeouts(peer, send, global, ANSWER, STEP)
    }
    pub fn with_timeouts(
        peer: IpAddr,
        send: impl Fn(String) -> bool + Send + Sync + 'static,
        global: Arc<Semaphore>,
        answer: Duration,
        step: Duration,
    ) -> Self {
        Self(Arc::new(Inner {
            send: Arc::new(send),
            peer,
            cancel: CancellationToken::new(),
            slots: Arc::new(Semaphore::new(4)),
            list_slots: Arc::new(Semaphore::new(1)),
            global,
            state: Mutex::new(State::default()),
            ids: Default::default(),
            answer,
            step,
        }))
    }
    pub fn token(&self) -> CancellationToken {
        self.0.cancel.clone()
    }
    pub fn active(&self) -> usize {
        4 - self.0.slots.available_permits()
    }
    pub fn pending(&self) -> usize {
        self.0.state.lock().unwrap().pending.len()
    }
    pub fn close(&self) {
        self.0.cancel.cancel();
        self.0.slots.close();
        self.0.list_slots.close();
        let mut s = self.0.state.lock().unwrap();
        for (_, p) in s.pending.drain() {
            let _ = p.reply.send(Err(Error::Closed));
        }
        s.list = None;
        s.tombstones.clear();
    }
    fn abandon(&self, rc: &str) {
        let mut s = self.0.state.lock().unwrap();
        if let Some(p) = s.pending.get(rc)
            && matches!(p.kind, Kind::List { .. })
        {
            return;
        } // untagged list must drain before reuse
        if let Some(p) = s.pending.remove(rc)
            && let Kind::Start { ftid, upload } = p.kind
        {
            s.tombstones.insert(
                ftid.id,
                CancelledStart {
                    until: Instant::now() + STEP,
                    upload,
                },
            );
        }
    }
    pub fn expire(&self) {
        let now = Instant::now();
        let mut s = self.0.state.lock().unwrap();
        let dead = s
            .pending
            .iter()
            .filter(|(_, p)| p.deadline <= now)
            .map(|(r, _)| r.clone())
            .collect::<Vec<_>>();
        for rc in dead {
            if let Some(p) = s.pending.remove(&rc) {
                match p.kind {
                    Kind::List { cid, path, .. } => {
                        s.list = None;
                        s.list_poisoned = Some((cid, path, rc.clone()));
                    }
                    Kind::Start { ftid, upload } => {
                        s.tombstones.insert(
                            ftid.id,
                            CancelledStart {
                                until: now + STEP,
                                upload,
                            },
                        );
                    }
                    _ => {}
                }
                let _ = p.reply.send(Err(Error::Timeout));
            }
        }
        s.tombstones.retain(|_, entry| entry.until > now);
    }
    fn register(
        &self,
        kind: Kind,
        command: &str,
        params: &[(&str, Option<&str>)],
    ) -> Result<(Registration, oneshot::Receiver<Result<Reply>>)> {
        if self.0.cancel.is_cancelled() {
            return Err(Error::Closed);
        }
        let (tx, rx) = oneshot::channel();
        let mut s = self.0.state.lock().unwrap();
        if s.pending.len() >= MAX_PENDING {
            return Err(Error::Busy);
        }
        if matches!(kind, Kind::List { .. }) && (s.list_poisoned.is_some() || s.list.is_some()) {
            return Err(Error::Busy);
        }
        s.seq = s.seq.checked_add(1).ok_or(Error::Busy)?;
        let rc = format!("ft-{}", s.seq);
        let mut fields = params.to_vec();
        fields.push(("return_code", Some(&rc)));
        let wire = build(command, &fields);
        if matches!(kind, Kind::List { .. }) {
            s.list = Some(rc.clone());
        }
        s.pending.insert(
            rc.clone(),
            Pending {
                kind,
                deadline: Instant::now() + self.0.answer,
                reply: tx,
            },
        );
        if !(self.0.send)(wire) {
            s.pending.remove(&rc);
            if s.list.as_deref() == Some(&rc) {
                s.list = None;
            }
            return Err(Error::Busy);
        }
        Ok((
            Registration {
                manager: self.clone(),
                rc,
            },
            rx,
        ))
    }
    async fn wait(
        &self,
        _guard: Registration,
        rx: oneshot::Receiver<Result<Reply>>,
    ) -> Result<Reply> {
        tokio::select! {biased;_=self.0.cancel.cancelled()=>Err(Error::Closed),r=tokio::time::timeout(self.0.answer,rx)=>match r{Ok(Ok(v))=>v,Ok(Err(_))=>Err(Error::Closed),Err(_)=>Err(Error::Timeout)}}
    }
    async fn semaphore(&self, s: Arc<Semaphore>) -> Result<OwnedSemaphorePermit> {
        tokio::select! {biased;_=self.0.cancel.cancelled()=>Err(Error::Closed),r=tokio::time::timeout(self.0.answer,s.acquire_owned())=>match r{Ok(Ok(p))=>Ok(p),Ok(Err(_))=>Err(Error::Closed),Err(_)=>Err(Error::Busy)}}
    }
    async fn slot(&self) -> Result<Slot> {
        let a = self.semaphore(self.0.slots.clone()).await?;
        let b = self.semaphore(self.0.global.clone()).await?;
        Ok(Slot {
            _session: a,
            _global: b,
        })
    }
    fn ftid(&self) -> Result<IdLease> {
        let mut s = self.0.state.lock().unwrap();
        if s.tombstones.len() >= 512 {
            return Err(Error::Busy);
        }
        let mut ids = self.0.ids.lock().unwrap();
        for _ in 0..65535 {
            s.ftid = if s.ftid == u16::MAX { 1 } else { s.ftid + 1 };
            if !s.tombstones.contains_key(&s.ftid) && ids.insert(s.ftid) {
                return Ok(IdLease {
                    id: s.ftid,
                    ids: self.0.ids.clone(),
                });
            }
        }
        Err(Error::Busy)
    }
    pub async fn list(&self, cid: u32, path: &str, cpw: &str) -> Result<Vec<Entry>> {
        let permit = self.semaphore(self.0.list_slots.clone()).await?;
        let (g, r) = self.register(
            Kind::List {
                cid,
                path: path.into(),
                ours: false,
                entries: vec![],
                bytes: 0,
                _permit: permit,
            },
            "ftgetfilelist",
            &[
                ("cid", Some(&cid.to_string())),
                ("cpw", Some(cpw)),
                ("path", Some(path)),
            ],
        )?;
        match self.wait(g, r).await? {
            Reply::List(v) => Ok(v),
            _ => Err(Error::Io),
        }
    }
    pub async fn ack(
        &self,
        command: &str,
        params: &[(&str, Option<&str>)],
        exists_ok: bool,
    ) -> Result<()> {
        let (g, r) = self.register(Kind::Ack { exists_ok }, command, params)?;
        match self.wait(g, r).await? {
            Reply::Ack => Ok(()),
            _ => Err(Error::Io),
        }
    }
    pub async fn mkdir(&self, cid: u32, name: &str, cpw: &str) -> Result<()> {
        self.ack(
            "ftcreatedir",
            &[
                ("cid", Some(&cid.to_string())),
                ("cpw", Some(cpw)),
                ("dirname", Some(name)),
            ],
            true,
        )
        .await
    }
    pub async fn delete(&self, cid: u32, name: &str, cpw: &str) -> Result<()> {
        self.ack(
            "ftdeletefile",
            &[
                ("cid", Some(&cid.to_string())),
                ("cpw", Some(cpw)),
                ("name", Some(name)),
            ],
            false,
        )
        .await
    }
    pub async fn rename(&self, cid: u32, from: &str, to: &str, cpw: &str) -> Result<()> {
        self.ack(
            "ftrenamefile",
            &[
                ("cid", Some(&cid.to_string())),
                ("cpw", Some(cpw)),
                ("tcid", Some(&cid.to_string())),
                ("tcpw", Some(cpw)),
                ("oldname", Some(from)),
                ("newname", Some(to)),
            ],
            false,
        )
        .await
    }
    async fn start(
        &self,
        upload: bool,
        cid: u32,
        path: &str,
        cpw: &str,
        size: u64,
        overwrite: bool,
    ) -> Result<Started> {
        let ftid = self.ftid()?;
        let fid = ftid.id.to_string();
        let cid = cid.to_string();
        let size = size.to_string();
        let mut params = vec![
            ("clientftfid", Some(fid.as_str())),
            ("name", Some(path)),
            ("cid", Some(cid.as_str())),
            ("cpw", Some(cpw)),
        ];
        if upload {
            params.extend([
                ("size", Some(size.as_str())),
                ("overwrite", Some(if overwrite { "1" } else { "0" })),
                ("resume", Some("0")),
            ]);
        } else {
            params.push(("seekpos", Some("0")));
        }
        let (g, r) = self.register(
            Kind::Start { ftid, upload },
            if upload {
                "ftinitupload"
            } else {
                "ftinitdownload"
            },
            &params,
        )?;
        match self.wait(g, r).await? {
            Reply::Start(v) => Ok(v),
            _ => Err(Error::Io),
        }
    }
    pub fn on_command(&self, cmd: &Command) {
        let mut s = self.0.state.lock().unwrap();
        if let Some((cid, path, rc)) = &s.list_poisoned
            && (cmd.name == "notifyfilelistfinished"
                && cmd.get("cid").and_then(|v| v.parse::<u32>().ok()) == Some(*cid)
                && cmd.get("path") == Some(path.as_str())
                || cmd.name == "error"
                    && cmd.get("return_code") == Some(rc.as_str())
                    && cmd.get("id") != Some("0"))
        {
            s.list_poisoned = None;
            return;
        }
        if cmd.name == "notifyfilelist" {
            let Some(rc) = s.list.clone() else { return };
            if let Some(p) = s.pending.get_mut(&rc)
                && let Kind::List {
                    cid,
                    path,
                    ours,
                    entries,
                    bytes,
                    ..
                } = &mut p.kind
            {
                if let Some(g) = cmd.groups.first()
                    && g.iter().any(|(k, _)| k == "cid")
                {
                    *ours = field(g, "cid").and_then(|v| v.parse::<u32>().ok()) == Some(*cid)
                        && field(g, "path") == Some(path.as_str());
                }
                if *ours && !p.reply.is_closed() {
                    for g in &cmd.groups {
                        if let Some(e) = entry(g) {
                            *bytes = bytes.saturating_add(e.name.len() + 64);
                            if entries.len() >= MAX_ENTRIES || *bytes > MAX_LIST_BYTES {
                                break;
                            }
                            entries.push(e);
                        }
                    }
                }
            }
            return;
        }
        let rc = if cmd.name == "notifyfilelistfinished" {
            s.list.clone().filter(|rc|s.pending.get(rc).is_some_and(|p|matches!(&p.kind,Kind::List{cid,path,..} if cmd.get("cid").and_then(|v|v.parse::<u32>().ok())==Some(*cid)&&cmd.get("path")==Some(path.as_str()))))
        } else if matches!(
            cmd.name.as_str(),
            "notifystartdownload" | "notifystartupload" | "notifystatusfiletransfer"
        ) {
            let Some(id) = cmd.get("clientftfid").and_then(|v| v.parse::<u16>().ok()) else {
                return;
            };
            let found = s
                .pending
                .iter()
                .find(|(_, p)| matches!(&p.kind,Kind::Start{ftid,..} if ftid.id==id))
                .map(|(r, _)| r.clone());
            // Only the matching-direction, actionable start consumes the tombstone.
            // A status, incomplete start or stray opposite-direction reply cannot
            // authorize deleting another transfer or suppress the legitimate late stop.
            if found.is_none()
                && let Some(cancelled) = s.tombstones.get(&id)
                && cmd.name
                    == if cancelled.upload {
                        "notifystartupload"
                    } else {
                        "notifystartdownload"
                    }
                && let Some(server_id) = cmd.get("serverftfid").and_then(|v| v.parse::<u32>().ok())
            {
                let delete = if cancelled.upload { "1" } else { "0" };
                s.tombstones.remove(&id);
                (self.0.send)(build(
                    "ftstop",
                    &[
                        ("serverftfid", Some(&server_id.to_string())),
                        ("delete", Some(delete)),
                    ],
                ));
            }
            found
        } else if cmd.name == "error" {
            cmd.get("return_code").map(str::to_owned)
        } else {
            None
        };
        let Some(rc) = rc else { return };
        let Some(p) = s.pending.get(&rc) else { return };
        let id = cmd
            .get("id")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(u32::MAX);
        let refusal = || Error::Refused(id, cmd.get("msg").unwrap_or("").into());
        // Only the terminal notification, empty result, or a tagged error finishes the list.
        let terminal = match &p.kind {
            Kind::List { .. } => {
                cmd.name == "notifyfilelistfinished" || cmd.name == "error" && id != 0
            }
            Kind::Ack { .. } => cmd.name == "error",
            Kind::Start { upload, .. } => {
                cmd.name == "notifystatusfiletransfer"
                    || cmd.name
                        == if *upload {
                            "notifystartupload"
                        } else {
                            "notifystartdownload"
                        }
                    || cmd.name == "error" && id != 0
            }
        };
        if !terminal {
            return;
        }
        let p = s.pending.remove(&rc).unwrap();
        let result = match p.kind {
            Kind::List { entries, bytes, .. } => {
                s.list = None;
                if cmd.name == "notifyfilelistfinished" || id == EMPTY {
                    if bytes > MAX_LIST_BYTES || entries.len() >= MAX_ENTRIES {
                        Err(Error::Limit)
                    } else {
                        Ok(Reply::List(entries))
                    }
                } else {
                    Err(refusal())
                }
            }
            Kind::Ack { exists_ok } => {
                if id == 0 || exists_ok && id == FILE_EXISTS {
                    Ok(Reply::Ack)
                } else {
                    Err(refusal())
                }
            }
            Kind::Start { upload, ftid } => {
                if cmd.name == "error" {
                    Err(refusal())
                } else if cmd.name == "notifystatusfiletransfer" {
                    Err(Error::Refused(
                        cmd.get("status")
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(u32::MAX),
                        cmd.get("msg").unwrap_or("").into(),
                    ))
                } else {
                    let port = cmd
                        .get("port")
                        .and_then(|p| p.parse::<u16>().ok())
                        .filter(|p| *p > 0);
                    let key = cmd.get("ftkey").unwrap_or("");
                    let st = Started {
                        _id: ftid,
                        send: self.0.send.clone(),
                        cancel: self.0.cancel.clone(),
                        server_id: cmd.get("serverftfid").and_then(|v| v.parse().ok()),
                        key: zeroize::Zeroizing::new(key.into()),
                        port: port.unwrap_or(0),
                        size: cmd.get("size").and_then(|s| s.parse().ok()),
                        upload,
                        complete: false,
                    };
                    if port.is_none()
                        || key.is_empty()
                        || key.len() > 256
                        || !key.bytes().all(|b| b.is_ascii_graphic())
                        || st.server_id.is_none()
                    {
                        Err(Error::InvalidMetadata)
                    } else {
                        Ok(Reply::Start(st))
                    }
                }
            }
        };
        let _ = p.reply.send(result);
    }
    async fn connect(&self, s: &Started) -> Result<TcpStream> {
        let peer = SocketAddr::new(self.0.peer, s.port); // never trust an IP from a transfer reply
        let mut stream = tokio::select! {biased;_=self.0.cancel.cancelled()=>return Err(Error::Closed),res=tokio::time::timeout(Duration::from_secs(10),TcpStream::connect(peer))=>match res{Ok(Ok(v))=>v,Ok(Err(_))=>return Err(Error::Connect),Err(_)=>return Err(Error::Timeout)}};
        bounded(
            &self.0.cancel,
            self.0.step,
            stream.write_all(s.key.as_bytes()),
        )
        .await?;
        Ok(stream)
    }
    pub async fn download(
        &self,
        cid: u32,
        path: &str,
        cpw: &str,
        max: u64,
        expected: Option<u64>,
    ) -> Result<Download> {
        let slot = self.slot().await?;
        let mut s = self.start(false, cid, path, cpw, 0, false).await?;
        let size = s.size.ok_or(Error::InvalidMetadata)?;
        if expected.is_some_and(|n| n != size) {
            return Err(Error::SizeChanged);
        }
        if size > max {
            return Err(Error::Limit);
        }
        let stream = if size == 0 {
            s.complete = true;
            None
        } else {
            Some(self.connect(&s).await?)
        };
        Ok(Download {
            state: s,
            stream,
            remaining: size,
            step: self.0.step,
            _slot: slot,
        })
    }
    pub async fn upload(
        &self,
        cid: u32,
        path: &str,
        cpw: &str,
        size: u64,
        overwrite: bool,
    ) -> Result<Upload> {
        if size > MAX_FILE {
            return Err(Error::Limit);
        }
        let slot = self.slot().await?;
        let s = self.start(true, cid, path, cpw, size, overwrite).await?;
        if s.size.is_some_and(|n| n != size) {
            return Err(Error::SizeChanged);
        }
        let stream = self.connect(&s).await?;
        Ok(Upload {
            state: s,
            stream,
            remaining: size,
            step: self.0.step,
            _slot: slot,
        })
    }
}
fn field<'a>(g: &'a [(String, String)], key: &str) -> Option<&'a str> {
    g.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}
fn entry(g: &[(String, String)]) -> Option<Entry> {
    let name = field(g, "name")?.to_owned();
    if name.is_empty() || name.len() > 1024 {
        return None;
    }
    let time = field(g, "datetime")
        .and_then(|s| s.parse::<i64>().ok())
        .map_or(0, |t| {
            if t > 100_000_000_000 {
                t
            } else {
                t.saturating_mul(1000)
            }
        });
    Some(Entry {
        name,
        folder: field(g, "type") == Some("0"),
        size: field(g, "size").and_then(|s| s.parse().ok()),
        time,
    })
}
async fn bounded<T>(
    cancel: &CancellationToken,
    step: Duration,
    f: impl Future<Output = std::io::Result<T>>,
) -> Result<T> {
    tokio::select! {biased;_=cancel.cancelled()=>Err(Error::Closed),r=tokio::time::timeout(step,f)=>match r{Ok(Ok(v))=>Ok(v),Ok(Err(_))=>Err(Error::Io),Err(_)=>Err(Error::Timeout)}}
}
impl Download {
    pub fn remaining(&self) -> u64 {
        self.remaining
    }
    pub async fn read(&mut self) -> Result<Option<Bytes>> {
        if self.state.cancel.is_cancelled() {
            return Err(Error::Closed);
        }
        if self.remaining == 0 {
            return Ok(None);
        }
        let mut buf = vec![0; self.remaining.min(65536) as usize];
        let n = bounded(
            &self.state.cancel,
            self.step,
            self.stream.as_mut().ok_or(Error::Io)?.read(&mut buf),
        )
        .await?;
        if n == 0 {
            return Err(Error::EarlyEof);
        }
        buf.truncate(n);
        self.remaining -= n as u64;
        if self.remaining == 0 {
            self.state.complete = true;
            self.stream.take();
        }
        Ok(Some(Bytes::from(buf)))
    }
    /// Caller must enforce the small-file/media limit before reading.
    pub async fn collect(mut self, max: u64) -> Result<Bytes> {
        if self.remaining > max {
            return Err(Error::Limit);
        }
        let mut out = Vec::with_capacity(self.remaining.min(65536) as usize);
        while let Some(b) = self.read().await? {
            out.extend_from_slice(&b);
        }
        Ok(Bytes::from(out))
    }
}
impl Upload {
    pub fn remaining(&self) -> u64 {
        self.remaining
    }
    pub async fn write(&mut self, b: &[u8]) -> Result<()> {
        if b.len() as u64 > self.remaining {
            return Err(Error::SizeChanged);
        }
        bounded(&self.state.cancel, self.step, self.stream.write_all(b)).await?;
        self.remaining -= b.len() as u64;
        Ok(())
    }
    pub async fn finish(mut self) -> Result<()> {
        if self.remaining != 0 {
            return Err(Error::EarlyEof);
        }
        bounded(&self.state.cancel, self.step, self.stream.shutdown()).await?;
        // The server closes the data connection after consuming the upload; one overall deadline.
        let mut buf = [0u8; 1024];
        bounded(&self.state.cancel, self.step, async {
            loop {
                if self.stream.read(&mut buf).await? == 0 {
                    return Ok(());
                }
            }
        })
        .await?;
        self.state.complete = true;
        Ok(())
    }
}
