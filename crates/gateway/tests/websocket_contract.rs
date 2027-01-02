mod common;
use common::Running;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::time::{Duration, timeout};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::Message};

type Peer = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

async fn text(peer: &mut Peer, value: Value) {
    peer.send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}
async fn next(peer: &mut Peer) -> Message {
    timeout(Duration::from_secs(7), peer.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}
async fn next_json(peer: &mut Peer) -> Value {
    let Message::Text(value) = next(peer).await else {
        panic!("expected JSON");
    };
    serde_json::from_str(&value).unwrap()
}
async fn close_code(peer: &mut Peer) -> u16 {
    let Message::Close(Some(frame)) = next(peer).await else {
        panic!("expected close");
    };
    frame.code.into()
}
async fn authorize(peer: &mut Peer) {
    text(peer, json!({"t":"auth","token":"test-token"})).await;
    assert_eq!(next_json(peer).await, json!({"t":"ready"}));
}
async fn await_count(app: &Running, expected: usize) {
    timeout(Duration::from_secs(3), async {
        while app.state.limiter.active() != expected {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn auth_unknown_ping_origin_and_limit() {
    let app = Running::start(Some("test-token"), None, "missing-dist".into()).await;
    let mut bad = app.ws(None, None).await;
    text(&mut bad, json!({"t":"auth","token":"wrong"})).await;
    assert_eq!(close_code(&mut bad).await, 1008);
    let mut blocked = app.ws(Some("https://untrusted.invalid"), None).await;
    assert_eq!(close_code(&mut blocked).await, 1008);
    let mut a = app.ws(None, None).await;
    authorize(&mut a).await;
    a.send(Message::Text("bad json".into())).await.unwrap();
    text(&mut a, json!({"t":"unknown"})).await;
    a.send(Message::Binary(vec![1, 99, 12].into()))
        .await
        .unwrap();
    text(&mut a, json!({"t":"ping","v":"probe"})).await;
    assert_eq!(
        next_json(&mut a).await,
        json!({"t":"pong","v":"probe","recovery":true})
    );
    text(&mut a, json!({"t":"leave"})).await;
    let snapshot = next_json(&mut a).await;
    assert_eq!(snapshot["phase"], "idle");
    let file_token = snapshot["fileToken"].as_str().unwrap().to_owned();
    let avatar_token = snapshot["avatarToken"].as_str().unwrap().to_owned();
    assert!(app.state.sessions.file_session(&file_token).is_some());
    assert!(app.state.sessions.avatar_session(&avatar_token).is_some());
    assert!(app.state.sessions.file_connection(&file_token).is_none());
    let mut peers = Vec::new();
    for _ in 0..3 {
        let mut p = app.ws(None, None).await;
        authorize(&mut p).await;
        peers.push(p);
    }
    await_count(&app, 4).await;
    let mut overflow = app.ws(None, None).await;
    assert_eq!(close_code(&mut overflow).await, 1013);
    a.close(None).await.unwrap();
    await_count(&app, 3).await;
    assert!(app.state.sessions.file_session(&file_token).is_none());
    assert!(app.state.sessions.avatar_session(&avatar_token).is_none());
    let mut replacement = app.ws(None, None).await;
    authorize(&mut replacement).await;
    let mut other_ip = app.ws(None, Some("203.0.113.20")).await;
    authorize(&mut other_ip).await;
    text(&mut other_ip, json!({"t":"ping","v":{"n":1}})).await;
    assert_eq!(
        next_json(&mut other_ip).await,
        json!({"t":"pong","v":{"n":1},"recovery":true})
    );
    drop(peers);
    drop(replacement);
    drop(other_ip);
    app.stop().await;
}

#[tokio::test]
async fn no_token_ping_and_shutdown_release_even_with_active_socket() {
    let app = Running::start(None, Some("https://trusted.invalid"), "missing-dist".into()).await;
    let mut peer = app.ws(Some("https://trusted.invalid"), None).await;
    text(&mut peer, json!({"t":"ping"})).await;
    assert_eq!(
        next_json(&mut peer).await,
        json!({"t":"pong","v":null,"recovery":true})
    );
    await_count(&app, 1).await;
    let shutdown = app.state.shutdown.clone();
    shutdown.cancel();
    assert_eq!(close_code(&mut peer).await, 1001);
    app.stop().await;
}

#[tokio::test]
async fn auth_timeout_and_busy_socket_release() {
    let app = Running::start(Some("test-token"), None, "missing-dist".into()).await;
    let mut peer = app.ws(None, None).await;
    assert_eq!(close_code(&mut peer).await, 1008);
    await_count(&app, 0).await;
    let mut peer = app.ws(None, None).await;
    authorize(&mut peer).await;
    peer.send(Message::Binary(vec![0; 65537].into()))
        .await
        .unwrap();
    // Reject the oversized frame (close or transport termination); quota must be released.
    let ended = timeout(Duration::from_secs(4), peer.next()).await.unwrap();
    assert!(!matches!(
        ended,
        Some(Ok(Message::Text(_) | Message::Binary(_)))
    ));
    await_count(&app, 0).await;
    app.stop().await;
}
