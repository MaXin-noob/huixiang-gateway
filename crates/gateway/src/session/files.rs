//! Generation-scoped file access snapshots and background media reads.
use super::{Session, chat::StorageReply};
use crate::{http::server_settings as settings, security::validation, storage::banner};
use bytes::Bytes;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::task::TaskTracker;
use tsproto::{
    file_transfer::{Entry, Error, FileTransfer},
    model::text,
};
use zeroize::Zeroizing;
#[derive(Clone)]
pub struct FileAccess {
    server_key: Arc<str>,
    pub transfer: FileTransfer,
    view: Arc<Mutex<View>>,
    pub tasks: TaskTracker,
    requests: Arc<Semaphore>,
    pub mutations: Arc<tokio::sync::Mutex<()>>,
    pub banner_edit: Arc<tokio::sync::Mutex<()>>,
    media: Arc<Mutex<Media>>,
}
#[derive(Default)]
struct View {
    passwords: HashMap<u32, Zeroizing<String>>,
    avatars: HashMap<u32, Avatar>,
    banner: String,
    override_url: Option<(String, String)>,
}
#[derive(Clone)]
pub struct Avatar {
    pub uid: String,
    pub name: String,
    pub flag: String,
}
#[derive(Default)]
struct Media {
    entries: VecDeque<(String, banner::Entry)>,
    bytes: usize,
}
impl FileAccess {
    pub fn new(transfer: FileTransfer, server_key: &str) -> Self {
        Self {
            server_key: server_key.into(),
            transfer,
            view: Default::default(),
            tasks: TaskTracker::new(),
            requests: Arc::new(Semaphore::new(16)),
            mutations: Default::default(),
            banner_edit: Default::default(),
            media: Default::default(),
        }
    }
    pub async fn close(&self) {
        self.transfer.close();
        self.requests.close();
        self.tasks.close();
        self.tasks.wait().await;
        // A cancelled HTTP request may still own an old FileAccess clone. Erase cached
        // credentials even for those handles, rather than waiting for their last drop.
        self.view
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .passwords
            .clear();
    }
    pub fn permit(&self) -> Result<OwnedSemaphorePermit, Error> {
        if self.transfer.token().is_cancelled() {
            Err(Error::Closed)
        } else {
            self.requests
                .clone()
                .try_acquire_owned()
                .map_err(|_| Error::Busy)
        }
    }
    pub fn password(&self, cid: u32) -> Zeroizing<String> {
        self.view
            .lock()
            .unwrap()
            .passwords
            .get(&cid)
            .cloned()
            .unwrap_or_default()
    }
    pub fn remember_password(&self, cid: u32, hash: String) {
        let mut v = self.view.lock().unwrap();
        if v.passwords.len() < 1024 || v.passwords.contains_key(&cid) {
            v.passwords.insert(cid, Zeroizing::new(hash));
        }
    }
    pub fn avatar(&self, id: u32) -> Option<Avatar> {
        self.view.lock().unwrap().avatars.get(&id).cloned()
    }
    pub fn banner_key(&self, gfx: &str) -> String {
        banner::scoped_key(&self.server_key, gfx)
    }
    pub fn banner(&self) -> String {
        self.view.lock().unwrap().banner.clone()
    }
    pub fn commit_banner(&self, old: String, new: String) {
        self.view.lock().unwrap().override_url = Some((old, new));
    }
    pub fn cached_media(&self, k: &str) -> Option<banner::Entry> {
        let mut m = self.media.lock().unwrap();
        let i = m.entries.iter().position(|(key, _)| key == k)?;
        let p = m.entries.remove(i).unwrap();
        let e = p.1.clone();
        m.entries.push_back(p);
        Some(e)
    }
    pub fn remember_media(&self, k: String, e: banner::Entry) {
        let mut m = self.media.lock().unwrap();
        if let Some(i) = m.entries.iter().position(|(s, _)| s == &k) {
            m.bytes -= m.entries.remove(i).unwrap().1.bytes.len();
        }
        m.bytes += e.bytes.len();
        m.entries.push_back((k, e));
        while m.entries.len() > 64 || m.bytes > 32 * 1024 * 1024 {
            m.bytes -= m.entries.pop_front().unwrap().1.bytes.len();
        }
    }
}
pub fn message(cid: u32, path: &str, entries: Vec<Entry>, error: Option<String>) -> Value {
    json!({"t":"files","cid":cid,"path":path,"error":error,"entries":entries.into_iter().map(|e|json!({"name":e.name,"folder":e.folder,"size":e.size.unwrap_or(0),"time":e.time})).collect::<Vec<_>>()})
}
pub fn picture_path(gfx: &str) -> Option<(u32, String)> {
    let (scheme, rest) = gfx.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("ts3image") {
        return None;
    }
    let (n, q) = rest.split_once('?')?;
    let decode = |s: &str| {
        percent_encoding::percent_decode_str(&s.replace('+', " "))
            .decode_utf8()
            .ok()
            .map(|s| s.into_owned())
    };
    let name = decode(n.trim())?;
    if name.is_empty()
        || name.encode_utf16().count() > 150
        || name.contains(['/', '\\'])
        || matches!(name.as_str(), "." | "..")
        || name.chars().any(char::is_control)
    {
        return None;
    }
    let mut cid = None;
    let mut folder = "/".to_owned();
    for p in q.split('&') {
        if let Some((k, v)) = p.split_once('=') {
            match k {
                "channel" => cid = decode(v)?.parse::<u32>().ok(),
                "path" => folder = decode(v)?,
                _ => {}
            }
        }
    }
    let cid = cid.filter(|c| *c > 0)?;
    if folder.is_empty() {
        folder = "/".into();
    }
    if !folder.starts_with('/')
        || folder.encode_utf16().count() > 200
        || folder.contains('\\')
        || folder.split('/').any(|s| matches!(s, "." | ".."))
        || folder.chars().any(char::is_control)
    {
        return None;
    }
    Some((cid, format!("{}/{}", folder.trim_end_matches('/'), name)))
}
pub fn media_type(bytes: &[u8], svg: bool) -> Option<&'static str> {
    settings::banner_image_type(bytes).or_else(|| {
        if !svg {
            return None;
        }
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
        let lower = head
            .trim_start_matches('\u{feff}')
            .trim_start()
            .to_ascii_lowercase();
        ((lower.starts_with("<?xml")
            || lower.starts_with("<svg")
            || lower.starts_with("<!--")
            || lower.starts_with("<!doctype svg"))
            && (lower.contains("<svg ")
                || lower.contains("<svg>")
                || lower.contains("<svg\n")
                || lower.contains("<svg\t")))
        .then_some("image/svg+xml")
    })
}
impl Session {
    pub(super) fn update_file_view(&mut self) {
        let Some(f) = &self.files else {
            return;
        };
        let mut view = f.view.lock().unwrap();
        let own = self.model.own_channel();
        if own > 0
            && let Some(hash) = self.pending_file_password.take()
        {
            view.passwords.entry(own).or_insert(hash);
        }
        view.avatars = self
            .model
            .clients
            .iter()
            .filter_map(|(&id, c)| {
                let flag = text(&c.fields, "client_flag_avatar");
                if flag.is_empty() {
                    None
                } else {
                    Some((
                        id,
                        Avatar {
                            uid: text(&c.fields, "client_unique_identifier").into(),
                            name: text(&c.fields, "client_base64HashClientUID").into(),
                            flag: flag.into(),
                        },
                    ))
                }
            })
            .collect();
        view.banner = text(&self.model.server, "virtualserver_hostbanner_gfx_url")
            .trim()
            .into();
    }
    pub(super) fn file_list(&self, v: &Value) {
        if v["act"] != "list" {
            return;
        }
        let Some(cid) = v["cid"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
        else {
            return;
        };
        let Some(path) = validation::file_path(v["path"].as_str()) else {
            return;
        };
        let Some(f) = &self.files else {
            self.emit(message(cid, &path, vec![], Some("还没连上服务器".into())));
            return;
        };
        if self.phase != "connected" {
            self.emit(message(cid, &path, vec![], Some("还没连上服务器".into())));
            return;
        }
        let Ok(permit) = f.permit() else {
            self.emit(message(cid, &path, vec![], Some(Error::Busy.message())));
            return;
        };
        let f = f.clone();
        let tracker = f.tasks.clone();
        let lease = self.handle.lease();
        let tx = self.storage_tx.clone();
        tracker.spawn(async move {
            let _permit = permit;
            let password = f.password(cid);
            let res = f.transfer.list(cid, &path, &password).await;
            let v = match res {
                Ok(e) => message(cid, &path, e, None),
                Err(e) => message(cid, &path, vec![], Some(e.message())),
            };
            StorageReply::Files(lease, v)
                .deliver(&tx, &f.transfer.token())
                .await;
        });
    }
    pub(super) fn apply_banner_edit(&mut self) {
        let Some(f) = &self.files else {
            return;
        };
        let edit = f.view.lock().unwrap().override_url.take();
        if let Some((old, new)) = edit {
            let current = text(&self.model.server, "virtualserver_hostbanner_gfx_url").trim();
            if current == old || current == new {
                self.model
                    .server
                    .insert("virtualserver_hostbanner_gfx_url".into(), new);
                self.dirty = true;
                self.update_file_view();
                self.refresh_banner();
            }
        }
    }
    pub(super) fn refresh_banner(&mut self) {
        let gfx = text(&self.model.server, "virtualserver_hostbanner_gfx_url")
            .trim()
            .to_owned();
        let pic = picture_path(&gfx);
        let key = pic
            .as_ref()
            .and(self.files.as_ref())
            .map(|f| f.banner_key(&gfx));
        if key == self.banner_key {
            return;
        }
        if let Some(old) = self.banner_cancel.take() {
            old.cancel();
        }
        self.banner_url = None;
        self.banner_revision = self.banner_revision.wrapping_add(1);
        let revision = self.banner_revision;
        self.banner_key = key.clone();
        let Some(key) = key else {
            return;
        };
        let Some((cid, path)) = pic else {
            return;
        };
        let Some(f) = &self.files else {
            self.banner_key = None;
            return;
        };
        let Ok(permit) = f.permit() else {
            self.banner_key = None;
            return;
        };
        let f = f.clone();
        let tracker = f.tasks.clone();
        let token = f.transfer.token().child_token();
        self.banner_cancel = Some(token.clone());
        let cache = self.banner_cache.clone();
        let lease = self.handle.lease();
        let tx = self.storage_tx.clone();
        tracker.spawn(async move {
            let _permit = permit;
            let work = async {
                let k = key.clone();
                if let Ok(Some(e)) = cache.call(move |c| c.read(&k)).await {
                    return Some(e);
                }
                let password = f.password(cid);
                let data = f
                    .transfer
                    .download(cid, &path, &password, 16 * 1024 * 1024, None)
                    .await
                    .ok()?
                    .collect(16 * 1024 * 1024)
                    .await
                    .ok()?;
                let mime = media_type(&data, true)?;
                let e = banner::Entry {
                    bytes: data,
                    mime: mime.into(),
                };
                if f.banner() != gfx {
                    return None;
                }
                let k = key.clone();
                let entry = e.clone();
                let valid = token.clone();
                let _ = cache
                    .call(move |c| {
                        if !valid.is_cancelled() {
                            c.write(&k, entry);
                        }
                    })
                    .await;
                Some(e)
            };
            let result = tokio::select! {biased;_=token.cancelled()=>return,v=work=>v};
            let url = result.map(|e| {
                format!(
                    "/server-banner/{key}?v={}",
                    banner::etag(&e.bytes).trim_matches('"')
                )
            });
            StorageReply::Banner(lease, revision, key, url)
                .deliver(&tx, &token)
                .await;
        });
    }
}
pub async fn upload_bytes(
    f: &FileAccess,
    cid: u32,
    path: &str,
    bytes: Bytes,
    overwrite: bool,
) -> Result<(), Error> {
    let password = f.password(cid);
    let mut up = f
        .transfer
        .upload(cid, path, &password, bytes.len() as u64, overwrite)
        .await?;
    for chunk in bytes.chunks(65536) {
        up.write(chunk).await?;
    }
    up.finish().await
}
