use std::time::{Duration, Instant};
use tsproto::{
    error::ProtocolError as E,
    transport::{
        compression,
        fragment::{Assembler, split},
        packet::{COMPRESSED, FRAGMENTED, MAX_CONTENT, PacketType},
        reliable::{Part, ReceiveWindow, ReliableSend},
    },
};
fn part(bytes: &[u8], flags: u8) -> Part {
    Part {
        data: bytes.to_vec(),
        flags,
    }
}
#[test]
fn ordered_window_reordering_duplicates_and_wrap() {
    let mut r = ReceiveWindow::default();
    assert_eq!(r.push(65534, part(b"a", 0)).unwrap()[0].data, b"a");
    assert!(r.push(65536, part(b"c", 0)).unwrap().is_empty());
    assert!(r.push(65536, part(b"duplicate", 0)).unwrap().is_empty());
    assert_eq!(r.waiting(), 1);
    let ready = r.push(65535, part(b"b", 0)).unwrap();
    assert_eq!(ready.len(), 2);
    assert_eq!(ready[0].data, b"b");
    assert_eq!(ready[1].data, b"c");
    assert!(r.push(65535, part(b"old", 0)).unwrap().is_empty());
    assert!(
        r.push(65537 + 1024, part(b"outside", 0))
            .unwrap()
            .is_empty()
    );
    assert_eq!(r.waiting(), 0);
    r.clear();
    assert_eq!(r.push(42, part(b"new", 0)).unwrap()[0].data, b"new");
}
#[test]
fn reliable_send_ack_retransmit_deadline_and_bounded_pending() {
    let now = Instant::now();
    let mut send = ReliableSend::default();
    send.track(PacketType::Command, 7, vec![1, 2], now).unwrap();
    assert_eq!(
        send.track(PacketType::Command, 7, vec![3], now)
            .unwrap_err(),
        E::Capacity
    );
    assert!(
        send.due(now + Duration::from_millis(999))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        send.due(now + Duration::from_secs(1)).unwrap(),
        vec![vec![1, 2]]
    );
    assert!(!send.ack(PacketType::CommandLow, 7));
    assert_eq!(
        send.due(now + Duration::from_secs(30)).unwrap_err(),
        E::Timeout
    );
    assert!(send.ack(PacketType::Command, 7));
    assert!(!send.ack(PacketType::Command, 7));
    for id in 0..1024 {
        send.track(PacketType::Command, id, vec![0], now).unwrap();
    }
    assert_eq!(
        send.track(PacketType::Command, 1024, vec![0], now)
            .unwrap_err(),
        E::Capacity
    );
    send.clear();
    assert_eq!(send.pending(), 0);
}
#[test]
fn fragmented_command_reassembles_and_ages_out() {
    let now = Instant::now();
    let data: Vec<u8> = (0..MAX_CONTENT * 3 + 5).map(|i| (i % 251) as u8).collect();
    let chunks = split(&data).unwrap();
    assert_eq!(chunks.len(), 4);
    assert_eq!(chunks[0].flags, FRAGMENTED);
    assert_eq!(chunks[1].flags, 0);
    assert_eq!(chunks[3].flags, FRAGMENTED);
    let mut a = Assembler::default();
    let mut whole = None;
    for p in chunks {
        whole = a.push(p, now).unwrap();
    }
    assert_eq!(whole.unwrap(), data);
    assert!(a.push(part(b"first", FRAGMENTED), now).unwrap().is_none());
    assert_eq!(
        a.push(part(b"last", FRAGMENTED), now + Duration::from_secs(30))
            .unwrap_err(),
        E::Timeout
    );
    assert!(split(&vec![0; 1024 * 1024 + 1]).is_err());
}
fn vector(key: &str) -> Vec<u8> {
    let text = include_str!("../../../tests/fixtures/tsproto/kotlin-vectors.txt");
    let v = text
        .lines()
        .find_map(|line| {
            line.split_once('=')
                .filter(|(k, _)| *k == key)
                .map(|(_, v)| v)
        })
        .unwrap();
    v.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| u8::from_str_radix(std::str::from_utf8(b).unwrap(), 16).unwrap())
        .collect()
}
#[test]
fn quicklz_compressed_vector_plus_fragments_and_invalid_inputs() {
    let compressed = vector("qlz.compressed");
    let plain = vector("qlz.plain");
    assert_eq!(compression::decompress(&compressed).unwrap(), plain);
    let mut a = Assembler::default();
    let now = Instant::now();
    assert!(
        a.push(part(&compressed[..5], FRAGMENTED | COMPRESSED), now)
            .unwrap()
            .is_none()
    );
    assert!(a.push(part(&compressed[5..9], 0), now).unwrap().is_none());
    assert_eq!(
        a.push(part(&compressed[9..], FRAGMENTED), now)
            .unwrap()
            .unwrap(),
        plain
    );
    assert_eq!(
        compression::decompress(&[4, 6, 3, b'a', b'b', b'c']).unwrap(),
        b"abc"
    );
    for i in 0..compressed.len() {
        assert!(compression::decompress(&compressed[..i]).is_err());
    }
    assert!(compression::decompress(&[6, 9, 0, 0, 0, 0, 0, 0x20, 0]).is_err());
    for n in 0..256 {
        let data: Vec<u8> = (0..n).map(|i| ((i * 37 + n * 13) % 256) as u8).collect();
        let _ = compression::decompress(&data);
    }
}

#[test]
fn replay_window_disallows_old_acks_and_cross_generation_duplicates() {
    let mut w = tsproto::transport::reliable::ReplayWindow::default();
    assert!(w.accept(65535));
    assert!(w.accept(65536));
    assert!(!w.accept(65535));
    assert!(!w.accept(65536));
    assert!(w.accept(65537));
    assert!(w.accept(65538 + 1024));
    assert!(!w.accept(65537));
    w.clear();
    assert!(w.accept(0));
}
