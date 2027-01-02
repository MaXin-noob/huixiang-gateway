use bytes::Bytes;
use gateway::storage::{
    Storage,
    auth::{self, AuthStore, Binding, MapayBinding, StateRow},
    banner::{self, BannerCache, Entry},
    history::{self, History, Line},
    worker::{Worker, WorkerError},
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
fn line(time: i64, msg: &str) -> Line {
    Line {
        time,
        from: 1,
        name: "user1".into(),
        uid: "uid1".into(),
        text: msg.into(),
    }
}
fn texts(h: &mut History, s: &str, c: u32, b: i64, n: i64) -> Vec<String> {
    h.page(s, c, b, n)
        .lines
        .into_iter()
        .map(|l| l.text)
        .collect()
}
fn binding(id: i64, login: &str, blob: &[u8], now: i64, email: Option<&str>) -> Binding {
    Binding {
        github_user_id: id,
        github_login: login.into(),
        myts_username: "alice".into(),
        myts_email: email.map(str::to_owned),
        myts_session: blob.into(),
        created_at: now,
        updated_at: now,
    }
}
fn mapay(provider: &str, uid: &str, nick: Option<&str>, blob: &[u8], now: i64) -> MapayBinding {
    MapayBinding {
        provider: provider.into(),
        social_uid: uid.into(),
        provider_nickname: nick.map(str::to_owned),
        myts_username: "alice".into(),
        myts_email: nick.map(|_| "alice@example.com".into()),
        myts_session: blob.into(),
        created_at: now,
        updated_at: now,
    }
}
fn oauth(token: &str, mode: &str, account: Option<&str>, expires: i64) -> StateRow {
    StateRow {
        state: token.into(),
        mode: mode.into(),
        account_ref: account.map(str::to_owned),
        redirect_to: None,
        expires_at: expires,
    }
}
#[test]
fn binding_schema_and_rebind_preserves_created() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("auth.db");
    let a = AuthStore::open(&p).unwrap();
    assert!(a.get_binding(42).unwrap().is_none());
    a.upsert_binding(&binding(
        42,
        "octocat",
        &[1, 2, 3, 4],
        1000,
        Some("alice@example.com"),
    ))
    .unwrap();
    let b = a.get_binding(42).unwrap().unwrap();
    assert_eq!(b.github_login, "octocat");
    assert_eq!(b.myts_username, "alice");
    assert_eq!(b.myts_email.as_deref(), Some("alice@example.com"));
    assert_eq!(b.myts_session, [1, 2, 3, 4]);
    assert_eq!((b.created_at, b.updated_at), (1000, 1000));
    assert_eq!(a.find_binding("alice").unwrap().unwrap().github_user_id, 42);
    a.upsert_binding(&binding(42, "octocat-renamed", &[9, 8, 7], 2000, None))
        .unwrap();
    let b = a.get_binding(42).unwrap().unwrap();
    assert_eq!(b.github_login, "octocat-renamed");
    assert_eq!(b.myts_email, None);
    assert_eq!(b.myts_session, [9, 8, 7]);
    assert_eq!((b.created_at, b.updated_at), (1000, 2000));
    a.upsert_binding(&binding(7, "other", &[1], 3000, None))
        .unwrap();
    drop(a);
    let a = AuthStore::open(&p).unwrap();
    assert_eq!(
        a.find_binding("alice").unwrap().unwrap().github_login,
        "other"
    );
    assert_eq!(a.delete_bindings("alice").unwrap(), 2);
    assert!(a.get_binding(42).unwrap().is_none());
    assert!(a.find_binding("alice").unwrap().is_none());
    assert_eq!(a.delete_bindings("alice").unwrap(), 0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
#[test]
fn mapay_provider_specific_bindings() {
    let d = tempfile::tempdir().unwrap();
    let a = AuthStore::open(&d.path().join("auth.db")).unwrap();
    assert!(a.get_mapay("qq", "uid-1").unwrap().is_none());
    a.upsert_mapay(&mapay("qq", "uid-1", Some("大白"), &[4, 5, 6], 1000))
        .unwrap();
    a.upsert_mapay(&mapay("wx", "uid-2", None, &[7], 2000))
        .unwrap();
    let b = a.get_mapay("qq", "uid-1").unwrap().unwrap();
    assert_eq!(b.provider_nickname.as_deref(), Some("大白"));
    assert_eq!(b.myts_username, "alice");
    assert_eq!(b.myts_email.as_deref(), Some("alice@example.com"));
    assert_eq!(b.myts_session, [4, 5, 6]);
    assert_eq!((b.created_at, b.updated_at), (1000, 1000));
    a.upsert_mapay(&mapay("qq", "uid-1", None, &[8, 9], 3000))
        .unwrap();
    let b = a.get_mapay("qq", "uid-1").unwrap().unwrap();
    assert_eq!(b.provider_nickname, None);
    assert_eq!(b.myts_session, [8, 9]);
    assert_eq!((b.created_at, b.updated_at), (1000, 3000));
    let all = a.find_mapay("alice").unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(
        all.iter()
            .map(|b| b.provider.as_str())
            .collect::<std::collections::BTreeSet<_>>(),
        ["qq", "wx"].into_iter().collect()
    );
    assert_eq!(a.delete_mapay("alice", "qq").unwrap(), 1);
    assert!(a.get_mapay("qq", "uid-1").unwrap().is_none());
    assert!(a.get_mapay("wx", "uid-2").unwrap().is_some());
    assert_eq!(a.delete_mapay("alice", "qq").unwrap(), 0);
}
#[test]
fn random_state_tokens_and_expiration() {
    let d = tempfile::tempdir().unwrap();
    let mut a = AuthStore::open(&d.path().join("a.db")).unwrap();
    let states = (0..100)
        .map(|_| auth::new_state_token())
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(states.len(), 100);
    assert!(states.iter().all(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }));
    let s = auth::new_state_token();
    a.put_state(&oauth(&s, "login", None, 5000), 1000).unwrap();
    let r = a.take_state(&s, 2000).unwrap().unwrap();
    assert_eq!(r.mode, "login");
    assert!(r.account_ref.is_none());
    assert!(a.take_state(&s, 2000).unwrap().is_none());
    a.put_state(&oauth("bind", "bind", Some("cookie-id"), 9000), 1000)
        .unwrap();
    assert_eq!(
        a.take_state("bind", 2000)
            .unwrap()
            .unwrap()
            .account_ref
            .as_deref(),
        Some("cookie-id")
    );
    a.put_state(&oauth("expired", "login", None, 5000), 1000)
        .unwrap();
    assert!(a.take_state("expired", 5000).unwrap().is_none());
    a.put_state(&oauth("stale", "login", None, 1000), 1000)
        .unwrap();
    a.put_state(&oauth("fresh", "login", None, 9000), 2000)
        .unwrap();
    assert!(a.take_state("stale", 2000).unwrap().is_none());
    assert!(a.find_state("fresh", 2000).unwrap().is_some());
    assert!(a.delete_state("fresh").unwrap());
}
#[test]
fn concurrent_state_take_is_atomic_even_across_connections() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("a.db");
    let mut a = AuthStore::open(&p).unwrap();
    a.put_state(&oauth("once", "login", None, 5000), 1000)
        .unwrap();
    drop(a);
    let p2 = p.clone();
    let x = std::thread::spawn(move || {
        AuthStore::open(&p)
            .unwrap()
            .take_state("once", 2000)
            .unwrap()
            .is_some()
    });
    let y = std::thread::spawn(move || {
        AuthStore::open(&p2)
            .unwrap()
            .take_state("once", 2000)
            .unwrap()
            .is_some()
    });
    assert_ne!(x.join().unwrap(), y.join().unwrap());
}
#[test]
fn history_page_isolation_trim_clear_memory() {
    let mut h = History::open(None);
    let n = history::now_ms() - 60_000;
    for (dt, t) in [(0, "a"), (1000, "b"), (2000, "c")] {
        h.append("ts.example", 7, line(n + dt, t));
    }
    let p = h.page("ts.example", 7, 0, 2);
    assert!(p.more);
    assert_eq!(
        p.lines.iter().map(|v| v.text.as_str()).collect::<Vec<_>>(),
        ["b", "c"]
    );
    let p = h.page("ts.example", 7, n + 1000, 2);
    assert!(!p.more);
    assert_eq!(p.lines[0].text, "a");
    h.append("ts.example", 8, line(n, "in eight"));
    h.append("other.example", 7, line(n, "other server"));
    assert_eq!(texts(&mut h, "ts.example", 8, 0, 10), ["in eight"]);
    assert_eq!(texts(&mut h, "other.example", 7, 0, 10), ["other server"]);
    assert!(texts(&mut h, "ts.example", 9, 0, 10).is_empty());
    h.append("ts.example", 7, line(n - history::DAYS - 1, "too old"));
    h.append("ts.example", 7, line(n, ""));
    h.append("ts.example", 0, line(n, "bad"));
    h.append("", 7, line(n, "bad"));
    assert_eq!(texts(&mut h, "ts.example", 7, 0, 10), ["a", "b", "c"]);
    assert!(texts(&mut h, "ts.example", 0, 0, 10).is_empty());
    h.clear("ts.example").unwrap();
    assert!(texts(&mut h, "ts.example", 7, 0, 10).is_empty());
    assert_eq!(texts(&mut h, "other.example", 7, 0, 10), ["other server"]);
    for i in 0..305 {
        h.append("new", 1, line(n + i, &i.to_string()));
    }
    let p = h.page("new", 1, 0, 999);
    assert_eq!(p.lines.len(), 300);
    assert_eq!(p.lines[0].text, "5");
    for i in 2..=102 {
        h.append("new", i, line(n + 1000 + i64::from(i), "channel"));
    }
    assert!(h.page("new", 1, 0, 300).lines.is_empty());
    assert_eq!(h.page("new", 102, 0, 10).lines.len(), 1);
    assert_eq!(history::server_key("TS.EXAMPLE.", 9987), "ts.example");
    assert_eq!(history::server_key("::1", 9988), "[::1]:9988");
}
#[test]
fn history_persists_and_skips_damaged_lines() {
    use std::io::Write;
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("a/b/c");
    let n = history::now_ms() - 1000;
    let mut h = History::open(Some(p.clone()));
    h.append("ts.example", 7, line(n, "keep me"));
    drop(h);
    let file = p.join(history::filename("ts.example"));
    assert!(file.is_file());
    std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(b"broken without newline")
        .unwrap();
    let mut h = History::open(Some(p.clone()));
    assert_eq!(texts(&mut h, "ts.example", 7, 0, 10), ["keep me"]);
    h.append("ts.example", 7, line(n + 1, "after damage"));
    drop(h);
    let mut h = History::open(Some(p));
    assert_eq!(
        texts(&mut h, "ts.example", 7, 0, 10),
        ["keep me", "after damage"]
    );
    h.clear("ts.example").unwrap();
    assert!(!file.exists());
}
fn entry(data: impl Into<Bytes>, mime: &str) -> Entry {
    Entry {
        bytes: data.into(),
        mime: mime.into(),
    }
}
#[test]
fn banner_disk_roundtrip_valid_keys_memory_refill_and_damage() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    let mut c = BannerCache::new(Some(p.into()));
    for bad in [
        "../evil",
        &"a".repeat(31),
        &"a".repeat(33),
        &"A".repeat(32),
        &"g".repeat(32),
        "../../etc/passwd",
        "",
    ] {
        c.write(bad, entry("not-a-banner", "image/png"));
        assert!(c.read(bad).is_none());
        assert!(banner::read_disk(p, bad).is_none());
    }
    assert_eq!(std::fs::read_dir(p).unwrap().count(), 0);
    let key = banner::key("ts3image://fixture.png?channel=1&path=/");
    let data = entry(
        (0..1024).map(|i| (i % 251) as u8).collect::<Vec<_>>(),
        "image/png",
    );
    c.write(&key, data.clone());
    let file = p.join(format!("{key}.banner"));
    assert!(file.is_file());
    assert_eq!(banner::read_disk(p, &key), Some(data.clone()));
    drop(c);
    let mut c = BannerCache::new(Some(p.into()));
    assert_eq!(c.read(&key), Some(data.clone()));
    assert_eq!(c.memory_len(), 1);
    std::fs::remove_file(&file).unwrap();
    assert_eq!(c.read(&key), Some(data));
    let bad = banner::key("bad");
    let damaged = p.join(format!("{bad}.banner"));
    std::fs::write(&damaged, b"bad header").unwrap();
    assert!(c.read(&bad).is_none());
    assert!(!damaged.exists());
}
#[test]
fn banner_cache_directory_and_lru_disk_limits() {
    use std::{
        fs::{File, FileTimes},
        time::SystemTime,
    };
    assert_eq!(
        banner::cache_dir(Some("  /data/custom-banner  "), None),
        PathBuf::from("/data/custom-banner")
    );
    assert_eq!(
        banner::cache_dir(None, Some("/data/chat-history")),
        PathBuf::from("/data/banner-cache")
    );
    assert_eq!(
        banner::cache_dir(Some("   "), None),
        PathBuf::from("banner-cache")
    );
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    let mut c = BannerCache::new(Some(p.into()));
    let mut files = vec![];
    for i in 0..3 {
        let k = banner::key(&i.to_string());
        c.write(&k, entry(vec![i as u8; 10], "image/png"));
        let file = p.join(format!("{k}.banner"));
        File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_times(
                FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(10 - i)),
            )
            .unwrap();
        files.push(file);
    }
    banner::evict(p, 2, u64::MAX);
    assert!(!files[0].exists());
    assert!(files[1].exists());
    assert!(files[2].exists());
    banner::evict(p, 2, 0);
    assert_eq!(std::fs::read_dir(p).unwrap().count(), 0);
}
#[tokio::test]
async fn bounded_worker_drains_and_busy_does_not_block_runtime() {
    let work = Worker::start("test-bounded", 1, || 0);
    let (started, rx) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    work.submit(move |v| {
        let _ = started.send(());
        wait.recv().unwrap();
        *v += 1;
    })
    .unwrap();
    rx.await.unwrap();
    work.submit(|v| *v += 1).unwrap();
    assert_eq!(work.submit(|_| {}), Err(WorkerError::Busy));
    tokio::time::timeout(
        Duration::from_millis(100),
        tokio::time::sleep(Duration::from_millis(10)),
    )
    .await
    .unwrap();
    release.send(()).unwrap();
    work.shutdown().await;
    assert_eq!(work.submit(|_| {}), Err(WorkerError::Closed));
}
#[tokio::test]
async fn unreadable_database_degrades_and_history_still_operates() {
    let d = tempfile::tempdir().unwrap();
    let storage = Storage::open(None, None, Some(d.path().into()));
    assert!(
        storage
            .auth
            .as_ref()
            .unwrap()
            .call(|a| a.is_none())
            .await
            .unwrap()
    );
    storage
        .history
        .call(|h| h.append("s", 7, line(history::now_ms(), "kept")))
        .await
        .unwrap();
    assert_eq!(
        storage
            .history
            .call(|h| texts(h, "s", 7, 0, 10))
            .await
            .unwrap(),
        ["kept"]
    );
    storage.shutdown().await;
}
#[test]
fn optional_kotlin_storage_roundtrip() {
    let Ok(dir) = std::env::var("STAGE7_STORE_FIXTURE") else {
        return;
    };
    let p = Path::new(&dir);
    let deploy_layout = std::env::var("STAGE12_STORAGE_LAYOUT").as_deref() == Ok("1");
    let mut a = AuthStore::open(&p.join("auth.db")).unwrap();
    let b = a.get_binding(42).unwrap().unwrap();
    assert_eq!(b.github_login, "kotlin-fixture");
    assert_eq!(b.myts_session, [0, 255, 3]);
    assert_eq!((b.created_at, b.updated_at), (1000, 1000));
    assert_eq!(b.myts_email.as_deref(), Some("fixture@example.invalid"));
    let m = a.get_mapay("qq", "fixture").unwrap().unwrap();
    assert_eq!(m.provider_nickname.as_deref(), Some("旧昵称"));
    assert_eq!(m.myts_session, [4, 5, 6]);
    assert_eq!(m.created_at, 1000);
    assert_eq!(
        a.take_state("kotlin-state", 2000)
            .unwrap()
            .unwrap()
            .account_ref
            .as_deref(),
        Some("fixture-cookie")
    );
    assert!(a.take_state("kotlin-state", 2000).unwrap().is_none());
    a.upsert_binding(&binding(42, "rust-fixture", &[9, 8, 7], 3000, None))
        .unwrap();
    a.upsert_binding(&binding(7, "new-rust", &[1, 2], 4000, None))
        .unwrap();
    a.upsert_mapay(&mapay("qq", "fixture", None, &[7, 6], 3000))
        .unwrap();
    a.put_state(&oauth("rust-state", "login", None, 9000), 3000)
        .unwrap();
    drop(a);
    let other = AuthStore::open(&p.join("rust-created.db")).unwrap();
    other
        .upsert_binding(&binding(99, "rust-created", &[99, 10], 4000, None))
        .unwrap();
    drop(other);
    let mut h = History::open(Some(p.join(if deploy_layout {
        "chat-history"
    } else {
        "history"
    })));
    assert_eq!(
        texts(&mut h, "ts.example", 7, 0, 10),
        ["Kotlin 中文 fixture"]
    );
    assert!(texts(&mut h, "ts.example", 8, 0, 10).is_empty());
    h.append(
        "ts.example",
        7,
        line(history::now_ms(), "Rust 中文 fixture"),
    );
    drop(h);
    let mut c = BannerCache::new(Some(p.join(if deploy_layout {
        "banner-cache"
    } else {
        "banner"
    })));
    let k = banner::key("kotlin-banner-fixture");
    assert_eq!(c.read(&k), Some(entry(vec![0, 255, 42, 128], "image/png")));
    c.write(
        &banner::key("rust-banner-fixture"),
        entry(vec![8, 9, 254], "image/jpeg"),
    );
    println!("RUST_READ_KOTLIN_WRITE_RUST=PASS");
}

#[test]
fn sqlite_busy_timeout_is_bounded_and_recoverable() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("busy.db");
    let a = AuthStore::open(&path).unwrap();
    let lock = rusqlite::Connection::open(&path).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let start = std::time::Instant::now();
    let error = a
        .upsert_binding(&binding(1, "fixture", &[1], 1, None))
        .unwrap_err();
    assert!(
        matches!(error,rusqlite::Error::SqliteFailure(e,_) if e.code==rusqlite::ErrorCode::DatabaseBusy)
    );
    assert!(start.elapsed() >= Duration::from_secs(4) && start.elapsed() < Duration::from_secs(8));
    lock.execute_batch("COMMIT").unwrap();
    assert_eq!(
        a.upsert_binding(&binding(1, "fixture", &[1], 1, None))
            .unwrap(),
        1
    );
}
