//! Raw asynchronous datagram socket. Stage 4 owns the single connection actor/cancellation.
use super::packet::{MAX_PACKET, MAX_RECEIVED};
use crate::error::{ProtocolError as E, Result};
use std::net::{IpAddr, SocketAddr};
use tokio::net::UdpSocket;

pub struct Transport {
    socket: UdpSocket,
}
impl Transport {
    /// IP must already be resolved and accepted by the gateway's policy; never re-resolve a hostname.
    pub async fn connect(peer: SocketAddr, allowed: impl Fn(IpAddr) -> bool) -> Result<Self> {
        if peer.port() == 0 || !allowed(peer.ip()) {
            return Err(E::InvalidAddress);
        }
        let socket = UdpSocket::bind(if peer.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        })
        .await
        .map_err(|_| E::Network)?;
        socket.connect(peer).await.map_err(|_| E::Network)?;
        Ok(Self { socket })
    }
    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.socket.local_addr().map_err(|_| E::Network)
    }
    pub async fn send(&self, raw: &[u8]) -> Result<()> {
        if raw.len() > MAX_PACKET {
            return Err(E::InvalidLength);
        }
        let n = self.socket.send(raw).await.map_err(|_| E::Network)?;
        if n != raw.len() {
            return Err(E::Network);
        }
        Ok(())
    }
    pub async fn receive_into<'a>(&self, data: &'a mut [u8; MAX_RECEIVED + 1]) -> Result<&'a [u8]> {
        let n = self.socket.recv(data).await.map_err(|_| E::Network)?;
        if n > MAX_RECEIVED {
            return Err(E::InvalidLength);
        }
        Ok(&data[..n])
    }
    pub async fn receive(&self) -> Result<Vec<u8>> {
        let mut data = [0; MAX_RECEIVED + 1];
        Ok(self.receive_into(&mut data).await?.to_vec())
    }
}
