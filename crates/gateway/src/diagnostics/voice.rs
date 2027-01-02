//! Aggregate only numeric counters when a session closes; no audio or member identifiers.
use crate::websocket::outbound_queue::Stats;
use std::sync::{Arc, Mutex};
use tsproto::transport::uplink::UplinkStats;
#[derive(Default, Clone, Copy, Debug)]
pub struct SessionOutcomes {
    pub timeouts: u64,
    pub stale_results: u64,
    pub release_failures: u64,
}
#[derive(Default, Clone, Copy, Debug)]
pub struct VoiceTotals {
    pub outcomes: SessionOutcomes,
    pub sessions: u64,
    pub uplink: UplinkStats,
    pub downlink: Stats,
    pub invalid: u64,
    pub disconnected: u64,
}
#[derive(Default, Clone)]
pub struct VoiceDiagnostics(Arc<Mutex<VoiceTotals>>);
impl VoiceDiagnostics {
    pub fn record(
        &self,
        up: UplinkStats,
        down: Stats,
        invalid: u64,
        disconnected: u64,
        outcomes: SessionOutcomes,
    ) {
        let mut t = self.0.lock().unwrap_or_else(|e| e.into_inner());
        t.sessions += 1;
        t.outcomes.timeouts += outcomes.timeouts;
        t.outcomes.stale_results += outcomes.stale_results;
        t.outcomes.release_failures += outcomes.release_failures;
        t.uplink.merge(up);
        let d = &mut t.downlink;
        d.size += down.size;
        d.ordinary += down.ordinary;
        d.peak = d.peak.max(down.peak);
        d.capacity_drops += down.capacity_drops;
        d.expired_drops += down.expired_drops;
        d.cleared_voice += down.cleared_voice;
        d.stale_drops += down.stale_drops;
        d.protected_failures += down.protected_failures;
        d.slow_disconnects += down.slow_disconnects;
        d.voice_received += down.voice_received;
        d.voice_enqueued += down.voice_enqueued;
        d.voice_dequeued += down.voice_dequeued;
        d.voice_written += down.voice_written;
        d.max_wait = d.max_wait.max(down.max_wait);
        d.max_ordinary_sent_wait = d.max_ordinary_sent_wait.max(down.max_ordinary_sent_wait);
        t.invalid += invalid;
        t.disconnected += disconnected;
    }
    pub fn totals(&self) -> VoiceTotals {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}
