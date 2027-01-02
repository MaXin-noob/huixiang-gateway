use base64::{Engine, engine::general_purpose::STANDARD};
use p256::ecdsa::{Signature, VerifyingKey, signature::Verifier};
use tsproto::{
    error::ProtocolError as E,
    handshake::{
        crypto, ed25519,
        identity::Identity,
        init,
        license::{self, TempKey},
    },
};

const VECTORS: &str = include_str!("../../../tests/fixtures/tsproto/kotlin-vectors.txt");
fn val(key: &str) -> &str {
    VECTORS
        .lines()
        .find_map(|line| {
            line.split_once('=')
                .filter(|(k, _)| *k == key)
                .map(|(_, v)| v)
        })
        .unwrap()
}
fn hex(s: &str) -> Vec<u8> {
    s.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| u8::from_str_radix(std::str::from_utf8(b).unwrap(), 16).unwrap())
        .collect()
}
fn bytes(key: &str) -> Vec<u8> {
    hex(val(key))
}
fn arr<const N: usize>(key: &str) -> [u8; N] {
    bytes(key).try_into().unwrap()
}
fn test_identity() -> Identity {
    let mut scalar = [0; 32];
    scalar[31] = 1;
    Identity::from_scalar(&scalar, 42).unwrap()
}

#[test]
fn kotlin_eax_password_and_generation_vectors() {
    let key = arr("eax.key");
    let nonce = arr("eax.nonce");
    let header = bytes("eax.header");
    let plain = bytes("eax.plain");
    let (cipher, mac) = crypto::eax_encrypt(&key, &nonce, &header, &plain).unwrap();
    assert_eq!(cipher, bytes("eax.ct"));
    assert_eq!(mac, arr::<8>("eax.mac"));
    assert_eq!(
        crypto::eax_decrypt(&key, &nonce, &header, &cipher, &mac).unwrap(),
        plain
    );
    let mut bad = mac;
    bad[0] ^= 1;
    assert_eq!(
        crypto::eax_decrypt(&key, &nonce, &header, &cipher, &bad).unwrap_err(),
        E::Authentication
    );
    let mut bad_header = header.clone();
    bad_header[0] ^= 1;
    assert!(crypto::eax_decrypt(&key, &nonce, &bad_header, &cipher, &mac).is_err());
    for size in [20, 64] {
        let iv = bytes(&format!("derive.{size}.iv"));
        let kn = crypto::derive_key_nonce(true, 0xcafe, 9, 2, &iv).unwrap();
        assert_eq!(kn.key, arr::<16>(&format!("derive.{size}.key")));
        assert_eq!(kn.nonce, arr::<16>(&format!("derive.{size}.nonce")));
    }
    assert!(crypto::derive_key_nonce(true, 1, 0, 2, &[0; 21]).is_err());
    assert_eq!(crypto::hash_password("fixture-password"), val("password"));
    assert_eq!(crypto::hash_password(""), "");
}
#[test]
fn identity_import_export_uid_and_ecdh_match_kotlin() {
    let id = test_identity();
    assert_eq!(id.public_key_string, val("id1.public"));
    assert_eq!(id.uid, val("id1.uid"));
    assert_eq!(id.hwid, val("id1.hwid"));
    assert_eq!(id.security_level().to_string(), val("id1.level"));
    let exported = id.export().unwrap();
    assert_eq!(exported, val("id1.export"));
    let id2 = Identity::import(val("id2.export")).unwrap();
    assert_eq!(id2.public_key_string, val("id2.public"));
    assert_eq!(Identity::import(&exported).unwrap().uid, id.uid);
    assert_eq!(
        Identity::import(&id.export_ini("fixture", "nickname").unwrap())
            .unwrap()
            .uid,
        id.uid
    );
    let secret = id
        .shared_secret(&STANDARD.decode(val("id2.public")).unwrap())
        .unwrap();
    assert_eq!(secret, arr::<20>("id.shared"));
    assert_eq!(
        id2.shared_secret(&STANDARD.decode(val("id1.public")).unwrap())
            .unwrap(),
        secret
    );
    for bad in ["", "1234VAA==", "9223372036854775808Vabc", "7V!!!!", "foo"] {
        assert!(Identity::import(bad).is_err());
    }
    assert!(Identity::from_scalar(&[0; 32], 0).is_err());
    assert!(!format!("{id:?}").contains("V"));
    let mut generated = Identity::generate().unwrap();
    assert!(generated.improve_to(8, 100_000, || false));
    assert!(generated.security_level() >= 8);
    assert!(!generated.improve_to(161, 1, || false));
}
#[test]
fn kotlin_signature_verified_and_rust_proof_valid() {
    let id = test_identity();
    let verifying = VerifyingKey::from(id.public_key());
    let challenge = bytes("id.challenge");
    verifying
        .verify(
            &challenge,
            &Signature::from_der(&bytes("id.signature")).unwrap(),
        )
        .unwrap();
    let signature = id.sign(&challenge);
    verifying
        .verify(&challenge, &Signature::from_der(&signature).unwrap())
        .unwrap();
    assert!(
        verifying
            .verify(b"modified", &Signature::from_der(&signature).unwrap())
            .is_err()
    );
    println!(
        "RUST_PROOF_HEX={}",
        signature
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
}
#[test]
fn license_edwards_key_and_shared_secret_match_kotlin() {
    assert_eq!(
        ed25519::scalar_mul_base(&arr("ed.scalar")).unwrap(),
        arr::<32>("ed.public")
    );
    let parsed = license::parse(&bytes("license.bytes")).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].hash, arr::<32>("license.hash"));
    let key = license::derive_key(&parsed).unwrap();
    assert_eq!(key, arr::<32>("license.key"));
    assert_eq!(
        license::shared_secret(&key, &arr("license.temp")).unwrap(),
        arr::<64>("license.shared")
    );
    assert!(ed25519::scalar_mul_base(&[0; 32]).is_err());
    let mut invalid = [0xff; 32];
    invalid[31] = 0x7f;
    assert!(ed25519::scalar_mul(&arr("ed.scalar"), &invalid).is_err());
    assert!(license::parse(&[1]).is_err());
    assert!(license::parse(&[2, 0]).is_err());
    for size in 1..43 {
        assert!(license::parse(&bytes("license.bytes")[..size]).is_err());
    }
}
#[test]
fn init_and_legacy_modern_handshake_primitives() {
    let id = test_identity();
    let a = [7; 10];
    let b = [9; 10];
    let iv = init::legacy_iv(&id, &STANDARD.decode(val("id2.public")).unwrap(), &a, &b).unwrap();
    let mut expected = arr::<20>("id.shared");
    for x in &mut expected[..10] {
        *x ^= 7;
    }
    for x in &mut expected[10..] {
        *x ^= 9;
    }
    assert_eq!(*iv, expected);
    let temp = TempKey::from_seed(arr("license.temp")).unwrap();
    let beta = [3; 54];
    let modern = init::modern_iv(&id, &bytes("license.bytes"), &a, &beta, &temp).unwrap();
    let mut expected = arr::<64>("license.shared");
    for x in &mut expected[..10] {
        *x ^= 7;
    }
    for x in &mut expected[10..] {
        *x ^= 3;
    }
    assert_eq!(*modern.iv, expected);
    let parsed = tsproto::command::codec::parse(&modern.clientek).unwrap();
    assert_eq!(parsed.name, "clientek");
    assert_eq!(
        STANDARD.decode(parsed.get("ek").unwrap()).unwrap(),
        temp.public
    );
    let mut payload = temp.public.to_vec();
    payload.extend_from_slice(&beta);
    let proof =
        Signature::from_der(&STANDARD.decode(parsed.get("proof").unwrap()).unwrap()).unwrap();
    VerifyingKey::from(id.public_key())
        .verify(&payload, &proof)
        .unwrap();
    let init0 = init::init0(0x12345678, [1, 2, 3, 4]);
    assert_eq!(&init0[..4], &crypto::INIT_VERSION.to_be_bytes());
    assert_eq!(&init0[5..13], &[0x12, 0x34, 0x56, 0x78, 1, 2, 3, 4]);
    let mut response = [0; 21];
    response[0] = 1;
    let i2 = init::init2(&response).unwrap();
    assert_eq!(i2[4], 2);
    assert_eq!(&i2[5..], &response[1..]);
    assert!(init::init2(&[1, 2]).is_err());
    let mut x = [0; 64];
    x[63] = 2;
    let mut n = [0; 64];
    n[63] = 7;
    let result = init::solve_puzzle(&x, &n, 3, || false).unwrap();
    assert_eq!(result[63], 4);
    assert_eq!(
        init::solve_puzzle(&x, &[0; 64], 3, || false).unwrap_err(),
        E::InvalidPacket
    );
    assert_eq!(
        init::solve_puzzle(&x, &n, init::MAX_PUZZLE_LEVEL + 1, || false).unwrap_err(),
        E::Capacity
    );
    assert_eq!(
        init::solve_puzzle(&x, &n, 3, || true).unwrap_err(),
        E::Cancelled
    );
    let mut challenge = [0; 233];
    challenge[0] = 3;
    challenge[1..65].copy_from_slice(&x);
    challenge[65..129].copy_from_slice(&n);
    challenge[129..133].copy_from_slice(&3u32.to_be_bytes());
    let out = init::init4(&challenge, &id, &a, || false).unwrap();
    assert_eq!(out[4], 4);
    assert_eq!(&out[237..301], &result);
    let cmd = tsproto::command::codec::parse(std::str::from_utf8(&out[301..]).unwrap()).unwrap();
    assert_eq!(cmd.name, "clientinitiv");
    assert_eq!(cmd.get("omega"), Some(id.public_key_string.as_str()));
}

