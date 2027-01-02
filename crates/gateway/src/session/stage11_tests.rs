//! Exact Kotlin scenario assertions, using runtime resources or equivalent Rust handles.
use super::*;
use crate::{
    diagnostics::voice::{SessionOutcomes, VoiceDiagnostics},
    storage::Storage,
    websocket::outbound_queue::{OutboundQueue, Output},
};
use axum::extract::ws::Message;
use tokio::{net::UdpSocket, time::timeout};
use tsproto::command::codec::parse;

fn session(registry: &Registry, queue: OutboundQueue) -> Session {
    Session::new(
        registry.clone(),
        Access::new(None, None, Some("127.0.0.1")).unwrap(),
        CancellationToken::new(),
        queue,
        Storage::open(None, None, None),
    )
}

async fn start(
    s: &mut Session,
    udp: &UdpSocket,
    id: &Identity,
    recovery: Option<i64>,
) -> SocketAddr {
    let request = json!({"t":"connect","host":"127.0.0.1","port":udp.local_addr().unwrap().port(),
        "nickname":"resource-fixture","guest":true,"identity":id.export().unwrap(),"expectedUid":id.uid,"recovery":recovery});
    assert_eq!(s.request(&request).await.unwrap()["phase"], "connecting");
    let e = timeout(Duration::from_secs(3), s.next()).await.unwrap();
    s.event(e).await;
    assert!(s.client.is_some());
    // The source port is observed on a real loopback UDP socket; no internet or actual TS.
    let mut bytes = [0u8; 1024];
    timeout(Duration::from_secs(3), udp.recv_from(&mut bytes))
        .await
        .unwrap()
        .unwrap()
        .1
}

#[tokio::test]
async fn session_keeps_only_current_callbacks() {
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let id = Identity::generate().unwrap();
    let registry = Registry::default();
    let mut s = session(&registry, OutboundQueue::default());
    start(&mut s, &udp, &id, None).await;
    let stale = s.handle.lease();
    let lost = s
        .event(SessionEvent::Ts(
            stale,
            Some(Event::Disconnected(End::Network)),
        ))
        .await
        .unwrap();
    assert_eq!(lost["disconnect"]["retryable"], true);
    start(&mut s, &udp, &id, Some(7)).await;
    let active = s.handle.lease();
    assert_ne!(stale, active);
    assert!(
        s.event(SessionEvent::Ts(
            stale,
            Some(Event::Disconnected(End::Lost))
        ))
        .await
        .is_none()
    );
    assert_eq!(s.handle.lease(), active);
    assert!(s.client.is_some());
    // Same owner entry points as the network dispatcher; a companion UDP integration
    // test also checks that actually issuing the join transmits this return_code.
    s.pending_join = Some(PendingJoin {
        code: "recover-7".into(),
        recovery: Some(7),
        deadline: Instant::now() + Duration::from_secs(15),
    });
    s.command(parse("error id=777 return_code=recover-6").unwrap());
    assert_eq!(s.state()["recovery"], 7);
    assert_eq!(s.state()["inputMuted"], true);
    assert!(s.state()["joinError"].is_null());
    s.command(parse("error id=777 return_code=recover-7").unwrap());
    assert_eq!(s.state()["joinError"], "原频道人数已满");
    let left = s.request(&json!({"t":"leave"})).await.unwrap();
    assert_eq!(left["phase"], "idle");
    assert!(left["disconnect"].is_null() && left["recovery"].is_null());
    let req = json!({"t":"connect","host":"127.0.0.1","port":udp.local_addr().unwrap().port(),"guest":true,"identity":id.export().unwrap(),"expectedUid":"different","recovery":8});
    s.request(&req).await;
    let e = timeout(Duration::from_secs(3), s.next()).await.unwrap();
    let refused = s.event(e).await.unwrap();
    assert_eq!(refused["phase"], "idle");
    assert_eq!(refused["recovery"], 8);
    assert_eq!(s.outcomes.stale_results, 1);
    s.close().await;
}

