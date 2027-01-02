//! Kotlin-compatible JSONL channel history; private messages never enter this storage.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
pub const DAYS: i64 = 90 * 86_400_000;
pub const LINES: usize = 300;
const CHANNELS: usize = 100;
const MAX_ROW: usize = 512 * 1024;
const MAX_MEMORY: usize = 64 * 1024 * 1024;
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(i64::MAX)
}
pub fn server_key(host: &str, port: u16) -> String {
    let host = host
        .trim_end_matches('.')
        .trim_matches(['[', ']'])
        .to_lowercase();
    if port == 9987 {
        host
    } else if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}
pub fn filename(server: &str) -> String {
    format!(
        "{}.jsonl",
        &format!("{:x}", Sha256::digest(server.as_bytes()))[..24]
    )
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Line {
    pub time: i64,
    #[serde(default)]
    pub from: u32,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub uid: String,
    pub text: String,
}
impl Line {
    fn size(&self) -> usize {
        self.name.len() + self.uid.len() + self.text.len() + 128
    }
}
#[derive(Deserialize, Serialize)]
struct Row {
    server: String,
    cid: u32,
    #[serde(flatten)]
    line: Line,
}
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Page {
    pub lines: Vec<Line>,
    pub more: bool,
}
pub struct History {
    dir: Option<PathBuf>,
    conversations: BTreeMap<String, BTreeMap<u32, VecDeque<Line>>>,
    bytes: usize,
}
impl History {
    pub fn open(dir: Option<PathBuf>) -> Self {
        let mut h = Self {
            dir,
            conversations: Default::default(),
            bytes: 0,
        };
        if let Some(dir) = h.dir.clone()
            && let Ok(files) = fs::read_dir(dir)
        {
            for f in files.flatten() {
                let path = f.path();
                if path.extension().and_then(|s| s.to_str()) != Some("jsonl")
                    || !f.file_type().is_ok_and(|t| t.is_file())
                {
                    continue;
                }
                let Ok(file) = File::open(&path) else {
                    continue;
                };
                let mut reader = BufReader::new(file);
                loop {
                    let mut raw = Vec::new();
                    let Ok(n) = reader
                        .by_ref()
                        .take(MAX_ROW as u64 + 1)
                        .read_until(b'\n', &mut raw)
                    else {
                        break;
                    };
                    if n == 0 {
                        break;
                    }
                    if raw.len() > MAX_ROW {
                        if raw.last() != Some(&b'\n') {
                            let _ = reader.skip_until(b'\n');
                        }
                        continue;
                    }
                    if let Ok(row) = serde_json::from_slice::<Row>(&raw)
                        && path.file_name().and_then(|x| x.to_str())
                            == Some(filename(&row.server).as_str())
                    {
                        h.insert(&row.server, row.cid, row.line, now_ms());
                    }
                }
            }
        }
        h
    }
    fn insert(&mut self, server: &str, cid: u32, line: Line, now: i64) -> bool {
        if server.is_empty()
            || server.len() > 512
            || cid == 0
            || line.text.is_empty()
            || line.time < now.saturating_sub(DAYS)
            || line.size() > MAX_ROW
        {
            return false;
        }
        let size = line.size();
        let channels = self.conversations.entry(server.into()).or_default();
        let q = channels.entry(cid).or_default();
        let idx = q.partition_point(|x| x.time <= line.time);
        q.insert(idx, line);
        self.bytes += size;
        while q.front().is_some_and(|x| x.time < now.saturating_sub(DAYS)) || q.len() > LINES {
            self.bytes -= q.pop_front().unwrap().size();
        }
        while channels.len() > CHANNELS {
            let victim = channels
                .iter()
                .filter(|(id, _)| **id != cid)
                .min_by_key(|(_, q)| q.back().map(|x| x.time))
                .map(|(id, _)| *id)
                .unwrap();
            self.bytes -= channels
                .remove(&victim)
                .unwrap()
                .iter()
                .map(Line::size)
                .sum::<usize>();
        }
        while self.bytes > MAX_MEMORY {
            let victim = self
                .conversations
                .iter()
                .flat_map(|(s, channels)| {
                    channels
                        .iter()
                        .map(move |(id, q)| (s.clone(), *id, q.back().map(|x| x.time)))
                })
                .min_by_key(|(_, _, t)| *t);
            let Some((s, id, _)) = victim else { break };
            let channels = self.conversations.get_mut(&s).unwrap();
            self.bytes -= channels
                .remove(&id)
                .unwrap()
                .iter()
                .map(Line::size)
                .sum::<usize>();
            if channels.is_empty() {
                self.conversations.remove(&s);
            }
        }
        true
    }
    pub fn append(&mut self, server: &str, cid: u32, line: Line) {
        if !self.insert(server, cid, line.clone(), now_ms()) {
            return;
        }
        if let Some(dir) = &self.dir
            && let Err(e) = Self::write(dir, server, cid, line)
        {
            tracing::warn!(kind=?e.kind(),"chat history write failed");
        }
    }
    fn write(dir: &Path, server: &str, cid: u32, line: Line) -> std::io::Result<()> {
        fs::create_dir_all(dir)?;
        let path = dir.join(filename(server));
        if fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file() || m.file_type().is_symlink()) {
            return Err(std::io::Error::other("not regular history file"));
        }
        let mut bytes = serde_json::to_vec(&Row {
            server: server.into(),
            cid,
            line,
        })
        .map_err(std::io::Error::other)?;
        if bytes.len() > MAX_ROW {
            return Err(std::io::Error::other("history row too long"));
        }
        bytes.push(b'\n');
        let mut f = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(path)?;
        if f.metadata()?.len() > 0 {
            f.seek(SeekFrom::End(-1))?;
            let mut last = [0u8; 1];
            f.read_exact(&mut last)?;
            if last[0] != b'\n' {
                f.write_all(b"\n")?;
            }
        }
        f.write_all(&bytes)
    }
    pub fn page(&mut self, server: &str, cid: u32, before: i64, limit: i64) -> Page {
        let Some(q) = self
            .conversations
            .get_mut(server)
            .and_then(|c| c.get_mut(&cid))
        else {
            return Page {
                lines: vec![],
                more: false,
            };
        };
        let now = now_ms();
        while q.front().is_some_and(|x| x.time < now.saturating_sub(DAYS)) {
            self.bytes -= q.pop_front().unwrap().size();
        }
        let end = if before > 0 {
            q.partition_point(|x| x.time < before)
        } else {
            q.len()
        };
        let start = end.saturating_sub(limit.clamp(1, LINES as i64) as usize);
        // Bound the serialized page even for adversarial unusually large text.
        let mut out = Vec::new();
        let mut bytes = 0usize;
        for line in q.iter().skip(start).take(end - start).rev() {
            bytes += line.size();
            if bytes > 1024 * 1024 && !out.is_empty() {
                break;
            }
            out.push(line.clone());
        }
        out.reverse();
        Page {
            more: end > out.len(),
            lines: out,
        }
    }
    pub fn clear(&mut self, server: &str) -> std::io::Result<()> {
        if let Some(dir) = &self.dir {
            match fs::remove_file(dir.join(filename(server))) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        if let Some(c) = self.conversations.remove(server) {
            self.bytes -= c.values().flatten().map(Line::size).sum::<usize>();
        }
        Ok(())
    }
}
