use std::time::{Duration, Instant};
use tsproto::{
    error::ProtocolError as E,
    transport::{heartbeat::Heartbeat, packet::*},
};
fn header(kind: PacketType, id: u16, flags: u8, d: Direction) -> Header {
    Header {
        kind,
        packet_id: id,
        flags,
        client_id: if d == Direction::ClientToServer {
            Some(0x1234)
        } else {
            None
        },
    }
}
#[test]
fn headers_crypto_init_and_unencrypted_signature() {
    for d in [Direction::ClientToServer, Direction::ServerToClient] {
        let h = header(PacketType::Command, 0xcafe, NEW_PROTOCOL, d);
        let mut codec = PacketCrypto::default();
        let raw = codec.encode(d, h, 0, b"fixture").unwrap();
        let parsed = parse(&raw, d).unwrap();
        assert_eq!(parsed.header, h);
        assert_eq!(codec.decode(d, &raw).unwrap().body, b"fixture");
        let mut altered = raw.clone();
        altered[0] ^= 1;
        assert_eq!(codec.decode(d, &altered).err(), Some(E::Authentication));
        assert!(codec.encode(d, h, 0, &vec![0; MAX_PACKET]).is_err());
        let init = codec
            .encode(d, header(PacketType::Init, 101, UNENCRYPTED, d), 0, b"init")
            .unwrap();
        assert_eq!(codec.decode(d, &init).unwrap().body, b"init");
        let mut bad = init;
        bad[0] ^= 1;
        assert!(codec.decode(d, &bad).is_err());
        codec.install(&[1; 64]).unwrap();
        let ping = codec
            .encode(d, header(PacketType::Ping, 8, UNENCRYPTED, d), 0, &[])
            .unwrap();
        assert!(codec.decode(d, &ping).unwrap().body.is_empty());
        let mut invalid = ping;
        invalid[0] ^= 1;
        assert!(codec.decode(d, &invalid).is_err());
    }
}
#[test]
fn sequence_wrap_and_authenticated_generation() {
    let mut seq = Sequence::default();
    for id in 0..=u16::MAX {
        assert_eq!(seq.take(PacketType::Command).unwrap(), (id, 0));
    }
    assert_eq!(seq.take(PacketType::Command).unwrap(), (0, 1));
    assert_eq!(seq.take(PacketType::CommandLow).unwrap(), (0, 0));
    let d = Direction::ServerToClient;
    let mut codec = PacketCrypto::default();
    codec.install(&[3; 64]).unwrap();
    codec.finish_transition();
    let prior = codec
        .encode(
            d,
            header(PacketType::Command, 65535, NEW_PROTOCOL, d),
            0,
            b"prior",
        )
        .unwrap();
    let next = codec
        .encode(
            d,
            header(PacketType::Command, 0, NEW_PROTOCOL, d),
            1,
            b"next",
        )
        .unwrap();
    assert_eq!(codec.decode(d, &prior).unwrap().generation, 0);
    assert_eq!(codec.decode(d, &next).unwrap().generation, 1);
    assert_eq!(codec.decode(d, &prior).unwrap().generation, 0);
    assert_eq!(codec.decode(d, &next).unwrap().generation, 1);
}
#[test]
fn old_dummy_only_in_transition_and_invalid_lengths_rejected() {
    let d = Direction::ServerToClient;
    let dummy = PacketCrypto::default();
    let h = header(PacketType::Ack, 2, 0, d);
    let old = dummy.encode(d, h, 0, &[1, 2]).unwrap();
    let mut codec = PacketCrypto::default();
    codec.install(&[3; 20]).unwrap();
    assert!(codec.decode(d, &old).is_ok());
    codec.finish_transition();
    assert!(codec.decode(d, &old).is_err());
    let mut invalid = old;
    invalid[10] = 0xff;
    assert!(parse(&invalid, d).is_err());
    for len in [0, 1, 7, 8, 10, MAX_RECEIVED + 1] {
        assert!(parse(&vec![0; len], d).is_err());
    }
}
#[test]
fn heartbeat_uses_latest_ping_and_caps_memory() {
    let now = Instant::now();
    let mut heartbeat = Heartbeat::new(now);
    assert!(!heartbeat.ever_heard());
    assert!(heartbeat.silent(now + Duration::from_secs(10)));
    heartbeat.heard(now);
    assert!(heartbeat.ever_heard());
    for n in 0..20 {
        heartbeat.ping(now + Duration::from_millis(n * 100));
    }
    assert_eq!(heartbeat.pending(), 16);
    assert_eq!(
        heartbeat.pong(now + Duration::from_millis(1930)),
        Some(Duration::from_millis(30))
    );
    assert_eq!(heartbeat.pending(), 0);
    assert_eq!(heartbeat.pong(now), None);
}

#[test]
fn voice_udp_body_accepts_stop_and_whisper() {
    use tsproto::transport::voice::{OpusCodec, client_voice_body, parse_server_voice};
    let body = client_voice_body(0x1234, OpusCodec::Voice, &[7, 8]).unwrap();
    assert_eq!(body, [0x12, 0x34, 4, 7, 8]);
    assert_eq!(
        client_voice_body(1, OpusCodec::Music, &[]).unwrap(),
        [0, 1, 5]
    );
    let down = parse_server_voice(PacketType::VoiceWhisper, &[0, 1, 0x12, 0x34, 5, 7]).unwrap();
    assert_eq!(down.packet_id, 1);
    assert_eq!(down.client_id, 0x1234);
    assert_eq!(down.codec, 5);
    assert_eq!(down.opus, &[7]);
    assert!(down.whisper);
    assert!(
        parse_server_voice(PacketType::Voice, &[0, 1, 0, 2, 4])
            .unwrap()
            .opus
            .is_empty()
    );
    assert!(parse_server_voice(PacketType::Ack, &[0; 5]).is_none());
    assert!(parse_server_voice(PacketType::Voice, &[0; 4]).is_none());
    assert!(client_voice_body(1, OpusCodec::Voice, &vec![0; MAX_CONTENT]).is_err());
}
