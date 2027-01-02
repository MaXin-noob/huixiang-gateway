use crate::{security::client_ip, state::AppState};
use axum::{
    extract::{
        ConnectInfo, State, WebSocketUpgrade,
        ws::{CloseFrame, Message, WebSocket},
    },
    http::HeaderMap,
    response::Response,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{net::SocketAddr, time::Duration};
use tokio::time::{Instant, interval_at, timeout};

pub const MAX_FRAME: usize = 64 * 1024;
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(5);
const PING_PERIOD: Duration = Duration::from_secs(20);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);

pub async fn upgrade(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let allowed = state.access.origin_allowed(&headers);
    let ip = client_ip(peer.ip(), &headers);
    let remembered = crate::account::routes::remember_id(&headers).map(str::to_owned);
    let tracked = state.connections.token();
    ws.max_frame_size(MAX_FRAME)
        .max_message_size(MAX_FRAME)
        .on_upgrade(move |socket| async move {
            let _tracked = tracked;
            session(socket, state, ip, allowed, remembered).await;
        })
}

async fn session(
    mut socket: WebSocket,
    state: AppState,
    ip: std::net::IpAddr,
    allowed: bool,
    remembered: Option<String>,
) {
    if !allowed {
        close(&mut socket, 1008, "origin not allowed").await;
        return;
    }
    if state.shutdown.is_cancelled() {
        close(&mut socket, 1001, "gateway shutting down").await;
        return;
    }
    let Some(_lease) = state.limiter.acquire(ip) else {
        close(&mut socket, 1013, "too many connections").await;
        return;
    };
    if state.access.token_required() {
        let first = tokio::select! {
            _ = state.shutdown.cancelled() => {
                close(&mut socket, 1001, "gateway shutting down").await;
                return;
            }
            result = timeout(AUTH_TIMEOUT, socket.recv()) => result,
        };
        let authorized = matches!(first, Ok(Some(Ok(Message::Text(ref text)))) if
            serde_json::from_str::<Value>(text).ok().is_some_and(|value|
                value.get("t").and_then(Value::as_str) == Some("auth")
                && state.access.token_matches(value.get("token").and_then(Value::as_str))));
        if !authorized {
            close(&mut socket, 1008, "unauthorized").await;
            return;
        }
        if !send(&mut socket, Message::Text(r#"{"t":"ready"}"#.into())).await {
            return;
        }
    }
    let outbound = super::outbound_queue::OutboundQueue::default();
    let done = tokio_util::sync::CancellationToken::new();
    let (sink, mut reader) = socket.split();
    let mut writer = tokio::spawn(super::outbound_pump::run(
        sink,
        outbound.clone(),
        done.clone(),
    ));
    let mut session = crate::session::Session::new(
        state.sessions.clone(),
        state.access.clone(),
        state.shutdown.child_token(),
        outbound.clone(),
        state.storage.clone(),
    );
    let account = state.accounts.register(
        session.file_token(),
        outbound.clone(),
        state.storage.clone(),
        state.connections.clone(),
    );
    session.rtc = state.rtc.clone();
    session.account = Some(account.clone());
    if let Some(id) = remembered
        && let Some(a) = state.accounts.get(&id)
    {
        account.start(None, Some((id, a)))
    }
    let mut snapshots = tokio::time::interval(Duration::from_millis(120));
    snapshots.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_rx = Instant::now();
    let mut ping = interval_at(last_rx + PING_PERIOD, PING_PERIOD);
    use super::outbound_queue::Offer;
    loop {
        tokio::select! {
            _ = done.cancelled() => {break;}
            _ = state.shutdown.cancelled() => {
                outbound.finish(Some(Message::Close(Some(CloseFrame{code:1001,reason:"gateway shutting down".into()}))));
                break;
            }
            _ = tokio::time::sleep_until(last_rx + IDLE_TIMEOUT) => {
                outbound.finish(Some(Message::Close(Some(CloseFrame{code:1001,reason:"timeout".into()}))));
                break;
            }
            _ = ping.tick() => {
                if outbound.control(Message::Ping(Default::default()))!=Offer::Accepted{break;}
            }
            _ = snapshots.tick() => {
                session.expire();
                if let Some(v) = session.take_snapshot() && outbound.control(Message::Text(v.to_string().into()))!=Offer::Accepted{break;}
            }
            event = session.next() => {
                if let Some(v) = session.event(event).await && outbound.control(Message::Text(v.to_string().into()))!=Offer::Accepted{break;}
            }
            received = reader.next() => {
                let Some(Ok(message)) = received else {outbound.abort();break;};
                last_rx = Instant::now();
                match message {
                    Message::Text(text) => {
                        if let Ok(value) = serde_json::from_str::<Value>(&text) {
                            if value.get("t").and_then(Value::as_str) == Some("ping") {
                                let pong = json!({"t":"pong","v":value.get("v").cloned().unwrap_or(Value::Null),"recovery":true});
                                if outbound.control(Message::Text(pong.to_string().into()))!=Offer::Accepted{break;}
                            } else if value["t"]=="account"{ account.request(&value);
                            } else if value["t"]=="cloud"{ crate::account::matrix::Controller::request(&account,&value);
                            } else if let Some(v) = session.request(&value).await && outbound.control(Message::Text(v.to_string().into()))!=Offer::Accepted{break;}
                        }
                    }
                    Message::Close(_) => {outbound.finish(None);break;}
                    Message::Ping(_) => {if outbound.flush()!=Offer::Accepted{break;}}
                    Message::Binary(bytes)=>session.voice(bytes),
                    _ => {}
                }
            }
        }
    }
    account.close().await;
    session.close().await;
    // If the queue is not already finishing/closed, close it without retaining any data.
    if tokio::time::timeout(Duration::from_secs(2), &mut writer)
        .await
        .is_err()
    {
        outbound.abort();
        writer.abort();
        let _ = writer.await;
    }
    outbound.abort();
    let (up, invalid, disconnected) = session.voice_stats();
    let down = outbound.stats();
    state
        .voice_diagnostics
        .record(up, down, invalid, disconnected, session.outcomes);
    tracing::debug!(
        uplink_received = up.received,
        uplink_sent = up.sent,
        downlink_received = down.voice_received,
        downlink_written = down.voice_written,
        capacity_drops = down.capacity_drops,
        expired_drops = down.expired_drops,
        slow_disconnects = down.slow_disconnects,
        "voice session totals"
    );
}

async fn send(socket: &mut WebSocket, message: Message) -> bool {
    matches!(
        timeout(WRITE_TIMEOUT, socket.send(message)).await,
        Ok(Ok(()))
    )
}
async fn close(socket: &mut WebSocket, code: u16, reason: &'static str) {
    let _ = send(
        socket,
        Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        })),
    )
    .await;
}
