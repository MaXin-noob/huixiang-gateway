use super::resolver::{Typed, parse};
use crate::error::{ProtocolError as E, Result};
use std::{net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::{Instant, timeout_at},
};

/// The address must be an already validated/pinned IP. The total deadline is bounded,
/// but a complete answer received before a read timeout is retained like Kotlin TSDNS.
pub async fn query(addr: SocketAddr, name: &str) -> Result<Option<Typed>> {
    if name.is_empty() || name.len() > 253 || !name.is_ascii() {
        return Err(E::InvalidAddress);
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut stream = timeout_at(deadline, TcpStream::connect(addr))
        .await
        .map_err(|_| E::Timeout)?
        .map_err(|_| E::Network)?;
    timeout_at(deadline, stream.write_all(name.as_bytes()))
        .await
        .map_err(|_| E::Timeout)?
        .map_err(|_| E::Network)?;
    let mut out = Vec::new();
    let mut buf = [0; 256];
    loop {
        let n = match timeout_at(deadline, stream.read(&mut buf)).await {
            Ok(Ok(n)) => n,
            Ok(Err(_)) | Err(_) if !out.is_empty() => break,
            Ok(Err(_)) => return Err(E::Network),
            Err(_) => return Err(E::Timeout),
        };
        if n == 0 {
            break;
        }
        if out.len() + n > 1024 {
            return Err(E::Capacity);
        }
        out.extend_from_slice(&buf[..n]);
    }
    let answer = String::from_utf8(out).map_err(|_| E::InvalidAddress)?;
    let answer = answer.trim();
    if answer.starts_with("404") || answer.to_ascii_lowercase().contains("no match") {
        return Ok(None);
    }
    Ok(parse(answer))
}