#[tokio::test]
async fn move_event_uses_old_channel_and_snapshot_uses_new_channel() {
    let queue = OutboundQueue::default();
    let mut s = session(&Registry::default(), queue.clone());
    for raw in [
        "channellist cid=1 cpid=0 channel_name=Alpha",
        "channellist cid=2 cpid=0 channel_name=Beta channel_order=1",
        "notifycliententerview clid=10 ctid=1 client_nickname=Guest client_type=0",
        "notifyclientmoved clid=10 ctid=2 reasonid=0",
    ] {
        s.command(parse(raw).unwrap());
    }
    let mut wire = Vec::new();
    for _ in 0..2 {
        let entry = timeout(Duration::from_secs(1), queue.take())
            .await
            .unwrap()
            .unwrap();
        let Output::Message(Message::Text(msg)) = entry.output else {
            panic!("missing event")
        };
        wire.push(serde_json::from_str::<Value>(&msg).unwrap());
    }
    assert_eq!(wire[0]["t"], "serverEvent");
    assert_eq!(wire[0]["ev"], "enter");
    assert_eq!(wire[0]["channel"], "Alpha");
    assert_eq!(wire[1]["t"], "serverEvent");
    assert_eq!(wire[1]["ev"], "move");
    assert_eq!(wire[1]["from"], "Alpha");
    assert_eq!(wire[1]["to"], "Beta");
    let history = s.request(&json!({"t":"events"})).await.unwrap();
    assert_eq!(history["t"], "serverEvents");
    assert_eq!(
        history["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| &v["ev"])
            .collect::<Vec<_>>(),
        vec![&json!("enter"), &json!("move")]
    );
    let state = s.take_snapshot().unwrap();
    let tree = state["tree"].as_array().unwrap();
    let row = |name: &str| tree.iter().find(|c| c["name"] == name).unwrap();
    assert_eq!(row("Alpha")["clients"], json!([]));
    let beta = row("Beta")["clients"].as_array().unwrap();
    assert_eq!(beta.len(), 1);
    assert_eq!(beta[0]["nickname"], "Guest");
    s.close().await;
}

#[tokio::test]
async fn leave_releases_only_connection_and_close_is_idempotent() {
    let reg = Registry::default();
    let mut s = session(&reg, OutboundQueue::default());
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let id = Identity::generate().unwrap();
    let before = start(&mut s, &udp, &id, None).await;
    let (token, avatar) = (
        s.file_token().to_owned(),
        s.handle.avatar_token().to_owned(),
    );
    let old = s.handle.lease();
    let old_files = s.files.clone().unwrap();
    old_files.remember_password(1, "fixture".into());
    for _ in 0..2 {
        s.request(&json!({"t":"leave"})).await;
    }
    assert!(s.files.is_none() && old_files.password(1).is_empty());
    assert!(!reg.current(old));
    assert_eq!(reg.file_session(&token), Some(s.handle.lease()));
    assert_eq!(reg.avatar_session(&avatar), Some(s.handle.lease()));
    assert!(old_files.transfer.list(1, "/", "").await.is_err());
    assert!(old_files.tasks.is_closed() && old_files.tasks.is_empty());
    drop(UdpSocket::bind(before).await.unwrap());
    start(&mut s, &udp, &id, None).await;
    let next = s.handle.lease();
    let next_files = s.files.clone().unwrap();
    assert!(
        s.event(SessionEvent::Ts(old, Some(Event::Disconnected(End::Lost))))
            .await
            .is_none()
    );
    assert_eq!(next, s.handle.lease());
    assert!(!next_files.transfer.token().is_cancelled());
    for _ in 0..2 {
        s.close().await;
    }
    assert!(reg.file_session(&token).is_none() && reg.avatar_session(&avatar).is_none());
    assert!(s.files.is_none() && s.closed && s.cancel.is_cancelled());
    assert!(next_files.tasks.is_closed() && next_files.tasks.is_empty());
    assert!(!reg.current(s.handle.lease()));
    assert!(
        s.request(
            &json!({"t":"connect","host":"127.0.0.1","port":udp.local_addr().unwrap().port()})
        )
        .await
        .is_none()
    );
    assert!(s.preparing.is_none() && s.client.is_none());
}

#[tokio::test]
async fn short_loopback_connect_close_resource_sample() {
    let reg = Registry::default();
    let id = Identity::generate().unwrap();
    let mut sessions = Vec::new();
    let baseline = reg.active();
    let initial_global = reg.file_global().available_permits();
    for _ in 0..3 {
        let mut s = session(&reg, OutboundQueue::default());
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let src = start(&mut s, &udp, &id, None).await;
        let files = s.files.as_ref().unwrap().clone();
        // Runtime uses Tokio instead of two reserved Java threads/session. Exercise
        // two owned cancellable business jobs, and check both really ran and exited.
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        for _ in 0..2 {
            let cancel = files.transfer.token();
            let tx = tx.clone();
            files.tasks.spawn(async move {
                tx.send(()).await.unwrap();
                cancel.cancelled().await;
            });
        }
        for _ in 0..2 {
            timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap();
        }
        sessions.push((s, udp, src, files));
    }
    assert_eq!(reg.active(), baseline + 3);
    assert_eq!(
        sessions
            .iter()
            .filter(|(s, _, _, _)| s.client.is_some())
            .count(),
        3
    );
    assert_eq!(
        sessions
            .iter()
            .map(|(_, _, _, f)| f.tasks.len())
            .sum::<usize>(),
        6
    );
    for (s, _, _, _) in &mut sessions {
        s.close().await;
        s.close().await;
    }
    let mut rebound = Vec::new();
    for (s, _, addr, files) in &sessions {
        assert!(s.closed && s.cancel.is_cancelled() && s.preparing.is_none() && s.client.is_none());
        assert!(
            s.events.is_none()
                && s.files.is_none()
                && s.operation_count() == 0
                && s.pending_join.is_none()
        );
        assert!(files.tasks.is_closed() && files.tasks.is_empty());
        assert_eq!(files.transfer.active(), 0);
        assert_eq!(files.transfer.pending(), 0);
        assert!(files.transfer.token().is_cancelled());
        rebound.push(UdpSocket::bind(addr).await.unwrap());
    }
    assert_eq!(reg.active(), baseline);
    assert_eq!(initial_global, reg.file_global().available_permits());
    println!(
        "resources sessions 0 -> 3 -> 0; live UDP 0 -> 3 -> 0, rebound {}; owned jobs 0 -> 6 -> 0",
        rebound.len()
    );
}

#[test]
fn aggregate_metrics_record_without_public_endpoint() {
    let agg = VoiceDiagnostics::default();
    let q = OutboundQueue::new(1);
    assert_eq!(q.control(Message::Text("control".into())), Offer::Accepted);
    assert_eq!(q.control(Message::Text("overflow".into())), Offer::Slow);
    let before = agg.totals();
    agg.record(
        Default::default(),
        q.stats(),
        0,
        0,
        SessionOutcomes {
            timeouts: 2,
            stale_results: 3,
            release_failures: 1,
        },
    );
    let after = agg.totals();
    assert_eq!(
        after.downlink.protected_failures,
        before.downlink.protected_failures + 1
    );
    assert_eq!(
        after.downlink.slow_disconnects,
        before.downlink.slow_disconnects + 1
    );
    assert_eq!(after.outcomes.timeouts, before.outcomes.timeouts + 2);
    assert_eq!(
        after.outcomes.stale_results,
        before.outcomes.stale_results + 3
    );
    assert_eq!(
        after.outcomes.release_failures,
        before.outcomes.release_failures + 1
    );
}
