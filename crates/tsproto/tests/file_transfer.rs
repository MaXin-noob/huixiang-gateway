use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::{Semaphore, mpsc},
    time::{sleep, timeout},
};
use tsproto::{
    command::codec::{self, Command},
    file_transfer::{Error, FileTransfer},
};
fn fixture() -> (
    FileTransfer,
    mpsc::UnboundedReceiver<String>,
    Arc<Semaphore>,
) {
    let (q, rx) = mpsc::unbounded_channel();
    let global = Arc::new(Semaphore::new(32));
    let f = FileTransfer::with_timeouts(
        "127.0.0.1".parse().unwrap(),
        move |s| q.send(s).is_ok(),
        global.clone(),
        Duration::from_millis(500),
        Duration::from_millis(150),
    );
    (f, rx, global)
}
async fn cmd(rx: &mut mpsc::UnboundedReceiver<String>, name: &str) -> Command {
    let c = codec::parse(
        &timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(c.name, name);
    c
}
fn feed(f: &FileTransfer, raw: &str) {
    f.on_command(&codec::parse(raw).unwrap());
}
fn start(f: &FileTransfer, c: &Command, p: u16, size: Option<&str>) {
    let verb = if c.name == "ftinitupload" {
        "notifystartupload"
    } else {
        "notifystartdownload"
    };
    let mut raw = format!(
        "{verb} clientftfid={} serverftfid=99 port={p} ftkey=key",
        c.get("clientftfid").unwrap()
    );
    if let Some(size) = size {
        raw += &format!(" size={size}");
    }
    feed(f, &raw);
}
fn done(f: &FileTransfer, g: &Semaphore) {
    assert_eq!(f.active(), 0);
    assert_eq!(f.pending(), 0);
    assert_eq!(g.available_permits(), 32);
}
#[tokio::test]
async fn serial_same_folder_lists_do_not_swap_and_queued_cancel_does_not_send() {
    let (f, mut rx, g) = fixture();
    let a = tokio::spawn({
        let f = f.clone();
        async move { f.list(1, "/", "").await }
    });
    let ca = cmd(&mut rx, "ftgetfilelist").await;
    assert_eq!(ca.get("path"), Some("/"));
    let cancelled = tokio::spawn({
        let f = f.clone();
        async move { f.list(1, "/", "").await }
    });
    sleep(Duration::from_millis(10)).await;
    cancelled.abort();
    let _ = cancelled.await;
    let b = tokio::spawn({
        let f = f.clone();
        async move { f.list(1, "/", "").await }
    });
    assert!(timeout(Duration::from_millis(25), rx.recv()).await.is_err());
    feed(
        &f,
        "notifyfilelist cid=1 path=/ name=one type=1 size=1 datetime=123",
    );
    feed(
        &f,
        "notifyfilelist name=next type=1 size=2 datetime=123000000001",
    );
    feed(&f, "notifyfilelistfinished cid=1 path=/");
    let a = a.await.unwrap().unwrap();
    assert_eq!(a[0].name, "one");
    assert_eq!(a[0].time, 123000);
    assert_eq!(a[1].name, "next");
    assert_eq!(a[1].time, 123000000001);
    let cb = cmd(&mut rx, "ftgetfilelist").await;
    assert_ne!(ca.get("return_code"), cb.get("return_code"));
    feed(&f, "notifyfilelist cid=2 path=/ name=wrong type=1 size=1");
    feed(&f, "notifyfilelist cid=1 path=/ name=two type=1 size=1");
    feed(&f, "notifyfilelistfinished cid=1 path=/");
    let b = b.await.unwrap().unwrap();
    assert_eq!(b.len(), 1);
    assert_eq!(b[0].name, "two");
    done(&f, &g);
}
#[tokio::test]
async fn cancelled_active_list_drains_and_untagged_timeout_never_matches_new_request() {
    let (f, mut rx, g) = fixture();
    let first = tokio::spawn({
        let f = f.clone();
        async move { f.list(1, "/", "").await }
    });
    cmd(&mut rx, "ftgetfilelist").await;
    first.abort();
    let _ = first.await;
    let second = tokio::spawn({
        let f = f.clone();
        async move { f.list(1, "/", "").await }
    });
    assert!(timeout(Duration::from_millis(25), rx.recv()).await.is_err());
    feed(&f, "notifyfilelist cid=1 path=/ name=stale type=1 size=1");
    feed(&f, "notifyfilelistfinished cid=1 path=/");
    cmd(&mut rx, "ftgetfilelist").await;
    feed(&f, "notifyfilelist cid=1 path=/ name=fresh type=1 size=1");
    feed(&f, "notifyfilelistfinished cid=1 path=/");
    assert_eq!(second.await.unwrap().unwrap()[0].name, "fresh");
    done(&f, &g);
    let timed = tokio::spawn({
        let f = f.clone();
        async move { f.list(1, "/", "").await }
    });
    cmd(&mut rx, "ftgetfilelist").await;
    assert_eq!(timed.await.unwrap().unwrap_err(), Error::Timeout);
    f.expire();
    done(&f, &g);
    assert_eq!(f.list(1, "/", "").await.unwrap_err(), Error::Busy);
    feed(&f, "notifyfilelistfinished cid=1 path=/");
    let fresh = tokio::spawn({
        let f = f.clone();
        async move { f.list(1, "/", "").await }
    });
    cmd(&mut rx, "ftgetfilelist").await;
    feed(
        &f,
        "notifyfilelist cid=1 path=/ name=after-timeout type=1 size=1",
    );
    feed(&f, "notifyfilelistfinished cid=1 path=/");
    assert_eq!(fresh.await.unwrap().unwrap()[0].name, "after-timeout");
    done(&f, &g);
}
#[tokio::test]
async fn list_empty_refusal_and_size_validity() {
    let (f, mut rx, g) = fixture();
    let job = tokio::spawn({
        let f = f.clone();
        async move { f.list(1, "/", "secret-hash").await }
    });
    let c = cmd(&mut rx, "ftgetfilelist").await;
    assert_eq!(c.get("cpw"), Some("secret-hash"));
    feed(
        &f,
        &format!(
            "error id=1281 return_code={}",
            c.get("return_code").unwrap()
        ),
    );
    assert!(job.await.unwrap().unwrap().is_empty());
    let job = tokio::spawn({
        let f = f.clone();
        async move { f.list(1, "/", "").await }
    });
    let c = cmd(&mut rx, "ftgetfilelist").await;
    feed(
        &f,
        &format!(
            "error id=2568 msg=denied return_code={}",
            c.get("return_code").unwrap()
        ),
    );
    assert!(matches!(job.await.unwrap(), Err(Error::Refused(2568, _))));
    let job = tokio::spawn({
        let f = f.clone();
        async move { f.list(1, "/", "").await }
    });
    cmd(&mut rx, "ftgetfilelist").await;
    feed(
        &f,
        "notifyfilelist cid=1 path=/ name=bad type=1 size=-1|name=missing type=1|name=folder type=0",
    );
    feed(&f, "notifyfilelistfinished cid=1 path=/");
    let e = job.await.unwrap().unwrap();
    assert_eq!(e[0].size, None);
    assert_eq!(e[1].size, None);
    assert!(e[2].folder);
    done(&f, &g);
}
#[tokio::test]
async fn fixed_length_download_success_and_small_early_eof() {
    for (n, sent) in [(0, 0), (4, 4), (100_000, 100_000), (10, 0), (10, 5)] {
        let (f, mut rx, g) = fixture();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p = listener.local_addr().unwrap().port();
        let peer = tokio::spawn(async move {
            if n == 0 {
                return;
            }
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut key = [0; 3];
            socket.read_exact(&mut key).await.unwrap();
            assert_eq!(&key, b"key");
            socket.write_all(&vec![42; sent]).await.unwrap();
            socket.shutdown().await.unwrap();
        });
        let job = tokio::spawn({
            let f = f.clone();
            async move {
                f.download(1, "/file", "", 200_000, Some(n as u64))
                    .await
                    .unwrap()
                    .collect(200_000)
                    .await
            }
        });
        let c = cmd(&mut rx, "ftinitdownload").await;
        start(&f, &c, p, Some(&n.to_string()));
        let result = job.await.unwrap();
        peer.await.unwrap();
        if n == sent {
            assert_eq!(result.unwrap(), vec![42; sent]);
            assert!(timeout(Duration::from_millis(10), rx.recv()).await.is_err());
        } else {
            assert_eq!(result.unwrap_err(), Error::EarlyEof);
            assert_eq!(cmd(&mut rx, "ftstop").await.get("delete"), Some("0"));
        }
        done(&f, &g);
    }
}
#[tokio::test]
async fn download_metadata_mismatch_invalid_and_limit_stop_without_connect() {
    for (meta, error, expected, max) in [
        (None, Error::InvalidMetadata, Some(10), 100),
        (Some("-1"), Error::InvalidMetadata, Some(10), 100),
        (Some("11"), Error::SizeChanged, Some(10), 100),
        (Some("101"), Error::Limit, None, 100),
    ] {
        let (f, mut rx, g) = fixture();
        let job = tokio::spawn({
            let f = f.clone();
            async move {
                f.download(1, "/file", "", max, expected)
                    .await
                    .err()
                    .unwrap()
            }
        });
        let c = cmd(&mut rx, "ftinitdownload").await;
        start(&f, &c, 1, meta);
        assert_eq!(job.await.unwrap(), error);
        cmd(&mut rx, "ftstop").await;
        done(&f, &g);
    }
}
#[tokio::test]
async fn transfer_timeout_and_abort_close_owned_tcp() {
    let (f, mut rx, g) = fixture();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let peer = tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut key = [0; 3];
        s.read_exact(&mut key).await.unwrap();
        let mut b = [0; 1];
        assert_eq!(
            timeout(Duration::from_secs(2), s.read(&mut b))
                .await
                .unwrap()
                .unwrap(),
            0
        );
    });
    let job = tokio::spawn({
        let f = f.clone();
        async move {
            f.download(1, "/slow", "", 10, Some(10))
                .await
                .unwrap()
                .collect(10)
                .await
        }
    });
    let c = cmd(&mut rx, "ftinitdownload").await;
    start(&f, &c, port, Some("10"));
    assert_eq!(job.await.unwrap().unwrap_err(), Error::Timeout);
    cmd(&mut rx, "ftstop").await;
    peer.await.unwrap();
    done(&f, &g);
    let job = tokio::spawn({
        let f = f.clone();
        async move { f.download(1, "/late", "", 10, Some(10)).await }
    });
    let c = cmd(&mut rx, "ftinitdownload").await;
    job.abort();
    let _ = job.await;
    done(&f, &g);
    start(&f, &c, 1, Some("10"));
    cmd(&mut rx, "ftstop").await;
    done(&f, &g);
}
#[tokio::test]
async fn cancelled_start_stops_only_the_late_reply_for_its_own_direction() {
    let (f, mut rx, g) = fixture();
    let job = tokio::spawn({
        let f = f.clone();
        async move { f.download(1, "/late", "", 10, Some(10)).await }
    });
    let c = cmd(&mut rx, "ftinitdownload").await;
    job.abort();
    let _ = job.await;
    let id = c.get("clientftfid").unwrap();
    feed(
        &f,
        &format!("notifystartupload clientftfid={id} serverftfid=21 port=1 ftkey=key"),
    );
    assert!(
        rx.try_recv().is_err(),
        "a late reply of another direction must never stop/delete an upload"
    );
    feed(
        &f,
        &format!("notifystatusfiletransfer clientftfid={id} status=0"),
    );
    feed(&f, &format!("notifystartdownload clientftfid={id}"));
    start(&f, &c, 1, Some("10"));
    let stop = cmd(&mut rx, "ftstop").await;
    assert_eq!(stop.get("serverftfid"), Some("99"));
    assert_eq!(stop.get("delete"), Some("0"));
    assert!(rx.try_recv().is_err());
    done(&f, &g);
}
#[tokio::test]
async fn upload_success_and_disconnect_cancel() {
    for cancel in [false, true] {
        let (f, mut rx, g) = fixture();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let peer = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut key = [0; 3];
            s.read_exact(&mut key).await.unwrap();
            assert_eq!(&key, b"key");
            let mut bytes = vec![];
            timeout(Duration::from_secs(2), s.read_to_end(&mut bytes))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(bytes, if cancel { vec![] } else { vec![1, 2, 3] });
            s.shutdown().await.unwrap();
        });
        let request = tokio::spawn({
            let f = f.clone();
            async move { f.upload(1, "/file", "hash", 3, false).await }
        });
        let c = cmd(&mut rx, "ftinitupload").await;
        assert_eq!(c.get("size"), Some("3"));
        assert_eq!(c.get("overwrite"), Some("0"));
        start(&f, &c, port, None);
        let mut up = request.await.unwrap().unwrap();
        if cancel {
            f.close();
            assert_eq!(up.write(&[1, 2, 3]).await.unwrap_err(), Error::Closed);
            drop(up);
        } else {
            up.write(&[1, 2, 3]).await.unwrap();
            up.finish().await.unwrap();
        }
        peer.await.unwrap();
        done(&f, &g);
    }
}
