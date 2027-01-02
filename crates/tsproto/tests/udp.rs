use std::{net::IpAddr, time::Duration};
use tokio::net::UdpSocket;
use tsproto::{
    error::ProtocolError as E,
    transport::{packet::MAX_PACKET, udp::Transport},
};
#[tokio::test]
async fn local_udp_echo_and_pinned_destination() {
    let listener = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    assert_eq!(
        Transport::connect(addr, |_| false).await.err(),
        Some(E::InvalidAddress)
    );
    let t = Transport::connect(addr, |ip: IpAddr| ip.is_loopback())
        .await
        .unwrap();
    assert!(t.local_addr().unwrap().ip().is_loopback());
    let echo = tokio::spawn(async move {
        let mut buf = [0; 500];
        let (n, peer) = listener.recv_from(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], b"fixture");
        listener.send_to(b"answer", peer).await.unwrap();
    });
    t.send(b"fixture").await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), t.receive())
            .await
            .unwrap()
            .unwrap(),
        b"answer"
    );
    assert_eq!(
        t.send(&vec![0; MAX_PACKET + 1]).await.unwrap_err(),
        E::InvalidLength
    );
    echo.await.unwrap();
}
