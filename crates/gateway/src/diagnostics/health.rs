use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::timeout;
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

static NEXT: AtomicU64 = AtomicU64::new(0);

pub async fn check_gateway_health(uri: &str, token: Option<&str>, deadline: Duration) -> bool {
    timeout(deadline, async {
        for _ in 0..3 {
            if probe(uri, token).await.is_err() {
                return false;
            }
        }
        true
    })
    .await
    .unwrap_or(false)
}

async fn probe(uri: &str, token: Option<&str>) -> Result<(), ()> {
    let cfg = WebSocketConfig::default()
        .max_message_size(Some(65536))
        .max_frame_size(Some(65536));
    let (mut ws, _) = connect_async_with_config(uri, Some(cfg), false)
        .await
        .map_err(|_| ())?;
    if let Some(token) = token.filter(|s| !s.trim().is_empty()) {
        ws.send(Message::Text(
            json!({"t":"auth","token":token}).to_string().into(),
        ))
        .await
        .map_err(|_| ())?;
        loop {
            let Some(Ok(m)) = ws.next().await else {
                return Err(());
            };
            match m {
                Message::Text(text) => {
                    let value: Value = serde_json::from_str(&text).map_err(|_| ())?;
                    match value.get("t").and_then(Value::as_str) {
                        Some("ready") => break,
                        Some("error" | "authError") => return Err(()),
                        _ => {}
                    }
                }
                Message::Close(_) => return Err(()),
                _ => {}
            }
        }
    }
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let id = format!(
        "{}-{timestamp}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    ws.send(Message::Text(json!({"t":"ping","v":id}).to_string().into()))
        .await
        .map_err(|_| ())?;
    loop {
        let Some(Ok(m)) = ws.next().await else {
            return Err(());
        };
        match m {
            Message::Text(text) => {
                let value: Value = serde_json::from_str(&text).map_err(|_| ())?;
                if value.get("t").and_then(Value::as_str) == Some("pong")
                    && value.get("v").and_then(Value::as_str) == Some(id.as_str())
                {
                    break;
                }
            }
            Message::Close(_) => return Err(()),
            _ => {}
        }
    }
    ws.close(None).await.map_err(|_| ())?;
    while let Some(message) = ws.next().await {
        if matches!(message, Ok(Message::Close(_))) {
            return Ok(());
        }
        if message.is_err() {
            return Err(());
        }
    }
    Err(())
}
