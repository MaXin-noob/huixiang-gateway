//! Bounded low-latency microphone queue. Stops are protected and mute clears pending ordinary audio.
use super::{packet::MAX_CONTENT, voice::OpusCodec};
use crate::error::{ProtocolError as E, Result};
use bytes::Bytes;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Notify;
const CAPACITY: usize = 16;
const ORDINARY: usize = 6;
const AGE: Duration = Duration::from_millis(120);
pub struct VoiceRequest {
    pub codec: OpusCodec,
    pub data: Bytes,
    at: Instant,
}
impl VoiceRequest {
    pub fn remaining(&self) -> Duration {
        if self.data.is_empty() {
            Duration::from_secs(1)
        } else {
            AGE.saturating_sub(self.at.elapsed())
        }
    }
}
#[derive(Default, Clone, Copy, Debug)]
pub struct UplinkStats {
    pub received: u64,
    pub sent: u64,
    pub capacity_drops: u64,
    pub expired_drops: u64,
    pub muted_drops: u64,
    pub stops_sent: u64,
    pub cleared: u64,
}
impl UplinkStats {
    pub fn merge(&mut self, other: Self) {
        self.received += other.received;
        self.sent += other.sent;
        self.capacity_drops += other.capacity_drops;
        self.expired_drops += other.expired_drops;
        self.muted_drops += other.muted_drops;
        self.stops_sent += other.stops_sent;
        self.cleared += other.cleared;
    }
}
struct State {
    queue: VecDeque<VoiceRequest>,
    muted: bool,
    active_codec: Option<OpusCodec>,
    stats: UplinkStats,
}
#[derive(Clone)]
pub struct Uplink(Arc<(Mutex<State>, Notify)>);
impl Uplink {
    pub fn new(muted: bool) -> Self {
        Self(Arc::new((
            Mutex::new(State {
                queue: VecDeque::new(),
                muted,
                active_codec: None,
                stats: Default::default(),
            }),
            Notify::new(),
        )))
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn offer(&self, codec: OpusCodec, data: Bytes) -> Result<bool> {
        if data.len() > MAX_CONTENT - 3 {
            return Err(E::InvalidLength);
        }
        let now = Instant::now();
        let mut s = self.lock();
        s.stats.received += 1;
        s.purge(now);
        if !data.is_empty() && s.muted {
            s.stats.muted_drops += 1;
            return Ok(false);
        }
        if !data.is_empty() {
            while s.queue.iter().filter(|f| !f.data.is_empty()).count() >= ORDINARY {
                s.evict();
            }
        }
        if s.queue.len() >= CAPACITY && !s.evict() {
            if data.is_empty() {
                return Err(E::Capacity);
            }
            s.stats.capacity_drops += 1;
            return Ok(false);
        }
        s.queue.push_back(VoiceRequest {
            codec,
            data,
            at: now,
        });
        drop(s);
        self.0.1.notify_one();
        Ok(true)
    }
    pub fn mute(&self, muted: bool) -> Result<()> {
        let mut s = self.lock();
        if muted && !s.muted {
            let before = s.queue.len();
            s.queue.retain(|f| f.data.is_empty());
            s.stats.muted_drops += (before - s.queue.len()) as u64;
            if let Some(codec) = s.active_codec.take() {
                if s.queue.len() >= CAPACITY {
                    return Err(E::Capacity);
                }
                s.queue.push_back(VoiceRequest {
                    codec,
                    data: Bytes::new(),
                    at: Instant::now(),
                });
            }
        }
        s.muted = muted;
        drop(s);
        self.0.1.notify_one();
        Ok(())
    }
    pub fn clear(&self) {
        let mut s = self.lock();
        s.stats.cleared += s.queue.len() as u64;
        s.queue.clear();
        s.active_codec = None;
    }
    pub fn stats(&self) -> UplinkStats {
        self.lock().stats
    }
    fn poll(&self) -> Option<VoiceRequest> {
        let mut s = self.lock();
        s.purge(Instant::now());
        let frame = s.queue.pop_front()?;
        if frame.data.is_empty() {
            s.active_codec = None;
        } else {
            s.active_codec = Some(frame.codec);
        }
        Some(frame)
    }
    pub async fn next(&self) -> VoiceRequest {
        loop {
            if let Some(frame) = self.poll() {
                return frame;
            }
            self.0.1.notified().await;
        }
    }
    pub fn allowed_now(&self, frame: &VoiceRequest) -> bool {
        if frame.data.is_empty() {
            return true;
        }
        let mut s = self.lock();
        if s.muted {
            s.stats.muted_drops += 1;
            return false;
        }
        if frame.at.elapsed() >= AGE {
            s.stats.expired_drops += 1;
            return false;
        }
        true
    }
    pub fn expired(&self) {
        self.lock().stats.expired_drops += 1;
    }
    pub fn sent(&self, stop: bool) {
        let mut s = self.lock();
        s.stats.sent += 1;
        if stop {
            s.stats.stops_sent += 1;
        }
    }
}
impl State {
    fn purge(&mut self, now: Instant) {
        let before = self.queue.len();
        self.queue
            .retain(|f| f.data.is_empty() || now.saturating_duration_since(f.at) < AGE);
        self.stats.expired_drops += (before - self.queue.len()) as u64;
    }
    fn evict(&mut self) -> bool {
        if let Some(i) = self.queue.iter().position(|f| !f.data.is_empty()) {
            self.queue.remove(i);
            self.stats.capacity_drops += 1;
            true
        } else {
            false
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn cap_expiry_stops_and_mute() {
        let q = Uplink::new(false);
        for i in 0..7 {
            q.offer(OpusCodec::Voice, Bytes::from(vec![i])).unwrap();
        }
        assert_eq!(q.stats().capacity_drops, 1);
        assert_eq!(q.next().await.data.as_ref(), [1]);
        q.mute(true).unwrap();
        assert!(
            !q.offer(OpusCodec::Voice, Bytes::from_static(b"muted"))
                .unwrap()
        );
        assert!(q.next().await.data.is_empty());
        q.offer(OpusCodec::Music, Bytes::new()).unwrap();
        assert!(q.next().await.data.is_empty());
        q.mute(false).unwrap();
        q.offer(OpusCodec::Voice, Bytes::from_static(b"late"))
            .unwrap();
        q.offer(OpusCodec::Voice, Bytes::new()).unwrap();
        {
            let mut s = q.lock();
            s.queue[0].at = Instant::now() - AGE;
        }
        assert!(q.next().await.data.is_empty());
        assert_eq!(q.stats().expired_drops, 1);
    }
}
