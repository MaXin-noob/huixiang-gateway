//! One short-lock FIFO per WebSocket; ordinary voice evicts only ordinary voice.
//! The single writer never awaits while holding this lock.
use axum::extract::ws::Message;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tsproto::client::VoiceFrame;

pub const MAX_AGE: Duration = Duration::from_millis(120);
const VOICE_LIMIT: usize = 64;
const SPEAKER_LIMIT: usize = 6;
const MAX_BYTES: usize = 16 * 1024 * 1024;
const TALK_TIMEOUT: Duration = Duration::from_millis(500);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offer {
    Accepted,
    DroppedVoice,
    Slow,
    Closed,
}
pub enum Output {
    Message(Message),
    Flush,
    Finish(Option<Message>),
}
pub struct Entry {
    pub output: Output,
    voice: Option<(u64, u16)>,
    ordinary: bool,
    at: Instant,
    bytes: usize,
}
impl Entry {
    pub fn ordinary(&self) -> bool {
        self.ordinary
    }
    pub fn age(&self) -> Duration {
        self.at.elapsed()
    }
    pub fn is_voice(&self) -> bool {
        self.voice.is_some()
    }
}
#[derive(Default, Clone, Copy, Debug)]
pub struct Stats {
    pub size: usize,
    pub peak: usize,
    pub ordinary: usize,
    pub capacity_drops: u64,
    pub expired_drops: u64,
    pub cleared_voice: u64,
    pub stale_drops: u64,
    pub protected_failures: u64,
    pub slow_disconnects: u64,
    pub voice_received: u64,
    pub voice_enqueued: u64,
    pub voice_dequeued: u64,
    pub voice_written: u64,
    pub max_wait: Duration,
    pub max_ordinary_sent_wait: Duration,
}
struct State {
    entries: VecDeque<Entry>,
    bytes: usize,
    accepting: bool,
    generation: u64,
    stats: Stats,
    talking: BTreeMap<u16, Instant>,
    talk_changes: BTreeMap<u16, bool>,
}
struct Inner {
    state: Mutex<State>,
    wake: Notify,
    cancel: CancellationToken,
    capacity: usize,
}
#[derive(Clone)]
pub struct OutboundQueue(Arc<Inner>);
impl Default for OutboundQueue {
    fn default() -> Self {
        Self::new(256)
    }
}
impl OutboundQueue {
    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0);
        Self(Arc::new(Inner {
            state: Mutex::new(State {
                entries: VecDeque::new(),
                bytes: 0,
                accepting: true,
                generation: 0,
                stats: Default::default(),
                talking: Default::default(),
                talk_changes: Default::default(),
            }),
            wake: Notify::new(),
            cancel: CancellationToken::new(),
            capacity,
        }))
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn cancel_token(&self) -> CancellationToken {
        self.0.cancel.clone()
    }
    pub fn control(&self, msg: Message) -> Offer {
        let bytes = message_bytes(&msg);
        self.offer(Entry {
            output: Output::Message(msg),
            voice: None,
            ordinary: false,
            at: Instant::now(),
            bytes,
        })
    }
    pub fn flush(&self) -> Offer {
        self.offer(Entry {
            output: Output::Flush,
            voice: None,
            ordinary: false,
            at: Instant::now(),
            bytes: 0,
        })
    }
    pub fn voice(&self, generation: u64, frame: VoiceFrame) -> Offer {
        let mut s = self.lock();
        if !s.accepting {
            return Offer::Closed;
        }
        if generation != s.generation {
            s.stats.stale_drops += 1;
            return Offer::DroppedVoice;
        }
        s.stats.voice_received += 1;
        let ordinary = !frame.data.is_empty();
        let speaker = frame.client_id;
        if ordinary {
            if s.talking.insert(speaker, frame.received_at).is_none() {
                s.talk_changes.insert(speaker, true);
            }
        } else {
            s.talking.remove(&speaker);
            s.talk_changes.insert(speaker, false);
        }
        let msg = Message::Binary(super::voice_frame::downlink_bytes(
            frame.codec,
            frame.client_id,
            &frame.data,
        ));
        let entry = Entry {
            output: Output::Message(msg),
            voice: Some((generation, speaker)),
            ordinary,
            at: frame.received_at,
            bytes: frame.data.len() + 4,
        };
        let result = self.offer_locked(&mut s, entry);
        drop(s);
        self.signal(result);
        result
    }
    fn offer(&self, entry: Entry) -> Offer {
        let mut s = self.lock();
        let result = self.offer_locked(&mut s, entry);
        drop(s);
        self.signal(result);
        result
    }
    fn signal(&self, result: Offer) {
        if result == Offer::Slow {
            self.0.cancel.cancel();
        }
        if matches!(result, Offer::Accepted | Offer::Slow) {
            self.0.wake.notify_one();
        }
    }
    fn offer_locked(&self, s: &mut State, entry: Entry) -> Offer {
        if !s.accepting {
            return Offer::Closed;
        }
        let now = Instant::now();
        s.purge(now);
        if entry.ordinary {
            if now.saturating_duration_since(entry.at) >= MAX_AGE {
                s.stats.expired_drops += 1;
                return Offer::DroppedVoice;
            }
            let speaker = entry.voice.map(|(_, id)| id);
            while s
                .entries
                .iter()
                .filter(|e| e.ordinary && e.voice.map(|(_, id)| id) == speaker)
                .count()
                >= SPEAKER_LIMIT
            {
                s.evict(speaker, now);
            }
            while s.entries.iter().filter(|e| e.ordinary).count() >= VOICE_LIMIT {
                s.evict(None, now);
            }
        }
        while s.entries.len() >= self.0.capacity || s.bytes.saturating_add(entry.bytes) > MAX_BYTES
        {
            if !s.evict(None, now) {
                if entry.ordinary {
                    s.stats.capacity_drops += 1;
                    return Offer::DroppedVoice;
                }
                s.stats.protected_failures += 1;
                s.stats.slow_disconnects += 1;
                s.abort();
                return Offer::Slow;
            }
        }
        if entry.voice.is_some() {
            s.stats.voice_enqueued += 1;
        }
        s.bytes += entry.bytes;
        s.entries.push_back(entry);
        s.stats.peak = s.stats.peak.max(s.entries.len());
        Offer::Accepted
    }
    /// Old TS producers racing this call are rejected by generation under the same lock.
    pub fn reset_voice(&self, generation: u64) {
        let mut s = self.lock();
        s.generation = generation;
        let old = s.entries.len();
        s.entries.retain(|e| e.voice.is_none());
        s.stats.cleared_voice += (old - s.entries.len()) as u64;
        s.bytes = s.entries.iter().map(|e| e.bytes).sum();
        s.talking.clear();
        s.talk_changes.clear();
    }
    pub fn talk_changes(&self) -> Vec<(u16, bool)> {
        let mut s = self.lock();
        let now = Instant::now();
        let expired: Vec<_> = s
            .talking
            .iter()
            .filter(|(_, at)| now.saturating_duration_since(**at) >= TALK_TIMEOUT)
            .map(|(&id, _)| id)
            .collect();
        for id in expired {
            s.talking.remove(&id);
            s.talk_changes.insert(id, false);
        }
        std::mem::take(&mut s.talk_changes).into_iter().collect()
    }
    pub fn current(&self, entry: &Entry) -> bool {
        entry.voice.is_none_or(|(g, _)| g == self.lock().generation)
    }
    pub fn finish(&self, msg: Option<Message>) {
        let mut s = self.lock();
        if !s.accepting {
            return;
        }
        let old = s.entries.len();
        s.entries.retain(|e| e.voice.is_none());
        s.stats.cleared_voice += (old - s.entries.len()) as u64;
        if msg.is_none() {
            s.entries.clear();
        }
        s.bytes = s.entries.iter().map(|e| e.bytes).sum();
        let bytes = msg.as_ref().map_or(0, message_bytes);
        let result = self.offer_locked(
            &mut s,
            Entry {
                output: Output::Finish(msg),
                voice: None,
                ordinary: false,
                at: Instant::now(),
                bytes,
            },
        );
        s.accepting = false;
        drop(s);
        self.signal(result)
    }
    pub fn abort(&self) {
        self.lock().abort();
        self.0.cancel.cancel();
        self.0.wake.notify_one();
    }
    pub fn slow_writer(&self) {
        let mut s = self.lock();
        if s.accepting {
            s.stats.slow_disconnects += 1;
        }
        s.abort();
        drop(s);
        self.0.cancel.cancel();
        self.0.wake.notify_one();
    }
    pub fn stats(&self) -> Stats {
        let s = self.lock();
        let mut stats = s.stats;
        stats.size = s.entries.len();
        stats.ordinary = s.entries.iter().filter(|e| e.ordinary).count();
        stats
    }
    pub fn written(&self, voice: bool, ordinary: bool, wait: Duration) {
        if voice {
            let mut s = self.lock();
            s.stats.voice_written += 1;
            if ordinary {
                s.stats.max_ordinary_sent_wait = s.stats.max_ordinary_sent_wait.max(wait);
            }
        }
    }
    pub fn expired_in_flight(&self) {
        self.lock().stats.expired_drops += 1;
    }
    fn poll(&self) -> Option<Entry> {
        self.poll_at(Instant::now())
    }
    fn poll_at(&self, now: Instant) -> Option<Entry> {
        let mut s = self.lock();
        s.purge(now);
        let first = s.entries.pop_front()?;
        s.bytes -= first.bytes;
        if first.voice.is_some() {
            s.stats.voice_dequeued += 1;
            let age = now.saturating_duration_since(first.at);
            s.stats.max_wait = s.stats.max_wait.max(age);
        }
        Some(first)
    }
    pub async fn take(&self) -> Option<Entry> {
        loop {
            if let Some(entry) = self.poll() {
                return Some(entry);
            }
            let closed = {
                let s = self.lock();
                !s.accepting && s.entries.is_empty()
            };
            if closed {
                return None;
            }
            self.0.wake.notified().await;
        }
    }
}
impl State {
    fn abort(&mut self) {
        self.accepting = false;
        self.entries.clear();
        self.bytes = 0;
        self.talking.clear();
        self.talk_changes.clear();
    }
    fn evict(&mut self, speaker: Option<u16>, now: Instant) -> bool {
        let index = self.entries.iter().position(|e| {
            e.ordinary && (speaker.is_none() || e.voice.map(|(_, id)| id) == speaker)
        });
        if let Some(i) = index {
            let old = self.entries.remove(i).unwrap();
            self.bytes -= old.bytes;
            self.stats.max_wait = self
                .stats
                .max_wait
                .max(now.saturating_duration_since(old.at));
            self.stats.capacity_drops += 1;
            true
        } else {
            false
        }
    }
    fn purge(&mut self, now: Instant) {
        let mut drops = 0;
        let mut bytes = 0;
        let mut max = self.stats.max_wait;
        self.entries.retain(|e| {
            if e.ordinary && now.saturating_duration_since(e.at) >= MAX_AGE {
                drops += 1;
                bytes += e.bytes;
                max = max.max(now.saturating_duration_since(e.at));
                false
            } else {
                true
            }
        });
        self.bytes -= bytes;
        self.stats.expired_drops += drops;
        self.stats.max_wait = max;
    }
}
fn message_bytes(msg: &Message) -> usize {
    match msg {
        Message::Text(s) => s.len(),
        Message::Binary(b) | Message::Ping(b) | Message::Pong(b) => b.len(),
        Message::Close(_) => 128,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    fn frame(id: u16, seq: Option<u8>, at: Instant) -> VoiceFrame {
        VoiceFrame {
            packet_id: 0,
            client_id: id,
            codec: 4,
            data: seq.map_or(Bytes::new(), |v| Bytes::from(vec![v])),
            whisper: false,
            received_at: at,
        }
    }
    fn binary(e: Entry) -> Bytes {
        if let Output::Message(Message::Binary(b)) = e.output {
            b
        } else {
            panic!("expected binary")
        }
    }
    fn text(e: Entry) -> String {
        if let Output::Message(Message::Text(t)) = e.output {
            t.to_string()
        } else {
            panic!("expected text")
        }
    }
    fn control(q: &OutboundQueue, s: &str) -> Offer {
        q.control(Message::Text(s.to_owned().into()))
    }
    #[test]
    fn per_speaker_limit_keeps_recent_frames_and_stop_order() {
        let q = OutboundQueue::default();
        let now = Instant::now();
        let who = 0xabc;
        for i in 0..6 {
            q.voice(0, frame(who, Some(i), now));
        }
        q.voice(0, frame(who, None, now));
        q.voice(0, frame(99, Some(7), now));
        q.voice(0, frame(who, Some(6), now));
        assert_eq!(q.stats().ordinary, 7);
        assert_eq!(q.stats().capacity_drops, 1);
        let frames: Vec<_> = (0..8).map(|_| binary(q.poll_at(now).unwrap())).collect();
        assert_eq!(
            frames[..5].iter().map(|f| f[4]).collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5]
        );
        assert_eq!(frames[5].as_ref(), [2, 4, 0x0a, 0xbc]);
        assert_eq!(frames[6][3], 99);
        assert_eq!(frames[7][4], 6);
    }
    #[test]
    fn global_voice_cap_and_normal_ordering() {
        let q = OutboundQueue::default();
        let now = Instant::now();
        control(&q, "before");
        for id in 1..=65 {
            q.voice(0, frame(id, Some(1), now));
        }
        control(&q, "after");
        assert_eq!(q.stats().ordinary, 64);
        assert_eq!(q.stats().capacity_drops, 1);
        assert_eq!(text(q.poll_at(now).unwrap()), "before");
        for id in 2..=65 {
            assert_eq!(binary(q.poll_at(now).unwrap())[3], id);
        }
        assert_eq!(text(q.poll_at(now).unwrap()), "after");
    }
    #[test]
    fn expired_audio_on_enqueue_and_dequeue_surviving_stop() {
        let q = OutboundQueue::default();
        let now = Instant::now();
        q.voice(0, frame(1, Some(1), now));
        q.voice(0, frame(1, None, now));
        control(&q, "control");
        {
            let mut s = q.lock();
            s.entries[0].at = Instant::now() - MAX_AGE;
        }
        q.voice(0, frame(2, Some(2), Instant::now()));
        assert_eq!(q.stats().expired_drops, 1);
        assert_eq!(binary(q.poll().unwrap()).as_ref(), [2, 4, 0, 1]);
        assert_eq!(text(q.poll().unwrap()), "control");
        assert_eq!(Offer::Accepted, control(&q, "last"));
        assert_eq!(text(q.poll_at(Instant::now() + MAX_AGE).unwrap()), "last");
        assert_eq!(q.stats().expired_drops, 2);
        let now = Instant::now();
        q.voice(0, frame(3, Some(3), now));
        let e = q.poll_at(now + Duration::from_millis(119)).unwrap();
        assert_eq!(binary(e).as_ref(), [2, 4, 0, 3, 3]);
        q.written(true, true, Duration::from_millis(119));
        assert_eq!(q.stats().max_ordinary_sent_wait, Duration::from_millis(119));
    }
    #[test]
    fn expiry_at_dequeue_with_no_new_frame() {
        let q = OutboundQueue::default();
        let now = Instant::now();
        q.voice(0, frame(1, Some(1), now));
        q.voice(0, frame(1, None, now));
        assert_eq!(
            binary(q.poll_at(now + MAX_AGE).unwrap()).as_ref(),
            [2, 4, 0, 1]
        );
        assert_eq!(q.stats().expired_drops, 1);
    }
    #[test]
    fn control_and_stop_evict_only_ordinary_voice() {
        let q = OutboundQueue::new(4);
        let now = Instant::now();
        control(&q, "c1");
        q.voice(0, frame(1, Some(1), now));
        q.voice(0, frame(1, None, now));
        control(&q, "c2");
        assert_eq!(control(&q, "c3"), Offer::Accepted);
        assert_eq!(text(q.poll().unwrap()), "c1");
        assert_eq!(binary(q.poll().unwrap()).as_ref(), [2, 4, 0, 1]);
        assert_eq!(text(q.poll().unwrap()), "c2");
        assert_eq!(text(q.poll().unwrap()), "c3");
        assert_eq!(q.stats().capacity_drops, 1);
    }
    #[test]
    fn old_voice_clears_without_discarding_control() {
        let q = OutboundQueue::new(4);
        let now = Instant::now();
        q.voice(0, frame(10, Some(1), now));
        control(&q, "state");
        q.voice(0, frame(10, None, now));
        q.reset_voice(1);
        assert_eq!(q.stats().cleared_voice, 2);
        assert_eq!(q.voice(0, frame(10, Some(2), now)), Offer::DroppedVoice);
        assert_eq!(q.stats().stale_drops, 1);
        assert_eq!(text(q.poll().unwrap()), "state");
        assert_eq!(q.voice(1, frame(10, Some(3), now)), Offer::Accepted);
        assert_eq!(binary(q.poll().unwrap())[4], 3);
    }
    #[test]
    fn all_protected_drops_new_voice_and_closes_on_stop() {
        let q = OutboundQueue::new(2);
        let now = Instant::now();
        control(&q, "1");
        control(&q, "2");
        assert_eq!(q.voice(0, frame(1, Some(1), now)), Offer::DroppedVoice);
        assert_eq!(q.stats().size, 2);
        assert_eq!(q.voice(0, frame(1, None, now)), Offer::Slow);
        assert!(q.cancel_token().is_cancelled());
        assert_eq!(q.stats().protected_failures, 1);
        assert_eq!(q.stats().size, 0);
        assert_eq!(control(&q, "3"), Offer::Closed);
    }
    #[test]
    fn talk_transitions_and_expiry_without_per_frame_events() {
        let q = OutboundQueue::default();
        let now = Instant::now();
        q.voice(0, frame(3, Some(1), now));
        q.voice(0, frame(3, Some(2), now));
        assert_eq!(q.talk_changes(), vec![(3, true)]);
        q.voice(0, frame(3, None, now));
        assert_eq!(q.talk_changes(), vec![(3, false)]);
        q.voice(0, frame(4, Some(1), now));
        assert_eq!(q.talk_changes(), vec![(4, true)]);
        q.lock().talking.insert(4, Instant::now() - TALK_TIMEOUT);
        assert_eq!(q.talk_changes(), vec![(4, false)]);
    }
    #[tokio::test]
    async fn finish_wakes_empty_writer_and_preserves_close() {
        let q = OutboundQueue::default();
        let reader = q.clone();
        let task = tokio::spawn(async move { reader.take().await });
        q.finish(Some(Message::Close(None)));
        let entry = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(matches!(
            entry.output,
            Output::Finish(Some(Message::Close(None)))
        ));
        assert!(q.take().await.is_none());
    }
}
