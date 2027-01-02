//! Local UDP mock + actual WebSocket entry point; never reaches a real TS host.
use futures_util::{SinkExt, StreamExt};
use gateway::{app, security::Access, state::AppState};
use serde_json::{Value, json};
use std::{net::SocketAddr, time::Duration};
use tokio::{
    net::{TcpListener, UdpSocket},
    time::timeout,
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};
use tsproto::{
    command::codec,
    handshake::{crypto, identity::Identity},
    transport::{
        fragment::Assembler,
        packet::{PacketType as P, UNENCRYPTED},
        reliable::Part,
    },
};
type Ws = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
#[path = "common/ts_peer.rs"]
mod ts_peer;
use ts_peer::Mock;
struct Server {
    ws: Ws,
    state: AppState,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
}
impl Server {
    async fn start(allowed: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = AppState::new(
            Access::new(None, None, allowed.then_some("127.0.0.1")).unwrap(),
            "missing-dist".into(),
        );
        let task = tokio::spawn(app::serve(listener, state.clone()));
        let (ws, _) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
        Self { ws, state, task }
    }
    async fn send(&mut self, v: Value) {
        self.ws
            .send(Message::Text(v.to_string().into()))
            .await
            .unwrap()
    }
    async fn wait(&mut self, condition: impl Fn(&Value) -> bool) -> Value {
        timeout(Duration::from_secs(8), async {
            loop {
                let msg = self.ws.next().await.unwrap().unwrap();
                if let Message::Text(s) = msg {
                    let v: Value = serde_json::from_str(&s).unwrap();
                    if condition(&v) {
                        return v;
                    }
                }
            }
        })
        .await
        .unwrap()
    }
    async fn close(mut self) {
        self.ws.close(None).await.unwrap();
        self.state.shutdown.cancel();
        timeout(Duration::from_secs(4), self.task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(self.state.sessions.active(), 0);
        assert_eq!(self.state.limiter.active(), 0);
    }
}
fn request(addr: SocketAddr) -> Value {
    json!({"t":"connect","host":addr.ip().to_string(),"port":addr.port(),"nickname":"guest","password":"synthetic","channel":"Lobby","channelPassword":"test","guest":true})
}

#[tokio::test]
async fn guest_login_channel_tree_and_leave() {
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = udp.local_addr().unwrap();
    let mock = tokio::spawn(async move {
        let mut m = Mock::start(udp).await;
        let cmd = m.handshake().await;
        assert_eq!(cmd.get("client_nickname"), Some("guest"));
        assert_eq!(
            cmd.get("client_server_password"),
            Some(crypto::hash_password("synthetic").as_str())
        );
        assert_eq!(cmd.get("client_default_channel"), Some("Lobby"));
        assert_eq!(
            cmd.get("client_default_channel_password"),
            Some(crypto::hash_password("test").as_str())
        );
        assert!(cmd.get("hwid").is_some());
        m.connected("Synthetic").await;
        m.until_disconnect().await;
    });
    let mut s = Server::start(true).await;
    s.send(request(addr)).await;
    let connecting = s.wait(|v| v["phase"] == "connecting").await;
    assert_eq!(connecting["ownId"], 0);
    let identity = s.wait(|v| v["t"] == "identity").await;
    let identity = Identity::import(identity["v"].as_str().unwrap()).unwrap();
    assert!(identity.security_level() >= 8);
    let state = s
        .wait(|v| {
            v["phase"] == "connected"
                && v["ownChannel"] == 1
                && v["tree"].as_array().is_some_and(|a| a.len() == 2)
        })
        .await;
    assert_eq!(state["voiceUid"], identity.uid);
    assert_eq!(state["ownId"], 7);
    assert_eq!(state["serverName"], "Synthetic");
    assert_eq!(state["clientCount"], 2);
    assert_eq!(state["tree"][0]["name"], "Lobby");
    assert_eq!(state["tree"][0]["children"][0]["name"], "Child");
    assert_eq!(state["tree"][0]["clients"][0]["nickname"], "guest");
    assert_eq!(state["server"]["passwordRequired"], true);
    assert_eq!(state["tree"][1]["id"], 3);
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/websocket/session.json"
    ))
    .unwrap();
    let keys = fixture["samples"]["state_idle_keys"].as_array().unwrap();
    assert_eq!(state.as_object().unwrap().len(), keys.len());
    for k in keys {
        assert!(state.get(k.as_str().unwrap()).is_some());
    }
    assert_eq!(s.state.sessions.active(), 1);
    s.send(json!({"t":"leave"})).await;
    let idle = s.wait(|v| v["phase"] == "idle").await;
    assert_eq!(idle["tree"], json!([]));
    assert_eq!(idle["voiceUid"], Value::Null);
    assert_eq!(idle["disconnect"], Value::Null);
    assert_eq!(idle["fileToken"], state["fileToken"]);
    mock.await.unwrap();
    s.close().await;
}

#[tokio::test]
async fn recovery_preserves_uid_refusal_and_mute() {
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = udp.local_addr().unwrap();
    let mock = tokio::spawn(async move {
        let mut m = Mock::start(udp).await;
        m.handshake().await;
        m.cmd("error id=521 msg=clone").await;
    });
    let mut s = Server::start(true).await;
    let identity = Identity::generate().unwrap();
    let mut v = request(addr);
    v["identity"] = json!(identity.export().unwrap());
    v["expectedUid"] = json!(identity.uid);
    v["recovery"] = json!(33);
    s.send(v).await;
    let connecting = s.wait(|v| v["phase"] == "connecting").await;
    assert_eq!(connecting["inputMuted"], true);
    let got = s.wait(|v| v["t"] == "identity").await;
    assert_eq!(
        Identity::import(got["v"].as_str().unwrap()).unwrap().uid,
        identity.uid
    );
    let idle = s.wait(|v| v["phase"] == "idle").await;
    assert_eq!(idle["recovery"], 33);
    assert_eq!(
        idle["disconnect"],
        json!({"reason":"REFUSED","refusal":"521","retryable":true})
    );
    mock.await.unwrap();
    s.close().await;
}
#[tokio::test]
async fn refused_password_not_retryable_and_no_internal_access() {
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = udp.local_addr().unwrap();
    let mut s = Server::start(false).await;
    s.send(request(addr)).await;
    let idle = s.wait(|v| v["phase"] == "idle").await;
    assert_eq!(idle["error"], "这个服务器地址不被允许");
    let mut b = [0; 1];
    assert!(
        timeout(Duration::from_millis(150), udp.recv_from(&mut b))
            .await
            .is_err()
    );
    s.close().await;
    let mock = tokio::spawn(async move {
        let mut m = Mock::start(udp).await;
        m.handshake().await;
        m.cmd("error id=520 msg=invalid").await;
    });
    let mut s = Server::start(true).await;
    s.send(request(addr)).await;
    let idle = s.wait(|v| v["phase"] == "idle").await;
    assert_eq!(
        idle["disconnect"],
        json!({"reason":"REFUSED","refusal":"520","retryable":false})
    );
    mock.await.unwrap();
    s.close().await;
}
#[tokio::test]
async fn stale_connection_cannot_overwrite_replacement_and_identity_mismatch_is_local() {
    let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let aa = a.local_addr().unwrap();
    let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let ba = b.local_addr().unwrap();
    let mut s = Server::start(true).await;
    s.send(request(aa)).await;
    let mut a = Mock::start(a).await;
    let mut r = request(ba);
    r["nickname"] = json!("second");
    s.send(r).await;
    let mock = tokio::spawn(async move {
        let mut m = Mock::start(b).await;
        let c = m.handshake().await;
        assert_eq!(c.get("client_nickname"), Some("second"));
        m.connected("New").await;
        m.until_disconnect().await;
    });
    let state = s
        .wait(|v| v["phase"] == "connected" && v["serverName"] == "New" && v["ownChannel"] == 1)
        .await;
    assert_eq!(state["nickname"], "second");
    // Only test a late packet after the replacement state proves the old socket was retired.
    a.packet(P::Init, 101, UNENCRYPTED, &[1; 21]).await;
    let identity = Identity::generate().unwrap();
    let mut invalid = request(aa);
    invalid["identity"] = json!(identity.export().unwrap());
    invalid["expectedUid"] = json!("wrong");
    invalid["recovery"] = json!(99);
    s.send(invalid).await;
    let idle = s.wait(|v| v["phase"] == "idle").await;
    assert_eq!(idle["error"], "原身份不可用，请重新登录");
    assert_eq!(idle["tree"], json!([]));
    let mut buf = [0; 4096];
    assert!(!matches!(
        timeout(Duration::from_millis(150), a.udp.recv_from(&mut buf)).await,
        Ok(Ok(_))
    ));
    mock.await.unwrap();
    s.close().await;
}
#[test]
fn lease_generation_and_registry_cleanup() {
    let r = gateway::session::registry::Registry::default();
    let mut h = r.register();
    let first = h.lease();
    assert!(r.current(first));
    h.invalidate();
    let second = h.lease();
    assert!(!r.current(first));
    assert!(r.current(second));
    drop(h);
    assert!(!r.current(second));
    assert_eq!(r.active(), 0);
}

