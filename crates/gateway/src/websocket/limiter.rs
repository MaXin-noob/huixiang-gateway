use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex, MutexGuard},
};

pub const TOTAL: usize = 96;
pub const PER_IP: usize = 4;

#[derive(Clone, Default)]
pub struct ConnectionLimiter(Arc<Mutex<Counts>>);
#[derive(Default)]
struct Counts {
    total: usize,
    by_ip: HashMap<IpAddr, usize>,
}

pub struct Lease {
    limiter: ConnectionLimiter,
    ip: IpAddr,
}

impl ConnectionLimiter {
    fn counts(&self) -> MutexGuard<'_, Counts> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn acquire(&self, ip: IpAddr) -> Option<Lease> {
        let ip = ip.to_canonical();
        let mut counts = self.counts();
        if counts.total >= TOTAL || counts.by_ip.get(&ip).copied().unwrap_or(0) >= PER_IP {
            return None;
        }
        *counts.by_ip.entry(ip).or_default() += 1;
        counts.total += 1;
        Some(Lease {
            limiter: self.clone(),
            ip,
        })
    }
    pub fn active(&self) -> usize {
        self.counts().total
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        let mut counts = self.limiter.counts();
        if let Some(n) = counts.by_ip.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                counts.by_ip.remove(&self.ip);
            }
            counts.total -= 1;
        }
    }
}
