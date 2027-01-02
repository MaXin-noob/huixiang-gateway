use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
pub const PING_INTERVAL: Duration = Duration::from_secs(1);
pub const SILENCE_TIMEOUT: Duration = Duration::from_secs(10);
pub struct Heartbeat {
    last_heard: Instant,
    sent: VecDeque<Instant>,
    heard: bool,
}
impl Heartbeat {
    pub fn new(now: Instant) -> Self {
        Self {
            last_heard: now,
            sent: VecDeque::new(),
            heard: false,
        }
    }
    pub fn heard(&mut self, now: Instant) {
        self.last_heard = now;
        self.heard = true;
    }
    pub fn ever_heard(&self) -> bool {
        self.heard
    }
    pub fn silent(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last_heard) >= SILENCE_TIMEOUT
    }
    pub fn ping(&mut self, now: Instant) {
        if self.sent.len() >= 16 {
            self.sent.pop_front();
        }
        self.sent.push_back(now);
    }
    pub fn pong(&mut self, now: Instant) -> Option<Duration> {
        let last = self.sent.pop_back()?;
        self.sent.clear();
        Some(now.saturating_duration_since(last))
    }
    pub fn pending(&self) -> usize {
        self.sent.len()
    }
}
