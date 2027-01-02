use super::{ConnectionLease, Session, snapshot};
use crate::storage::history::{self, Line};
use serde_json::{Value, json};
use tsproto::{
    command::codec::{Command, build},
    model::text,
};
pub(crate) enum StorageReply {
    History(ConnectionLease, Value),
    Banner(ConnectionLease, u64, String, Option<String>),
    Files(ConnectionLease, Value),
}
impl StorageReply {
    /// Wait off the session actor; leaving a server must still drain the task tracker even
    /// when the actor is not reading this shared mailbox during teardown.
    pub(super) async fn deliver(
        self,
        tx: &tokio::sync::mpsc::Sender<Self>,
        cancel: &tokio_util::sync::CancellationToken,
    ) {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {},
            _ = tx.send(self) => {},
        }
    }
}
impl Session {
    pub(super) fn say(&mut self, v: &Value) {
        if self.phase != "connected" {
            return;
        }
        let msg = v["text"].as_str().unwrap_or("");
        if msg.trim().is_empty() {
            return;
        }
        let client = v["client"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0);
        let cid = v["channel"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0);
        let (mode, target) = if client > 0 {
            ("1", client)
        } else {
            ("2", cid)
        };
        // The real server echo (mine=true), not an optimistic duplicate, confirms the send.
        self.send(build(
            "sendtextmessage",
            &[
                ("targetmode", Some(mode)),
                ("target", Some(&target.to_string())),
                ("msg", Some(msg)),
            ],
        ));
    }
    pub(super) fn history_request(&mut self, v: &Value) {
        let Some(cid) = v["channel"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|c| *c > 0)
        else {
            return;
        };
        if self.phase != "connected" || self.server_key.is_empty() {
            return;
        }
        if self.pending_history >= 8 {
            self.error = Some("聊天历史暂时繁忙，请稍后重试".into());
            self.dirty = true;
            return;
        }
        let server = self.server_key.clone();
        let lease = self.handle.lease();
        let registry = self.registry.clone();
        // Reserve before accepting work: the synchronous history worker must neither block
        // on a full actor mailbox nor lose the reply that releases pending_history.
        let Ok(reply_slot) = self.storage_tx.clone().try_reserve_owned() else {
            self.error = Some("聊天历史暂时繁忙，请稍后重试".into());
            self.dirty = true;
            return;
        };
        let before = v["before"].as_i64().unwrap_or(0);
        let limit = v["limit"].as_i64().unwrap_or(0);
        if self
            .history
            .submit(move |h| {
                let page = h.page(&server, cid, before, limit);
                if !registry.current(lease) {
                    return;
                }
                reply_slot.send(StorageReply::History(
                    lease,
                    json!({"t":"history","channel":cid,"lines":page.lines,"more":page.more}),
                ));
            })
            .is_err()
        {
            self.error = Some("聊天历史暂时繁忙，请稍后重试".into());
            self.dirty = true;
        } else {
            self.pending_history += 1;
        }
    }
    pub(super) fn chat_event(&self, cmd: &Command) {
        let int = |k: &str| cmd.get(k).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
        let get = |k: &str| cmd.get(k).unwrap_or("");
        let from = int("invokerid");
        let target = int("target");
        let mode = cmd
            .get("targetmode")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(2);
        let own = u32::from(self.model.own_id);
        let channel = if mode == 2 {
            self.model
                .clients
                .get(&own)
                .map(|c| c.channel)
                .unwrap_or(target)
        } else {
            target
        };
        let from_name = get("invokername");
        let person = self.model.clients.get(&from);
        let from_uid = if get("invokeruid").is_empty() {
            person.map_or("", |p| text(&p.fields, "client_unique_identifier"))
        } else {
            get("invokeruid")
        };
        let (peer_uid, peer_name) = if mode == 1 {
            if from == own {
                self.model.clients.get(&target).map_or(("", ""), |p| {
                    (
                        text(&p.fields, "client_unique_identifier"),
                        text(&p.fields, "client_nickname"),
                    )
                })
            } else {
                (from_uid, from_name)
            }
        } else {
            ("", "")
        };
        let body = get("msg");
        let time = history::now_ms();
        if mode == 2 && channel > 0 && !self.server_key.is_empty() && !body.is_empty() {
            let server = self.server_key.clone();
            let line = Line {
                time,
                from,
                name: from_name.into(),
                uid: get("invokeruid").into(),
                text: body.into(),
            };
            if self
                .history
                .submit(move |h| h.append(&server, channel, line))
                .is_err()
            {
                tracing::warn!("chat persistence queue full");
            }
        }
        let profile = person
            .map(|_| snapshot::client(&self.model, from))
            .unwrap_or(Value::Null);
        let field = |k: &str| profile[k].as_str().unwrap_or("");
        self.emit(json!({"t":"chat","from":from,"name":from_name,"channel":channel,"mode":mode,"text":body,"time":time,"avatar":field("avatar"),"avatarName":field("avatarName"),"myTeamSpeakAvatar":field("myTeamSpeakAvatar"),"fromUid":from_uid,"peerUid":peer_uid,"peerName":peer_name,"mine":own!=0&&from==own}));
    }
    pub(super) fn storage_reply(&mut self, reply: StorageReply) -> Option<Value> {
        match reply {
            StorageReply::Files(lease, v)
                if self.registry.current(lease) && lease == self.handle.lease() =>
            {
                Some(v)
            }
            StorageReply::History(lease, v)
                if self.registry.current(lease) && lease == self.handle.lease() =>
            {
                self.pending_history = self.pending_history.saturating_sub(1);
                Some(v)
            }
            StorageReply::Banner(lease, revision, key, url)
                if self.registry.current(lease)
                    && lease == self.handle.lease()
                    && self.banner_revision == revision
                    && self.banner_key.as_deref() == Some(key.as_str()) =>
            {
                self.banner_url = url;
                self.dirty = true;
                None
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod file_generation_tests {
    use super::*;
    #[tokio::test]
    async fn file_replies_wait_for_a_slot_but_teardown_never_waits_for_the_consumer() {
        let registry = crate::session::registry::Registry::default();
        let lease = registry.register().lease();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let token = tokio_util::sync::CancellationToken::new();
        let reply = || StorageReply::Files(lease, Value::Null);
        tx.try_send(reply()).ok().unwrap();
        let pending = reply().deliver(&tx, &token);
        tokio::pin!(pending);
        assert!(futures_util::poll!(&mut pending).is_pending());
        rx.try_recv().unwrap();
        pending.await;
        assert!(rx.try_recv().is_ok());
        tx.try_send(reply()).ok().unwrap();
        let cancelled = reply().deliver(&tx, &token);
        tokio::pin!(cancelled);
        assert!(futures_util::poll!(&mut cancelled).is_pending());
        token.cancel();
        cancelled.await;
        rx.try_recv().unwrap();
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn full_reply_queue_does_not_strand_history_slots() {
        let storage = crate::storage::Storage::open(None, None, None);
        let mut s = Session::new(
            Default::default(),
            crate::security::Access::new(None, None, None).unwrap(),
            tokio_util::sync::CancellationToken::new(),
            crate::websocket::outbound_queue::OutboundQueue::default(),
            storage.clone(),
        );
        s.phase = "connected";
        s.server_key = "queue-fixture".into();
        let lease = s.handle.lease();
        while s
            .storage_tx
            .try_send(StorageReply::Files(lease, Value::Null))
            .is_ok()
        {}
        let request = json!({"channel":1});
        s.history_request(&request);
        assert_eq!(
            s.pending_history, 0,
            "a full mailbox must not accept undispatchable work"
        );
        assert!(s.error.is_some());
        while s.storage_rx.try_recv().is_ok() {}
        s.history_request(&request);
        assert_eq!(s.pending_history, 1);
        let reply = tokio::time::timeout(std::time::Duration::from_secs(2), s.storage_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(s.storage_reply(reply).unwrap()["t"], "history");
        assert_eq!(s.pending_history, 0);
        s.close().await;
        storage.shutdown().await;
    }

    #[tokio::test]
    async fn same_url_older_banner_and_old_list_generation_are_rejected() {
        let registry = crate::session::registry::Registry::default();
        let storage = crate::storage::Storage::open(None, None, None);
        let mut s = Session::new(
            registry,
            crate::security::Access::new(None, None, None).unwrap(),
            tokio_util::sync::CancellationToken::new(),
            crate::websocket::outbound_queue::OutboundQueue::default(),
            storage.clone(),
        );
        let lease = s.handle.lease();
        s.banner_revision = 3;
        s.banner_key = Some("same-key".into());
        assert!(
            s.storage_reply(StorageReply::Banner(
                lease,
                1,
                "same-key".into(),
                Some("old-url".into())
            ))
            .is_none()
        );
        assert!(s.banner_url.is_none());
        assert!(
            s.storage_reply(StorageReply::Banner(
                lease,
                2,
                "other-key".into(),
                Some("middle-url".into())
            ))
            .is_none()
        );
        assert!(s.banner_url.is_none());
        s.storage_reply(StorageReply::Banner(
            lease,
            3,
            "same-key".into(),
            Some("latest".into()),
        ));
        assert_eq!(s.banner_url.as_deref(), Some("latest"));
        s.release(true).await;
        assert!(
            s.storage_reply(StorageReply::Files(
                lease,
                json!({"t":"files","entries":["OLD"]})
            ))
            .is_none()
        );
        s.banner_revision = 4;
        s.banner_key = Some("same-key".into());
        s.storage_reply(StorageReply::Banner(
            lease,
            4,
            "same-key".into(),
            Some("stale".into()),
        ));
        assert!(s.banner_url.is_none());
        let fresh = s.handle.lease();
        assert_eq!(
            s.storage_reply(StorageReply::Files(
                fresh,
                json!({"t":"files","entries":["NEW"]})
            ))
            .unwrap()["entries"],
            json!(["NEW"])
        );
        s.close().await;
        storage.shutdown().await;
    }
}