// Integration of actual UDP primitives against a private synthetic legacy peer.
#[tokio::test]
async fn synthetic_legacy_udp_handshake_exchange() {
    use tokio::{
        net::UdpSocket,
        time::{Duration, timeout},
    };
    use tsproto::{
        command::codec::{self, build},
        transport::{packet::*, udp::Transport},
    };
    fn h(kind: PacketType, id: u16, flags: u8, d: Direction) -> Header {
        Header {
            kind,
            packet_id: id,
            flags,
            client_id: if d == Direction::ClientToServer {
                Some(0)
            } else {
                None
            },
        }
    }
    let listener = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let to_server = Direction::ClientToServer;
    let to_client = Direction::ServerToClient;
    let server = tokio::spawn(async move {
        let mut codec = PacketCrypto::default();
        let mut buf = [0; 500];
        let (n, peer) = listener.recv_from(&mut buf).await.unwrap();
        let start = codec.decode(to_server, &buf[..n]).unwrap();
        assert_eq!(start.header.kind, PacketType::Init);
        assert_eq!(start.body[4], 0);
        let mut challenge = [0; 21];
        challenge[0] = 1;
        challenge[1..].fill(4);
        listener
            .send_to(
                &codec
                    .encode(
                        to_client,
                        h(PacketType::Init, 101, UNENCRYPTED, to_client),
                        0,
                        &challenge,
                    )
                    .unwrap(),
                peer,
            )
            .await
            .unwrap();
        let (n, from) = listener.recv_from(&mut buf).await.unwrap();
        assert_eq!(from, peer);
        let answer = codec.decode(to_server, &buf[..n]).unwrap();
        assert_eq!(&answer.body[5..], &challenge[1..]);
        let mut puzzle = [0; 233];
        puzzle[0] = 3;
        puzzle[64] = 2;
        puzzle[128] = 7;
        puzzle[129..133].copy_from_slice(&3u32.to_be_bytes());
        listener
            .send_to(
                &codec
                    .encode(
                        to_client,
                        h(PacketType::Init, 101, UNENCRYPTED, to_client),
                        0,
                        &puzzle,
                    )
                    .unwrap(),
                peer,
            )
            .await
            .unwrap();
        let (n, _) = listener.recv_from(&mut buf).await.unwrap();
        let answer = codec.decode(to_server, &buf[..n]).unwrap();
        assert_eq!(answer.body[4], 4);
        assert_eq!(answer.body[300], 4);
        let cmd = codec::parse(std::str::from_utf8(&answer.body[301..]).unwrap()).unwrap();
        assert_eq!(cmd.name, "clientinitiv");
        let alpha: [u8; 10] = STANDARD
            .decode(cmd.get("alpha").unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let user_public = STANDARD.decode(cmd.get("omega").unwrap()).unwrap();
        let mut scalar = [0; 32];
        scalar[31] = 2;
        let identity = Identity::from_scalar(&scalar, 7).unwrap();
        let beta = [9; 10];
        let beta64 = STANDARD.encode(beta);
        let expand = build(
            "initivexpand",
            &[
                ("beta", Some(&beta64)),
                ("omega", Some(&identity.public_key_string)),
            ],
        );
        listener
            .send_to(
                &codec
                    .encode(
                        to_client,
                        h(PacketType::Command, 0, NEW_PROTOCOL, to_client),
                        0,
                        expand.as_bytes(),
                    )
                    .unwrap(),
                peer,
            )
            .await
            .unwrap();
        let (n, _) = listener.recv_from(&mut buf).await.unwrap();
        let ack = codec.decode(to_server, &buf[..n]).unwrap();
        assert_eq!(ack.header.kind, PacketType::Ack);
        assert_eq!(ack.body, [0, 0]);
        let iv = init::legacy_iv(&identity, &user_public, &alpha, &beta).unwrap();
        codec.install(&*iv).unwrap();
        listener
            .send_to(
                &codec
                    .encode(
                        to_client,
                        h(PacketType::Command, 1, NEW_PROTOCOL, to_client),
                        0,
                        b"initserver aclid=7",
                    )
                    .unwrap(),
                peer,
            )
            .await
            .unwrap();
    });
    timeout(Duration::from_secs(3), async {
        let udp = Transport::connect(addr, |ip| ip.is_loopback())
            .await
            .unwrap();
        let mut crypto = PacketCrypto::default();
        let identity = test_identity();
        let alpha = [7; 10];
        udp.send(
            &crypto
                .encode(
                    to_server,
                    h(PacketType::Init, 101, UNENCRYPTED, to_server),
                    0,
                    &init::init0(1, [3; 4]),
                )
                .unwrap(),
        )
        .await
        .unwrap();
        let i1 = crypto
            .decode(to_client, &udp.receive().await.unwrap())
            .unwrap();
        udp.send(
            &crypto
                .encode(
                    to_server,
                    h(PacketType::Init, 101, UNENCRYPTED, to_server),
                    0,
                    &init::init2(&i1.body).unwrap(),
                )
                .unwrap(),
        )
        .await
        .unwrap();
        let i3 = crypto
            .decode(to_client, &udp.receive().await.unwrap())
            .unwrap();
        udp.send(
            &crypto
                .encode(
                    to_server,
                    h(PacketType::Init, 101, UNENCRYPTED, to_server),
                    0,
                    &init::init4(&i3.body, &identity, &alpha, || false).unwrap(),
                )
                .unwrap(),
        )
        .await
        .unwrap();
        let expand = crypto
            .decode(to_client, &udp.receive().await.unwrap())
            .unwrap();
        let cmd = codec::parse(std::str::from_utf8(&expand.body).unwrap()).unwrap();
        assert_eq!(cmd.name, "initivexpand");
        let beta: [u8; 10] = STANDARD
            .decode(cmd.get("beta").unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let public = STANDARD.decode(cmd.get("omega").unwrap()).unwrap();
        udp.send(
            &crypto
                .encode(
                    to_server,
                    h(PacketType::Ack, 0, 0, to_server),
                    0,
                    &expand.header.packet_id.to_be_bytes(),
                )
                .unwrap(),
        )
        .await
        .unwrap();
        let iv = init::legacy_iv(&identity, &public, &alpha, &beta).unwrap();
        crypto.install(&*iv).unwrap();
        let packet = crypto
            .decode(to_client, &udp.receive().await.unwrap())
            .unwrap();
        assert_eq!(&packet.body, b"initserver aclid=7");
        crypto.finish_transition();
        server.await.unwrap();
    })
    .await
    .unwrap();
}
