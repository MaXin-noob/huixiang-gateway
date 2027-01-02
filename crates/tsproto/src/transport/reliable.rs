use super::packet::{MAX_RECEIVED, PacketType};
use crate::error::{ProtocolError as E, Result};
use std::{
    collections::{BTreeMap, HashMap},
    time::{Duration, Instant},
};

pub const RECEIVE_WINDOW: u64 = 1024;
pub const RESEND_AFTER: Duration = Duration::from_secs(1);
pub const GIVE_UP: Duration = Duration::from_secs(30);

pub struct Part {
    pub data: Vec<u8>,
    pub flags: u8,
}
#[derive(Default)]
pub struct ReceiveWindow {
    next: Option<u64>,
    early: BTreeMap<u64, Part>,
}
impl ReceiveWindow {
    pub fn push(&mut self, seq: u64, part: Part) -> Result<Vec<Part>> {
        if part.data.len() > MAX_RECEIVED {
            return Err(E::InvalidLength);
        }
        let next = *self.next.get_or_insert(seq);
        if seq < next || seq.saturating_sub(next) >= RECEIVE_WINDOW {
            return Ok(vec![]);
        }
        self.early.entry(seq).or_insert(part);
        let mut ready = vec![];
        let mut next = next;
        while let Some(part) = self.early.remove(&next) {
            ready.push(part);
            next = next.checked_add(1).ok_or(E::Capacity)?;
        }
        self.next = Some(next);
        Ok(ready)
    }
    pub fn waiting(&self) -> usize {
        self.early.len()
    }
    pub fn clear(&mut self) {
        self.next = None;
        self.early.clear();
    }
}
struct Pending {
    raw: Vec<u8>,
    first: Instant,
    last: Instant,
}
#[derive(Default)]
pub struct ReliableSend {
    pending: HashMap<(u8, u16), Pending>,
}
impl ReliableSend {
    pub fn track(&mut self, kind: PacketType, id: u16, raw: Vec<u8>, now: Instant) -> Result<()> {
        if !kind.reliable() {
            return Err(E::InvalidPacket);
        }
        if raw.len() > super::packet::MAX_PACKET {
            return Err(E::InvalidLength);
        }
        let k = (kind as u8, id);
        if self.pending.len() >= 1024 || self.pending.contains_key(&k) {
            return Err(E::Capacity);
        }
        self.pending.insert(
            k,
            Pending {
                raw,
                first: now,
                last: now,
            },
        );
        Ok(())
    }
    pub fn ack(&mut self, acked_kind: PacketType, id: u16) -> bool {
        self.pending.remove(&(acked_kind as u8, id)).is_some()
    }
    pub fn due(&mut self, now: Instant) -> Result<Vec<Vec<u8>>> {
        if self
            .pending
            .values()
            .any(|p| now.saturating_duration_since(p.first) >= GIVE_UP)
        {
            return Err(E::Timeout);
        }
        let mut ready = vec![];
        for p in self.pending.values_mut() {
            if now.saturating_duration_since(p.last) >= RESEND_AFTER {
                p.last = now;
                ready.push(p.raw.clone());
            }
        }
        Ok(ready)
    }
    pub fn pending(&self) -> usize {
        self.pending.len()
    }
    pub fn clear(&mut self) {
        self.pending.clear();
    }
}

// Authenticated non-command packet replay filter (ACK/voice/ping) for the session actor.
#[derive(Default)]
pub struct ReplayWindow {
    highest: Option<u64>,
    seen: std::collections::BTreeSet<u64>,
}
impl ReplayWindow {
    // PING/PONG use a connection signature, not a generation-dependent cipher.
    pub fn accept_wrapping(&mut self, id: u16) -> bool {
        let Some(high) = self.highest else {
            return self.accept(u64::from(id));
        };
        let low = high as u16;
        let generation = high >> 16;
        let generation = if low > id && low - id > 32768 {
            generation + 1
        } else if id > low && id - low > 32768 {
            let Some(g) = generation.checked_sub(1) else {
                return false;
            };
            g
        } else {
            generation
        };
        self.accept((generation << 16) | u64::from(id))
    }
    pub fn accept(&mut self, seq: u64) -> bool {
        if let Some(highest) = self.highest
            && highest.saturating_sub(seq) >= RECEIVE_WINDOW
        {
            return false;
        }
        let highest = self.highest.map_or(seq, |prev| prev.max(seq));
        self.highest = Some(highest);
        let oldest = highest.saturating_sub(RECEIVE_WINDOW - 1);
        while self.seen.first().is_some_and(|n| *n < oldest) {
            self.seen.pop_first();
        }
        self.seen.insert(seq)
    }
    pub fn clear(&mut self) {
        self.highest = None;
        self.seen.clear();
    }
}

#[cfg(test)]
mod rollover_tests {
    use super::*;
    #[test]
    fn unencrypted_heartbeat_wraps_without_accepting_replays() {
        let mut w = ReplayWindow::default();
        for id in [65533, 65534, 65535, 0, 1] {
            assert!(w.accept_wrapping(id));
        }
        assert!(!w.accept_wrapping(65534));
        assert!(!w.accept_wrapping(1));
        assert!(w.accept_wrapping(3));
        assert!(w.accept_wrapping(2));
        assert!(!w.accept_wrapping(2));
    }
}
