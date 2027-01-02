//! Media never traverses the gateway. Membership, publisher ownership and fan-out share one leaf lock.
mod livekit;
mod sdp;
pub(crate) mod stream_bridge;
mod volcengine;
struct Grant<'a> {
    room: &'a str,
    identity: &'a str,
    name: &'a str,
    publish: bool,
    now: u64,
}
fn sign(key: &str, data: &[u8]) -> ring::hmac::Tag {
    use ring::hmac;
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key.as_bytes()), data)
}
pub mod provider;
pub mod routes;
use crate::{
    session::registry::{ConnectionLease, SessionId},
    websocket::outbound_queue::OutboundQueue,
};
use axum::{extract::ws::Message, http::StatusCode};
use provider::Provider;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
#[derive(Clone, Default)]
pub struct Hub {
    provider: Arc<Provider>,
    members: Arc<Mutex<HashMap<SessionId, Member>>>,
}
struct Member {
    stamp: Arc<()>,
    server: String,
    cid: u32,
    lease: ConnectionLease,
    room: String,
    id: u32,
    name: String,
    queue: OutboundQueue,
    live: bool,
}
type Members = HashMap<SessionId, Member>;
impl Hub {
    pub fn new(provider: Provider) -> Self {
        Self {
            provider: Arc::new(provider),
            ..Self::default()
        }
    }
    pub(crate) fn member(
        &self,
        lease: ConnectionLease,
        server: &str,
        cid: u32,
        id: u32,
        name: &str,
        queue: &OutboundQueue,
    ) {
        if matches!(*self.provider, Provider::Disabled) {
            return;
        }
        let mut map = self.members.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = map.get_mut(&lease.session)
            && prev.lease == lease
            && prev.server == server
            && prev.cid == cid
            && prev.id == id
        {
            if prev.name != name {
                prev.name = name.to_owned();
            }
            return;
        }
        remove(&mut map, lease);
        if let Some(room) = provider::room(server, cid).filter(|_| id > 0) {
            map.insert(
                lease.session,
                Member {
                    stamp: Arc::new(()),
                    server: server.to_owned(),
                    cid,
                    lease,
                    room,
                    id,
                    name: name.to_owned(),
                    queue: queue.clone(),
                    live: false,
                },
            );
        }
    }
    pub(crate) fn leave(&self, lease: ConnectionLease) {
        remove(
            &mut self.members.lock().unwrap_or_else(|e| e.into_inner()),
            lease,
        );
    }
    pub(crate) fn stop(&self, lease: ConnectionLease) {
        let mut m = self.members.lock().unwrap_or_else(|e| e.into_inner());
        stop(&mut m, lease);
    }
    pub(crate) fn list(&self, lease: ConnectionLease) -> Vec<Value> {
        let m = self.members.lock().unwrap_or_else(|e| e.into_inner());
        let Some(me) = m.get(&lease.session).filter(|p| p.lease == lease) else {
            return vec![];
        };
        let mut list = m
            .values()
            .filter(|p| p.live && p.room == me.room)
            .collect::<Vec<_>>();
        list.sort_unstable_by_key(|p| p.id);
        list.into_iter()
            .map(|p| json!({"from":p.id,"name":p.name}))
            .collect()
    }
    fn stamp(&self, lease: ConnectionLease) -> Option<Arc<()>> {
        self.members
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&lease.session)
            .filter(|p| p.lease == lease)
            .map(|p| p.stamp.clone())
    }
    fn action(
        &self,
        lease: ConnectionLease,
        stamp: Option<&Arc<()>>,
        connected: bool,
        token: bool,
        value: bool,
    ) -> Result<Value, (StatusCode, &'static str)> {
        use StatusCode as S;
        let mut m = self.members.lock().unwrap_or_else(|e| e.into_inner());
        let current = m
            .get(&lease.session)
            .filter(|p| p.lease == lease)
            .map(|p| &p.stamp);
        if !match (current, stamp) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        } {
            return Err((S::CONFLICT, "频道已切换，请重试"));
        }
        if !token && !value {
            stop(&mut m, lease);
            return Ok(json!({"ok":true}));
        }
        if matches!(*self.provider, Provider::Disabled) {
            return Err((
                if token {
                    S::SERVICE_UNAVAILABLE
                } else {
                    S::CONFLICT
                },
                "网关没有配置直播厂商",
            ));
        }
        if !connected {
            return Err((S::CONFLICT, "还没有连上服务器"));
        }
        let me = m
            .get(&lease.session)
            .filter(|p| p.lease == lease)
            .ok_or((S::CONFLICT, "还没有加入频道"))?;
        if token {
            let (room, id, name) = (me.room.clone(), me.id, me.name.clone());
            drop(m);
            return self
                .provider
                .grant(&room, id, &name, value)
                .ok_or((S::SERVICE_UNAVAILABLE, "直播授权暂不可用"));
        }
        let (room, id, name) = (me.room.clone(), me.id, me.name.clone());
        for p in m.values_mut().filter(|p| p.room == room && p.id == id) {
            p.live = p.lease == lease;
        }
        broadcast(
            &m,
            &room,
            json!({"t":"weblive","event":"started","from":id,"name":name}),
        );
        Ok(json!({"ok":true}))
    }
}
fn broadcast(m: &Members, room: &str, event: Value) {
    let msg = Message::Text(event.to_string().into());
    for p in m.values().filter(|p| p.room == room) {
        p.queue.control(msg.clone());
    }
}
fn stop(m: &mut Members, lease: ConnectionLease) {
    if let Some(p) = m.get_mut(&lease.session)
        && p.lease == lease
        && p.live
    {
        p.live = false;
        let (room, id) = (p.room.clone(), p.id);
        broadcast(m, &room, json!({"t":"weblive","event":"stopped","from":id}));
    }
}
fn remove(m: &mut Members, lease: ConnectionLease) {
    stop(m, lease);
    if m.get(&lease.session).is_some_and(|p| p.lease == lease) {
        m.remove(&lease.session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_body_cannot_publish_or_stop_after_leaving_and_rejoining_same_room() {
        let hub = Hub::new(
            Provider::from_source(|k| match k {
                "VOLC_RTC_APP_ID" | "VOLC_RTC_APP_KEY" => Some("example".into()),
                _ => None,
            })
            .unwrap(),
        );
        let reg = crate::session::registry::Registry::default();
        let h = reg.register();
        let lease = h.lease();
        let q = OutboundQueue::default();
        hub.member(lease, "ts", 1, 5, "first", &q);
        let old = hub.stamp(lease).unwrap();
        hub.member(lease, "ts", 2, 5, "first", &q);
        hub.member(lease, "ts", 1, 5, "same", &q);
        for (token, value) in [(false, true), (false, false), (true, false), (true, true)] {
            assert_eq!(
                hub.action(lease, Some(&old), true, token, value)
                    .unwrap_err()
                    .0,
                StatusCode::CONFLICT
            );
        }
        assert!(hub.list(lease).is_empty());
        let current = hub.stamp(lease).unwrap();
        hub.action(lease, Some(&current), true, false, true)
            .unwrap();
        assert!(hub.action(lease, Some(&old), true, false, false).is_err());
        assert_eq!(hub.list(lease).len(), 1);
        hub.leave(lease);
        assert!(hub.stamp(lease).is_none());
        assert!(hub.list(lease).is_empty());
    }
}
