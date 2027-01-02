mod common;
use common::Running;
use futures_util::{SinkExt, StreamExt};
use gateway::diagnostics::health::check_gateway_health;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_tungstenite::{accept_async, tungstenite::Message};

#[tokio::test]
async fn actual_business_probe_with_and_without_token() {
    for token in [None, Some("test-token")] {
        let app = Running::start(token, None, "missing-dist".into()).await;
        assert!(check_gateway_health(&app.ws_url(), token, Duration::from_secs(3)).await);
        if token.is_some() {
            assert!(
                !check_gateway_health(&app.ws_url(), Some("bad"), Duration::from_secs(2)).await
            );
        }
        app.stop().await;
    }
}

#[tokio::test]
async fn wrong_business_response_fails_even_when_transport_works() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/ws", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        let _ = ws.next().await;
        ws.send(Message::Text(
            json!({"t":"pong","v":"wrong"}).to_string().into(),
        ))
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
    });
    assert!(!check_gateway_health(&url, None, Duration::from_millis(150)).await);
    task.abort();
}

#[tokio::test]
async fn fragmented_pong_and_three_distinct_probes() {
    use tokio_tungstenite::tungstenite::protocol::frame::{
        Frame,
        coding::{Data, OpCode},
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/ws", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let mut ids = std::collections::HashSet::new();
        for _ in 0..3 {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let Message::Text(text) = ws.next().await.unwrap().unwrap() else {
                panic!("ping")
            };
            let ping: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(ping["t"], "ping");
            assert!(ids.insert(ping["v"].as_str().unwrap().to_owned()));
            let v = json!({"t":"pong","v":ping["v"]}).to_string().into_bytes();
            let (first, second) = v.split_at(8);
            ws.send(Message::Frame(Frame::message(
                first.to_vec(),
                OpCode::Data(Data::Text),
                false,
            )))
            .await
            .unwrap();
            ws.send(Message::Frame(Frame::message(
                second.to_vec(),
                OpCode::Data(Data::Continue),
                true,
            )))
            .await
            .unwrap();
            if let Some(Ok(Message::Close(_))) = ws.next().await {
                let _ = ws.flush().await;
            } else {
                panic!("close");
            }
        }
        assert_eq!(ids.len(), 3);
    });
    assert!(check_gateway_health(&url, None, Duration::from_secs(3)).await);
    task.await.unwrap();
}

// Mirrors all modes in Kotlin HealthProbeRegressionTest.httpHealthyButWsNotHealthy.
#[tokio::test]
async fn http_healthy_but_ws_wrong_none_close_or_second_probe_failure() {
    use axum::{
        Router,
        extract::{
            State, WebSocketUpgrade,
            ws::{Message as AxMessage, WebSocket},
        },
        routing::get,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    async fn handle(mut socket: WebSocket, mode: &'static str, index: usize) {
        while let Some(Ok(message)) = socket.recv().await {
            match message {
                AxMessage::Text(text) => {
                    let ping: Value = serde_json::from_str(&text).unwrap();
                    if ping["t"] != "ping" {
                        continue;
                    }
                    if mode == "close" {
                        let _ = socket.send(AxMessage::Close(None)).await;
                        return;
                    }
                    if mode == "none" || mode == "secondFails" && index == 2 {
                        continue;
                    }
                    let reply = if mode == "wrong" {
                        json!({"t":"pong","v":"wrong"})
                    } else {
                        json!({"t":"pong","v":ping["v"]})
                    };
                    if socket
                        .send(AxMessage::Text(reply.to_string().into()))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                AxMessage::Close(_) => {
                    let _ = socket.flush().await;
                    return;
                }
                _ => {}
            }
        }
    }
    for mode in ["wrong", "none", "close", "secondFails"] {
        let count = Arc::new(AtomicUsize::new(0));
        let router = Router::new()
            .route("/healthz", get(|| async { "ok" }))
            .route(
                "/ws",
                get(
                    move |State(count): State<Arc<AtomicUsize>>, ws: WebSocketUpgrade| async move {
                        let index = count.fetch_add(1, Ordering::SeqCst) + 1;
                        ws.on_upgrade(move |s| handle(s, mode, index))
                    },
                ),
            )
            .with_state(count.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        stream
            .write_all(
                format!("GET /healthz HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .unwrap();
        let mut buf = String::new();
        stream.read_to_string(&mut buf).await.unwrap();
        assert!(buf.starts_with("HTTP/1.1 200") && buf.ends_with("ok"));
        assert!(
            !check_gateway_health(
                &format!("ws://{address}/ws"),
                None,
                Duration::from_millis(400)
            )
            .await,
            "{mode}"
        );
        let seen = count.load(Ordering::SeqCst);
        assert!(seen >= 1, "{mode}");
        if mode == "secondFails" {
            assert_eq!(seen, 2);
        }
        task.abort();
    }
}
