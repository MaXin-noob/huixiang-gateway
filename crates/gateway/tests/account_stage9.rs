//! Synthetic network-only fixtures: real gateway WS/HTTP, loopback cloud RPC, Matrix, GitHub, Mapay and temporary SQLite.
use axum::{
    Router,
    body::to_bytes,
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use gateway::{
    account::{keys, myts, net::Net, oauth, proto::*, runtime},
    security::Access,
    state::AppState,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha512};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};
use zeroize::Zeroizing;
async fn flow(r: &Rig, provider: &str, bind: bool, c: &str) -> (String, String, String) {
    let gh = provider == "github";
    let route = if gh { "github" } else { "mapay" };
    let path = format!(
        "/auth/{route}/{}start?type={provider}",
        if bind { "bind/" } else { "" }
    );
    let resp = r.get(&path, c).await;
    assert_eq!(resp.status(), 302);
    let cookie = resp.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let u = url::Url::parse(resp.headers()["location"].to_str().unwrap()).unwrap();
    let q = u.query_pairs().into_owned().collect::<HashMap<_, _>>();
    let state = if gh {
        assert_eq!(q["scope"], "read:user");
        assert_eq!(q["client_id"], "fixture");
        assert_eq!(
            q["redirect_uri"],
            "https://fixture.invalid/auth/github/callback"
        );
        assert!(!q.contains_key("client_secret"));
        q["state"].clone()
    } else {
        let cb = url::Url::parse(&q["redirect"]).unwrap();
        cb.path_segments().unwrap().next_back().unwrap().to_string()
    };
    let path = if gh {
        format!("/auth/github/callback?state={state}&code=fixture-code")
    } else {
        format!("/auth/mapay/callback/{state}?type={provider}&code=fixture-code")
    };
    (path, cookie, state)
}
#[tokio::test]
async fn github_and_mapay_bind_login_resume_unbind_and_expiry() {
    let r = Rig::new().await;
    let (mut w, live, file) = r.logged().await;
    for provider in ["github", "qq", "wx", "alipay"] {
        let gh = provider == "github";
        let route = if gh { "github" } else { "mapay" };
        let (path, proof, _) = flow(&r, provider, true, &live).await;
        let res = r.get(&path, &proof).await;
        assert!(
            res.headers()["location"]
                .to_str()
                .unwrap()
                .contains("_bind=ok")
        );
        let status = r
            .get(&format!("/auth/{route}/status"), &live)
            .await
            .text()
            .await
            .unwrap();
        let js: Value = serde_json::from_str(&status).unwrap();
        if gh {
            assert_eq!(js["bound"], true);
            assert_eq!(js["login"], "gh-fixture-user")
        } else if provider != "alipay" {
            assert_eq!(js["bindings"][provider]["bound"], true)
        } else {
            assert!(js["bindings"].get("alipay").is_none())
        }
        let blob = runtime::db(&r.state.storage, move |d| {
            if gh {
                Ok(d.get_binding(777)?.unwrap().myts_session)
            } else {
                Ok(d.get_mapay(provider, "fixture-id")?.unwrap().myts_session)
            }
        })
        .await
        .unwrap();
        assert!(!blob.windows(TOKEN.len()).any(|s| s == TOKEN.as_bytes()));
        let plain = keys::open(&AUTHKEY, &blob).unwrap();
        let j: Value = serde_json::from_slice(&plain).unwrap();
        for key in [
            "token",
            "username",
            "email",
            "syncKey",
            "bookmarkKeyError",
            "voiceMaterial",
            "voiceMaterialError",
        ] {
            assert!(j.get(key).is_some())
        }
        assert_eq!(j["email"], EMAIL);
        let (path, proof, _) = flow(&r, provider, false, "").await;
        let res = r.get(&path, &proof).await;
        assert!(
            res.headers()["location"]
                .to_str()
                .unwrap()
                .contains("_login=ok")
        );
        let replacement = res.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        let mut resumed = r.ws(Some(replacement)).await;
        until(&mut resumed, |v| v["phase"] == "signedIn").await;
        resumed.close(None).await.unwrap();
        let again = r.get(&path, "").await;
        assert!(again.headers().get("set-cookie").is_none());
        let (path, proof, st) = flow(&r, provider, false, "").await;
        runtime::db(&r.state.storage, move |d| {
            let mut row = d.find_state(&st, 0)?.unwrap();
            row.expires_at = 1;
            d.put_state(&row, 0)
        })
        .await
        .unwrap();
        assert!(
            r.get(&path, &proof).await.headers()["location"]
                .to_str()
                .unwrap()
                .contains("_login=error")
        );
        let u = r
            .http
            .post(format!("{}/auth/{route}/unbind?type={provider}", r.url))
            .header("x-file-token", &file)
            .send()
            .await
            .unwrap();
        assert_eq!(u.status(), 204);
        let (path, proof, _) = flow(&r, provider, false, "").await;
        assert!(
            r.get(&path, &proof).await.headers()["location"]
                .to_str()
                .unwrap()
                .contains("_login=unbound")
        );
    }
    send(&mut w, json!({"t":"account","act":"logout"})).await;
    until(&mut w, |v| v["phase"] == "guest").await;
    tokio::time::timeout(Duration::from_secs(2), async {
        while r.m.revoke.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .unwrap();
    w.close(None).await.unwrap();
    r.stop().await;
}
#[tokio::test]
async fn desktop_collects_concurrent_mobile_mapay_callback_only_with_original_cookie() {
    let r = Rig::new().await;
    let (mut w, live, _) = r.logged().await;
    let (path, proof, _) = flow(&r, "qq", true, &live).await;
    assert!(
        r.get(&path, &proof).await.headers()["location"]
            .to_str()
            .unwrap()
            .contains("_bind=ok")
    );
    let (path, proof, _) = flow(&r, "qq", false, "").await;
    r.m.slow_callback.store(true, Ordering::SeqCst);
    let (phone, desktop) = tokio::join!(r.get(&path, ""), async {
        tokio::time::timeout(Duration::from_secs(4), r.m.callback_arrived.notified())
            .await
            .unwrap();
        tokio::join!(r.get(&path, &proof), async {
            tokio::time::sleep(Duration::from_millis(130)).await;
            r.m.callback_continue.notify_one();
        })
        .0
    });
    assert!(phone.headers().get("set-cookie").is_none());
    assert!(
        desktop.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .starts_with("huixiang_account=")
    );
    assert!(r.get(&path, "").await.headers().get("set-cookie").is_none());
    w.close(None).await.unwrap();
    r.stop().await;
}
#[tokio::test]
async fn creates_a_new_private_direct_room_preserves_other_dms_and_serves_public_avatar() {
    let r = Rig::new().await;
    let a = r
        .get(
            &format!("/cloud-avatar/{}", gateway::account::routes::quote(PEER)),
            "",
        )
        .await;
    assert_eq!(a.status(), 200);
    assert_eq!(a.headers()["content-type"], "image/gif");
    assert_eq!(a.bytes().await.unwrap().as_ref(), b"GIF89a-synthetic");
    let (mut w, _, _) = r.logged().await;
    r.m.new_room.store(true, Ordering::SeqCst);
    send(&mut w, json!({"t":"cloud","act":"connect"})).await;
    until(&mut w, |v| v["connected"] == true).await;
    for _ in 0..2 {
        send(
            &mut w,
            json!({"t":"cloud","act":"open","friendId":"friend"}),
        )
        .await;
        let m = until(&mut w, |v| v["t"] == "cloudChat").await;
        assert!(m["error"].is_null(), "{m}");
        assert_eq!(m["roomId"], ROOM);
    }
    assert_eq!(r.m.room_creates.load(Ordering::SeqCst), 1);
    assert!(r.m.direct_saved.load(Ordering::SeqCst));
    w.close(None).await.unwrap();
    r.stop().await;
}
#[tokio::test]
async fn explicit_logout_revokes_even_if_the_websocket_immediately_closes() {
    let r = Rig::new().await;
    let (mut w, c, _) = r.logged().await;
    send(&mut w, json!({"t":"account","act":"logout"})).await;
    w.close(None).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while r.m.revoke.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .unwrap();
    assert!(r.state.accounts.get(c.split_once('=').unwrap().1).is_none());
    r.stop().await;
}
#[tokio::test]
async fn signed_account_material_is_used_only_for_current_identity() {
    let r = Rig::new().await;
    let net = &r.state.accounts.net;
    let mut saved = myts::login(
        net,
        EMAIL.into(),
        Zeroizing::new(PASS.into()),
        Zeroizing::new("123456".into()),
        "fixture-device".into(),
    )
    .await
    .unwrap();
    let voice = gateway::account::voice::Voice::read(&saved).unwrap();
    let iv = [19; 20];
    let wire = voice.proof(&iv).unwrap();
    let cmd = tsproto::command::codec::parse(&format!("proof{wire}")).unwrap();
    assert_eq!(cmd.get("acTime"), Some("77"));
    let pk: [u8; 32] = STANDARD
        .decode(cmd.get("userPubKey").unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    let sig = STANDARD.decode(cmd.get("authSign").unwrap()).unwrap();
    let en = tsproto::handshake::crypto::derive_key_nonce(true, 0, 0, 8, &iv).unwrap();
    let message = [en.key.as_slice(), en.nonce.as_slice(), b"MyTeamSpeakID"].concat();
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, pk)
        .verify(&message, &sig)
        .unwrap();
    assert!(!wire.contains(TOKEN));
    let data = gateway::account::voice::metadata(net, &saved)
        .await
        .unwrap();
    assert!(data.starts_with(b"updatemytsdata"));
    let tag = gateway::account::voice::chat_tag(net, &saved)
        .await
        .unwrap();
    let cmd = tsproto::command::codec::parse(&tag).unwrap();
    assert_eq!(cmd.name, "clientupdate");
    assert_eq!(cmd.get("return_code"), Some("quiet-myts-tag"));
    assert!(cmd.get("client_meta_data").is_none());
    let v: Value = serde_json::from_str(cmd.get("client_user_tag").unwrap()).unwrap();
    assert_eq!(v["tag"], "fixture#1");
    assert!(v["updated"].as_i64().unwrap() > 1_000_000_000_000);
    assert_eq!(
        STANDARD.decode(v["myts_token"].as_str().unwrap()).unwrap(),
        [
            bytes(1, &[1; 64]),
            bytes(2, b"provider-fixture-certificate"),
            int(3, 99),
            bytes(4, &string(1, "fixture#1"))
        ]
        .concat()
    );
    for malformed in 1..=3 {
        r.m.malformed.store(malformed, Ordering::Relaxed);
        assert!(myts::collection(net, &saved, true).await.is_err());
    }
    saved.sync_key = None;
    let n = r.m.collections.load(Ordering::SeqCst);
    assert!(myts::collection(net, &saved, true).await.is_err());
    assert_eq!(n, r.m.collections.load(Ordering::SeqCst));
    r.stop().await
}
#[test]
fn snapshot_minimal_json_and_authenticated_envelope() {
    let saved: myts::Saved = serde_json::from_value(json!({"token":"t","username":"u"})).unwrap();
    assert!(saved.valid_shape());
    assert_eq!(saved.email, "");
    assert!(serde_json::from_value::<myts::Saved>(json!({"username":"u"})).is_err());
    let j = json!({"token":"t","username":"u","syncKey":"not-base64"});
    assert!(
        !serde_json::from_value::<myts::Saved>(j)
            .unwrap()
            .valid_shape()
    );
    let wire = serde_json::to_vec(&saved).unwrap();
    let a = keys::seal(&AUTHKEY, &wire).unwrap();
    let b = keys::seal(&AUTHKEY, &wire).unwrap();
    assert_ne!(a, b);
    assert_eq!(&**keys::open(&AUTHKEY, &b).unwrap(), &wire);
}

#[path = "common/ts_peer.rs"]
mod ts_peer;
#[tokio::test]
async fn account_ws_to_ts_voice_proof_and_public_metadata_no_private_identity_frame() {
    use tsproto::{
        command::codec,
        transport::packet::{PacketType as Packet, UNENCRYPTED},
    };
    let r = Rig::new().await;
    let (mut w, _, _) = r.logged().await;
    let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let peer = udp.local_addr().unwrap();
    let (done, wait) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let mut m = ts_peer::Mock::start(udp).await;
        let cmd = m.handshake().await;
        let sig = STANDARD.decode(cmd.get("authSign").unwrap()).unwrap();
        let key = STANDARD.decode(cmd.get("userPubKey").unwrap()).unwrap();
        let challenge =
            tsproto::handshake::crypto::derive_key_nonce(true, 0, 0, 8, &m.last_iv).unwrap();
        ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key)
            .verify(
                &[
                    challenge.key.as_slice(),
                    challenge.nonce.as_slice(),
                    b"MyTeamSpeakID",
                ]
                .concat(),
                &sig,
            )
            .unwrap();
        assert_eq!(cmd.get("acTime"), Some("77"));
        m.connected("Account stage9").await;
        let (mut data, mut tag) = (false, false);
        while !(data && tag) {
            let p = m.recv().await;
            match p.header.kind {
                Packet::Command => {
                    m.ack(p.header.packet_id).await;
                    let c = codec::parse(std::str::from_utf8(&p.body).unwrap()).unwrap();
                    match c.name.as_str() {
                        "updatemytsdata" => {
                            data = true;
                            assert_eq!(c.get("myts_certificate"), Some("test-attested-public-data"))
                        }
                        "clientupdate" if c.get("client_user_tag").is_some() => {
                            tag = true;
                            assert!(c.get("client_user_tag").unwrap().contains("fixture#1"));
                            assert!(c.get("client_meta_data").is_none())
                        }
                        _ => {}
                    }
                }
                Packet::Ping => {
                    m.packet(
                        Packet::Pong,
                        0,
                        UNENCRYPTED,
                        &p.header.packet_id.to_be_bytes(),
                    )
                    .await
                }
                _ => {}
            }
        }
        done.send(()).unwrap();
        m.until_disconnect().await
    });
    send(&mut w,json!({"t":"connect","host":"127.0.0.1","port":peer.port(),"nickname":"account-fixture","guest":false,"cloudIdentityId":"synthetic-id"})).await;
    until(&mut w, |v| {
        assert_ne!(
            v["t"], "identity",
            "synced private key must never be returned to browser"
        );
        v["t"] == "state" && v["phase"] == "connected"
    })
    .await;
    tokio::time::timeout(Duration::from_secs(5), wait)
        .await
        .unwrap()
        .unwrap();
    send(&mut w, json!({"t":"leave"})).await;
    until(&mut w, |v| v["t"] == "state" && v["phase"] == "idle").await;
    send(&mut w, json!({"t":"account","act":"refresh"})).await;
    until(&mut w, |v| {
        v["phase"] == "signedIn" && v["identitiesLoading"] == false
    })
    .await;
    server.await.unwrap();
    w.close(None).await.unwrap();
    r.stop().await
}
#[tokio::test]
async fn provider_failures_return_fixed_results_without_issuing_credentials() {
    let r = Rig::new().await;
    let (mut ws, c, _) = r.logged().await;
    for mode in 1..=4 {
        let (path, proof, _) = flow(&r, "github", true, &c).await;
        r.m.provider_error.store(mode, Ordering::SeqCst);
        let res = r.get(&path, &proof).await;
        assert!(
            res.headers()["location"]
                .to_str()
                .unwrap()
                .ends_with("github_bind=error")
        );
        assert!(!res.headers().contains_key("set-cookie"));
    }
    for mode in 1..=3 {
        r.m.provider_error.store(mode, Ordering::SeqCst);
        let res = r.get("/auth/mapay/start?type=wx", "").await;
        assert!(
            res.headers()["location"]
                .to_str()
                .unwrap()
                .ends_with("mapay_login=error&mapay_type=wx")
        );
        r.m.provider_error.store(0, Ordering::SeqCst);
        let (path, proof, _) = flow(&r, "qq", false, "").await;
        r.m.provider_error.store(mode, Ordering::SeqCst);
        assert!(
            r.get(&path, &proof).await.headers()["location"]
                .to_str()
                .unwrap()
                .ends_with("mapay_login=error&mapay_type=qq")
        )
    }
    assert!(
        r.get("/auth/mapay/start?type=other", "").await.headers()["location"]
            .to_str()
            .unwrap()
            .ends_with("mapay_login=error")
    );
    ws.close(None).await.unwrap();
    r.stop().await;
}
#[tokio::test]
async fn pending_refresh_can_logout_without_blocking_heartbeat_or_repopulating_tab() {
    let r = Rig::new().await;
    let (mut w, c, _) = r.logged().await;
    r.m.slow_profile.store(true, Ordering::SeqCst);
    send(&mut w, json!({"t":"account","act":"refresh"})).await;
    until(&mut w, |v| {
        v["phase"] == "signedIn" && v["identitiesLoading"] == true
    })
    .await;
    send(&mut w, json!({"t":"ping","v":97})).await;
    until(&mut w, |v| v["t"] == "pong" && v["v"] == 97).await;
    send(&mut w, json!({"t":"account","act":"logout"})).await;
    until(&mut w, |v| v["phase"] == "guest").await;
    r.m.delay.notify_waiters();
    assert!(r.state.accounts.get(c.split_once('=').unwrap().1).is_none());
    send(&mut w, json!({"t":"cloud","act":"connect"})).await;
    until(&mut w, |v| v["t"] == "cloud" && v["error"] == "MYTS_103").await;
    w.close(None).await.unwrap();
    r.stop().await
}
const EMAIL: &str = "fixture@example.invalid";
const PASS: &str = "stage9-fixture-password";
const TOKEN: &str = "fixture-private-session";
const MX: &str = "@fixture:chat.tmspk.net";
const PEER: &str = "@friend:chat.tmspk.net";
const ROOM: &str = "!test:chat.tmspk.net";
const AUTHKEY: [u8; 32] = [17; 32];
#[derive(Default)]
struct Mock {
    sent: AtomicUsize,
    revoke: AtomicUsize,
    otp_asked: AtomicUsize,
    encrypted: AtomicBool,
    upload: AtomicUsize,
    expired: AtomicBool,
    reads: AtomicUsize,
    malformed: AtomicUsize,
    collections: AtomicUsize,
    provider_error: AtomicUsize,
    slow_profile: AtomicBool,
    new_room: AtomicBool,
    room_creates: AtomicUsize,
    direct_saved: AtomicBool,
    slow_callback: AtomicBool,
    callback_arrived: tokio::sync::Notify,
    callback_continue: tokio::sync::Notify,
    delay: tokio::sync::Notify,
}
fn encrypted_item(b: &[u8]) -> Vec<u8> {
    use ctr::cipher::{KeyIvInit, StreamCipher};
    let iv = [7; 16];
    let mut c = b.to_vec();
    let mut aes = ctr::Ctr128LE::<aes::Aes256>::new_from_slices(&[8; 32], &iv).unwrap();
    aes.apply_keystream(&mut c);
    [iv.as_slice(), &c, Sha512::digest(b).as_slice()].concat()
}
fn identity_record() -> (String, String) {
    let id = tsproto::handshake::identity::Identity::from_scalar(&[9; 32], 0).unwrap();
    (id.export().unwrap(), id.uid)
}
fn group(ids: bool, mal: usize) -> Vec<u8> {
    let id = "synthetic-id";
    let meta = if ids {
        [
            int(6, 1),
            string(2, if mal == 2 { "wrong" } else { id }),
            bytes(
                17,
                &[
                    string(1, &identity_record().0),
                    string(2, "Default"),
                    string(3, "Synth"),
                ]
                .concat(),
            ),
        ]
        .concat()
    } else {
        [
            string(2, id),
            bytes(
                16,
                &[
                    string(1, "Test"),
                    string(2, "server.invalid"),
                    int(3, 9987),
                    string(4, "Tester"),
                    string(7, "fixture-channel"),
                ]
                .concat(),
            ),
        ]
        .concat()
    };
    let mut cipher = encrypted_item(&meta);
    if mal == 1 {
        cipher[17] ^= 1
    }
    let record = bytes(3, &[string(1, id), bytes(3, &cipher)].concat());
    let mut details = [int(1, u64::from(ids)), record.clone()].concat();
    if mal == 3 {
        details.extend(record)
    }
    [int(1, 300), bytes(2, &details)].concat()
}
fn voice_data() -> Vec<u8> {
    use curve25519_dalek::{constants::ED25519_BASEPOINT_POINT, scalar::Scalar};
    let secret = [3u8; 32];
    let public = (ED25519_BASEPOINT_POINT * Scalar::from_bytes_mod_order(secret))
        .compress()
        .to_bytes();
    [
        bytes(
            9,
            &[
                bytes(1, &public),
                bytes(2, &bytes(2, &secret)),
                int(3, 77u64.swap_bytes()),
                bytes(4, &[4; 33]),
                bytes(5, &[6; 70]),
            ]
            .concat(),
        ),
        bytes(10, &bytes(1, b"test-attested-public-data")),
    ]
    .concat()
}
fn rpc(m: &Mock, method: &str, f: Fields) -> Vec<u8> {
    match method {
        "login" => {
            if f.s(2) != STANDARD.encode(&*keys::derive(EMAIL, PASS, "ts3Login", 48)) {
                return int(5, 202);
            }
            if f.s(6) != "123456" {
                m.otp_asked.fetch_add(1, Ordering::Relaxed);
                return int(5, if f.s(6).is_empty() { 208 } else { 209 });
            }
            let aes = keys::derive(EMAIL, PASS, "ts3Encryption", 32);
            let f1 = keys::seal(&aes, &[8; 32]).unwrap();
            let wrap = [&[2][..], &f1[f1.len() - 16..], &f1[..f1.len() - 16]].concat();
            [
                int(5, 200),
                string(2, TOKEN),
                string(8, "fixture"),
                bytes(1, &wrap),
                voice_data(),
            ]
            .concat()
        }
        "session" => int(
            1,
            if m.expired.load(Ordering::Relaxed) {
                103
            } else {
                102
            },
        ),
        "deleteSession" => {
            m.revoke.fetch_add(1, Ordering::SeqCst);
            int(1, 204)
        }
        "getAccountData" => [
            bytes(1, &int(1, 1)),
            string(2, "fixture"),
            string(3, EMAIL),
            bytes(
                5,
                &bytes(
                    1,
                    &[
                        int(1, 2),
                        string(2, "https://storage.googleapis.com/synthetic/avatar"),
                    ]
                    .concat(),
                ),
            ),
        ]
        .concat(),
        "requestServerItems" => {
            m.collections.fetch_add(1, Ordering::SeqCst);
            group(
                f.sub(2).unwrap().n(1) == Some(1),
                m.malformed.load(Ordering::Relaxed),
            )
        }
        "getContactList" => [
            bytes(2, &int(1, 1)),
            bytes(
                1,
                &[string(1, "friend"), string(2, "Friend"), string(3, PEER)].concat(),
            ),
        ]
        .concat(),
        "createAccount" => [
            bytes(1, &int(1, 1)),
            bytes(
                2,
                &[
                    string(1, "chat.tmspk.net"),
                    string(2, "fixture"),
                    string(3, "matrix-fixture"),
                ]
                .concat(),
            ),
        ]
        .concat(),
        "requestAvatarSignedUrl" => [
            bytes(1, &int(1, 1)),
            bytes(
                2,
                &[
                    string(1, f.s(2)),
                    string(2, "https://storage.googleapis.com/synthetic/avatar"),
                ]
                .concat(),
            ),
        ]
        .concat(),
        "requestUploadAvatar" | "requestDeleteAvatar" => int(1, 1),
        "getSignedBadges" => int(2, 0),
        "getActiveIdentifierList" => [
            bytes(
                1,
                &[string(1, "fixture#1"), string(2, MX), int(3, 1)].concat(),
            ),
            bytes(2, &int(1, 1)),
        ]
        .concat(),
        "requestSignedAllowedIdentifierList" => bytes(
            1,
            &[
                bytes(1, &[1; 64]),
                bytes(2, b"provider-fixture-certificate"),
                int(3, 99),
                bytes(4, &string(1, "fixture#1")),
            ]
            .concat(),
        ),
        _ => panic!("unknown fixture method"),
    }
}
fn events(enc: bool) -> Vec<Value> {
    let mut v = vec![
        json!({"type":"m.room.member","state_key":MX,"content":{"membership":"join"}}),
        json!({"type":"m.room.member","state_key":PEER,"content":{"membership":"join"}}),
    ];
    if enc {
        v.push(json!({"type":"m.room.encryption","content":{"algorithm":"m.megolm.v1.aes-sha2"}}))
    }
    v
}
async fn mock(State(m): State<Arc<Mock>>, req: Request) -> Response {
    let (p, b) = req.into_parts();
    let path = p.uri.path();
    let query: HashMap<String, String> =
        url::form_urlencoded::parse(p.uri.query().unwrap_or("").as_bytes())
            .into_owned()
            .collect();
    let b = to_bytes(b, 1024 * 1024).await.unwrap();
    if path.starts_with("/clientapi.myteamspeak.com/") {
        let n = usize::from(b[0]);
        let name = std::str::from_utf8(&b[1..1 + n]).unwrap();
        if name == "getAccountData" && m.slow_profile.load(Ordering::SeqCst) {
            m.delay.notified().await
        }
        return rpc(&m, name, Fields::parse(&b[1 + n..]).unwrap()).into_response();
    }
    let js = |j: Value| axum::Json(j).into_response();
    if path.contains("/profile/") || path.contains("/thumbnail/") {
        assert!(p.headers.get("authorization").is_none());
        if path.ends_with("/displayname") {
            return js(json!({"displayname":"Fixture Friend"}));
        }
        if path.ends_with("/avatar_url") {
            return js(json!({"avatar_url":"mxc://chat.tmspk.net/testavatar"}));
        }
        if path.contains("/thumbnail/") {
            return b"GIF89a-synthetic".to_vec().into_response();
        }
    }
    if path.contains(".well-known/") {
        return js(json!({"m.homeserver":{"base_url":"https://chat-2.tmspk.net"}}));
    }
    if path.ends_with("/r0/login") {
        let v: Value = serde_json::from_slice(&b).unwrap();
        assert_eq!(v["password"], "matrix-fixture");
        return js(
            json!({"user_id":MX,"access_token":"synthetic-matrix-token","device_id":v["device_id"]}),
        );
    }
    if path.contains("/_matrix/client/r0/") {
        assert!(path.starts_with("/chat-2.tmspk.net/"));
        assert_eq!(p.headers["authorization"], "Bearer synthetic-matrix-token");
        let enc = m.encrypted.load(Ordering::SeqCst);
        let state = events(enc);
        if m.new_room.load(Ordering::SeqCst) {
            if path.ends_with("/sync") && !m.direct_saved.load(Ordering::SeqCst) {
                return js(json!({"next_batch":"n0","rooms":{},"account_data":{"events":[]}}));
            }
            if path.ends_with("/createRoom") {
                let v: Value = serde_json::from_slice(&b).unwrap();
                assert_eq!(v["invite"], json!([PEER]));
                assert_eq!(v["is_direct"], true);
                assert_eq!(v["visibility"], "private");
                m.room_creates.fetch_add(1, Ordering::SeqCst);
                return js(json!({"room_id":ROOM}));
            }
            if path.ends_with("/m.direct") && p.method == "PUT" {
                let v: Value = serde_json::from_slice(&b).unwrap();
                assert_eq!(v[PEER], json!([ROOM]));
                assert_eq!(v["@other:chat.tmspk.net"], json!(["!keep:chat.tmspk.net"]));
                m.direct_saved.store(true, Ordering::SeqCst);
                return js(json!({}));
            }
            if path.ends_with("/m.direct") && !m.direct_saved.load(Ordering::SeqCst) {
                return js(json!({"@other:chat.tmspk.net":["!keep:chat.tmspk.net"]}));
            }
        }
        if path.ends_with("/sync") {
            return js(
                json!({"next_batch":"n1","account_data":{"events":[{"type":"m.direct","content":{(PEER):[ROOM]}}]},"rooms":{"join":{(ROOM):{"state":{"events":state},"timeline":{"prev_batch":"prev","events":[{"type":"m.room.message","event_id":"$e1","origin_server_ts":1,"sender":PEER,"content":{"body":"fixture clear"}}]}}}}}),
            );
        }
        if path.ends_with("/m.direct") {
            return js(json!({(PEER):[ROOM]}));
        }
        if path.ends_with("/state") {
            return js(json!(state));
        }
        if path.contains("/send/") {
            m.sent.fetch_add(1, Ordering::SeqCst);
            return js(json!({"event_id":"$sent"}));
        }
        if path.contains("/receipt/") {
            m.reads.fetch_add(1, Ordering::SeqCst);
            return js(json!({}));
        }
        if path.ends_with("/messages") {
            return js(
                json!({"chunk":[{"type":"m.room.message","sender":PEER,"event_id":"$old","origin_server_ts":0,"content":{"body":"older"}}]}),
            );
        }
    }
    if path.starts_with("/storage.googleapis.com/") {
        m.upload.fetch_add(1, Ordering::SeqCst);
        return StatusCode::OK.into_response();
    }
    if path == "/github.com/login/oauth/access_token" {
        assert_eq!(p.headers["accept"], "application/json");
        assert!(
            std::str::from_utf8(&b)
                .unwrap()
                .contains("client_id=fixture")
        );
        match m.provider_error.load(Ordering::SeqCst) {
            1 => return js(json!({"error":"bad_verification_code"})),
            2 => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            _ => {}
        }
        return js(json!({"access_token":"gh-fixture"}));
    }
    if path == "/api.github.com/user" {
        assert_eq!(p.headers["authorization"], "Bearer gh-fixture");
        assert_eq!(p.headers["user-agent"], "huixiang-gateway");
        match m.provider_error.load(Ordering::SeqCst) {
            3 => return StatusCode::UNAUTHORIZED.into_response(),
            4 => return js(json!({"id":777})),
            _ => {}
        }
        return js(json!({"id":777,"login":"gh-fixture-user"}));
    }
    if path == "/login.mapay.cn/connect.php" {
        assert_eq!(p.headers["accept"], "application/json");
        assert_eq!(query["appid"], "fixture");
        if query["act"] == "callback" && m.slow_callback.load(Ordering::SeqCst) {
            m.callback_arrived.notify_one();
            m.callback_continue.notified().await;
        }
        if query["act"] == "login" {
            match m.provider_error.load(Ordering::SeqCst) {
                1 => return js(json!({"code":1})),
                2 => return StatusCode::BAD_GATEWAY.into_response(),
                3 => return js(json!({"code":0})),
                _ => {}
            }
            return js(
                json!({"code":0,"url":format!("https://fixture.invalid/authorize?redirect={}",gateway::account::routes::quote(&query["redirect_uri"]))}),
            );
        }
        match m.provider_error.load(Ordering::SeqCst) {
            1 => return js(json!({"code":2})),
            2 => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            3 => return js(json!({"code":0})),
            _ => {}
        }
        return js(json!({"code":0,"social_uid":"fixture-id","nickname":"mapay-fixture"}));
    }
    StatusCode::NOT_FOUND.into_response()
}
struct Rig {
    state: AppState,
    m: Arc<Mock>,
    url: String,
    _dir: tempfile::TempDir,
    gate: tokio::task::JoinHandle<std::io::Result<()>>,
    remote: tokio::task::JoinHandle<()>,
    http: reqwest::Client,
}
type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;
impl Rig {
    async fn new() -> Self {
        let m = Arc::new(Mock::default());
        let sock = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up = sock.local_addr().unwrap();
        let router = Router::new().fallback(mock).with_state(m.clone());
        let remote = tokio::spawn(async move { axum::serve(sock, router).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::new(
            Access::new(None, Some("test-access"), Some("127.0.0.1")).unwrap(),
            dir.path().into(),
        );
        state.storage =
            gateway::storage::Storage::open(None, None, Some(dir.path().join("fixture.db")));
        state.accounts.net = Net::loopback(up).unwrap();
        state.accounts.provider = Arc::new(oauth::Config::from_source(|k| {
            Some(match k {
                "AUTH_ENCRYPTION_KEY" => STANDARD.encode(AUTHKEY),
                "GITHUB_CLIENT_ID" | "GITHUB_CLIENT_SECRET" | "MAPAY_APPID" | "MAPAY_APPKEY" => {
                    "fixture".into()
                }
                "GITHUB_REDIRECT_URI" => "https://fixture.invalid/auth/github/callback".into(),
                _ => return None,
            })
        }));
        let sock = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", sock.local_addr().unwrap());
        let gate = tokio::spawn(gateway::app::serve(sock, state.clone()));
        Self {
            state,
            m,
            url,
            _dir: dir,
            gate,
            remote,
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
        }
    }
    async fn ws(&self, c: Option<&str>) -> Ws {
        let mut req = format!("{}/ws", self.url.replace("http", "ws"))
            .into_client_request()
            .unwrap();
        if let Some(c) = c {
            req.headers_mut().insert("cookie", c.parse().unwrap());
        }
        let mut ws = connect_async(req).await.unwrap().0;
        send(&mut ws, json!({"t":"auth","token":"test-access"})).await;
        until(&mut ws, |v| v["t"] == "ready").await;
        ws
    }
    async fn stop(self) {
        self.state.shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(5), self.gate)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        self.remote.abort();
    }
    async fn get(&self, path: &str, c: &str) -> reqwest::Response {
        self.http
            .get(format!("{}{path}", self.url))
            .header("cookie", c)
            .send()
            .await
            .unwrap()
    }
    async fn logged(&self) -> (Ws, String, String) {
        let mut w = self.ws(None).await;
        send(
            &mut w,
            json!({"t":"account","act":"login","email":EMAIL,"password":PASS,"otp":"123456"}),
        )
        .await;
        until(&mut w, |v| v["phase"] == "signedIn").await;
        let id = until(&mut w, |v| v["t"] == "remember").await;
        assert_eq!(id.as_object().unwrap().len(), 2);
        let resume = id["resume"].as_str().unwrap();
        assert!(
            resume.len() == 48
                && resume
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );

        let r = self
            .http
            .post(format!("{}/account/resume", self.url))
            .body(id["resume"].as_str().unwrap().to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 204);
        let cookie = r.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .into();
        let a = until(&mut w, |v| {
            v["t"] == "account" && v["identitiesLoading"] == false
        })
        .await;
        assert_eq!(a["identities"][0]["name"], "Default");
        assert!(!a.to_string().contains(&identity_record().0));
        (w, cookie, a["fileToken"].as_str().unwrap().into())
    }
}
async fn send(w: &mut Ws, v: Value) {
    w.send(Message::Text(v.to_string().into())).await.unwrap()
}
async fn until(w: &mut Ws, ok: impl Fn(&Value) -> bool) -> Value {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let m = w.next().await.unwrap().unwrap();
            if let Message::Text(t) = m {
                assert!(
                    !t.contains(TOKEN)
                        && !t.contains(PASS)
                        && !t.contains("synthetic-matrix-token")
                );
                let v: Value = serde_json::from_str(&t).unwrap();
                if ok(&v) {
                    return v;
                }
            }
        }
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn login_wrong_password_otp_profile_bookmark_identity_and_remember() {
    let r = Rig::new().await;
    let mut w = r.ws(None).await;
    for (p, o, err) in [
        ("wrong", "", "MYTS_202"),
        (PASS, "", "MYTS_208"),
        (PASS, "000000", "MYTS_209"),
    ] {
        send(
            &mut w,
            json!({"t":"account","act":"login","email":EMAIL,"password":p,"otp":o}),
        )
        .await;
        until(&mut w, |v| v["error"] == err).await;
    }
    w.close(None).await.unwrap();
    let (mut w, c, file) = r.logged().await;
    assert_eq!(
        until(&mut w, |v| v["t"] == "bookmarks").await["items"][0]["address"],
        "server.invalid"
    );
    assert_eq!(
        until(&mut w, |v| v["t"] == "contacts").await["items"][0]["matrixId"],
        PEER
    );
    send(&mut w, json!({"t":"leave"})).await;
    send(&mut w, json!({"t":"account","act":"refresh"})).await;
    until(&mut w, |v| {
        v["phase"] == "signedIn" && v["identitiesLoading"] == false
    })
    .await;
    let mut pic = vec![0; 24];
    pic[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    pic[12..16].copy_from_slice(b"IHDR");
    pic[19] = 1;
    pic[23] = 1;
    for (verb, b, status) in [
        (reqwest::Method::POST, Some(pic), 200),
        (reqwest::Method::DELETE, None, 204),
    ] {
        let mut q = r
            .http
            .request(verb, format!("{}/account/avatar", r.url))
            .header("x-file-token", &file);
        if let Some(b) = b {
            q = q.body(b)
        }
        assert_eq!(q.send().await.unwrap().status(), status)
    }
    w.close(None).await.unwrap();
    let mut w = r.ws(Some(&c)).await;
    until(&mut w, |v| v["phase"] == "signedIn").await;
    send(&mut w, json!({"t":"account","act":"logout"})).await;
    until(&mut w, |v| v["phase"] == "guest").await;
    assert!(r.state.accounts.get(c.split_once('=').unwrap().1).is_none());
    assert_eq!(r.m.upload.load(Ordering::SeqCst), 1);
    w.close(None).await.unwrap();
    r.stop().await
}
#[tokio::test]
async fn matrix_room_sync_history_read_send_and_encrypted_room_read_only() {
    let r = Rig::new().await;
    let (mut w, _, _) = r.logged().await;
    for (req, kind) in [
        (json!({"act":"connect"}), "cloud"),
        (json!({"act":"open","friendId":"friend"}), "cloudChat"),
        (json!({"act":"history","roomId":ROOM}), "cloudChat"),
    ] {
        let mut v = req;
        v["t"] = json!("cloud");
        send(&mut w, v).await;
        until(&mut w, |v| {
            v["t"] == kind && (kind != "cloud" || v["connected"] == true) && v["error"].is_null()
        })
        .await;
    }
    send(
        &mut w,
        json!({"t":"cloud","act":"read","roomId":ROOM,"eventId":"$e1"}),
    )
    .await;
    send(
        &mut w,
        json!({"t":"cloud","act":"send","roomId":ROOM,"text":"synthetic sample"}),
    )
    .await;
    until(&mut w, |v| v["t"] == "cloudSend" && v["ok"] == true).await;
    let push = until(&mut w, |v| {
        v["t"] == "cloudMessage" && v["message"]["id"] == "$sent"
    })
    .await;
    assert_eq!(push["roomId"], ROOM);
    assert_eq!(push.as_object().unwrap().len(), 3);
    let m = push["message"].as_object().unwrap();
    assert_eq!(
        m.keys().cloned().collect::<std::collections::BTreeSet<_>>(),
        ["id", "sender", "body", "time", "encrypted"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    );
    assert_eq!(m["encrypted"], false);
    assert_eq!(m["body"], "synthetic sample");
    assert!(m["time"].as_i64().is_some_and(|n| n > 0));
    assert!(m["sender"].as_str().is_some_and(|s| s.starts_with('@')));
    r.m.encrypted.store(true, Ordering::SeqCst);
    send(
        &mut w,
        json!({"t":"cloud","act":"send","roomId":ROOM,"text":"must not send"}),
    )
    .await;
    until(&mut w, |v| v["error"] == "ENCRYPTED_ROOM").await;
    assert_eq!(r.m.sent.load(Ordering::SeqCst), 1);
    assert_eq!(r.m.reads.load(Ordering::SeqCst), 1);
    send(&mut w, json!({"t":"cloud","act":"disconnect"})).await;
    until(&mut w, |v| v["t"] == "cloud" && v["phase"] == "idle").await;
    send(&mut w, json!({"t":"cloud","act":"connect"})).await;
    until(&mut w, |v| v["connected"] == true).await;
    w.close(None).await.unwrap();
    r.stop().await
}
