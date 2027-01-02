//! Shared successful protocol fixture for local integration tests.
#![allow(dead_code)]
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{net::SocketAddr, time::Duration};
use tokio::{net::UdpSocket, time::timeout};
use tsproto::{
    command::codec,
    handshake::{identity::Identity, init},
    transport::{
        fragment::Assembler,
        packet::{
            Decoded, Direction, Header, NEW_PROTOCOL, PacketCrypto, PacketType as P, UNENCRYPTED,
        },
        reliable::Part,
    },
};
pub(crate) struct Mock {
    pub(crate) last_iv: Vec<u8>,
    pub(crate) udp: UdpSocket,
    pub(crate) remote: SocketAddr,
    pub(crate) codec: PacketCrypto,
    pub(crate) seq: u16,
    pub(crate) ack: u16,
}
impl Mock {
    pub(crate) async fn start(udp: UdpSocket) -> Self {
        let mut data = [0; 4096];
        let (n, remote) = timeout(Duration::from_secs(5), udp.recv_from(&mut data))
            .await
            .unwrap()
            .unwrap();
        let mut codec = PacketCrypto::default();
        let p = codec.decode(Direction::ClientToServer, &data[..n]).unwrap();
        assert_eq!(p.header.kind, P::Init);
        assert_eq!(p.body[4], 0);
        assert_eq!(p.header.packet_id, 101);
        Self {
            last_iv: vec![],
            udp,
            remote,
            codec,
            seq: 0,
            ack: 0,
        }
    }
    pub(crate) async fn packet(&mut self, kind: P, id: u16, flags: u8, body: &[u8]) {
        let raw = self
            .codec
            .encode(
                Direction::ServerToClient,
                Header {
                    packet_id: id,
                    client_id: None,
                    kind,
                    flags,
                },
                0,
                body,
            )
            .unwrap();
        self.udp.send_to(&raw, self.remote).await.unwrap();
    }
    pub(crate) async fn recv(&mut self) -> Decoded {
        let mut data = [0; 4096];
        let (n, peer) = timeout(Duration::from_secs(5), self.udp.recv_from(&mut data))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(peer, self.remote);
        self.codec
            .decode(Direction::ClientToServer, &data[..n])
            .unwrap()
    }
    pub(crate) async fn cmd(&mut self, body: &str) {
        let id = self.seq;
        self.seq += 1;
        self.packet(P::Command, id, NEW_PROTOCOL, body.as_bytes())
            .await
    }
    pub(crate) async fn ack(&mut self, id: u16) {
        let seq = self.ack;
        self.ack += 1;
        self.packet(P::Ack, seq, 0, &id.to_be_bytes()).await
    }
    pub(crate) async fn handshake(&mut self) -> codec::Command {
        let mut i1 = [1; 21];
        i1[0] = 1;
        self.packet(P::Init, 101, UNENCRYPTED, &i1).await;
        let p = self.recv().await;
        assert_eq!(p.body[4], 2);
        let mut puzzle = [0; 233];
        puzzle[0] = 3;
        puzzle[64] = 2;
        puzzle[128] = 7;
        puzzle[129..133].copy_from_slice(&3u32.to_be_bytes());
        self.packet(P::Init, 101, UNENCRYPTED, &puzzle).await;
        let p = self.recv().await;
        assert_eq!(p.body[4], 4);
        assert_eq!(p.body[300], 4);
        let cmd = codec::parse(std::str::from_utf8(&p.body[301..]).unwrap()).unwrap();
        assert_eq!(cmd.name, "clientinitiv");
        let public = STANDARD.decode(cmd.get("omega").unwrap()).unwrap();
        let alpha: [u8; 10] = STANDARD
            .decode(cmd.get("alpha").unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let mut scalar = [0; 32];
        scalar[31] = 2;
        let server = Identity::from_scalar(&scalar, 7).unwrap();
        let beta = [9; 10];
        self.cmd(&codec::build(
            "initivexpand",
            &[
                ("beta", Some(&STANDARD.encode(beta))),
                ("omega", Some(&server.public_key_string)),
            ],
        ))
        .await;
        let p = self.recv().await;
        assert_eq!(p.header.kind, P::Ack);
        assert_eq!(p.body, [0, 0]);
        let iv = init::legacy_iv(&server, &public, &alpha, &beta).unwrap();
        self.last_iv = iv.to_vec();
        self.codec.install(&*iv).unwrap();
        let mut asm = Assembler::default();
        loop {
            let p = self.recv().await;
            assert_eq!(p.header.kind, P::Command);
            assert!(!p.used_dummy);
            self.ack(p.header.packet_id).await;
            if let Some(data) = asm
                .push(
                    Part {
                        data: p.body,
                        flags: p.header.flags,
                    },
                    std::time::Instant::now(),
                )
                .unwrap()
            {
                let cmd = codec::parse(std::str::from_utf8(&data).unwrap()).unwrap();
                assert_eq!(cmd.name, "clientinit");
                return cmd;
            }
        }
    }
    pub(crate) async fn connected(&mut self, name: &str) {
        self.connected_as(name, 7).await;
    }
    pub(crate) async fn connected_as(&mut self, name: &str, own: u16) {
        self.cmd(&format!("initserver aclid={own} virtualserver_name={name} virtualserver_welcomemessage=Welcome virtualserver_maxclients=32 virtualserver_password=synthetic-secret")).await;
        self.codec.finish_transition();
        // Deliberately reorder item #3 before #2. The actor must hold it until the preceding command arrives.
        self.packet(P::Command,3,NEW_PROTOCOL,b"notifycliententerview ctid=1 clid=7 client_nickname=guest client_talk_power=5 client_servergroups=9|clid=8 client_nickname=friend|clid=9 client_type=1 client_nickname=query").await;
        self.packet(P::Command,2,NEW_PROTOCOL,b"channellist cid=1 cpid=0 channel_order=0 channel_name=Lobby|cid=2 cpid=1 channel_order=0 channel_name=Child|cid=3 cpid=0 channel_order=1 channel_name=Second").await;
        self.seq = 4;
        self.cmd("channellistfinished").await;
        self.cmd("notifyservergrouplist sgid=9 name=Guest iconid=42 sortid=1")
            .await;
    }
    pub(crate) async fn until_disconnect(mut self) {
        loop {
            let p = self.recv().await;
            match p.header.kind {
                P::Command => {
                    self.ack(p.header.packet_id).await;
                    let cmd = codec::parse(std::str::from_utf8(&p.body).unwrap()).unwrap();
                    if cmd.name == "clientdisconnect" {
                        self.cmd("notifyclientleftview clid=7 reasonid=8").await;
                        return;
                    }
                }
                P::Ping => {
                    self.packet(P::Pong, 0, UNENCRYPTED, &p.header.packet_id.to_be_bytes())
                        .await
                }
                _ => {}
            }
        }
    }
}
