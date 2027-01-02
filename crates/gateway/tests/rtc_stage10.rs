//! Real HTTP/WebSockets, distinct synthetic TS sessions behind one loopback endpoint. No external RTC/media.
use futures_util::{SinkExt, StreamExt};
use gateway::{
    app,
    rtc::{Hub, provider::Provider},
    security::Access,
    state::AppState,
};
use serde_json::{Value, json};
use std::{collections::HashMap, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    net::{TcpListener, UdpSocket},
    sync::mpsc,
    task::JoinHandle,
    time::timeout,
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};
use tsproto::{
    command::codec::{self, Command},
    transport::{
        fragment::Assembler,
        packet::{PacketType as P, UNENCRYPTED},
        reliable::Part,
    },
};
#[path = "common/ts_peer.rs"]
mod ts_peer;
type Ws = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
const WAIT: Duration = Duration::from_secs(8);
const LK: [(&str, &str); 3] = [
    ("LIVEKIT_URL", "wss://rtc.fixture.invalid"),
    ("LIVEKIT_API_KEY", "fixture-lk-key"),
    ("LIVEKIT_API_SECRET", "fixture-lk-secret-not-real"),
];
const VOLC: [(&str, &str); 2] = [
    ("VOLC_RTC_APP_ID", "0123456789abcdef01234567"),
    ("VOLC_RTC_APP_KEY", "fixture-volc-key-not-real"),
];
fn provider(which: &str) -> Provider {
    let env = match which {
        "livekit" => LK.as_slice(),
        "volcengine" => VOLC.as_slice(),
        _ => &[],
    };
    Provider::from_source(|k| {
        env.iter()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| v.to_string())
    })
    .unwrap()
}
struct Server {
    url: String,
    http: String,
    client: reqwest::Client,
    stop: tokio_util::sync::CancellationToken,
    task: Option<JoinHandle<std::io::Result<()>>>,
    _dir: tempfile::TempDir,
}
impl Server {
    async fn new(which: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut state = AppState::new(
            Access::new(
                Some("https://local.fixture.invalid"),
                Some("rtc-test"),
                Some("127.0.0.1"),
            )
            .unwrap(),
            dir.path().join("web"),
        );
        state.rtc = Hub::new(provider(which));
        state.storage =
            gateway::storage::Storage::open(Some(dir.path().join("history")), None, None);
        let stop = state.shutdown.clone();
        let task = tokio::spawn(app::serve(listener, state));
        Self {
            url: format!("ws://{addr}/ws"),
            http: format!("http://{addr}"),
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            stop,
            task: Some(task),
            _dir: dir,
        }
    }
    async fn http(&self, route: &str, key: &str, body: &str) -> (u16, Value) {
        let r = self
            .client
            .post(format!("{}/rtc/{route}", self.http))
            .header("x-file-token", key)
            .body(body.to_owned())
            .send()
            .await
            .unwrap();
        (
            r.status().as_u16(),
            serde_json::from_slice(&r.bytes().await.unwrap()).unwrap(),
        )
    }
    async fn tab(&self) -> (Ws, String) {
        let (mut ws, _) = connect_async(&self.url).await.unwrap();
        send(&mut ws, json!({"t":"auth","token":"rtc-test"})).await;
        wait(&mut ws, |v| v["t"] == "ready").await;
        send(&mut ws, json!({"t":"leave"})).await;
        let s = wait(&mut ws, |v| v["t"] == "state").await;
        (ws, s["fileToken"].as_str().unwrap().to_owned())
    }
    async fn finish(self) {
        self.stop.cancel();
        if let Some(task) = self.task {
            timeout(WAIT, task).await.unwrap().unwrap().unwrap();
        }
    }
}
async fn send(ws: &mut Ws, v: Value) {
    ws.send(Message::Text(v.to_string().into())).await.unwrap();
}
async fn wait(ws: &mut Ws, test: impl Fn(&Value) -> bool) -> Value {
    timeout(WAIT, async {
        loop {
            if let Message::Text(raw) = ws.next().await.unwrap().unwrap() {
                let v: Value = serde_json::from_str(&raw).unwrap();
                if test(&v) {
                    return v;
                }
            }
        }
    })
    .await
    .expect("expected websocket event")
}
async fn connect(ws: &mut Ws, addr: SocketAddr, chan: u32) -> Value {
    send(ws,json!({"t":"connect","host":addr.ip().to_string(),"port":addr.port(),"nickname":"guest","guest":true})).await;
    wait(ws, |v| v["phase"] == "connected" && v["ownChannel"] == chan).await
}
struct Peer {
    input: mpsc::Sender<String>,
    output: mpsc::Receiver<Command>,
    task: JoinHandle<()>,
}
impl Peer {
    async fn launch(id: u16, chan: u32) -> (SocketAddr, Self) {
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = udp.local_addr().unwrap();
        let (input, mut rx) = mpsc::channel::<String>(16);
        let (tx, output) = mpsc::channel(32);
        let task = tokio::spawn(async move {
            let mut m = ts_peer::Mock::start(udp).await;
            m.handshake().await;
            m.connected_as("Fixture", id).await;
            m.cmd(&format!(
                "notifycliententerview ctid={chan} clid={id} client_nickname=guest{id}"
            ))
            .await;
            let mut assembler = Assembler::default();
            loop {
                tokio::select! {
                    msg=rx.recv()=>match msg{Some(s)=>m.cmd(&s).await,None=>break},
                    p=m.recv()=>match p.header.kind{
                        P::Command=>{
                            m.ack(p.header.packet_id).await;
                            if let Some(bytes)=assembler.push(Part{data:p.body,flags:p.header.flags},std::time::Instant::now()).unwrap(){
                                let c=codec::parse(std::str::from_utf8(&bytes).unwrap()).unwrap();
                                if c.name=="clientdisconnect"{m.cmd(&format!("notifyclientleftview clid={id} reasonid=8")).await;break;}
                                if c.name.contains("stream") || c.name=="clientmove"{tx.send(c).await.unwrap();}
                            }
                        }
                        P::Ping=>m.packet(P::Pong,0,UNENCRYPTED,&p.header.packet_id.to_be_bytes()).await,
                        _=>{}
                    }
                }
            }
        });
        (
            addr,
            Self {
                input,
                output,
                task,
            },
        )
    }
    async fn push(&self, line: &str) {
        self.input.send(line.to_string()).await.unwrap();
    }
    async fn got(&mut self, name: &str) -> Command {
        let c = timeout(WAIT, self.output.recv())
            .await
            .unwrap_or_else(|_| panic!("fixture did not receive TS command {name}"))
            .expect("fixture peer exited");
        assert_eq!(c.name, name);
        c
    }
}
/// This fixture NAT is byte-transparent. TS identities share serverKey without mocking room computation.
async fn mux(peers: Vec<SocketAddr>) -> (SocketAddr, JoinHandle<()>) {
    let ingress = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr = ingress.local_addr().unwrap();
    (
        addr,
        tokio::spawn(async move {
            let mut remotes = HashMap::<SocketAddr, Arc<UdpSocket>>::new();
            let mut peers = peers.into_iter();
            let mut children = tokio::task::JoinSet::new();
            let mut buf = [0; 4096];
            loop {
                let (n, client) = ingress.recv_from(&mut buf).await.unwrap();
                if let std::collections::hash_map::Entry::Vacant(slot) = remotes.entry(client) {
                    let target = peers.next().unwrap();
                    let f = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
                    f.connect(target).await.unwrap();
                    slot.insert(f.clone());
                    let back = ingress.clone();
                    children.spawn(async move {
                        let mut buf = [0; 4096];
                        while let Ok(n) = f.recv(&mut buf).await {
                            if back.send_to(&buf[..n], client).await.is_err() {
                                break;
                            }
                        }
                    });
                }
                remotes[&client].send(&buf[..n]).await.unwrap();
            }
        }),
    )
}
#[tokio::test]
async fn actual_http_grants_scope_errors_and_provider_interop() {
    let mut records = vec![];
    for p in ["disabled", "livekit", "volcengine"] {
        let s = Server::new(p).await;
        let (mut ws, key) = s.tab().await;
        assert_eq!(s.http("state", "wrong", "{}").await.0, 401);
        assert_eq!(
            s.http("state", &key, "not json").await,
            (200, json!({"ok":true}))
        );
        assert_eq!(
            s.http("token", &key, "{}").await.0,
            if p == "disabled" { 503 } else { 409 }
        );
        assert_eq!(s.http("state", &key, r#"{"active":true}"#).await.0, 409);
        let denied = s
            .client
            .post(format!("{}/rtc/token", s.http))
            .header("origin", "https://other.invalid")
            .header("x-file-token", &key)
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), 403);
        if p != "disabled" {
            let (addr, peer) = Peer::launch(7, 1).await;
            connect(&mut ws, addr, 1).await;
            // Wait for final fixture nickname, not the initial roster.
            let mut ready = false;
            for _ in 0..50 {
                let (code, r) = s.http("token", &key, "{}").await;
                assert_eq!(code, 200);
                if p == "volcengine" || claims(r["token"].as_str().unwrap())["name"] == "guest7" {
                    ready = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            assert!(ready);
            for publish in [true, false] {
                let body = if publish {
                    r#"{"publish":true,"room":"forged","userId":"p999","name":"fake"}"#
                } else {
                    r#"{"publish":"true","room":"forged","userId":"p999"}"#
                };
                let (code, r) = s.http("token", &key, body).await;
                assert_eq!(code, 200);
                assert_eq!(r["provider"], p);
                let server = gateway::storage::history::server_key("127.0.0.1", addr.port());
                verify(&r, &server, publish);
                records.push(json!({"provider":p,"publish":publish,"serverKey":server,"channelId":1,"clientId":7,"name":"guest7","response":r}));
            }
            send(&mut ws, json!({"t":"leave"})).await;
            wait(&mut ws, |v| v["phase"] == "idle").await;
            assert_eq!(s.http("token", &key, "{}").await.0, 409);
            peer.task.await.unwrap();
        }
        ws.close(None).await.unwrap();
        s.finish().await;
    }
    if let Some(dir) = std::env::var_os("STAGE10_SYNTHETIC_RTC_DIR") {
        let path = std::path::PathBuf::from(dir);
        assert!(path.is_dir());
        std::fs::write(
            path.join("rtc-http-tokens.json"),
            serde_json::to_vec_pretty(&records).unwrap(),
        )
        .unwrap();
    }
}
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as URL64},
};
fn claims(token: &str) -> Value {
    serde_json::from_slice(&URL64.decode(token.split('.').nth(1).unwrap()).unwrap()).unwrap()
}
fn verify(r: &Value, server: &str, publish: bool) {
    let id = if publish { "p7" } else { "v7" };
    let room = format!(
        "r_{}",
        ring::digest::digest(
            &ring::digest::SHA1_FOR_LEGACY_USE_ONLY,
            format!("{server}|1").as_bytes()
        )
        .as_ref()[..12]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let token = r["token"].as_str().unwrap();
    use ring::hmac::{self, HMAC_SHA256, Key};
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    if r["provider"] == "livekit" {
        assert_eq!(r.as_object().unwrap().len(), 4);
        assert_eq!(r["url"], LK[0].1);
        let (d, s) = token.rsplit_once('.').unwrap();
        hmac::verify(
            &Key::new(HMAC_SHA256, LK[2].1.as_bytes()),
            d.as_bytes(),
            &URL64.decode(s).unwrap(),
        )
        .unwrap();
        let c = claims(token);
        assert_eq!(c["iss"], LK[1].1);
        assert_eq!(c["sub"], id);
        assert_eq!(c["name"], "guest7");
        assert_eq!(
            c["video"],
            json!({"room":room,"roomJoin":true,"canPublish":publish,"canSubscribe":true,"canPublishData":false})
        );
        assert!((c["nbf"].as_i64().unwrap() - (now - 10)).abs() < 5);
        assert_eq!(
            c["exp"].as_i64().unwrap() - c["nbf"].as_i64().unwrap(),
            21610
        );
    } else {
        assert_eq!(r.as_object().unwrap().len(), 6);
        assert_eq!(r["appId"], VOLC[0].1);
        assert_eq!(r["userId"], id);
        assert_eq!(r["room"], room);
        let b = STANDARD
            .decode(token.strip_prefix(&format!("001{}", VOLC[0].1)).unwrap())
            .unwrap();
        let pref = |s: &[u8]| u16::from_le_bytes(s[..2].try_into().unwrap()) as usize;
        let n = pref(&b);
        let (msg, sig) = b[2..].split_at(n);
        assert_eq!(pref(sig), 32);
        hmac::verify(&Key::new(HMAC_SHA256, VOLC[1].1.as_bytes()), msg, &sig[2..]).unwrap();
        let stamp = |i| u32::from_le_bytes(msg[i..i + 4].try_into().unwrap()) as i64;
        assert!((stamp(4) - now).abs() < 5);
        assert_eq!(stamp(8) - stamp(4), 21600);
        let mut pos = 12;
        for expected in [&room, id] {
            let n = pref(&msg[pos..]);
            assert_eq!(&msg[pos + 2..pos + 2 + n], expected.as_bytes());
            pos += 2 + n;
        }
        let n = pref(&msg[pos..]);
        assert_eq!(n, if publish { 5 } else { 1 });
        pos += 2;
        for i in (5 - n)..5 {
            assert_eq!(pref(&msg[pos..]), i);
            assert_eq!(&msg[pos + 2..pos + 6], &[0; 4]);
            pos += 6;
        }
        assert_eq!(pos, msg.len());
    }
}

async fn until_pong(ws: &mut Ws) -> Vec<Value> {
    send(ws, json!({"t":"ping","v":2121})).await;
    timeout(WAIT, async {
        let mut live = vec![];
        loop {
            if let Message::Text(m) = ws.next().await.unwrap().unwrap() {
                let v: Value = serde_json::from_str(&m).unwrap();
                if v["t"] == "weblive" {
                    live.push(v);
                } else if v["t"] == "pong" && v["v"] == 2121 {
                    return live;
                }
            }
        }
    })
    .await
    .unwrap()
}
async fn snapshot(ws: &mut Ws) -> Value {
    send(ws, json!({"t":"mute","input":true})).await;
    wait(ws, |v| v["t"] == "state" && v["inputMuted"] == true).await
}
async fn stop_peer(ws: &mut Ws, peer: Peer) {
    send(ws, json!({"t":"leave"})).await;
    wait(ws, |v| v["phase"] == "idle").await;
    timeout(WAIT, peer.task)
        .await
        .expect("local TS peer did not receive disconnect")
        .unwrap();
    ws.close(None).await.unwrap();
}
#[tokio::test]
async fn room_sync_multi_publisher_move_owner_reuse_close_and_server_isolation() {
    let s = Server::new("livekit").await;
    let (a, pa) = Peer::launch(7, 1).await;
    let (b, pb) = Peer::launch(8, 1).await;
    let (c, pc) = Peer::launch(7, 2).await;
    let (d, pd) = Peer::launch(7, 1).await;
    let (different, pe) = Peer::launch(7, 1).await;
    let (addr, relay) = mux(vec![a, b, c, d]).await;
    let (mut aw, ak) = s.tab().await;
    connect(&mut aw, addr, 1).await;
    let (mut bw, bk) = s.tab().await;
    connect(&mut bw, addr, 1).await;
    let (mut cw, _) = s.tab().await;
    connect(&mut cw, addr, 2).await;
    let (mut ew, _) = s.tab().await;
    connect(&mut ew, different, 1).await;
    for key in [&ak, &bk] {
        assert_eq!(
            s.http("state", key, r#"{"active":true}"#).await,
            (200, json!({"ok":true}))
        );
    }
    for ws in [&mut aw, &mut bw] {
        let events = until_pong(ws).await;
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["from"], 7);
        assert_eq!(events[1]["from"], 8);
        assert_eq!(events[0]["event"], "started");
    }
    for ws in [&mut cw, &mut ew] {
        assert!(until_pong(ws).await.is_empty());
        assert_eq!(snapshot(ws).await["webLive"], json!([]));
    }
    stop_peer(&mut ew, pe).await; // release one of the four permitted loopback sockets before opening the replacement
    let (mut dw, dk) = s.tab().await;
    let state = connect(&mut dw, addr, 1).await;
    assert_eq!(state["webLive"].as_array().unwrap().len(), 2);
    assert_eq!(s.http("state", &dk, r#"{"active":true}"#).await.0, 200);
    // Same identity, new owning connection. Closing the prior owner must not remove it.
    assert_eq!(until_pong(&mut bw).await.len(), 1);
    stop_peer(&mut aw, pa).await;
    assert!(until_pong(&mut bw).await.is_empty());
    assert_eq!(
        snapshot(&mut bw).await["webLive"].as_array().unwrap().len(),
        2
    );
    // A TS-initiated channel move of broadcaster 8 removes it from 1; never broadcasts its stop to 2.
    pb.push("notifyclientmoved ctid=2 clid=8").await;
    wait(&mut bw, |v| v["ownChannel"] == 2).await;
    assert_eq!(
        wait(&mut dw, |v| v["t"] == "weblive" && v["event"] == "stopped").await["from"],
        8
    );
    assert!(until_pong(&mut cw).await.is_empty());
    assert_eq!(s.http("state", &bk, r#"{"active":true}"#).await.0, 200);
    assert_eq!(until_pong(&mut cw).await[0]["from"], 8);
    // Browser disappears without posting /rtc/state false.
    bw.close(None).await.unwrap();
    assert_eq!(wait(&mut cw, |v| v["event"] == "stopped").await["from"], 8);
    pb.task.await.unwrap();
    assert_eq!(snapshot(&mut cw).await["webLive"], json!([]));
    assert!(until_pong(&mut dw).await.is_empty());
    assert_eq!(s.http("state", &dk, r#"{"active":false}"#).await.0, 200);
    assert_eq!(until_pong(&mut dw).await[0]["event"], "stopped");
    assert_eq!(s.http("state", &dk, "{}").await.0, 200);
    assert!(until_pong(&mut dw).await.is_empty());
    stop_peer(&mut dw, pd).await;
    stop_peer(&mut cw, pc).await;
    s.finish().await;
    relay.abort();
}
async fn act(w: &mut Ws, mut v: Value) {
    v["t"] = json!("stream");
    send(w, v).await;
}
async fn event(w: &mut Ws, kind: &str) -> Value {
    wait(w, |v| v["t"] == "stream" && v["event"] == kind).await
}
fn note(kind: &str, id: &str, from: &str, extras: &[(&str, &str)]) -> String {
    let mut args = vec![("id", Some(id)), ("clid", Some(from))];
    args.extend(extras.iter().map(|(k, v)| (*k, Some(*v))));
    codec::build(kind, &args)
}
#[tokio::test]
async fn native_screen_two_actual_ws_ts_wire_round_trip() {
    let s = Server::new("disabled").await;
    native_roundtrip(&s, true).await;
    s.finish().await;
}
async fn native_roundtrip(s: &Server, extended_uplink: bool) {
    let (a, mut pa) = Peer::launch(7, 1).await;
    let (b, mut pb) = Peer::launch(8, 1).await;
    let (addr, relay) = mux(vec![a, b]).await;
    let (mut aw, _) = s.tab().await;
    connect(&mut aw, addr, 1).await;
    let (mut bw, _) = s.tab().await;
    connect(&mut bw, addr, 1).await;
    act(
        &mut aw,
        json!({"act":"share","name":"测试 屏幕","kind":2,"audio":true}),
    )
    .await;
    let cmd = pa.got("setupstream").await;
    assert_eq!(cmd.get("name"), Some("测试 屏幕"));
    assert_eq!(cmd.get("audio"), Some("1"));
    assert_eq!(cmd.get("type"), Some("2"));
    assert_eq!(cmd.get("bitrate"), Some("4000"));
    pa.push("notifystreamstarted id=S clid=7").await;
    assert_eq!(event(&mut aw, "started").await["streamId"], "S");
    act(&mut bw, json!({"act":"watch","streamer":7})).await;
    assert_eq!(pb.got("requeststreaminfo").await.get("clid"), Some("7"));
    pb.push("notifystreaminfo id=S clid=7").await;
    assert_eq!(
        pb.got("joinstreamrequest").await.get("is_remove"),
        Some("0")
    );
    pa.push("notifyjoinstreamrequest id=S clid=8 is_remove=0")
        .await;
    assert_eq!(event(&mut aw, "viewer").await["viewer"], 8);
    let offer = "v=0\r\no=- 77 42 IN IP4 127.0.0.1\r\nm=video 9 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\na=fmtp:96 profile-level-id=42e01f\r\na=fmtp:99 apt=96\r\na=extmap:3 urn:3gpp:video-orientation\r\n";
    act(&mut aw, json!({"act":"offer","to":8,"sdp":offer})).await;
    let c = pa.got("respondjoinstreamrequest").await;
    let off = c.get("offer").unwrap();
    assert!(off.contains("640c1f") && !off.contains("extmap:") && !off.contains("fmtp:99"));
    pb.push(&note(
        "notifyrespondjoinstreamrequest",
        "S",
        "7",
        &[("decision", "1"), ("offer", off)],
    ))
    .await;
    let v = event(&mut bw, "offer").await;
    assert!(v["sdp"].as_str().unwrap().contains("42e01f"));
    assert_eq!(v["from"], 7);
    let ans = v["sdp"].as_str().unwrap().replace("77 42", "123 2");
    act(&mut bw, json!({"act":"answer","to":7,"sdp":ans})).await;
    let c = pb.got("streamsignaling").await;
    let sig = c.get("json").unwrap();
    assert!(sig.contains("123 42") && sig.contains("640c1f"));
    pa.push(&note("notifystreamsignaling", "S", "8", &[("json", sig)]))
        .await;
    let answer = event(&mut aw, "answer").await;
    assert!(answer["sdp"].as_str().unwrap().contains("42e034"));
    act(&mut bw,json!({"act":"candidate","to":7,"candidate":"candidate:1 1 UDP 1 127.0.0.1 9 typ host","mid":"video","mLine":1})).await;
    let c = pb.got("streamsignaling").await;
    pa.push(&note(
        "notifystreamsignaling",
        "S",
        "8",
        &[("json", c.get("json").unwrap())],
    ))
    .await;
    let v = event(&mut aw, "candidate").await;
    assert!(v["candidate"].as_str().unwrap().contains(" udp "));
    assert_eq!(v["mid"], "video");
    assert_eq!(v["mLine"], 1);
    for (act_name, kind) in [
        ("renegotiateOffer", "offer"),
        ("reconnectOffer", "reconnectOffer"),
    ] {
        act(&mut aw, json!({"act":act_name,"to":8,"sdp":offer})).await;
        let signal = if extended_uplink {
            let c = pa.got("streamsignaling").await;
            let j = c.get("json").unwrap();
            assert_eq!(serde_json::from_str::<Value>(j).unwrap()["cmd"], kind);
            j.to_string()
        } else {
            // The fixed dispatcher has no inbound browser action with either name.
            // Prove it ignored this action on a live session, rather than masking a hang.
            send(&mut aw, json!({"t":"ping","v":act_name})).await;
            wait(&mut aw, |v| v["t"] == "pong" && v["v"] == act_name).await;
            assert!(
                timeout(Duration::from_millis(300), pa.output.recv())
                    .await
                    .is_err()
            );
            eprintln!("FIXED_KOTLIN_EXTENSION_IGNORED {act_name}; normal pong");
            // Both implementations do handle a TS-originated new offer. Deliver it
            // independently for Kotlin, and use Rust's observed packet on that side.
            json!({"cmd":kind,"args":{"offer":off}}).to_string()
        };
        pb.push(&note(
            "notifystreamsignaling",
            "S",
            "7",
            &[("json", &signal)],
        ))
        .await;
        assert_eq!(event(&mut bw, "offer").await["from"], 7);
    }
    pa.push(&note(
        "notifystreamsignaling",
        "S",
        "8",
        &[("json", r#"{"cmd":"reconnect","args":{}}"#)],
    ))
    .await;
    assert_eq!(event(&mut aw, "reconnect").await["from"], 8);
    act(&mut bw, json!({"act":"unwatch"})).await;
    assert_eq!(
        pb.got("joinstreamrequest").await.get("is_remove"),
        Some("1")
    );
    pa.push("notifystreamclientleft id=S clid=8").await;
    assert_eq!(event(&mut aw, "viewerLeft").await["count"], 0);
    act(&mut aw, json!({"act":"stop"})).await;
    assert_eq!(pa.got("stopstream").await.get("id"), Some("S"));
    event(&mut aw, "stopped").await;
    stop_peer(&mut aw, pa).await;
    stop_peer(&mut bw, pb).await;
    relay.abort();
}

#[tokio::test]
#[ignore = "requires the two locally compiled original frontend modules (no network installation)"]
async fn original_frontend_rtc_http_and_gateway_stream_callbacks() {
    let bundle =
        std::env::var("STAGE4_FRONTEND_BUNDLE").expect("original gateway.ts compiled module");
    let rtc = std::env::var("STAGE10_WEBLIVE_BUNDLE").expect("original weblive.ts compiled module");
    for which in ["livekit", "volcengine"] {
        let s = Server::new(which).await;
        let (addr, mut peer) = Peer::launch(7, 1).await;
        let url = s.url.clone();
        let g = bundle.clone();
        let rtc = rtc.clone();
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/compatibility/frontend-rtc.mjs");
        let child = tokio::task::spawn_blocking(move || {
            std::process::Command::new("node")
                .arg(script)
                .arg(g)
                .arg(rtc)
                .arg(url)
                .arg(addr.port().to_string())
                .arg(which)
                .output()
                .unwrap()
        });
        let first = timeout(WAIT, peer.output.recv()).await;
        if !matches!(&first,Ok(Some(cmd)) if cmd.name=="setupstream") {
            let out = child.await.unwrap();
            panic!(
                "original frontend did not send setupstream: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        peer.push("notifystreamstarted clid=7 id=front").await;
        let second = timeout(WAIT, peer.output.recv()).await;
        if !matches!(&second,Ok(Some(cmd)) if cmd.name=="stopstream" && cmd.get("id")==Some("front"))
        {
            let received = second
                .ok()
                .flatten()
                .map(|c| (c.name.clone(), c.get("id").map(str::to_owned)));
            let out = child.await.unwrap();
            panic!(
                "wrong stop command {:?}, original frontend: {}",
                received,
                String::from_utf8_lossy(&out.stderr)
            );
        }
        peer.push("notifyserverupdated virtualserver_name=RtcStopAck")
            .await;
        let out = timeout(WAIT, child).await.unwrap().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("ACTUAL_FRONTEND_RTC=PASS"));
        peer.task.await.unwrap();
        s.finish().await;
    }
}

#[tokio::test]
async fn authenticated_no_known_channel_and_expired_file_session() {
    let s = Server::new("livekit").await;
    let (mut ws, key) = s.tab().await;
    let (addr, p) = Peer::launch(7, 99).await;
    connect(&mut ws, addr, 99).await;
    for (route, body) in [("token", "{}"), ("state", r#"{"active":true}"#)] {
        assert_eq!(
            s.http(route, &key, body).await,
            (409, json!({"ok":false,"error":"还没有加入频道"}))
        );
    }
    assert_eq!(s.http("state", &key, "{}").await, (200, json!({"ok":true})));
    p.push("notifyclientmoved ctid=1 clid=7").await;
    wait(&mut ws, |v| v["ownChannel"] == 1).await;
    assert_eq!(s.http("token", &key, "{}").await.0, 200);
    assert_eq!(s.http("state", &key, &" ".repeat(65537)).await.0, 413);
    stop_peer(&mut ws, p).await;
    timeout(WAIT, async {
        while s.http("token", &key, "{}").await.0 != 401 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    s.finish().await;
}

/// Run only against two separately launched isolated processes. Local port numbers
/// (never arbitrary URLs) are supplied by run-local.py --paired-rtc.
#[tokio::test]
#[ignore = "requires fixed Kotlin and Rust standalone loopback processes"]
async fn stage11_real_kotlin_rust_stream_and_weblive() {
    let mut observed = Vec::new();
    let key = std::env::var("STAGE11_PAIR_PORTS").unwrap();
    let ports = key
        .split(',')
        .map(|n| n.parse::<u16>().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ports.len(), 2);
    assert_ne!(ports[0], ports[1]);
    for (implementation, port) in ["kotlin", "rust"].into_iter().zip(ports) {
        eprintln!("STAGE11_PAIR {implementation}: native signaling");
        let dir = tempfile::tempdir().unwrap();
        let s = Server {
            url: format!("ws://127.0.0.1:{port}/ws"),
            http: format!("http://127.0.0.1:{port}"),
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            stop: Default::default(),
            task: None,
            _dir: dir,
        };
        native_roundtrip(&s, implementation == "rust").await;
        eprintln!("STAGE11_PAIR {implementation}: local peers and business ping");
        let (a, mut pa) = Peer::launch(7, 1).await;
        let (b, pb) = Peer::launch(8, 1).await;
        let (dest, relay) = mux(vec![a, b]).await;
        let (mut aw, ak) = s.tab().await;
        connect(&mut aw, dest, 1).await;
        let (mut bw, _) = s.tab().await;
        connect(&mut bw, dest, 1).await;
        let ping = wait(&mut aw, |x| x["t"] == "serverPing").await;
        assert_eq!(ping.as_object().unwrap().len(), 2);
        assert!(ping["v"].as_f64().is_some_and(|n| n >= 0.0));
        eprintln!("STAGE11_PAIR {implementation}: channel moves");
        for cid in [2, 1] {
            send(&mut aw, json!({"t":"join","cid":cid})).await;
            let cmd = pa.got("clientmove").await;
            assert_eq!(cmd.get("clid"), Some("7"));
            assert_eq!(cmd.get("cid"), Some(cid.to_string().as_str()));
            pa.push(&format!("notifyclientmoved clid=7 ctid={cid} reasonid=0"))
                .await;
            if let Some(rc) = cmd.get("return_code") {
                pa.push(&format!("error id=0 return_code={rc}")).await;
            }
            wait(&mut aw, |v| v["t"] == "state" && v["ownChannel"] == cid).await;
        }
        eprintln!("STAGE11_PAIR {implementation}: weblive event shapes");
        let mut frames = Vec::new();
        for (active, ev) in [(true, "started"), (false, "stopped")] {
            let response = s
                .http("state", &ak, &json!({"active":active}).to_string())
                .await;
            assert_eq!(response, (200, json!({"ok":true})));
            let f = wait(&mut bw, |x| x["t"] == "weblive" && x["event"] == ev).await;
            assert_eq!(f["from"], 7);
            frames.push(f);
        }
        stop_peer(&mut aw, pa).await;
        stop_peer(&mut bw, pb).await;
        relay.abort();
        observed.push(frames);
    }
    assert_eq!(observed[0], observed[1]);
    println!(
        "REAL_KOTLIN_RUST_STREAM_AND_WEBLIVE=PASS signaling 2 actual peers; complete started/stopped events"
    );
}
