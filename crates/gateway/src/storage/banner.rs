//! Kotlin HXB1 cache, shared LRU memory and atomic disk writes; file transfer comes in stage eight.
use bytes::Bytes;
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs::{self, File, FileTimes},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};
const MAX_IMAGE: usize = 16 * 1024 * 1024;
const MAX_DISK: u64 = 256 * 1024 * 1024;
const MAX_MEMORY: usize = 64 * 1024 * 1024;
pub fn key(gfx: &str) -> String {
    format!("{:x}", Sha256::digest(gfx.as_bytes()))[..32].to_owned()
}
/// Legacy URL-only keys remain readable by their existing HTTP links. Never consult
/// them for a live TS session: two servers can have exactly the same TS-local image URL.
pub fn scoped_key(server: &str, gfx: &str) -> String {
    key(&format!("ts-server-banner\0{server}\0{gfx}"))
}
pub fn valid_key(k: &str) -> bool {
    k.len() == 32
        && k.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub fn valid_type(t: &str) -> bool {
    t.strip_prefix("image/").is_some_and(|s| {
        (1..=64).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".+-".contains(&b))
    })
}
pub fn cache_dir(explicit: Option<&str>, history: Option<&str>) -> PathBuf {
    if let Some(s) = explicit
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('\0'))
    {
        return PathBuf::from(s);
    }
    Path::new(
        history
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.contains('\0'))
            .unwrap_or("chat-history"),
    )
    .with_file_name("banner-cache")
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub bytes: Bytes,
    pub mime: String,
}
pub struct BannerCache {
    dir: Option<PathBuf>,
    memory: VecDeque<(String, Entry)>,
    bytes: usize,
}
impl BannerCache {
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self {
            dir,
            memory: VecDeque::new(),
            bytes: 0,
        }
    }
    pub fn memory_len(&self) -> usize {
        self.memory.len()
    }
    fn remember(&mut self, k: &str, e: Entry) {
        if let Some(i) = self.memory.iter().position(|(s, _)| s == k) {
            self.bytes -= self.memory.remove(i).unwrap().1.bytes.len();
        }
        self.bytes += e.bytes.len();
        self.memory.push_back((k.into(), e));
        while self.memory.len() > 32 || self.bytes > MAX_MEMORY {
            self.bytes -= self.memory.pop_front().unwrap().1.bytes.len();
        }
    }
    pub fn read(&mut self, k: &str) -> Option<Entry> {
        if !valid_key(k) {
            return None;
        }
        if let Some(i) = self.memory.iter().position(|(s, _)| s == k) {
            let pair = self.memory.remove(i).unwrap();
            let e = pair.1.clone();
            self.memory.push_back(pair);
            return Some(e);
        }
        let dir = self.dir.as_ref()?;
        let e = read_disk(dir, k)?;
        self.remember(k, e.clone());
        Some(e)
    }
    pub fn write(&mut self, k: &str, e: Entry) {
        if !valid_key(k) || !valid_type(&e.mime) || e.bytes.is_empty() || e.bytes.len() > MAX_IMAGE
        {
            return;
        }
        self.remember(k, e.clone());
        if let Some(dir) = &self.dir {
            if let Err(err) = write_disk(dir, k, &e) {
                tracing::warn!(kind=?err.kind(),"banner cache write failed");
            } else {
                evict(dir, 64, MAX_DISK);
            }
        }
    }
}
pub fn read_disk(dir: &Path, k: &str) -> Option<Entry> {
    if !valid_key(k) {
        return None;
    }
    let path = dir.join(format!("{k}.banner"));
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > (MAX_IMAGE + 128) as u64 {
        return None;
    }
    let f = File::open(&path).ok()?;
    let mut raw = Vec::new();
    f.take((MAX_IMAGE + 129) as u64)
        .read_to_end(&mut raw)
        .ok()?;
    let entry = parse(&raw);
    if entry.is_some() {
        if let Ok(f) = fs::OpenOptions::new().write(true).open(&path) {
            let _ = f.set_times(FileTimes::new().set_modified(SystemTime::now()));
        }
    } else {
        let _ = fs::remove_file(&path);
    }
    entry
}
fn parse(raw: &[u8]) -> Option<Entry> {
    let raw = raw.strip_prefix(b"HXB1\n")?;
    let n = raw.iter().take(128).position(|b| *b == b'\n')?;
    let mime = std::str::from_utf8(&raw[..n]).ok()?;
    let bytes = &raw[n + 1..];
    if !valid_type(mime) || bytes.is_empty() || bytes.len() > MAX_IMAGE {
        return None;
    }
    Some(Entry {
        bytes: Bytes::copy_from_slice(bytes),
        mime: mime.into(),
    })
}
fn write_disk(dir: &Path, k: &str, e: &Entry) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    write!(tmp, "HXB1\n{}\n", e.mime)?;
    tmp.write_all(&e.bytes)?;
    tmp.as_file().sync_all()?;
    let path = dir.join(format!("{k}.banner"));
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}
pub fn evict(dir: &Path, max_entries: usize, max_bytes: u64) {
    let Ok(files) = fs::read_dir(dir) else { return };
    let mut items = Vec::new();
    let mut total = 0;
    for f in files.flatten() {
        let path = f.path();
        if !path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|s| s.strip_suffix(".banner"))
            .is_some_and(valid_key)
        {
            continue;
        }
        let Ok(m) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !m.is_file() || m.file_type().is_symlink() {
            continue;
        }
        total += m.len();
        items.push((
            m.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            path,
            m.len(),
        ));
    }
    items.sort_by_key(|(modified, _, _)| *modified);
    let mut count = items.len();
    for (_, path, len) in items {
        if count <= max_entries && total <= max_bytes {
            break;
        }
        if fs::remove_file(path).is_ok() {
            count -= 1;
            total -= len;
        }
    }
}
pub fn etag(bytes: &[u8]) -> String {
    let h = bytes.iter().fold(1i32, |h, b| {
        h.wrapping_mul(31).wrapping_add(*b as i8 as i32)
    });
    format!("\"{:x}\"", h as u32)
}
