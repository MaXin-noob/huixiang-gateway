use super::codec::Command;
use crate::error::{ProtocolError as E, Result};
use std::collections::VecDeque;

const MAX_QUEUED: usize = 256;
const MAX_SENT: usize = 200;
const MAX_BUFFERED_BYTES: usize = 4 * 1024 * 1024;
pub struct Packet {
    pub bytes: Vec<u8>,
    flood_retries: u8,
}
impl std::fmt::Debug for Packet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PacedCommand(redacted)")
    }
}
pub struct CommandPacer {
    queue: VecDeque<Packet>,
    sent: VecDeque<(Vec<u8>, Packet)>,
    next: u64,
    credit: f64,
    refilled: Option<u64>,
    paused_until: u64,
}
impl Default for CommandPacer {
    fn default() -> Self {
        Self {
            queue: VecDeque::new(),
            sent: VecDeque::new(),
            next: 0,
            credit: 10.0,
            refilled: None,
            paused_until: 0,
        }
    }
}
impl CommandPacer {
    pub fn add(&mut self, cmd: &[u8]) -> Result<()> {
        if self.queue.len() >= MAX_QUEUED || cmd.len() > 1024 * 1024 {
            return Err(E::Capacity);
        }
        let mut bytes = cmd.to_vec();
        if return_code(&bytes).is_none() {
            let suffix = format!(" return_code=pq-{}", self.next);
            self.next = self.next.checked_add(1).ok_or(E::Capacity)?;
            bytes.extend_from_slice(suffix.as_bytes());
        }
        let buffered = self.queue.iter().map(|p| p.bytes.len()).sum::<usize>()
            + self.sent.iter().map(|(_, p)| p.bytes.len()).sum::<usize>();
        if bytes.len() > 1024 * 1024 || buffered + bytes.len() > MAX_BUFFERED_BYTES {
            return Err(E::Capacity);
        }
        self.queue.push_back(Packet {
            bytes,
            flood_retries: 0,
        });
        Ok(())
    }
    fn refill(&mut self, now: u64) {
        if let Some(prev) = self.refilled {
            self.credit = (self.credit + now.saturating_sub(prev) as f64 * 4.0 / 1000.0).min(10.0);
        }
        self.refilled = Some(now);
    }
    pub fn take(&mut self, now: u64) -> Vec<Vec<u8>> {
        self.refill(now);
        if now < self.paused_until {
            return vec![];
        }
        let mut out = vec![];
        while self.credit >= 1.0 {
            let Some(packet) = self.queue.pop_front() else {
                break;
            };
            self.credit -= 1.0;
            out.push(packet.bytes.clone());
            if let Some(code) = return_code(&packet.bytes).map(|v| v.to_vec()) {
                if let Some(i) = self.sent.iter().position(|(k, _)| k == &code) {
                    self.sent.remove(i);
                }
                self.sent.push_back((code, packet));
                if self.sent.len() > MAX_SENT {
                    self.sent.pop_front();
                }
            }
        }
        out
    }
    pub fn wait_ms(&mut self, now: u64) -> Option<u64> {
        if self.queue.is_empty() {
            return None;
        }
        self.refill(now);
        Some(
            (((1.0 - self.credit).max(0.0) * 250.0).ceil() as u64)
                .max(self.paused_until.saturating_sub(now))
                .max(1),
        )
    }
    /// Only explicit flood refusals (524), never timeout retries. Cap repeated flood refuses.
    pub fn on_error(&mut self, cmd: &Command, now: u64) -> bool {
        let Some(code) = cmd.get("return_code") else {
            return false;
        };
        let Some(i) = self.sent.iter().position(|(k, _)| k == code.as_bytes()) else {
            return false;
        };
        let Some((_, mut original)) = self.sent.remove(i) else {
            return false;
        };
        if cmd.get("id") != Some("524")
            || original.flood_retries >= 3
            || self.queue.len() >= MAX_QUEUED
        {
            return false;
        }
        original.flood_retries += 1;
        self.paused_until = now
            .saturating_add(wait_asked(cmd.get("extra_msg").unwrap_or("")).min(30_000))
            .saturating_add(300);
        self.queue.push_front(original);
        true
    }
    pub fn clear(&mut self) {
        self.queue.clear();
        self.sent.clear();
    }
}
pub fn return_code(cmd: &[u8]) -> Option<&[u8]> {
    cmd.split(|b| *b == b' ')
        .filter_map(|t| t.strip_prefix(b"return_code="))
        .find(|v| !v.is_empty())
}
pub fn wait_asked(message: &str) -> u64 {
    // Same priority as Kotlin: a milliseconds expression wins over seconds.
    for (suffix, mul) in [("ms", 1u64), ("s", 1000)] {
        let bytes = message.as_bytes();
        let mut pos = 0;
        while pos < bytes.len() {
            if !bytes[pos].is_ascii_digit() {
                pos += 1;
                continue;
            }
            let start = pos;
            while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                pos += 1;
            }
            let end = pos;
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if message.get(pos..).is_some_and(|s| s.starts_with(suffix))
                && let Ok(n) = message[start..end].parse::<u64>()
            {
                return n.saturating_mul(mul);
            }
        }
    }
    5000
}