async fn normalized_fixture(mut ws: Ws, auth: bool) -> Value {
    if auth {
        ws.send(Message::Text(
            json!({"t":"auth","token":"stage4-fixture-token"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        timeout(Duration::from_secs(5), async {
            loop {
                if let Message::Text(t) = ws.next().await.unwrap().unwrap()
                    && serde_json::from_str::<Value>(&t).unwrap()["t"] == "ready"
                {
                    break;
                }
            }
        })
        .await
        .unwrap();
    }
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = udp.local_addr().unwrap();
    let mock = tokio::spawn(async move {
        let mut m = Mock::start(udp).await;
        let c = m.handshake().await;
        assert_eq!(c.get("client_nickname"), Some("guest"));
        m.connected("Synthetic").await;
        m.until_disconnect().await;
    });
    let mut scalar = [0; 32];
    scalar[31] = 1;
    let id = Identity::from_scalar(&scalar, 42).unwrap();
    let mut v = request(addr);
    v["identity"] = json!(id.export().unwrap());
    ws.send(Message::Text(v.to_string().into())).await.unwrap();
    let mut state = timeout(Duration::from_secs(8), async {
        loop {
            if let Message::Text(t) = ws.next().await.unwrap().unwrap() {
                let v: Value = serde_json::from_str(&t).unwrap();
                if v["phase"] == "connected"
                    && v["ownChannel"] == 1
                    && v["tree"][0]["clients"][0]["badges"][0] == 42
                {
                    return v;
                }
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(state["voiceUid"], id.uid);
    assert!(!state.to_string().contains("synthetic-secret"));
    ws.send(Message::Text(json!({"t":"leave"}).to_string().into()))
        .await
        .unwrap();
    mock.await.unwrap();
    ws.close(None).await.unwrap();
    for key in ["fileToken", "avatarToken", "address"] {
        state.as_object_mut().unwrap().remove(key);
    }
    state
}
#[tokio::test]
async fn local_rust_snapshot_and_optional_kotlin_wire_parity() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = AppState::new(
        Access::new(None, None, Some("127.0.0.1")).unwrap(),
        "missing-dist".into(),
    );
    let task = tokio::spawn(app::serve(listener, state.clone()));
    let (ws, _) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
    let rust = normalized_fixture(ws, false).await;
    assert_eq!(
        rust["tree"][0]["clients"][0]["serverGroups"],
        json!(["Guest"])
    );
    if let Ok(port) = std::env::var("KOTLIN_FIXTURE_PORT") {
        let port: u16 = port.parse().unwrap();
        let (ws, _) = connect_async(format!("ws://127.0.0.1:{port}/ws"))
            .await
            .unwrap();
        let kotlin = normalized_fixture(ws, true).await;
        assert_eq!(kotlin, rust);
        println!("KOTLIN_RUST_FULL_STATE_PARITY=PASS");
    }
    if let Ok(bundle) = std::env::var("STAGE4_FRONTEND_BUNDLE") {
        actual_frontend_fixture(addr, bundle.clone()).await;
        actual_frontend_voice_fixture(addr, bundle).await;
    }
    state.shutdown.cancel();
    timeout(Duration::from_secs(4), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(state.sessions.active(), 0);
}

async fn actual_frontend_fixture(gateway: SocketAddr, bundle: String) {
    let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let aa = a.local_addr().unwrap();
    let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let ba = b.local_addr().unwrap();
    let first = tokio::spawn(async move {
        let mut m = Mock::start(a).await;
        m.handshake().await;
        m.connected("Before").await;
        loop {
            let p = m.recv().await;
            match p.header.kind {
                P::Command => m.ack(p.header.packet_id).await,
                P::Ping => {
                    m.packet(P::Pong, 0, UNENCRYPTED, &p.header.packet_id.to_be_bytes())
                        .await;
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    m.cmd("notifyclientleftview clid=7 reasonid=11 reasonmsg=fixture")
                        .await;
                    return;
                }
                _ => {}
            }
        }
    });
    let second = tokio::spawn(async move {
        let mut m = Mock::start(b).await;
        m.handshake().await;
        m.connected("After").await;
        m.until_disconnect().await;
    });
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/compatibility/frontend-session.mjs");
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new("node")
            .arg(script)
            .arg(bundle)
            .arg(gateway.port().to_string())
            .arg(aa.port().to_string())
            .arg(ba.port().to_string())
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("ACTUAL_FRONTEND_GATEWAY_RECOVERY=PASS"));
    println!("{stdout}");
    first.await.unwrap();
    second.await.unwrap();
}

#[tokio::test]
async fn recovery_join_rejects_stale_result_and_reports_current_refusal() {
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = udp.local_addr().unwrap();
    let (allow, gate) = tokio::sync::oneshot::channel();
    let mock = tokio::spawn(async move {
        let mut m = Mock::start(udp).await;
        m.handshake().await;
        m.connected("Recovery").await;
        loop {
            let p = m.recv().await;
            if p.header.kind == P::Command {
                m.ack(p.header.packet_id).await;
                let c = codec::parse(std::str::from_utf8(&p.body).unwrap()).unwrap();
                if c.name == "clientmove" {
                    assert_eq!(c.get("return_code"), Some("recover-7"));
                    assert_eq!(c.get("cid"), Some("2"));
                    assert_eq!(
                        c.get("cpw"),
                        Some(crypto::hash_password("fixture").as_str())
                    );
                    m.cmd("error id=777 return_code=recover-6").await;
                    m.cmd("notifyclientupdated clid=7 client_away=1").await;
                    gate.await.unwrap();
                    m.cmd("error id=777 return_code=recover-7").await;
                    break;
                }
            }
        }
        m.until_disconnect().await;
    });
    let mut s = Server::start(true).await;
    let identity = Identity::generate().unwrap();
    let mut v = request(addr);
    v["identity"] = json!(identity.export().unwrap());
    v["expectedUid"] = json!(identity.uid);
    v["recovery"] = json!(7);
    s.send(v).await;
    s.wait(|v| v["phase"] == "connected" && v["ownChannel"] == 1)
        .await;
    s.send(json!({"t":"join","cid":3,"recovery":6})).await;
    s.send(json!({"t":"join","cid":2,"password":"fixture","recovery":7}))
        .await;
    let state = s
        .wait(|v| v["phase"] == "connected" && v["away"] == true)
        .await;
    assert_eq!(state["joinError"], Value::Null);
    allow.send(()).unwrap();
    let state = s.wait(|v| v["joinError"] == "原频道人数已满").await;
    assert_eq!(state["recovery"], 7);
    s.send(json!({"t":"leave"})).await;
    let idle = s.wait(|v| v["phase"] == "idle").await;
    assert!(
        idle["joinError"].is_null() && idle["recovery"].is_null() && idle["disconnect"].is_null()
    );
    mock.await.unwrap();
    s.close().await;
}

fn opus_frames(codec: u8) -> Vec<Vec<u8>> {
    let data: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/websocket/synthetic-opus.json"
    ))
    .unwrap();
    data[format!("codec{codec}")]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            v.as_str()
                .unwrap()
                .as_bytes()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| u8::from_str_radix(std::str::from_utf8(b).unwrap(), 16).unwrap())
                .collect()
        })
        .collect()
}
#[derive(Clone)]
struct Relay {
    from: u16,
    codec: u8,
    data: Vec<u8>,
}
type ObservedMute = (u16, bool, bool);
async fn voice_peer(
    udp: UdpSocket,
    own: u16,
    tx: tokio::sync::mpsc::Sender<Relay>,
    mut rx: tokio::sync::mpsc::Receiver<Relay>,
    mute: tokio::sync::mpsc::Sender<ObservedMute>,
) {
    let mut m = Mock::start(udp).await;
    m.handshake().await;
    m.connected_as("VoiceFixture", own).await;
    let mut seq = [0u16; 2];
    let mut pong = 0u16;
    let mut peer_open = true;
    loop {
        tokio::select! {
            incoming=rx.recv(),if peer_open=>{
                match incoming{
                    Some(v)=>{
                        let kind=if v.codec==5{P::VoiceWhisper}else{P::Voice};let i=usize::from(kind==P::VoiceWhisper);let id=seq[i];seq[i]=id.wrapping_add(1);
                        let mut body=id.to_be_bytes().to_vec();body.extend(v.from.to_be_bytes());body.push(v.codec);body.extend(v.data);
                        m.packet(kind,id,0,&body).await;
                    }
                    None=>peer_open=false,
                }
            }
            p=m.recv()=>match p.header.kind{
                P::Command=>{
                    m.ack(p.header.packet_id).await;
                    let c=codec::parse(std::str::from_utf8(&p.body).unwrap()).unwrap();
                    if c.name=="clientdisconnect"{m.cmd(&format!("notifyclientleftview clid={own} reasonid=8")).await;return;}
                    if c.name=="clientupdate"{let _=mute.try_send((own,c.get("client_input_muted")==Some("1"),c.get("client_output_muted")==Some("1")));}
                }
                P::Ping=>{m.packet(P::Pong,pong,UNENCRYPTED,&p.header.packet_id.to_be_bytes()).await;pong=pong.wrapping_add(1);}
                P::Voice=>{
                    assert_eq!(p.header.client_id,Some(own));assert_eq!(&p.body[..2],&p.header.packet_id.to_be_bytes());
                    assert!(matches!(p.body[2],4|5));
                    let _=tx.send(Relay{from:own,codec:p.body[2],data:p.body[3..].to_vec()}).await;
                }
                _=>{}
            }
        }
    }
}
async fn ws_text(ws: &mut Ws, v: Value) {
    ws.send(Message::Text(v.to_string().into())).await.unwrap();
}
async fn ws_state(ws: &mut Ws, cond: impl Fn(&Value) -> bool) -> Value {
    timeout(Duration::from_secs(6), async {
        loop {
            if let Message::Text(t) = ws.next().await.unwrap().unwrap() {
                let v: Value = serde_json::from_str(&t).unwrap();
                if cond(&v) {
                    return v;
                }
            }
        }
    })
    .await
    .unwrap()
}
async fn ws_voice(ws: &mut Ws, codec: u8, opus: &[u8]) {
    let mut v = vec![1, codec];
    v.extend_from_slice(opus);
    ws.send(Message::Binary(v.into())).await.unwrap();
}
async fn ws_audio(ws: &mut Ws) -> Vec<u8> {
    timeout(Duration::from_secs(3), async {
        loop {
            if let Message::Binary(v) = ws.next().await.unwrap().unwrap() {
                return v.to_vec();
            }
        }
    })
    .await
    .unwrap()
}
fn expected_down(codec: u8, id: u16, opus: &[u8]) -> Vec<u8> {
    let mut b = vec![2, codec];
    b.extend(id.to_be_bytes());
    b.extend(opus);
    b
}
async fn open_ws(url: &str, auth: bool) -> Ws {
    let (mut ws, _) = connect_async(url).await.unwrap();
    if auth {
        ws_text(&mut ws, json!({"t":"auth","token":"stage4-fixture-token"})).await;
        ws_state(&mut ws, |v| v["t"] == "ready").await;
    }
    ws
}
struct VoicePair {
    a: Ws,
    b: Ws,
    mutes: tokio::sync::mpsc::Receiver<ObservedMute>,
    tasks: [tokio::task::JoinHandle<()>; 2],
}
impl VoicePair {
    async fn start(url: &str, auth: bool) -> Self {
        let ua = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let aa = ua.local_addr().unwrap();
        let ub = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let ba = ub.local_addr().unwrap();
        let (a_tx, a_rx) = tokio::sync::mpsc::channel(32);
        let (b_tx, b_rx) = tokio::sync::mpsc::channel(32);
        let (mute_tx, mutes) = tokio::sync::mpsc::channel(64);
        let tasks = [
            tokio::spawn(voice_peer(ua, 7, b_tx, a_rx, mute_tx.clone())),
            tokio::spawn(voice_peer(ub, 8, a_tx, b_rx, mute_tx)),
        ];
        let mut a = open_ws(url, auth).await;
        let mut b = open_ws(url, auth).await;
        let mut r = request(aa);
        r["nickname"] = json!("guest");
        ws_text(&mut a, r).await;
        let mut r = request(ba);
        r["nickname"] = json!("friend");
        ws_text(&mut b, r).await;
        ws_state(&mut a, |v| {
            v["phase"] == "connected" && v["ownId"] == 7 && v["ownChannel"] == 1
        })
        .await;
        ws_state(&mut b, |v| {
            v["phase"] == "connected" && v["ownId"] == 8 && v["ownChannel"] == 1
        })
        .await;
        Self { a, b, mutes, tasks }
    }
    async fn close(mut self) {
        ws_text(&mut self.a, json!({"t":"leave"})).await;
        ws_text(&mut self.b, json!({"t":"leave"})).await;
        for t in self.tasks {
            timeout(Duration::from_secs(4), t).await.unwrap().unwrap();
        }
        self.a.close(None).await.unwrap();
        self.b.close(None).await.unwrap();
    }
}
async fn start_rust_voice() -> (
    String,
    AppState,
    tokio::task::JoinHandle<std::io::Result<()>>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = AppState::new(
        Access::new(None, None, Some("127.0.0.1")).unwrap(),
        "missing-dist".into(),
    );
    let task = tokio::spawn(app::serve(listener, state.clone()));
    (format!("ws://{addr}/ws"), state, task)
}
async fn stop_rust_voice(state: &AppState, task: tokio::task::JoinHandle<std::io::Result<()>>) {
    state.shutdown.cancel();
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(state.sessions.active(), 0);
    assert_eq!(state.limiter.active(), 0);
}

#[tokio::test]
async fn two_websockets_opus_both_directions_stop_mute_and_talking() {
    let (url, state, task) = start_rust_voice().await;
    let mut pair = VoicePair::start(&url, false).await;
    let p4 = opus_frames(4);
    let p5 = opus_frames(5);
    ws_voice(&mut pair.a, 4, &p4[0]).await;
    assert_eq!(ws_audio(&mut pair.b).await, expected_down(4, 7, &p4[0]));
    ws_state(&mut pair.b, |v| {
        v["tree"][0]["clients"]
            .as_array()
            .is_some_and(|a| a.iter().any(|c| c["id"] == 7 && c["talking"] == true))
    })
    .await;
    ws_voice(&mut pair.a, 4, &[]).await;
    assert_eq!(ws_audio(&mut pair.b).await, expected_down(4, 7, &[]));
    ws_state(&mut pair.b, |v| {
        v["tree"][0]["clients"]
            .as_array()
            .is_some_and(|a| a.iter().any(|c| c["id"] == 7 && c["talking"] == false))
    })
    .await;
    ws_voice(&mut pair.b, 5, &p5[0]).await;
    assert_eq!(ws_audio(&mut pair.a).await, expected_down(5, 8, &p5[0]));
    ws_voice(&mut pair.b, 5, &[]).await;
    assert_eq!(ws_audio(&mut pair.a).await, expected_down(5, 8, &[]));
    ws_text(&mut pair.a, json!({"t":"mute","input":true,"output":true})).await;
    ws_state(&mut pair.a, |v| {
        v["inputMuted"] == true && v["outputMuted"] == true
    })
    .await;
    timeout(Duration::from_secs(3), async {
        loop {
            if pair.mutes.recv().await.unwrap() == (7, true, true) {
                break;
            }
        }
    })
    .await
    .unwrap();
    ws_voice(&mut pair.a, 4, &p4[1]).await;
    ws_voice(&mut pair.a, 4, &[]).await;
    assert_eq!(ws_audio(&mut pair.b).await, expected_down(4, 7, &[]));
    assert!(
        timeout(Duration::from_millis(200), async {
            loop {
                if let Message::Binary(b) = pair.b.next().await.unwrap().unwrap()
                    && b.len() > 4
                {
                    return b;
                }
            }
        })
        .await
        .is_err()
    );
    for bytes in [vec![0, 4, 1], vec![1, 3, 1], {
        let mut oversized = vec![1, 4];
        oversized.resize(500, 0);
        oversized
    }] {
        pair.a.send(Message::Binary(bytes.into())).await.unwrap();
    }
    ws_text(
        &mut pair.a,
        json!({"t":"mute","input":false,"output":false}),
    )
    .await;
    ws_state(&mut pair.a, |v| {
        v["inputMuted"] == false && v["outputMuted"] == false
    })
    .await;
    ws_voice(&mut pair.a, 4, &p4[2]).await;
    assert_eq!(ws_audio(&mut pair.b).await, expected_down(4, 7, &p4[2]));
    pair.close().await;
    stop_rust_voice(&state, task).await;
    let d = state.voice_diagnostics.totals();
    assert_eq!(d.sessions, 2);
    assert_eq!(d.uplink.muted_drops, 1);
    assert_eq!(d.invalid, 3);
    assert_eq!(d.uplink.sent, 6);
    assert_eq!(d.downlink.voice_written, 6);
    assert_eq!(d.downlink.size, 0);
    assert_eq!(d.downlink.capacity_drops, 0);
    assert_eq!(d.downlink.expired_drops, 0);
    assert!(d.downlink.max_ordinary_sent_wait < Duration::from_millis(120));
}
async fn sample_voice(url: &str, auth: bool) -> Vec<f64> {
    let mut pair = VoicePair::start(url, auth).await;
    let p4 = opus_frames(4);
    let p5 = opus_frames(5);
    let mut times = vec![];
    // Warmup frames are not counted. Same synthetic bytes, cadence and topology for both gateways.
    for i in 0..36 {
        let p = &p4[i % p4.len()];
        let start = std::time::Instant::now();
        ws_voice(&mut pair.a, 4, p).await;
        assert_eq!(ws_audio(&mut pair.b).await, expected_down(4, 7, p));
        if i >= 4 {
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        let p = &p5[i % p5.len()];
        let start = std::time::Instant::now();
        ws_voice(&mut pair.b, 5, p).await;
        assert_eq!(ws_audio(&mut pair.a).await, expected_down(5, 8, p));
        if i >= 4 {
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    ws_voice(&mut pair.a, 4, &[]).await;
    assert_eq!(ws_audio(&mut pair.b).await, expected_down(4, 7, &[]));
    ws_voice(&mut pair.b, 5, &[]).await;
    assert_eq!(ws_audio(&mut pair.a).await, expected_down(5, 8, &[]));
    pair.close().await;
    times
}
fn percentile(mut v: Vec<f64>, p: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    let i = ((p * v.len() as f64).ceil() as usize).saturating_sub(1);
    v[i]
}
#[tokio::test]
async fn local_normal_voice_latency_optional_kotlin_parity() {
    let (url, state, task) = start_rust_voice().await;
    let rust = sample_voice(&url, false).await;
    let p95 = percentile(rust.clone(), 0.95);
    let p99 = percentile(rust.clone(), 0.99);
    stop_rust_voice(&state, task).await;
    let d = state.voice_diagnostics.totals();
    assert_eq!(d.uplink.sent, 74);
    assert_eq!(d.downlink.voice_written, 74);
    assert_eq!(d.downlink.capacity_drops + d.downlink.expired_drops, 0);
    let mut report = json!({"scope":"synthetic loopback normal load two WS clients and two encrypted UDP legs","samples_each":rust.len(),"rust_p95_ms":p95,"rust_p99_ms":p99,"rust_max_queue_wait_ms":d.downlink.max_ordinary_sent_wait.as_secs_f64()*1000.0,"rust_frames":d.downlink.voice_written,"rust_drops":d.downlink.capacity_drops+d.downlink.expired_drops});
    if let Ok(port) = std::env::var("KOTLIN_VOICE_FIXTURE_PORT") {
        let port: u16 = port.parse().unwrap();
        let k = sample_voice(&format!("ws://127.0.0.1:{port}/ws"), true).await;
        let k95 = percentile(k.clone(), 0.95);
        let k99 = percentile(k, 0.99);
        report["kotlin_p95_ms"] = json!(k95);
        report["kotlin_p99_ms"] = json!(k99);
        report["gate_pass"] = json!(p95 <= k95 + 2.0 && p99 <= k99 + 5.0);
    }
    println!("VOICE_LATENCY_REPORT={report}");
}

async fn actual_frontend_voice_fixture(gateway: SocketAddr, bundle: String) {
    let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let aa = a.local_addr().unwrap();
    let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let ba = b.local_addr().unwrap();
    let (at, ar) = tokio::sync::mpsc::channel(32);
    let (bt, br) = tokio::sync::mpsc::channel(32);
    let (mt, _mr) = tokio::sync::mpsc::channel(64);
    let first = tokio::spawn(voice_peer(a, 7, bt, ar, mt.clone()));
    let second = tokio::spawn(voice_peer(b, 8, at, br, mt));
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests");
    let script = root.join("compatibility/frontend-voice.mjs");
    let fixture = root.join("fixtures/websocket/synthetic-opus.json");
    let out = tokio::task::spawn_blocking(move || {
        std::process::Command::new("node")
            .arg(script)
            .arg(bundle)
            .arg(gateway.port().to_string())
            .arg(aa.port().to_string())
            .arg(ba.port().to_string())
            .arg(fixture)
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("ACTUAL_FRONTEND_GATEWAY_VOICE=PASS"));
    println!("{stdout}");
    first.await.unwrap();
    second.await.unwrap();
}

async fn mock_action(m: &mut Mock, wanted: &str) -> codec::Command {
    let mut asm = Assembler::default();
    let mut pong = 0u16;
    loop {
        let p = m.recv().await;
        match p.header.kind {
            P::Command => {
                m.ack(p.header.packet_id).await;
                if let Some(bytes) = asm
                    .push(
                        Part {
                            data: p.body,
                            flags: p.header.flags,
                        },
                        std::time::Instant::now(),
                    )
                    .unwrap()
                {
                    let c = codec::parse(std::str::from_utf8(&bytes).unwrap()).unwrap();
                    if c.name == wanted {
                        return c;
                    }
                }
            }
            P::Ping => {
                m.packet(
                    P::Pong,
                    pong,
                    UNENCRYPTED,
                    &p.header.packet_id.to_be_bytes(),
                )
                .await;
                pong = pong.wrapping_add(1);
            }
            _ => {}
        }
    }
}
async fn mock_any_action(m: &mut Mock, names: &[&str]) -> codec::Command {
    let mut asm = Assembler::default();
    let mut pong = 0u16;
    loop {
        let p = m.recv().await;
        match p.header.kind {
            P::Command => {
                m.ack(p.header.packet_id).await;
                if let Some(bytes) = asm
                    .push(
                        Part {
                            data: p.body,
                            flags: p.header.flags,
                        },
                        std::time::Instant::now(),
                    )
                    .unwrap()
                {
                    let c = codec::parse(std::str::from_utf8(&bytes).unwrap()).unwrap();
                    if names.contains(&c.name.as_str())
                        && c.get("return_code")
                            .is_some_and(|rc| rc.starts_with("chop-") || rc.starts_with("poke-"))
                    {
                        return c;
                    }
                }
            }
            P::Ping => {
                m.packet(
                    P::Pong,
                    pong,
                    UNENCRYPTED,
                    &p.header.packet_id.to_be_bytes(),
                )
                .await;
                pong = pong.wrapping_add(1);
            }
            _ => {}
        }
    }
}
fn normalized_command(c: &codec::Command) -> Value {
    let params: std::collections::BTreeMap<_, _> = c.groups[0]
        .iter()
        .filter(|(k, _)| k != "return_code")
        .cloned()
        .collect();
    json!({"name":c.name,"params":params})
}
async fn result(m: &mut Mock, c: &codec::Command, id: &str, msg: &str, cid: Option<u32>) {
    let cid = cid.map(|i| i.to_string());
    m.cmd(&codec::build(
        "error",
        &[
            ("id", Some(id)),
            ("msg", Some(msg)),
            ("return_code", c.get("return_code")),
            ("cid", cid.as_deref()),
        ],
    ))
    .await;
}
async fn channel_mock(udp: UdpSocket) -> Vec<Value> {
    let mut m = Mock::start(udp).await;
    m.handshake().await;
    m.connected("Actions").await;
    let mut commands = vec![];
    let c = mock_action(&mut m, "channelcreate").await;
    assert_eq!(c.get("channel_name"), Some("New Room"));
    assert_eq!(
        c.get("channel_password"),
        Some(crypto::hash_password("fixture-channel").as_str())
    );
    assert!(c.get("channel_icon_id").is_none());
    commands.push(normalized_command(&c));
    m.cmd("notifychannelcreated cid=10 cpid=1 channel_order=2 channel_name=New\\sRoom channel_description=Topic channel_flag_permanent=0 channel_flag_semi_permanent=1 channel_codec=5 channel_codec_quality=8 channel_maxclients=3 channel_flag_password=1").await;
    result(&mut m, &c, "0", "ok", Some(10)).await;
    let icon = mock_action(&mut m, "channeladdperm").await;
    assert_eq!(icon.get("cid"), Some("10"));
    assert_eq!(icon.get("permsid"), Some("i_icon_id"));
    assert_eq!(icon.get("permvalue"), Some("99"));
    commands.push(normalized_command(&icon));
    m.cmd("notifychanneledited cid=10 channel_icon_id=99").await;
    result(&mut m, &icon, "0", "ok", None).await;
    // Collect three edit commands and two separate logical operations, then intentionally reply in reverse order.
    let mut concurrent = vec![];
    for _ in 0..5 {
        concurrent.push(
            mock_any_action(
                &mut m,
                &[
                    "channeledit",
                    "channeldelperm",
                    "channelmove",
                    "clientpoke",
                    "clientkick",
                ],
            )
            .await,
        );
    }
    assert_eq!(
        concurrent
            .iter()
            .filter(|c| c.name == "channeledit")
            .count(),
        1
    );
    assert_eq!(
        concurrent
            .iter()
            .filter(|c| c.name == "channelmove")
            .count(),
        1
    );
    assert_eq!(
        concurrent
            .iter()
            .filter(|c| c.name == "channeldelperm")
            .count(),
        1
    );
    for c in &concurrent {
        commands.push(normalized_command(c));
    }
    m.cmd("notifychanneledited cid=10 channel_name=Updated channel_description=Edited channel_password= channel_flag_password=0 channel_icon_id=0").await;
    m.cmd("notifychannelmoved cid=10 cpid=0 order=3").await;
    for c in concurrent.iter().rev() {
        if c.name == "clientkick" {
            result(&mut m, c, "2568", "insufficient permissions", None).await;
        } else {
            result(&mut m, c, "0", "ok", None).await;
        }
    }
    result(&mut m, &concurrent[0], "0", "duplicate", None).await;
    let reorder = mock_action(&mut m, "channeledit").await;
    assert_eq!(reorder.get("channel_order"), Some("0"));
    assert_eq!(reorder.get("cid"), Some("10"));
    commands.push(normalized_command(&reorder));
    m.cmd("notifychanneledited cid=10 channel_order=0").await;
    result(&mut m, &reorder, "0", "ok", None).await;
    let ban = mock_action(&mut m, "banclient").await;
    assert_eq!(ban.get("time"), Some("0"));
    assert_eq!(ban.get("banreason"), Some("fixture"));
    commands.push(normalized_command(&ban));
    result(&mut m, &ban, "2568", "", None).await;
    // Client rename/away commands can interleave with housekeeping, match fields, not only command name.
    loop {
        let c = mock_action(&mut m, "clientupdate").await;
        if c.get("client_nickname") == Some("Renamed") {
            commands.push(normalized_command(&c));
            break;
        }
    }
    m.cmd("notifyclientupdated clid=7 client_nickname=Renamed")
        .await;
    loop {
        let c = mock_action(&mut m, "clientupdate").await;
        if c.get("client_away") == Some("1") {
            commands.push(normalized_command(&c));
            break;
        }
    }
    m.cmd("notifyclientupdated clid=7 client_away=1 client_away_message=Away")
        .await;
    let person = mock_action(&mut m, "clientinfo").await;
    assert_eq!(person.get("clid"), Some("8"));
    commands.push(normalized_command(&person));
    let tag = r#"{"tag":"Fixture tag","myts_token":"synthetic-secret"}"#;
    m.cmd(&codec::build(
        "clientvariables",
        &[
            ("clid", Some("8")),
            ("return_code", person.get("return_code")),
            ("client_description", Some("Guest detail")),
            ("client_country", Some("CN")),
            ("client_platform", Some("Linux")),
            ("client_version", Some("1.0")),
            ("client_connection_start_time", Some("123")),
            ("client_user_tag", Some(tag)),
        ],
    ))
    .await;
    result(&mut m, &person, "0", "ok", None).await;
    m.cmd("notifyclientpoke invokerid=8 invokername=friend invokeruid=fixture msg=hello")
        .await;
    m.cmd("notifyclientmoved clid=8 ctid=2 reasonid=1 invokername=Admin")
        .await;
    m.cmd("notifyclientleftview clid=8 reasonid=5 reasonmsg=fixture invokername=Admin")
        .await;
    let delete = mock_action(&mut m, "channeldelete").await;
    assert_eq!(delete.get("force"), Some("1"));
    commands.push(normalized_command(&delete));
    m.cmd("notifychanneldeleted cid=10").await;
    result(&mut m, &delete, "0", "ok", None).await;
    m.until_disconnect().await;
    commands
}
fn find_node(nodes: &Value, cid: u32) -> Option<&Value> {
    for n in nodes.as_array()? {
        if n["id"] == cid {
            return Some(n);
        }
        if let Some(v) = find_node(&n["children"], cid) {
            return Some(v);
        }
    }
    None
}
fn normalized_op(v: Value) -> Value {
    json!({"label":v["label"],"ok":v["ok"],"error":v["error"]})
}
async fn channel_actions_fixture(url: &str, auth: bool) -> Value {
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = udp.local_addr().unwrap();
    let mock = tokio::spawn(channel_mock(udp));
    let mut ws = open_ws(url, auth).await;
    ws_text(&mut ws, request(addr)).await;
    ws_state(&mut ws, |v| {
        v["phase"] == "connected" && v["ownChannel"] == 1
    })
    .await;
    ws_text(&mut ws,json!({"t":"channel","act":"create","name":"New Room","description":"Topic","kind":"semi","password":true,"newPassword":"fixture-channel","codec":5,"quality":8,"maxClients":3,"parent":1,"after":2,"iconId":99})).await;
    let mut ops = vec![];
    let op = ws_state(&mut ws, |v| v["t"] == "chanOp").await;
    assert_eq!(op["label"], "创建频道");
    assert_eq!(op["ok"], true);
    ops.push(normalized_op(op));
    ws_state(&mut ws, |v| {
        v["t"] == "state" && find_node(&v["tree"], 10).is_some_and(|n| n["iconId"] == 99)
    })
    .await;
    ws_text(&mut ws,json!({"t":"channel","act":"edit","cid":10,"name":"Updated","description":"Edited","password":false,"parent":0,"after":3,"iconId":0})).await;
    ws_text(&mut ws, json!({"t":"poke","clid":8,"msg":"hello"})).await;
    ws_text(
        &mut ws,
        json!({"t":"channel","act":"kick","clid":8,"fromChannel":true,"reason":"fixture"}),
    )
    .await;
    let mut concurrent = Vec::new();
    for _ in 0..3 {
        concurrent.push(normalized_op(
            ws_state(&mut ws, |v| v["t"] == "chanOp").await,
        ));
    }
    assert_eq!(concurrent.iter().filter(|v| v["ok"] == true).count(), 2);
    assert_eq!(
        concurrent
            .iter()
            .filter(|v| v["label"] == "踢出成员" && v["ok"] == false)
            .count(),
        1
    );
    concurrent.sort_by_key(|v| v["label"].as_str().unwrap().to_owned());
    ops.extend(concurrent);
    ws_state(&mut ws, |v| {
        v["t"] == "state"
            && find_node(&v["tree"], 10).is_some_and(|n| n["parent"] == 0 && n["name"] == "Updated")
    })
    .await;
    ws_text(
        &mut ws,
        json!({"t":"channel","act":"edit","cid":10,"after":0}),
    )
    .await;
    let reorder = ws_state(&mut ws, |v| v["t"] == "chanOp").await;
    assert_eq!(reorder["label"], "修改频道");
    assert_eq!(reorder["ok"], true);
    ops.push(normalized_op(reorder));
    ws_state(&mut ws, |v| v["t"] == "state" && v["tree"][0]["id"] == 10).await;
    ws_text(
        &mut ws,
        json!({"t":"channel","act":"ban","clid":8,"seconds":-17,"reason":" fixture "}),
    )
    .await;
    let ban = ws_state(&mut ws, |v| v["t"] == "chanOp").await;
    assert_eq!(ban["label"], "封禁成员");
    assert_eq!(ban["error"], "没有权限执行这个操作");
    ops.push(normalized_op(ban));
    ws_text(&mut ws, json!({"t":"rename","name":"Renamed"})).await;
    ws_state(&mut ws, |v| v["t"] == "state" && v["nickname"] == "Renamed").await;
    ws_text(&mut ws, json!({"t":"away","away":true,"message":"Away"})).await;
    ws_state(&mut ws, |v| v["t"] == "state" && v["away"] == true).await;
    ws_text(&mut ws, json!({"t":"person","clid":8})).await;
    let person = ws_state(&mut ws, |v| v["t"] == "person").await;
    assert_eq!(person["userTag"], "Fixture tag");
    assert!(!person.to_string().contains("synthetic-secret"));
    let poke = ws_state(&mut ws, |v| v["t"] == "poke").await;
    assert_eq!(poke["msg"], "hello");
    ws_state(&mut ws, |v| v["t"] == "state" && v["clientCount"] == 1).await;
    ws_text(&mut ws, json!({"t":"events"})).await;
    let history = ws_state(&mut ws, |v| v["t"] == "serverEvents").await;
    let mut events: Vec<_> = history["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["ev"] == "move" || v["ev"] == "leave")
        .cloned()
        .collect();
    for v in &mut events {
        v.as_object_mut().unwrap().remove("time");
    }
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["from"], "Lobby");
    assert_eq!(events[0]["to"], "Child");
    assert_eq!(events[1]["ev"], "leave");
    ws_text(&mut ws, json!({"t":"channel","act":"delete","cid":10})).await;
    let delete = ws_state(&mut ws, |v| v["t"] == "chanOp").await;
    assert_eq!(delete["label"], "删除频道");
    assert_eq!(delete["ok"], true);
    ops.push(normalized_op(delete));
    let final_state = ws_state(&mut ws, |v| {
        v["t"] == "state" && find_node(&v["tree"], 10).is_none()
    })
    .await;
    ws_text(&mut ws, json!({"t":"leave"})).await;
    let commands = mock.await.unwrap();
    ws.close(None).await.unwrap();
    // Compare command parameters and results, ignoring generated return codes and timestamps.
    let mut commands = commands;
    commands.sort_by_key(|c| c.to_string());
    json!({"commands":commands,"operations":ops,"person":person,"poke":poke,"events":events,"tree":final_state["tree"],"ownChannel":final_state["ownChannel"],"away":final_state["away"]})
}
#[tokio::test]
async fn channel_member_operations_and_optional_kotlin_parity() {
    let (url, state, task) = start_rust_voice().await;
    let rust = channel_actions_fixture(&url, false).await;
    if let Ok(port) = std::env::var("KOTLIN_ACTION_FIXTURE_PORT") {
        let port: u16 = port.parse().unwrap();
        let kotlin = channel_actions_fixture(&format!("ws://127.0.0.1:{port}/ws"), true).await;
        assert_eq!(rust, kotlin);
        println!("KOTLIN_RUST_CHANNEL_ACTIONS_PARITY=PASS");
    }
    if let Ok(bundle) = std::env::var("STAGE4_FRONTEND_BUNDLE") {
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = udp.local_addr().unwrap().port();
        let mock = tokio::spawn(channel_mock(udp));
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/compatibility/frontend-actions.mjs");
        let url = url.clone();
        let out = tokio::task::spawn_blocking(move || {
            std::process::Command::new("node")
                .arg(script)
                .arg(bundle)
                .arg(url)
                .arg(port.to_string())
                .output()
                .unwrap()
        })
        .await
        .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("ACTUAL_FRONTEND_GATEWAY_ACTIONS=PASS"));
        println!("{stdout}");
        mock.await.unwrap();
    }
    stop_rust_voice(&state, task).await;
}

async fn http_raw(url: &str, path: &str, headers: &str, body: &[u8]) -> (u16, Value) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let addr = url
        .strip_prefix("ws://")
        .unwrap()
        .strip_suffix("/ws")
        .unwrap();
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream.write_all(format!("POST {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n",body.len()).as_bytes()).await.unwrap();
    stream.write_all(body).await.unwrap();
    let mut data = vec![];
    timeout(Duration::from_secs(20), stream.read_to_end(&mut data))
        .await
        .unwrap()
        .unwrap();
    parse_http(data)
}
fn parse_http(data: Vec<u8>) -> (u16, Value) {
    let raw = String::from_utf8(data).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    let status = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let value = serde_json::from_str(body)
        .unwrap_or_else(|_| panic!("invalid HTTP JSON response, status={status}"));
    (status, value)
}
async fn password_post(url: &str, token: &str, password: &str) -> (u16, Value) {
    http_raw(
        url,
        "/server/password",
        &format!("Content-Type: application/json\r\nx-file-token: {token}\r\n"),
        json!({"password":password}).to_string().as_bytes(),
    )
    .await
}
async fn password_wire_fixture(url: &str, auth: bool) -> Value {
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = udp.local_addr().unwrap();
    let mock = tokio::spawn(async move {
        let mut m = Mock::start(udp).await;
        m.handshake().await;
        m.connected("Settings").await;
        let mut commands = vec![];
        let c = mock_action(&mut m, "serveredit").await;
        assert_eq!(c.get("virtualserver_password"), Some(""));
        commands.push(normalized_command(&c));
        m.cmd("notifyserverupdated virtualserver_password=").await;
        result(&mut m, &c, "0", "ok", None).await;
        let c = mock_action(&mut m, "serveredit").await;
        assert_eq!(c.get("virtualserver_password"), Some("fixture-secret"));
        commands.push(normalized_command(&c));
        result(&mut m, &c, "0", "ok", None).await;
        let c = mock_action(&mut m, "serveredit").await;
        commands.push(normalized_command(&c));
        result(&mut m, &c, "2568", "fixture-secret echo not for user", None).await;
        m.until_disconnect().await;
        commands
    });
    let mut ws = open_ws(url, auth).await;
    ws_text(&mut ws, request(addr)).await;
    let v = ws_state(&mut ws, |v| {
        v["phase"] == "connected" && v["ownChannel"] == 1
    })
    .await;
    let token = v["fileToken"].as_str().unwrap().to_owned();
    assert_eq!(v["server"]["passwordRequired"], true);
    let clear = password_post(url, &token, "").await;
    assert_eq!(clear, (200, json!({"ok":true})));
    let clear_state = ws_state(&mut ws, |v| v["server"]["passwordRequired"] == false).await;
    assert!(!clear_state.to_string().contains("synthetic-secret"));
    let set = password_post(url, &token, "fixture-secret").await;
    assert_eq!(set, (200, json!({"ok":true})));
    let set_state = ws_state(&mut ws, |v| v["server"]["passwordRequired"] == true).await;
    assert!(!set_state.to_string().contains("fixture-secret"));
    let denied = password_post(url, &token, "fixture-denied").await;
    assert_eq!(
        denied,
        (409, json!({"ok":false,"error":"没有权限修改服务器设置"}))
    );
    assert!(!denied.1.to_string().contains("fixture-secret"));
    ws_text(&mut ws, json!({"t":"leave"})).await;
    let commands = mock.await.unwrap();
    ws.close(None).await.unwrap();
    json!({"commands":commands,"clear":clear,"set":set,"denied":denied,"clearedFlag":clear_state["server"]["passwordRequired"],"setFlag":set_state["server"]["passwordRequired"]})
}
#[tokio::test]
async fn server_password_http_and_optional_kotlin_parity() {
    let (url, state, task) = start_rust_voice().await;
    let rust = password_wire_fixture(&url, false).await;
    if let Ok(port) = std::env::var("KOTLIN_ACTION_FIXTURE_PORT") {
        let port: u16 = port.parse().unwrap();
        let kotlin = password_wire_fixture(&format!("ws://127.0.0.1:{port}/ws"), true).await;
        assert_eq!(rust, kotlin);
        println!("KOTLIN_RUST_PASSWORD_SETTINGS_PARITY=PASS");
    }
    stop_rust_voice(&state, task).await;
}
#[tokio::test]
async fn server_password_concurrency_timeout_stale_lease_and_banner_boundary() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (url, state, task) = start_rust_voice().await;
    let denied = http_raw(
        &url,
        "/server/password",
        "Content-Type: application/json\r\n",
        b"{}",
    )
    .await;
    assert_eq!(denied.0, 401);
    assert_eq!(http_raw(&url, "/server/banner", "", b"").await.0, 401);
    assert_eq!(
        http_raw(
            &url,
            "/server/password",
            "Origin: https://invalid.example\r\n",
            b"{}"
        )
        .await
        .0,
        403
    );
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = udp.local_addr().unwrap();
    let (observed, observed_rx) = tokio::sync::oneshot::channel();
    let (allow, gate) = tokio::sync::oneshot::channel();
    let mock = tokio::spawn(async move {
        let mut m = Mock::start(udp).await;
        m.handshake().await;
        m.connected("SettingsConcurrent").await;
        let c = mock_action(&mut m, "serveredit").await;
        assert_eq!(c.get("virtualserver_password"), Some("fixture-first"));
        observed.send(()).unwrap();
        gate.await.unwrap();
        result(&mut m, &c, "0", "ok", None).await;
        let late = mock_action(&mut m, "serveredit").await;
        assert_eq!(late.get("virtualserver_password"), Some("fixture-timeout"));
        let next = mock_action(&mut m, "serveredit").await;
        assert_eq!(next.get("virtualserver_password"), Some("fixture-next"));
        result(&mut m, &late, "0", "late", None).await;
        result(&mut m, &next, "2568", "secret not returned", None).await;
        m.until_disconnect().await;
    });
    let mut ws = open_ws(&url, false).await;
    ws_text(&mut ws, request(addr)).await;
    let v = ws_state(&mut ws, |v| {
        v["phase"] == "connected" && v["ownChannel"] == 1
    })
    .await;
    let token = v["fileToken"].as_str().unwrap().to_owned();
    assert_eq!(
        http_raw(
            &url,
            "/server/password",
            &format!("x-file-token: {token}\r\n"),
            b"{}"
        )
        .await
        .0,
        400
    );
    assert_eq!(
        http_raw(
            &url,
            "/server/password",
            &format!("x-file-token: {token}\r\n"),
            &vec![b'x'; 65537]
        )
        .await
        .0,
        413
    );
    assert_eq!(
        http_raw(
            &url,
            "/server/banner",
            &format!("x-file-token: {token}\r\nContent-Type: image/svg+xml\r\n"),
            b"<svg/>"
        )
        .await
        .0,
        415
    );
    assert_eq!(
        http_raw(
            &url,
            "/server/banner",
            &format!("x-file-token: {token}\r\nContent-Type: image/png\r\n"),
            b""
        )
        .await
        .0,
        400
    );
    assert_eq!(
        http_raw(
            &url,
            "/server/banner",
            &format!("x-file-token: {token}\r\nContent-Type: image/jpeg\r\n"),
            b"\x89PNG\r\n\x1a\n"
        )
        .await
        .0,
        415
    );
    let lease = state.sessions.file_connection(&token).unwrap();
    let u = url.clone();
    let t = token.clone();
    let first = tokio::spawn(async move { password_post(&u, &t, "fixture-first").await });
    timeout(Duration::from_secs(3), observed_rx)
        .await
        .unwrap()
        .unwrap();
    let second = password_post(&url, &token, "fixture-second").await;
    assert_eq!(second.0, 409);
    assert_eq!(second.1["error"], "操作请求过多，请稍后重试");
    allow.send(()).unwrap();
    assert_eq!(first.await.unwrap().0, 200);
    let timed = password_post(&url, &token, "fixture-timeout").await;
    assert_eq!(timed.0, 409);
    assert_eq!(
        timed.1["error"],
        "等待服务器回应超时，请确认是否有权限修改服务器设置"
    );
    let next = password_post(&url, &token, "fixture-next").await;
    assert_eq!(next.0, 409);
    assert_eq!(next.1["error"], "没有权限修改服务器设置");
    assert!(!next.1.to_string().contains("secret"));
    // Capture the real HTTP request before the old connection is invalidated; finish the body after leave.
    let addr = url
        .strip_prefix("ws://")
        .unwrap()
        .strip_suffix("/ws")
        .unwrap();
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let body = b"{\"password\":\"stale-fixture\"}";
    stream.write_all(format!("POST /server/password HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\nx-file-token: {token}\r\n\r\n",body.len()).as_bytes()).await.unwrap();
    stream.write_all(&body[..3]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    ws_text(&mut ws, json!({"t":"leave"})).await;
    ws_state(&mut ws, |v| v["phase"] == "idle").await;
    assert!(!state.sessions.current(lease));
    stream.write_all(&body[3..]).await.unwrap();
    let mut data = vec![];
    timeout(Duration::from_secs(3), stream.read_to_end(&mut data))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(parse_http(data).0, 409);
    mock.await.unwrap();
    ws.close(None).await.unwrap();
    stop_rust_voice(&state, task).await;
}

#[tokio::test]
async fn normal_join_ignores_superseded_return_code_and_reports_permission() {
    let (url, state, task) = start_rust_voice().await;
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = udp.local_addr().unwrap();
    let mock = tokio::spawn(async move {
        let mut m = Mock::start(udp).await;
        m.handshake().await;
        m.connected("Join").await;
        let a = mock_action(&mut m, "clientmove").await;
        let b = mock_action(&mut m, "clientmove").await;
        assert_ne!(a.get("return_code"), b.get("return_code"));
        assert!(a.get("return_code").unwrap().starts_with("join-"));
        result(&mut m, &a, "781", "", None).await;
        result(&mut m, &b, "2568", "", None).await;
        m.until_disconnect().await;
    });
    let mut ws = open_ws(&url, false).await;
    ws_text(&mut ws, request(addr)).await;
    ws_state(&mut ws, |v| {
        v["phase"] == "connected" && v["ownChannel"] == 1
    })
    .await;
    ws_text(&mut ws, json!({"t":"join","cid":2,"password":"fixture"})).await;
    ws_text(&mut ws, json!({"t":"join","cid":3})).await;
    let result = ws_state(&mut ws, |v| v["error"].is_string()).await;
    assert_eq!(result["error"], "没有权限执行这个操作");
    ws_text(&mut ws, json!({"t":"leave"})).await;
    mock.await.unwrap();
    ws.close(None).await.unwrap();
    stop_rust_voice(&state, task).await;
}
async fn chat_mock(udp: UdpSocket) {
    let mut m = Mock::start(udp).await;
    m.handshake().await;
    m.connected("ChatFixture").await;
    m.cmd("notifyclientupdated clid=7 client_unique_identifier=uid-self")
        .await;
    m.cmd("notifyclientupdated clid=8 client_unique_identifier=uid-peer")
        .await;
    let c = mock_action(&mut m, "sendtextmessage").await;
    assert_eq!(c.get("targetmode"), Some("2"));
    assert_eq!(c.get("target"), Some("1"));
    assert_eq!(c.get("msg"), Some("hello 中文 / line\nnext"));
    m.cmd("error id=0 msg=ok").await;
    m.cmd(&codec::build(
        "notifytextmessage",
        &[
            ("targetmode", Some("2")),
            ("invokerid", Some("7")),
            ("invokername", Some("guest")),
            ("invokeruid", Some("uid-self")),
            ("msg", c.get("msg")),
        ],
    ))
    .await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    m.cmd("notifytextmessage targetmode=2 invokerid=8 invokername=friend invokeruid=uid-peer msg=reply").await;
    let c = mock_action(&mut m, "sendtextmessage").await;
    assert_eq!(c.get("targetmode"), Some("1"));
    assert_eq!(c.get("target"), Some("8"));
    assert_eq!(c.get("msg"), Some("private-out"));
    m.cmd("error id=0 msg=ok").await;
    m.cmd("notifytextmessage targetmode=1 target=8 invokerid=7 invokername=guest invokeruid=uid-self msg=private-out").await;
    m.cmd("notifytextmessage targetmode=1 target=7 invokerid=8 invokername=friend msg=private-in")
        .await;
    let c = mock_action(&mut m, "sendtextmessage").await;
    assert_eq!(c.get("msg"), Some("denied"));
    m.cmd("error id=2568").await;
    m.until_disconnect().await;
}
async fn chat_fixture(url: &str, auth: bool) -> Value {
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = udp.local_addr().unwrap();
    let mock = tokio::spawn(chat_mock(udp));
    let mut ws = open_ws(url, auth).await;
    ws_text(&mut ws, request(addr)).await;
    ws_state(&mut ws, |v| {
        v["phase"] == "connected" && v["ownChannel"] == 1
    })
    .await;
    ws_text(
        &mut ws,
        json!({"t":"say","text":"hello 中文 / line\nnext","channel":1,"client":0}),
    )
    .await;
    let mut chats = vec![];
    for (body, mine, mode, from) in [
        ("hello 中文 / line\nnext", true, 2, 7),
        ("reply", false, 2, 8),
    ] {
        let c = ws_state(&mut ws, |v| v["t"] == "chat").await;
        assert_eq!(c["text"], body);
        assert_eq!(c["mine"], mine);
        assert_eq!(c["mode"], mode);
        assert_eq!(c["channel"], 1);
        assert_eq!(c["from"], from);
        chats.push(c);
    }
    ws_text(
        &mut ws,
        json!({"t":"say","text":"private-out","channel":1,"client":8}),
    )
    .await;
    for (body, mine) in [("private-out", true), ("private-in", false)] {
        let c = ws_state(&mut ws, |v| v["t"] == "chat").await;
        assert_eq!(c["text"], body);
        assert_eq!(c["mine"], mine);
        assert_eq!(c["mode"], 1);
        assert_eq!(c["peerUid"], "uid-peer");
        assert_eq!(c["peerName"], "friend");
        chats.push(c);
    }
    ws_text(&mut ws, json!({"t":"history","channel":1,"limit":1})).await;
    let recent = ws_state(&mut ws, |v| v["t"] == "history").await;
    assert_eq!(recent["more"], true);
    assert_eq!(recent["lines"].as_array().unwrap().len(), 1);
    assert_eq!(recent["lines"][0]["text"], "reply");
    ws_text(
        &mut ws,
        json!({"t":"history","channel":1,"limit":30,"before":recent["lines"][0]["time"]}),
    )
    .await;
    let previous = ws_state(&mut ws, |v| v["t"] == "history").await;
    assert_eq!(previous["more"], false);
    assert_eq!(previous["lines"].as_array().unwrap().len(), 1);
    assert_eq!(previous["lines"][0]["text"], "hello 中文 / line\nnext");
    ws_text(&mut ws, json!({"t":"history","channel":2,"limit":30})).await;
    assert_eq!(
        ws_state(&mut ws, |v| v["t"] == "history").await["lines"],
        json!([])
    );
    ws_text(&mut ws, json!({"t":"say","text":"denied","channel":1})).await;
    let denied = ws_state(&mut ws, |v| v["error"].is_string()).await;
    assert_eq!(denied["error"], "没有权限执行这个操作");
    ws_text(&mut ws, json!({"t":"leave"})).await;
    mock.await.unwrap();
    ws.close(None).await.unwrap();
    for c in &mut chats {
        c.as_object_mut().unwrap().remove("time");
    }
    let mut pages = vec![recent, previous];
    for p in &mut pages {
        for r in p["lines"].as_array_mut().unwrap() {
            r.as_object_mut().unwrap().remove("time");
        }
    }
    json!({"chats":chats,"pages":pages,"denied":denied["error"]})
}
#[tokio::test]
async fn chat_websocket_and_optional_kotlin_parity() {
    let (url, state, task) = start_rust_voice().await;
    let rust = chat_fixture(&url, false).await;
    if let Ok(port) = std::env::var("KOTLIN_CHAT_FIXTURE_PORT") {
        let p: u16 = port.parse().unwrap();
        let kotlin = chat_fixture(&format!("ws://127.0.0.1:{p}/ws"), true).await;
        assert_eq!(rust, kotlin);
        println!("KOTLIN_RUST_CHAT_PARITY=PASS");
    }
    if let Ok(bundle) = std::env::var("STAGE4_FRONTEND_BUNDLE") {
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = udp.local_addr().unwrap().port();
        let mock = tokio::spawn(chat_mock(udp));
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/compatibility/frontend-chat.mjs");
        let url = url.clone();
        let out = tokio::task::spawn_blocking(move || {
            std::process::Command::new("node")
                .arg(script)
                .arg(bundle)
                .arg(url)
                .arg(port.to_string())
                .output()
                .unwrap()
        })
        .await
        .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("ACTUAL_FRONTEND_CHAT=PASS"));
        println!("{stdout}");
        mock.await.unwrap();
    }
    stop_rust_voice(&state, task).await;
}
#[tokio::test]
async fn database_lock_does_not_block_two_way_voice_or_heartbeat() {
    use gateway::storage::{Storage, auth::Binding};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("auth.db");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut state = AppState::new(
        Access::new(None, None, Some("127.0.0.1")).unwrap(),
        "missing-dist".into(),
    );
    state.storage = Storage::open(None, None, Some(db.clone()));
    let auth = state.storage.auth.as_ref().unwrap().clone();
    assert!(auth.call(|a| a.is_some()).await.unwrap());
    let task = tokio::spawn(app::serve(listener, state.clone()));
    let url = format!("ws://{addr}/ws");
    let mut pair = VoicePair::start(&url, false).await;
    let lock = rusqlite::Connection::open(&db).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (started, rx) = tokio::sync::oneshot::channel();
    let (done, mut result) = tokio::sync::oneshot::channel();
    auth.submit(move |a| {
        let _ = started.send(());
        let b = Binding {
            github_user_id: 1,
            github_login: "fixture".into(),
            myts_username: "fixture".into(),
            myts_email: None,
            myts_session: vec![1],
            created_at: 1,
            updated_at: 1,
        };
        let _ = done.send(a.as_ref().unwrap().upsert_binding(&b));
    })
    .unwrap();
    rx.await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(result.try_recv().is_err());
    let p4 = opus_frames(4);
    let p5 = opus_frames(5);
    timeout(Duration::from_secs(1), async {
        ws_voice(&mut pair.a, 4, &p4[0]).await;
        assert_eq!(ws_audio(&mut pair.b).await, expected_down(4, 7, &p4[0]));
        ws_voice(&mut pair.b, 5, &p5[0]).await;
        assert_eq!(ws_audio(&mut pair.a).await, expected_down(5, 8, &p5[0]));
        ws_text(&mut pair.a, json!({"t":"ping","v":"locked"})).await;
        assert_eq!(
            ws_state(&mut pair.a, |v| v["t"] == "pong").await["v"],
            "locked"
        );
    })
    .await
    .unwrap();
    assert!(result.try_recv().is_err());
    lock.execute_batch("COMMIT").unwrap();
    assert_eq!(
        timeout(Duration::from_secs(3), result)
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        1
    );
    assert!(
        auth.call(|a| a.as_ref().unwrap().get_binding(1).unwrap().is_some())
            .await
            .unwrap()
    );
    pair.close().await;
    stop_rust_voice(&state, task).await;
    println!("SQLITE_LOCK_VOICE_AND_HEARTBEAT=PASS");
}
async fn http_get_raw(url: &str, path: &str, headers: &str) -> (u16, String, Vec<u8>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let addr = url
        .strip_prefix("ws://")
        .unwrap()
        .strip_suffix("/ws")
        .unwrap();
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(
        format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{headers}\r\n")
            .as_bytes(),
    )
    .await
    .unwrap();
    let mut bytes = vec![];
    timeout(Duration::from_secs(2), s.read_to_end(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    let i = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let header = String::from_utf8(bytes[..i].to_vec()).unwrap();
    let code = header.split_whitespace().nth(1).unwrap().parse().unwrap();
    (code, header, bytes[i + 4..].to_vec())
}
#[tokio::test]
async fn banner_cache_http_etag_and_cached_server_snapshot() {
    use gateway::storage::banner;
    let (url, state, task) = start_rust_voice().await;
    let gfx = "ts3image://banner.png?channel=1&path=/";
    let key = banner::key(gfx);
    let k = key.clone();
    let bytes = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let data = bytes.clone();
    state
        .storage
        .banner
        .call(move |c| {
            c.write(
                &k,
                banner::Entry {
                    bytes: data.into(),
                    mime: "image/png".into(),
                },
            )
        })
        .await
        .unwrap();
    let path = format!("/server-banner/{key}");
    let (code, h, b) = http_get_raw(&url, &path, "").await;
    assert_eq!(code, 200);
    assert_eq!(b, bytes);
    let h = h.to_ascii_lowercase();
    assert!(h.contains("content-type: image/png"));
    assert!(h.contains("cache-control: public, max-age=3600"));
    let etag = banner::etag(&bytes);
    assert!(h.contains(&format!("etag: {etag}")));
    assert_eq!(
        http_get_raw(&url, &path, &format!("If-None-Match: {etag}\r\n"))
            .await
            .0,
        304
    );
    assert_eq!(
        http_get_raw(&url, "/server-banner/not-a-key", "").await.0,
        404
    );
    assert_eq!(
        http_get_raw(&url, &format!("/server-banner/{}", "b".repeat(32)), "")
            .await
            .0,
        404
    );
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = udp.local_addr().unwrap();
    // Same TS-local URL in three namespaces: legacy disk, server A, and server B.
    // Only A is preseeded; B must fetch its own banner instead of inheriting either.
    let canonical = gateway::storage::history::server_key(&addr.ip().to_string(), addr.port());
    let scoped = banner::scoped_key(&canonical, gfx);
    let scoped_copy = scoped.clone();
    let mut image_a = bytes.clone();
    image_a.extend_from_slice(b"fixture A");
    let payload = image_a.clone();
    state
        .storage
        .banner
        .call(move |c| {
            c.write(
                &scoped_copy,
                banner::Entry {
                    bytes: payload.into(),
                    mime: "image/png".into(),
                },
            )
        })
        .await
        .unwrap();
    let mock = tokio::spawn(async move {
        let mut m = Mock::start(udp).await;
        m.handshake().await;
        m.connected("Banner").await;
        m.cmd(&codec::build(
            "notifyserverupdated",
            &[("virtualserver_hostbanner_gfx_url", Some(gfx))],
        ))
        .await;
        m.until_disconnect().await;
    });
    let mut ws = open_ws(&url, false).await;
    ws_text(&mut ws, request(addr)).await;
    let expected = format!(
        "/server-banner/{scoped}?v={}",
        banner::etag(&image_a).trim_matches('"')
    );
    let v = ws_state(&mut ws, |v| v["server"]["bannerUrl"] == expected).await;
    assert_eq!(v["server"]["bannerUrl"], expected);
    assert_eq!(http_get_raw(&url, &expected, "").await.2, image_a);
    let second = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr_b = second.local_addr().unwrap();
    let mock_b = tokio::spawn(file_mock(second, Default::default()));
    let mut ws_b = open_ws(&url, false).await;
    ws_text(&mut ws_b, request(addr_b)).await;
    let b = ws_state(&mut ws_b, |v| v["server"]["bannerUrl"].is_string()).await;
    let b_url = b["server"]["bannerUrl"].as_str().unwrap();
    assert_ne!(b_url.split('?').next(), expected.split('?').next());
    assert_eq!(http_get_raw(&url, b_url, "").await.2, FILE_PNG);
    assert_eq!(http_get_raw(&url, &expected, "").await.2, image_a);
    assert_eq!(http_get_raw(&url, &path, "").await.2, bytes);
    ws_text(&mut ws_b, json!({"t":"leave"})).await;
    mock_b.await.unwrap();
    ws_b.close(None).await.unwrap();
    ws_text(&mut ws, json!({"t":"leave"})).await;
    mock.await.unwrap();
    ws.close(None).await.unwrap();
    stop_rust_voice(&state, task).await;
}
#[tokio::test]
async fn stale_history_request_never_reaches_released_session() {
    let (url, state, task) = start_rust_voice().await;
    let (started, rx) = tokio::sync::oneshot::channel();
    let (go, gate) = std::sync::mpsc::channel();
    state
        .storage
        .history
        .submit(move |_| {
            let _ = started.send(());
            gate.recv().unwrap();
        })
        .unwrap();
    rx.await.unwrap();
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = udp.local_addr().unwrap();
    let mock = tokio::spawn(async move {
        let mut m = Mock::start(udp).await;
        m.handshake().await;
        m.connected("History").await;
        m.until_disconnect().await;
    });
    let mut ws = open_ws(&url, false).await;
    ws_text(&mut ws, request(addr)).await;
    ws_state(&mut ws, |v| {
        v["phase"] == "connected" && v["ownChannel"] == 1
    })
    .await;
    ws_text(&mut ws, json!({"t":"history","channel":1,"limit":30})).await;
    ws_text(&mut ws, json!({"t":"leave"})).await;
    ws_state(&mut ws, |v| v["phase"] == "idle").await;
    mock.await.unwrap();
    go.send(()).unwrap();
    state.storage.history.call(|_| ()).await.unwrap();
    assert!(
        timeout(Duration::from_millis(250), async {
            loop {
                if let Message::Text(t) = ws.next().await.unwrap().unwrap() {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    if v["t"] == "history" {
                        return v;
                    }
                }
            }
        })
        .await
        .is_err()
    );
    ws.close(None).await.unwrap();
    stop_rust_voice(&state, task).await;
}
const FILE_SMALL: &[u8] = b"small-ok";
const FILE_PNG: &[u8] = b"\x89PNG\r\n\x1a\nfixture";
fn file_bytes(path: &str) -> Vec<u8> {
    match path {
        "/small.bin" => FILE_SMALL.to_vec(),
        "/large.bin" => (0..200_000).map(|n| (n % 251) as u8).collect(),
        "/empty.bin" => vec![],
        "/short.bin" => vec![5; 5],
        "/large-short.bin" => vec![6; 1024],
        _ => FILE_PNG.to_vec(),
    }
}
async fn file_mock(
    udp: UdpSocket,
    stall: std::sync::Arc<tokio::sync::Notify>,
) -> (usize, usize, usize) {
    file_mock_with_banner_outcome(udp, stall, None).await
}
async fn file_mock_with_banner_outcome(
    udp: UdpSocket,
    stall: std::sync::Arc<tokio::sync::Notify>,
    mut refuse_banner: Option<tokio::sync::oneshot::Sender<String>>,
) -> (usize, usize, usize) {
    let mut rejected_path: Option<String> = None;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut m = Mock::start(udp).await;
    m.handshake().await;
    m.connected("FileFixture").await;
    m.cmd("notifyclientupdated clid=8 client_unique_identifier=fixture-uid client_flag_avatar=flag client_base64HashClientUID=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").await;
    m.cmd(&codec::build(
        "notifyserverupdated",
        &[(
            "virtualserver_hostbanner_gfx_url",
            Some("ts3image://banner.png?channel=1&path=/"),
        )],
    ))
    .await;
    let mut asm = Assembler::default();
    let mut pong = 0u16;
    let mut tasks = vec![];
    let mut stops = 0;
    let mut mutations = 0;
    let mut serial = 1u32;
    loop {
        let p = m.recv().await;
        match p.header.kind {
            P::Ping => {
                m.packet(
                    P::Pong,
                    pong,
                    UNENCRYPTED,
                    &p.header.packet_id.to_be_bytes(),
                )
                .await;
                pong = pong.wrapping_add(1);
            }
            P::Command => {
                m.ack(p.header.packet_id).await;
                let Some(raw) = asm
                    .push(
                        Part {
                            data: p.body,
                            flags: p.header.flags,
                        },
                        std::time::Instant::now(),
                    )
                    .unwrap()
                else {
                    continue;
                };
                let c = codec::parse(std::str::from_utf8(&raw).unwrap()).unwrap();
                match c.name.as_str() {
                    "ftgetfilelist" => {
                        assert_eq!(c.get("cid"), Some("1"));
                        assert_eq!(c.get("cpw"), Some(crypto::hash_password("test").as_str()));
                        let path = c.get("path").unwrap();
                        assert_eq!(path, "/");
                        for (i, (name, size, kind)) in [
                            ("small.bin", Some("8"), "1"),
                            ("large.bin", Some("200000"), "1"),
                            ("empty.bin", Some("0"), "1"),
                            ("short.bin", Some("10"), "1"),
                            ("large-short.bin", Some("200000"), "1"),
                            ("wrong.bin", Some("10"), "1"),
                            ("invalid.bin", None, "1"),
                            ("huge.bin", Some("1073741825"), "1"),
                            ("stall.bin", Some("200000"), "1"),
                            ("folder", None, "0"),
                            ("exists.txt", Some("1"), "1"),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            let mut fields = vec![
                                ("name", Some(name)),
                                ("size", size),
                                ("type", Some(kind)),
                                ("datetime", Some("123")),
                            ];
                            if i == 0 {
                                fields.push(("cid", Some("1")));
                                fields.push(("path", Some(path)));
                            }
                            m.cmd(&codec::build("notifyfilelist", &fields)).await;
                        }
                        m.cmd("notifyfilelistfinished cid=1 path=/").await;
                        result(&mut m, &c, "0", "ok", None).await;
                    }
                    "ftinitdownload" => {
                        let name = c.get("name").unwrap().to_owned();
                        let cid = c.get("cid").unwrap();
                        if name.starts_with("/avatar_") || name.starts_with("/icon_") {
                            assert_eq!(cid, "0");
                            assert_eq!(c.get("cpw"), Some(""));
                        } else {
                            assert_eq!(cid, "1");
                            if !name.starts_with("/banner") {
                                assert_eq!(
                                    c.get("cpw"),
                                    Some(crypto::hash_password("test").as_str())
                                );
                            }
                        }
                        assert_eq!(c.get("seekpos"), Some("0"));
                        let size = match name.as_str() {
                            "/wrong.bin" => 11,
                            "/short.bin" => 10,
                            "/stall.bin" | "/large-short.bin" => 200000,
                            _ => file_bytes(&name).len(),
                        };
                        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                        let port = listener.local_addr().unwrap().port().to_string();
                        let server_id = serial.to_string();
                        serial += 1;
                        if size > 0 && name != "/wrong.bin" {
                            let stall = stall.clone();
                            tasks.push(tokio::spawn(async move {
                                let (mut socket, _) =
                                    timeout(Duration::from_secs(3), listener.accept())
                                        .await
                                        .unwrap()
                                        .unwrap();
                                let mut key = [0; 3];
                                socket.read_exact(&mut key).await.unwrap();
                                assert_eq!(&key, b"key");
                                if name == "/stall.bin" {
                                    socket.write_all(&vec![9; 1024]).await.unwrap();
                                    stall.notify_one();
                                    let mut b = [0; 1];
                                    assert_eq!(
                                        timeout(Duration::from_secs(4), socket.read(&mut b))
                                            .await
                                            .unwrap()
                                            .unwrap(),
                                        0
                                    );
                                } else {
                                    socket.write_all(&file_bytes(&name)).await.unwrap();
                                    socket.shutdown().await.unwrap();
                                }
                            }));
                        }
                        m.cmd(&codec::build(
                            "notifystartdownload",
                            &[
                                ("clientftfid", c.get("clientftfid")),
                                ("serverftfid", Some(&server_id)),
                                ("port", Some(&port)),
                                ("ftkey", Some("key")),
                                ("size", Some(&size.to_string())),
                            ],
                        ))
                        .await;
                    }
                    "ftinitupload" => {
                        let name = c.get("name").unwrap().to_owned();
                        let size = c.get("size").unwrap().parse::<usize>().unwrap();
                        assert_eq!(c.get("cid"), Some("1"));
                        assert_eq!(c.get("cpw"), Some(crypto::hash_password("test").as_str()));
                        if name == "/exists.txt" && c.get("overwrite") == Some("0") {
                            result(&mut m, &c, "2050", "exists", None).await;
                            continue;
                        }
                        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                        let port = listener.local_addr().unwrap().port().to_string();
                        let server_id = serial.to_string();
                        serial += 1;
                        let stall = stall.clone();
                        tasks.push(tokio::spawn(async move {
                            let (mut socket, _) =
                                timeout(Duration::from_secs(3), listener.accept())
                                    .await
                                    .unwrap()
                                    .unwrap();
                            let mut key = [0; 3];
                            socket.read_exact(&mut key).await.unwrap();
                            assert_eq!(&key, b"key");
                            if name == "/cancel-upload.bin" {
                                stall.notify_one();
                                let mut data = vec![];
                                timeout(Duration::from_secs(4), socket.read_to_end(&mut data))
                                    .await
                                    .unwrap()
                                    .unwrap();
                                assert!(data.len() < size);
                            } else {
                                let mut data = vec![];
                                timeout(Duration::from_secs(3), socket.read_to_end(&mut data))
                                    .await
                                    .unwrap()
                                    .unwrap();
                                assert_eq!(data.len(), size);
                                if name.starts_with("/server-cover-") {
                                    assert_eq!(data, FILE_PNG);
                                } else if name == "/exists.txt" {
                                    assert_eq!(data, b"overwrite");
                                } else {
                                    assert_eq!(
                                        data,
                                        (0..size).map(|i| (i % 251) as u8).collect::<Vec<_>>()
                                    );
                                }
                            }
                            let _ = socket.shutdown().await;
                        }));
                        m.cmd(&codec::build(
                            "notifystartupload",
                            &[
                                ("clientftfid", c.get("clientftfid")),
                                ("serverftfid", Some(&server_id)),
                                ("port", Some(&port)),
                                ("ftkey", Some("key")),
                            ],
                        ))
                        .await;
                    }
                    "ftstop" => {
                        stops += 1;
                    }
                    "ftcreatedir" => {
                        mutations += 1;
                        assert_eq!(c.get("dirname"), Some("/folder"));
                        result(&mut m, &c, "2050", "exists", None).await;
                    }
                    "ftdeletefile" => {
                        mutations += 1;
                        if let Some(path) = rejected_path.take() {
                            assert_eq!(c.get("name"), Some(path.as_str()));
                        } else {
                            assert_eq!(c.get("name"), Some("/small.bin"));
                        }
                        result(&mut m, &c, "0", "ok", None).await;
                    }
                    "ftrenamefile" => {
                        mutations += 1;
                        assert_eq!(c.get("oldname"), Some("/small.bin"));
                        assert_eq!(c.get("newname"), Some("/renamed.bin"));
                        result(&mut m, &c, "0", "ok", None).await;
                    }
                    "serveredit" if c.get("virtualserver_hostbanner_gfx_url").is_some() => {
                        let gfx = c.get("virtualserver_hostbanner_gfx_url").unwrap();
                        assert!(gfx.starts_with("ts3image://server-cover-"));
                        if let Some(notify) = refuse_banner.take() {
                            let name = gfx
                                .strip_prefix("ts3image://")
                                .unwrap()
                                .split('?')
                                .next()
                                .unwrap();
                            rejected_path = Some(format!("/{name}"));
                            notify.send(gfx.to_owned()).unwrap();
                            result(&mut m, &c, "2568", "refused", None).await;
                            continue;
                        }
                        m.cmd(&codec::build(
                            "notifyserverupdated",
                            &[("virtualserver_hostbanner_gfx_url", Some(gfx))],
                        ))
                        .await;
                        result(&mut m, &c, "0", "ok", None).await;
                    }
                    "clientdisconnect" => {
                        m.cmd("notifyclientleftview clid=7 reasonid=8").await;
                        break;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    let transfers = tasks.len();
    for t in tasks {
        t.await.unwrap();
    }
    (stops, mutations, transfers)
}
async fn file_http(
    url: &str,
    method: &str,
    path: &str,
    token: &str,
    headers: &str,
    body: &[u8],
) -> (u16, String, Vec<u8>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let addr = url
        .strip_prefix("ws://")
        .unwrap()
        .strip_suffix("/ws")
        .unwrap();
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nx-file-token: {token}\r\nContent-Length: {}\r\n{headers}\r\n",body.len()).as_bytes()).await.unwrap();
    s.write_all(body).await.unwrap();
    let mut data = vec![];
    timeout(Duration::from_secs(5), s.read_to_end(&mut data))
        .await
        .unwrap()
        .unwrap();
    let i = data.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let h = String::from_utf8(data[..i].to_vec()).unwrap();
    (
        h.split_whitespace().nth(1).unwrap().parse().unwrap(),
        h,
        data[i + 4..].to_vec(),
    )
}
async fn file_fixture(url: &str, auth: bool) -> Value {
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = udp.local_addr().unwrap();
    let mock = tokio::spawn(file_mock(udp, Default::default()));
    let mut ws = open_ws(url, auth).await;
    ws_text(&mut ws, request(addr)).await;
    let state = ws_state(&mut ws, |v| {
        v["phase"] == "connected"
            && v["ownChannel"] == 1
            && v["tree"][0]["clients"]
                .as_array()
                .is_some_and(|a| a.iter().any(|c| c["avatar"] == "flag"))
    })
    .await;
    let token = state["fileToken"].as_str().unwrap();
    let avatar = state["avatarToken"].as_str().unwrap();
    let old = if state["server"]["bannerUrl"].is_string() {
        state["server"]["bannerUrl"].as_str().unwrap().to_owned()
    } else {
        ws_state(&mut ws, |v| v["server"]["bannerUrl"].is_string()).await["server"]["bannerUrl"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(file_http(url, "GET", &old, "", "", b"").await.2, FILE_PNG);

    ws_text(&mut ws, json!({"t":"file","act":"list","cid":1,"path":"/"})).await;
    let listing = ws_state(&mut ws, |v| v["t"] == "files").await;
    assert_eq!(listing["entries"].as_array().unwrap().len(), 11);
    assert!(listing["error"].is_null());
    let route = |name: &str| format!("/files/download?cid=1&path=/{name}");
    let mut statuses = vec![];
    for (name, expected) in [
        ("small.bin", 200),
        ("large.bin", 200),
        ("empty.bin", 200),
        ("short.bin", 502),
        ("wrong.bin", 502),
        ("invalid.bin", 502),
        ("huge.bin", 413),
        ("missing", 404),
        ("folder", 400),
    ] {
        let resp = file_http(url, "GET", &route(name), token, "", b"").await;
        assert_eq!(resp.0, expected, "{name}");
        if expected == 200 {
            assert_eq!(resp.2, file_bytes(&format!("/{name}")));
            assert!(
                resp.1
                    .to_ascii_lowercase()
                    .contains(&format!("content-length: {}", resp.2.len()))
            );
        }
        statuses.push(resp.0);
    }
    let small = route("small.bin");
    let large = route("large.bin");
    let (a, b) = tokio::join!(
        file_http(url, "GET", &small, token, "", b""),
        file_http(url, "GET", &large, token, "", b"")
    );
    assert_eq!(a.2, FILE_SMALL);
    assert_eq!(b.2, file_bytes("/large.bin"));
    let data: Vec<u8> = (0..200_000).map(|n| (n % 251) as u8).collect();
    let r = file_http(
        url,
        "POST",
        "/files/upload?cid=1&path=/uploaded.bin",
        token,
        "",
        &data,
    )
    .await;
    assert_eq!(r.0, 200);
    assert_eq!(r.2, b"ok");
    assert_eq!(
        file_http(
            url,
            "POST",
            "/files/upload?cid=1&path=/exists.txt",
            token,
            "",
            b"x"
        )
        .await
        .0,
        409
    );
    assert_eq!(
        file_http(
            url,
            "POST",
            "/files/upload?cid=1&path=/exists.txt&overwrite=1",
            token,
            "",
            b"overwrite"
        )
        .await
        .0,
        200
    );
    assert_eq!(
        file_http(
            url,
            "POST",
            "/files/mkdir?cid=1&path=/folder",
            token,
            "",
            b""
        )
        .await
        .0,
        200
    );
    assert_eq!(
        file_http(
            url,
            "POST",
            "/files/rename?cid=1&path=/small.bin&name=exists.txt",
            token,
            "",
            b""
        )
        .await
        .0,
        409
    );
    assert_eq!(
        file_http(
            url,
            "POST",
            "/files/rename?cid=1&path=/small.bin&name=renamed.bin",
            token,
            "",
            b""
        )
        .await
        .0,
        200
    );
    assert_eq!(
        file_http(
            url,
            "DELETE",
            "/files?cid=1&path=/small.bin",
            token,
            "",
            b""
        )
        .await
        .0,
        200
    );
    assert_eq!(
        file_http(url, "GET", &route("small.bin"), avatar, "", b"")
            .await
            .0,
        401
    );
    assert_eq!(
        file_http(url, "GET", &format!("/avatar/{token}/8"), "", "", b"")
            .await
            .0,
        404
    );
    let r = file_http(url, "GET", &format!("/avatar/{avatar}/8"), "", "", b"").await;
    assert_eq!(r.0, 200);
    assert_eq!(r.2, FILE_PNG);
    let r = file_http(url, "GET", &format!("/icon/{avatar}/1234"), "", "", b"").await;
    assert_eq!(r.0, 200);
    assert_eq!(r.2, FILE_PNG);
    assert_eq!(
        file_http(url, "GET", &format!("/icon/{avatar}/1"), "", "", b"")
            .await
            .0,
        404
    );
    let res = file_http(
        url,
        "POST",
        "/server/banner",
        token,
        "Content-Type: image/png\r\n",
        FILE_PNG,
    )
    .await;
    assert_eq!(res.0, 200, "{}", String::from_utf8_lossy(&res.2));
    let banner_state = ws_state(&mut ws, |v| {
        v["server"]["bannerUrl"]
            .as_str()
            .is_some_and(|s| s.starts_with("/server-banner/") && s != old)
    })
    .await;
    let banner_path = banner_state["server"]["bannerUrl"].as_str().unwrap();
    let r = file_http(url, "GET", banner_path, "", "", b"").await;
    assert_eq!(r.0, 200);
    assert_eq!(r.2, FILE_PNG);
    ws_text(&mut ws, json!({"t":"leave"})).await;
    let (stops, mutations, transfers) = mock.await.unwrap();
    assert!(stops >= 2);
    assert_eq!(mutations, 3);
    assert!(transfers >= 9);
    ws.close(None).await.unwrap();
    json!({"list":listing["entries"],"statuses":statuses,"upload":true,"rename_conflict":true,"avatars":true,"banner":true})
}
#[tokio::test]
async fn file_management_http_and_optional_kotlin_parity() {
    let (url, state, task) = start_rust_voice().await;
    let rust = file_fixture(&url, false).await;
    if let Ok(port) = std::env::var("KOTLIN_FILE_FIXTURE_PORT") {
        let p: u16 = port.parse().unwrap();
        let kotlin = file_fixture(&format!("ws://127.0.0.1:{p}/ws"), true).await;
        assert_eq!(rust, kotlin);
        println!("KOTLIN_RUST_FILES_PARITY=PASS");
    }
    if let Ok(bundle) = std::env::var("STAGE4_FRONTEND_BUNDLE") {
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = udp.local_addr().unwrap().port();
        let mock = tokio::spawn(file_mock(udp, Default::default()));
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/compatibility/frontend-files.mjs");
        let url = url.clone();
        let out = tokio::task::spawn_blocking(move || {
            std::process::Command::new("node")
                .arg(script)
                .arg(bundle)
                .arg(url)
                .arg(port.to_string())
                .output()
                .unwrap()
        })
        .await
        .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("ACTUAL_FRONTEND_FILES=PASS"));
        println!("{stdout}");
        mock.await.unwrap();
    }
    stop_rust_voice(&state, task).await;
}
#[tokio::test]
async fn refused_cover_is_not_published_and_previous_cover_survives() {
    let (url, state, task) = start_rust_voice().await;
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = udp.local_addr().unwrap();
    let (refuse, rejected) = tokio::sync::oneshot::channel();
    let mock = tokio::spawn(file_mock_with_banner_outcome(
        udp,
        Default::default(),
        Some(refuse),
    ));
    let mut ws = open_ws(&url, false).await;
    ws_text(&mut ws, request(addr)).await;
    let ready = ws_state(&mut ws, |v| {
        v["phase"] == "connected" && v["ownChannel"] == 1 && v["server"]["bannerUrl"].is_string()
    })
    .await;
    let token = ready["fileToken"].as_str().unwrap();
    let old_url = ready["server"]["bannerUrl"].as_str().unwrap();
    let r = file_http(
        &url,
        "POST",
        "/server/banner",
        token,
        "Content-Type: image/png\r\n",
        FILE_PNG,
    )
    .await;
    assert_eq!(r.0, 409);
    let rejected_url = rejected.await.unwrap();
    let canonical = gateway::storage::history::server_key(&addr.ip().to_string(), addr.port());
    let key = gateway::storage::banner::scoped_key(&canonical, &rejected_url);
    assert_eq!(
        file_http(&url, "GET", &format!("/server-banner/{key}"), "", "", b"")
            .await
            .0,
        404
    );
    let old = file_http(&url, "GET", old_url, "", "", b"").await;
    assert_eq!(old.0, 200);
    assert_eq!(old.2, FILE_PNG);
    ws_text(&mut ws, json!({"t":"leave"})).await;
    assert_eq!(mock.await.unwrap().1, 1);
    ws.close(None).await.unwrap();
    stop_rust_voice(&state, task).await;
}
#[tokio::test]
async fn interrupted_stream_and_upload_cleanup_keep_heartbeat() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (url, state, task) = start_rust_voice().await;
    let addr_str = url
        .strip_prefix("ws://")
        .unwrap()
        .strip_suffix("/ws")
        .unwrap();
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = udp.local_addr().unwrap();
    let stall = std::sync::Arc::new(tokio::sync::Notify::new());
    let mock = tokio::spawn(file_mock(udp, stall.clone()));
    let mut ws = open_ws(&url, false).await;
    ws_text(&mut ws, request(addr)).await;
    let v = ws_state(&mut ws, |v| {
        v["phase"] == "connected" && v["ownChannel"] == 1
    })
    .await;
    let token = v["fileToken"].as_str().unwrap();
    if !v["server"]["bannerUrl"].is_string() {
        ws_state(&mut ws, |v| v["server"]["bannerUrl"].is_string()).await;
    }
    let f = state
        .sessions
        .files(state.sessions.file_connection(token).unwrap())
        .unwrap();
    // Early EOF after a committed large response: 200 header, shorter body, no extra JSON/string.
    let r = file_http(
        &url,
        "GET",
        "/files/download?cid=1&path=/large-short.bin",
        token,
        "",
        b"",
    )
    .await;
    assert_eq!(r.0, 200);
    assert!(r.1.to_ascii_lowercase().contains("content-length: 200000"));
    assert!(
        r.2.len() <= 1024 && r.2.iter().all(|b| *b == 6),
        "truncation must not append an error body"
    );
    let mut client = tokio::net::TcpStream::connect(addr_str).await.unwrap();
    client.write_all(format!("GET /files/download?cid=1&path=/stall.bin HTTP/1.1\r\nHost: {addr_str}\r\nx-file-token: {token}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    timeout(Duration::from_secs(3), stall.notified())
        .await
        .unwrap();
    let mut buffer = [0; 4096];
    let n = timeout(Duration::from_secs(2), client.read(&mut buffer))
        .await
        .unwrap()
        .unwrap();
    assert!(n > 0);
    assert_eq!(f.transfer.active(), 1);
    for n in 0..10 {
        ws_text(&mut ws, json!({"t":"ping","v":n})).await;
        assert_eq!(ws_state(&mut ws, |v| v["t"] == "pong").await["v"], n);
    }
    drop(client);
    timeout(Duration::from_secs(3), async {
        while f.transfer.active() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let mut up = tokio::net::TcpStream::connect(addr_str).await.unwrap();
    up.write_all(format!("POST /files/upload?cid=1&path=/cancel-upload.bin HTTP/1.1\r\nHost: {addr_str}\r\nx-file-token: {token}\r\nContent-Length: 200000\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    timeout(Duration::from_secs(3), stall.notified())
        .await
        .unwrap();
    assert_eq!(f.transfer.active(), 1);
    drop(up);
    timeout(Duration::from_secs(3), async {
        while f.transfer.active() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    // Disconnect while a large TCP response remains stalled, even if browser stays open.
    let mut client = tokio::net::TcpStream::connect(addr_str).await.unwrap();
    client.write_all(format!("GET /files/download?cid=1&path=/stall.bin HTTP/1.1\r\nHost: {addr_str}\r\nx-file-token: {token}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    timeout(Duration::from_secs(3), stall.notified())
        .await
        .unwrap();
    assert_eq!(f.transfer.active(), 1);
    let mut u = tokio::net::TcpStream::connect(addr_str).await.unwrap();
    u.write_all(format!("POST /files/upload?cid=1&path=/cancel-upload.bin HTTP/1.1\r\nHost: {addr_str}\r\nx-file-token: {token}\r\nContent-Length: 200000\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    timeout(Duration::from_secs(3), stall.notified())
        .await
        .unwrap();
    ws_text(&mut ws, json!({"t":"leave"})).await;
    ws_state(&mut ws, |v| v["phase"] == "idle").await;
    drop(client);
    drop(u);
    timeout(Duration::from_secs(3), async {
        while f.transfer.active() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(f.transfer.active(), 0);
    assert_eq!(f.transfer.pending(), 0);
    let (stops, _, _) = mock.await.unwrap();
    assert!(stops >= 3);
    ws.close(None).await.unwrap();
    stop_rust_voice(&state, task).await;
    println!("HTTP_FILE_CANCELLATION_HEARTBEAT_ZERO_RESIDUAL=PASS");
}
fn stress_spec(path: &str) -> (Option<String>, Option<String>, &str) {
    let mode = path.trim_matches('/').split('/').next().unwrap_or("");
    match mode {
        "negative" => (Some("-1".into()), None, "bad"),
        "bad" => (Some("x".into()), None, "bad"),
        "missing" => (None, None, "bad"),
        "zeroBad" => (Some("0".into()), None, "bad"),
        "bigger" => (Some("1024".into()), Some("1025".into()), "bad"),
        "smaller" => (Some("1024".into()), Some("1023".into()), "bad"),
        "limit" => (Some("1073741825".into()), None, "bad"),
        "empty-eof" => (Some("1024".into()), Some("1024".into()), "empty"),
        "partial" => (Some("1024".into()), Some("1024".into()), "partial"),
        "blocked" | "timeout" => (Some("1024".into()), Some("1024".into()), "block"),
        "reset" => (Some("1024".into()), Some("1024".into()), "reset"),
        "init" => (Some("1024".into()), None, "wait"),
        "good" => (Some("1024".into()), Some("1024".into()), "good"),
        _ => {
            let n = mode.strip_prefix('n').unwrap_or("0").to_owned();
            (Some(n.clone()), Some(n), "good")
        }
    }
}
async fn stress_mock(udp: UdpSocket, notice: tokio::sync::mpsc::UnboundedSender<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut m = Mock::start(udp).await;
    m.handshake().await;
    m.connected("Stress").await;
    let mut asm = Assembler::default();
    let mut pong = 0u16;
    let mut tasks = vec![];
    loop {
        let p = m.recv().await;
        match p.header.kind {
            P::Ping => {
                m.packet(
                    P::Pong,
                    pong,
                    UNENCRYPTED,
                    &p.header.packet_id.to_be_bytes(),
                )
                .await;
                pong = pong.wrapping_add(1);
            }
            P::Command => {
                m.ack(p.header.packet_id).await;
                let Some(raw) = asm
                    .push(
                        Part {
                            data: p.body,
                            flags: p.header.flags,
                        },
                        std::time::Instant::now(),
                    )
                    .unwrap()
                else {
                    continue;
                };
                let c = codec::parse(std::str::from_utf8(&raw).unwrap()).unwrap();
                match c.name.as_str() {
                    "ftgetfilelist" => {
                        let path = c.get("path").unwrap();
                        let (size, _, _) = stress_spec(path);
                        m.cmd(&codec::build(
                            "notifyfilelist",
                            &[
                                ("cid", Some("1")),
                                ("path", Some(path)),
                                ("name", Some("blob")),
                                ("type", Some("1")),
                                ("size", size.as_deref()),
                            ],
                        ))
                        .await;
                        m.cmd(&codec::build(
                            "notifyfilelistfinished",
                            &[("cid", Some("1")), ("path", Some(path))],
                        ))
                        .await;
                        result(&mut m, &c, "0", "ok", None).await;
                    }
                    "ftinitdownload" => {
                        let name = c.get("name").unwrap().to_owned();
                        let (_, size, mode) = stress_spec(&name);
                        let mode = mode.to_owned();
                        if mode == "wait" {
                            let _ = notice.send(name);
                            continue;
                        }
                        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                        let port = listener.local_addr().unwrap().port().to_string();
                        let n = size
                            .as_deref()
                            .and_then(|s| s.parse::<u64>().ok())
                            .unwrap_or(0);
                        if n > 0 && mode != "bad" {
                            let notify = notice.clone();
                            tasks.push(tokio::spawn(async move {
                                let (mut socket, _) =
                                    timeout(Duration::from_secs(3), listener.accept())
                                        .await
                                        .unwrap()
                                        .unwrap();
                                let mut key = [0; 3];
                                socket.read_exact(&mut key).await.unwrap();
                                assert_eq!(&key, b"key");
                                let _ = notify.send(name);
                                match mode.as_str() {
                                    "block" => {
                                        let mut b = [0; 1];
                                        assert_eq!(
                                            timeout(Duration::from_secs(4), socket.read(&mut b))
                                                .await
                                                .unwrap()
                                                .unwrap(),
                                            0
                                        );
                                    }
                                    "reset" => {
                                        #[allow(deprecated)]
                                        socket.set_linger(Some(Duration::ZERO)).unwrap();
                                        drop(socket);
                                    }
                                    _ => {
                                        let bytes = [42u8; 65536];
                                        let mut remaining = if mode == "empty" {
                                            0
                                        } else if mode == "partial" {
                                            n / 2
                                        } else {
                                            n
                                        };
                                        while remaining > 0 {
                                            let len = remaining.min(65536) as usize;
                                            socket.write_all(&bytes[..len]).await.unwrap();
                                            remaining -= len as u64;
                                        }
                                        socket.shutdown().await.unwrap();
                                    }
                                }
                            }));
                        }
                        m.cmd(&codec::build(
                            "notifystartdownload",
                            &[
                                ("clientftfid", c.get("clientftfid")),
                                ("serverftfid", c.get("clientftfid")),
                                ("port", Some(&port)),
                                ("ftkey", Some("key")),
                                ("size", size.as_deref()),
                            ],
                        ))
                        .await;
                    }
                    "clientdisconnect" => {
                        m.cmd("notifyclientleftview clid=7 reasonid=8").await;
                        break;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    for t in tasks {
        t.await.unwrap();
    }
}
async fn stress_session(
    url: &str,
) -> (
    Ws,
    String,
    tokio::task::JoinHandle<()>,
    tokio::sync::mpsc::UnboundedReceiver<String>,
) {
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = udp.local_addr().unwrap();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mock = tokio::spawn(stress_mock(udp, tx));
    let mut ws = open_ws(url, false).await;
    ws_text(&mut ws, request(addr)).await;
    let v = ws_state(&mut ws, |v| {
        v["phase"] == "connected" && v["ownChannel"] == 1
    })
    .await;
    (ws, v["fileToken"].as_str().unwrap().into(), mock, rx)
}
async fn close_stress(mut ws: Ws, mock: tokio::task::JoinHandle<()>) {
    ws_text(&mut ws, json!({"t":"leave"})).await;
    ws_state(&mut ws, |v| v["phase"] == "idle").await;
    mock.await.unwrap();
    ws.close(None).await.unwrap();
}
fn stress_path(mode: &str) -> String {
    format!("/files/download?cid=1&path=/{mode}/blob")
}
async fn stream_count(url: &str, mode: &str, token: &str, expected: u64) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let addr = url
        .strip_prefix("ws://")
        .unwrap()
        .strip_suffix("/ws")
        .unwrap();
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let path = stress_path(mode);
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nx-file-token: {token}\r\n\r\n").as_bytes()).await.unwrap();
    timeout(Duration::from_secs(90), async {
        let mut h = vec![];
        let mut first = [0u8; 1];
        while !h.ends_with(b"\r\n\r\n") {
            s.read_exact(&mut first).await.unwrap();
            h.push(first[0]);
            assert!(h.len() < 8192);
        }
        let headers = String::from_utf8(h).unwrap().to_ascii_lowercase();
        assert!(headers.starts_with("http/1.1 200"));
        assert!(headers.contains(&format!("content-length: {expected}")));
        let mut buf = [0u8; 65536];
        let mut n = 0;
        loop {
            let count = s.read(&mut buf).await.unwrap();
            if count == 0 {
                break;
            }
            assert!(buf[..count].iter().all(|v| *v == 42));
            n += count as u64;
        }
        assert_eq!(n, expected);
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn file_exact_size_boundaries_including_one_gib_stream() {
    let (url, state, task) = start_rust_voice().await;
    let (ws, token, mock, _) = stress_session(&url).await;
    for n in [
        0u64,
        1,
        1024,
        65535,
        65536,
        65537,
        10 * 1024 * 1024,
        1 << 30,
    ] {
        stream_count(&url, &format!("n{n}"), &token, n).await;
        println!("HTTP_EXACT_BYTES={n}");
    }
    for (mode, status) in [
        ("missing", 502),
        ("negative", 502),
        ("bad", 502),
        ("zeroBad", 502),
        ("bigger", 502),
        ("smaller", 502),
        ("limit", 413),
        ("empty-eof", 502),
        ("partial", 502),
    ] {
        assert_eq!(
            file_http(&url, "GET", &stress_path(mode), &token, "", b"")
                .await
                .0,
            status,
            "{mode}"
        );
    }
    close_stress(ws, mock).await;
    stop_rust_voice(&state, task).await;
}
#[tokio::test]
async fn file_four_slots_cancel_waiter_timeout_reset_then_reconnect() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut state = AppState::new(
        Access::new(None, None, Some("127.0.0.1")).unwrap(),
        "missing-dist".into(),
    );
    state.sessions = gateway::session::registry::Registry::with_file_timeouts(
        Duration::from_secs(3),
        Duration::from_millis(350),
    );
    let task = tokio::spawn(app::serve(listener, state.clone()));
    let url = format!("ws://{addr}/ws");
    let (ws, token, mock, mut notices) = stress_session(&url).await;
    assert_eq!(
        file_http(&url, "GET", &stress_path("timeout"), &token, "", b"")
            .await
            .0,
        504
    );
    assert_eq!(notices.recv().await.unwrap(), "/timeout/blob");
    assert_eq!(
        file_http(&url, "GET", &stress_path("reset"), &token, "", b"")
            .await
            .0,
        502
    );
    assert_eq!(notices.recv().await.unwrap(), "/reset/blob");
    stream_count(&url, "good", &token, 1024).await;
    assert_eq!(notices.recv().await.unwrap(), "/good/blob");
    // New session with production read timeout for four active blocked streams.
    close_stress(ws, mock).await;
    stop_rust_voice(&state, task).await;
    let (url, state, task) = start_rust_voice().await;
    let (mut ws, token, mock, mut notices) = stress_session(&url).await;
    let f = state
        .sessions
        .files(state.sessions.file_connection(&token).unwrap())
        .unwrap();
    let mut blocked = vec![];
    for _ in 0..4 {
        let (url, token) = (url.clone(), token.clone());
        blocked.push(tokio::spawn(async move {
            file_http(&url, "GET", &stress_path("blocked"), &token, "", b"").await
        }));
    }
    for _ in 0..4 {
        assert_eq!(
            timeout(Duration::from_secs(3), notices.recv())
                .await
                .unwrap()
                .unwrap(),
            "/blocked/blob"
        );
    }
    assert_eq!(f.transfer.active(), 4);
    let u = url.clone();
    let t = token.clone();
    let fifth =
        tokio::spawn(async move { file_http(&u, "GET", &stress_path("good"), &t, "", b"").await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!fifth.is_finished());
    for b in blocked {
        b.abort();
        let _ = b.await;
    }
    assert_eq!(
        timeout(Duration::from_secs(3), fifth)
            .await
            .unwrap()
            .unwrap()
            .0,
        200
    );
    assert_eq!(notices.recv().await.unwrap(), "/good/blob");
    let u = url.clone();
    let t = token.clone();
    let pending =
        tokio::spawn(async move { file_http(&u, "GET", &stress_path("init"), &t, "", b"").await });
    assert_eq!(
        timeout(Duration::from_secs(3), notices.recv())
            .await
            .unwrap()
            .unwrap(),
        "/init/blob"
    );
    ws_text(&mut ws, json!({"t":"leave"})).await;
    ws_state(&mut ws, |v| v["phase"] == "idle").await;
    assert_ne!(
        timeout(Duration::from_secs(3), pending)
            .await
            .unwrap()
            .unwrap()
            .0,
        200
    );
    mock.await.unwrap();
    ws.close(None).await.unwrap();
    assert_eq!(f.transfer.active(), 0);
    assert_eq!(f.transfer.pending(), 0);
    let (mut ws, new_token, mock, _) = stress_session(&url).await;
    stream_count(&url, "good", &new_token, 1024).await;
    ws_text(&mut ws, json!({"t":"ping","v":"reconnected"})).await;
    assert_eq!(
        ws_state(&mut ws, |v| v["t"] == "pong").await["v"],
        "reconnected"
    );
    close_stress(ws, mock).await;
    stop_rust_voice(&state, task).await;
}
#[tokio::test]
async fn one_hundred_disconnect_rounds_while_other_session_serves() {
    let (url, state, task) = start_rust_voice().await;
    let (mut survivor, stoken, smock, mut sno) = stress_session(&url).await;
    for round in 0..100 {
        let (mut victim, token, mock, mut notes) = stress_session(&url).await;
        let f = state
            .sessions
            .files(state.sessions.file_connection(&token).unwrap())
            .unwrap();
        let mut requests = vec![];
        for _ in 0..3 {
            let (u, t) = (url.clone(), token.clone());
            requests.push(tokio::spawn(async move {
                file_http(&u, "GET", &stress_path("blocked"), &t, "", b"").await
            }));
        }
        for _ in 0..3 {
            assert_eq!(
                timeout(Duration::from_secs(3), notes.recv())
                    .await
                    .unwrap()
                    .unwrap(),
                "/blocked/blob"
            );
        }
        ws_text(&mut victim, json!({"t":"leave"})).await;
        ws_state(&mut victim, |v| v["phase"] == "idle").await;
        for req in requests {
            assert_ne!(
                timeout(Duration::from_secs(3), req)
                    .await
                    .unwrap()
                    .unwrap()
                    .0,
                200
            );
        }
        mock.await.unwrap();
        victim.close(None).await.unwrap();
        assert_eq!(f.transfer.active(), 0);
        assert_eq!(f.transfer.pending(), 0);
        assert_eq!(state.sessions.file_global().available_permits(), 32);
        ws_text(&mut survivor, json!({"t":"ping","v":round})).await;
        assert_eq!(
            ws_state(&mut survivor, |v| v["t"] == "pong").await["v"],
            round
        );
        stream_count(&url, "good", &stoken, 1024).await;
        assert_eq!(sno.recv().await.unwrap(), "/good/blob");
        if (round + 1) % 10 == 0 {
            println!(
                "DISCONNECT_ROUNDS={} active_transfer=0 pending=0",
                round + 1
            );
        }
    }
    close_stress(survivor, smock).await;
    stop_rust_voice(&state, task).await;
    println!("HUNDRED_DISCONNECT_ROUNDS=PASS");
}

#[path = "common/mixed_stage11.rs"]
mod mixed_stage11;
