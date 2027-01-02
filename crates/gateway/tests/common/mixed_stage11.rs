//! Low-volume, bounded, isolated mixed workload. Separate from a soak and from process benchmarks.
use super::*;

#[tokio::test]
async fn mixed_voice_chat_files_pong_and_normal_reconnects() {
    let (url, state, task) = start_rust_voice().await;
    let mut pair = VoicePair::start(&url, false).await;
    let voice = async {
        let a = opus_frames(4);
        let b = opus_frames(5);
        for i in 0..30 {
            // The actual two clients send at the same instant, before either peer consumes.
            let pa = &a[i % a.len()];
            let pb = &b[i % b.len()];
            tokio::join!(ws_voice(&mut pair.a, 4, pa), ws_voice(&mut pair.b, 5, pb));
            let (ba, ab) = tokio::join!(ws_audio(&mut pair.a), ws_audio(&mut pair.b));
            assert_eq!(ba, expected_down(5, 8, pb));
            assert_eq!(ab, expected_down(4, 7, pa));
            ws_text(&mut pair.a, json!({"t":"ping","v":i})).await;
            assert_eq!(ws_state(&mut pair.a, |v| v["t"] == "pong").await["v"], i);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let ((), chat, files) = timeout(Duration::from_secs(25), async {
        tokio::join!(voice, chat_fixture(&url, false), file_fixture(&url, false))
    })
    .await
    .unwrap();
    assert!(chat["chats"].as_array().is_some_and(|x| !x.is_empty()));
    assert_eq!(files["upload"], true);
    pair.close().await;
    timeout(Duration::from_secs(4), async {
        while state.limiter.active() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    // A real client leaves a tiny reply unread; its peer continues to exchange complete
    // heartbeats. This is not a forced OS socket stall (that is deterministic in the pump test).
    let mut unread = open_ws(&url, false).await;
    ws_text(&mut unread, json!({"t":"ping","v":"unread-fixture"})).await;
    for i in 0..12 {
        let mut ws = open_ws(&url, false).await;
        ws_text(&mut ws, json!({"t":"ping","v":i})).await;
        assert_eq!(ws_state(&mut ws, |v| v["t"] == "pong").await["v"], i);
        ws.close(None).await.unwrap();
        timeout(Duration::from_secs(2), async {
            while state.limiter.active() > 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
    assert_eq!(
        ws_state(&mut unread, |v| v["t"] == "pong").await["v"],
        "unread-fixture"
    );
    unread.close(None).await.unwrap();
    stop_rust_voice(&state, task).await;
    assert_eq!(state.sessions.active(), 0);
    assert_eq!(state.sessions.file_global().available_permits(), 32);
    assert!(state.connections.is_empty());
    let totals = state.voice_diagnostics.totals();
    assert!(totals.downlink.voice_written >= 60);
    assert_eq!(totals.downlink.expired_drops, 0);
    assert_eq!(totals.outcomes.release_failures, 0);
    println!(
        "MIXED_STAGE11=PASS ordinary frames=60 pongs=42 reconnects=12 sessions=0 permits=32 unread peer isolated"
    );
}
