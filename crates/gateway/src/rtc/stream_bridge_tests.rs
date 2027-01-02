//! One-for-one translations of the twelve Kotlin StreamBridgeTest cases, plus stale and malformed input.
use super::*;
use tsproto::command::codec::parse;
fn commands(out: Vec<Effect>) -> Vec<Command> {
    out.into_iter()
        .filter_map(|e| match e {
            Effect::Ts(s) => Some(parse(&s).unwrap()),
            _ => None,
        })
        .collect()
}
fn events(out: Vec<Effect>) -> Vec<Value> {
    out.into_iter()
        .filter_map(|e| match e {
            Effect::Tab(v) => Some(v),
            _ => None,
        })
        .collect()
}
fn push(b: &mut Bridge, s: &str) -> Vec<Effect> {
    b.command(1, &parse(s).unwrap())
}
fn act(b: &mut Bridge, v: Value) -> Vec<Effect> {
    b.input(1, &v)
}
fn setup(b: &mut Bridge) -> Vec<Effect> {
    act(
        b,
        json!({"act":"share","kind":2,"name":"我的屏幕","audio":false}),
    )
}
fn watch(b: &mut Bridge) -> Vec<Effect> {
    act(b, json!({"act":"watch","streamer":7}))
}
fn sharing() -> Bridge {
    let mut b = Bridge::default();
    setup(&mut b);
    push(&mut b, "notifystreamstarted id=S clid=1");
    push(&mut b, "notifyjoinstreamrequest id=S clid=7");
    b
}
fn watching() -> Bridge {
    let mut b = Bridge::default();
    watch(&mut b);
    push(&mut b, "notifystreaminfo id=W clid=7");
    b
}
const OFFER: &str = "v=0\r\no=- 135 7 IN IP4 127.0.0.1\r\nm=video 9 RTP/AVP 96 97\r\na=rtpmap:96 H264/90000\r\na=fmtp:96 profile-level-id=42e01f;packetization-mode=1\r\na=fmtp:99 apt=96\r\na=extmap:3 urn:3gpp:video-orientation\r\nm=audio 9 RTP/AVP 111\r\na=rtpmap:111 opus/48000/2\r\n";
fn remote_offer(b: &mut Bridge) -> Vec<Effect> {
    push(
        b,
        &stream::command(
            "notifyrespondjoinstreamrequest",
            &[
                ("id", "W"),
                ("clid", "7"),
                ("decision", "1"),
                ("offer", &OFFER.replace("42e01f", "640c1f")),
            ],
        ),
    )
}
#[test]
fn screen_setup() {
    let mut b = Bridge::default();
    let c = &commands(setup(&mut b))[0];
    assert_eq!(c.name, "setupstream");
    for (k, v) in [
        ("type", "2"),
        ("bitrate", "4000"),
        ("audio", "0"),
        ("name", "我的屏幕"),
    ] {
        assert_eq!(c.get(k), Some(v));
    }
}
#[test]
fn camera_setup() {
    let mut b = Bridge::default();
    let c = &commands(act(&mut b, json!({"act":"share","kind":1,"audio":true})))[0];
    assert_eq!(c.get("type"), Some("1"));
    assert_eq!(c.get("audio"), Some("1"));
    assert_eq!(c.get("bitrate"), Some("2500"));
}
#[test]
fn watch_asks_info_first() {
    let mut b = Bridge::default();
    let c = commands(watch(&mut b));
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].name, "requeststreaminfo");
    assert_eq!(c[0].get("clid"), Some("7"));
}
#[test]
fn stream_id_then_join() {
    let mut b = Bridge::default();
    watch(&mut b);
    let c = commands(push(&mut b, "notifystreaminfo id=abc clid=7"));
    assert_eq!(c[0].name, "joinstreamrequest");
    assert_eq!(c[0].get("id"), Some("abc"));
    assert_eq!(c[0].get("clid"), Some("7"));
}
#[test]
fn only_own_share_announced() {
    let mut b = Bridge::default();
    setup(&mut b);
    assert!(push(&mut b, "notifystreamstarted id=other clid=9").is_empty());
    assert_eq!(
        events(push(&mut b, "notifystreamstarted id=S clid=1"))[0],
        json!({"t":"stream","event":"started","streamId":"S","audio":false})
    );
}
#[test]
fn viewer_offer_h264_and_orientation() {
    let mut b = sharing();
    let c = commands(act(&mut b, json!({"act":"offer","to":7,"sdp":OFFER})));
    assert_eq!(c[0].name, "respondjoinstreamrequest");
    assert_eq!(c[0].get("clid"), Some("7"));
    assert_eq!(c[0].get("decision"), Some("1"));
    let s = c[0].get("offer").unwrap();
    assert!(
        s.contains("640c1f")
            && !s.contains("orientation")
            && !s.contains("fmtp:99")
            && s.contains("m=audio")
    );
}
#[test]
fn viewer_answer_restores_send_level() {
    let mut b = sharing();
    act(&mut b, json!({"act":"offer","to":7,"sdp":OFFER}));
    let j = json!({"cmd":"answer","args":{"answer":OFFER.replace("42e01f","640c1f")}}).to_string();
    let e = events(push(
        &mut b,
        &stream::command(
            "notifystreamsignaling",
            &[("id", "S"), ("clid", "7"), ("json", &j)],
        ),
    ));
    let s = e[0]["sdp"].as_str().unwrap();
    assert!(s.contains("42e034") && s.contains("level-asymmetry-allowed=1"));
}
#[test]
fn watch_browser_baseline() {
    let mut b = watching();
    let e = events(remote_offer(&mut b));
    let s = e[0]["sdp"].as_str().unwrap();
    assert!(!s.contains("640c1f") && s.contains("42e01f"));
}
#[test]
fn watch_answer_original_profile_version() {
    let mut b = watching();
    remote_offer(&mut b);
    let c = commands(act(
        &mut b,
        json!({"act":"answer","to":7,"sdp":OFFER.replace("135 7","999 1")}),
    ));
    let s = c[0].get("json").unwrap();
    assert!(s.contains("640c1f") && !s.contains("42e01f") && s.contains("o=- 999 7 "));
}
#[test]
fn ok_ack_not_failure() {
    let mut b = Bridge::default();
    setup(&mut b);
    assert!(push(&mut b, "error id=0 msg=ok return_code=stream-setup-1").is_empty());
    assert!(b.share.is_some());
}
#[test]
fn setup_refusal() {
    let mut b = Bridge::default();
    setup(&mut b);
    let e = events(push(
        &mut b,
        r"error id=2568 msg=insufficient\spermissions return_code=stream-setup-1",
    ));
    assert!(b.share.is_none());
    assert_eq!(
        e[0],
        json!({"t":"stream","event":"failed","what":"share","reason":"insufficient permissions"})
    );
}
#[test]
fn stop_tells_server() {
    let mut b = sharing();
    let mut out = act(&mut b, json!({"act":"stop"}));
    assert_eq!(events(vec![out.pop().unwrap()])[0]["event"], "stopped");
    let c = commands(out);
    assert_eq!(c[0].name, "stopstream");
    assert_eq!(c[0].get("id"), Some("S"));
}
#[test]
fn wrong_peer_limits_and_late_replies_do_not_mutate_watch_or_share() {
    let mut b = watching();
    assert!(
        push(
            &mut b,
            "notifyrespondjoinstreamrequest id=another clid=8 decision=0"
        )
        .is_empty()
    );
    assert!(push(&mut b, "notifystreamsignaling id=W clid=7 json=not-json").is_empty());
    assert!(act(&mut b, json!({"act":"candidate","to":8,"candidate":"x"})).is_empty());
    assert!(
        act(
            &mut b,
            json!({"act":"candidate","to":7,"candidate":"x".repeat(2001)})
        )
        .is_empty()
    );
    let old = b.watch.as_ref().unwrap().code.clone();
    assert_eq!(
        commands(act(&mut b, json!({"act":"watch","streamer":9})))[0].get("is_remove"),
        Some("1")
    );
    assert!(push(&mut b, &format!("error id=1 return_code={old}")).is_empty());
    assert_eq!(b.watch.as_ref().unwrap().from, 9);
    assert!(
        events(push(
            &mut b,
            "notifyrespondjoinstreamrequest clid=9 decision=0"
        ))[0]["reason"]
            .is_string()
    );
    setup(&mut b);
    act(&mut b, json!({"act":"stop"}));
    assert_eq!(
        commands(push(&mut b, "notifystreamstarted id=late clid=1"))[0].name,
        "stopstream"
    );
    assert!(b.cancelled_setup.is_none());
    assert!(b.share.is_none());
    assert!(b.watch.is_none());
}
#[test]
fn simultaneous_watch_share_ice_routes_by_recipient() {
    let mut b = sharing();
    act(&mut b, json!({"act":"watch","streamer":8}));
    push(&mut b, "notifystreaminfo id=W clid=8");
    for (to, id) in [(7, "S"), (8, "W")] {
        let c = commands(act(
            &mut b,
            json!({"act":"candidate","to":to,"candidate":"candidate:1 1 TCP 2 127.0.0.1 9 typ host"}),
        ));
        assert_eq!(c[0].get("id"), Some(id));
        assert!(c[0].get("json").unwrap().contains(" tcp "));
    }
    let m = r#"{"cmd":"joinResponse","args":{"offer":"v=0"}}"#;
    let e = events(push(
        &mut b,
        &stream::command(
            "notifystreamsignaling",
            &[("stream_id", "W"), ("clid", "8"), ("data", m)],
        ),
    ));
    assert_eq!(e[0]["event"], "offer");
    assert_eq!(e[0]["streamId"], "W");
    assert!(
        act(
            &mut b,
            json!({"act":"offer","to":7,"sdp":"x".repeat(48001)})
        )
        .is_empty()
    );
    assert!(events(push(&mut b, "notifyclientleftview clid=7"))[0]["count"] == 0);
    assert_eq!(
        events(push(&mut b, "notifystreamstopped id=W"))[0]["event"],
        "ended"
    );
}
