//! Offline handshake messages; Session actor/UDP exchange is implemented in stage 4.
use super::{
    crypto,
    identity::Identity,
    license::{self, TempKey},
};
use crate::{
    command::codec::build,
    error::{ProtocolError as E, Result},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use num_bigint::BigUint;
use zeroize::Zeroizing;

pub const MAX_PUZZLE_LEVEL: u32 = 100_000;

pub fn init0(epoch_seconds: u32, random: [u8; 4]) -> [u8; 21] {
    let mut out = [0; 21];
    out[..4].copy_from_slice(&crypto::INIT_VERSION.to_be_bytes());
    out[5..9].copy_from_slice(&epoch_seconds.to_be_bytes());
    out[9..13].copy_from_slice(&random);
    out
}
pub fn init2(data: &[u8]) -> Result<Vec<u8>> {
    if data.len() < 21 || data[0] != 1 {
        return Err(E::InvalidPacket);
    }
    let mut out = crypto::INIT_VERSION.to_be_bytes().to_vec();
    out.push(2);
    out.extend_from_slice(&data[1..21]);
    Ok(out)
}
/// Public server puzzle; capped and cancellable, with no unbounded modular work.
pub fn solve_puzzle(
    x: &[u8; 64],
    n: &[u8; 64],
    level: u32,
    cancelled: impl Fn() -> bool,
) -> Result<[u8; 64]> {
    if level > MAX_PUZZLE_LEVEL {
        return Err(E::Capacity);
    }
    let n = BigUint::from_bytes_be(n);
    if n <= BigUint::from(1u8) {
        return Err(E::InvalidPacket);
    }
    let mut y = BigUint::from_bytes_be(x) % &n;
    for i in 0..level {
        if i % 128 == 0 && cancelled() {
            return Err(E::Cancelled);
        }
        y = (&y * &y) % &n;
    }
    let bytes = y.to_bytes_be();
    if bytes.len() > 64 {
        return Err(E::InvalidLength);
    }
    let mut out = [0; 64];
    out[64 - bytes.len()..].copy_from_slice(&bytes);
    Ok(out)
}
pub fn init4(
    data: &[u8],
    identity: &Identity,
    alpha: &[u8; 10],
    cancelled: impl Fn() -> bool,
) -> Result<Vec<u8>> {
    if data.len() < 233 || data[0] != 3 {
        return Err(E::InvalidPacket);
    }
    let x = data[1..65].try_into().map_err(|_| E::InvalidLength)?;
    let n = data[65..129].try_into().map_err(|_| E::InvalidLength)?;
    let level = u32::from_be_bytes(data[129..133].try_into().map_err(|_| E::InvalidLength)?);
    let y = solve_puzzle(x, n, level, cancelled)?;
    let alpha = STANDARD.encode(alpha);
    let cmd = build(
        "clientinitiv",
        &[
            ("alpha", Some(&alpha)),
            ("omega", Some(&identity.public_key_string)),
            ("ot", Some("1")),
            ("ip", Some("")),
        ],
    );
    let mut out = crypto::INIT_VERSION.to_be_bytes().to_vec();
    out.push(4);
    out.extend_from_slice(&data[1..233]);
    out.extend_from_slice(&y);
    out.extend_from_slice(cmd.as_bytes());
    Ok(out)
}
pub fn legacy_iv(
    identity: &Identity,
    server_public_der: &[u8],
    alpha: &[u8; 10],
    beta: &[u8; 10],
) -> Result<Zeroizing<[u8; 20]>> {
    let mut iv = Zeroizing::new(identity.shared_secret(server_public_der)?);
    for (a, b) in iv[..10].iter_mut().zip(alpha) {
        *a ^= *b;
    }
    for (a, b) in iv[10..].iter_mut().zip(beta) {
        *a ^= *b;
    }
    Ok(iv)
}
pub struct Modern {
    pub clientek: String,
    pub iv: Zeroizing<[u8; 64]>,
}
pub fn modern_iv(
    identity: &Identity,
    license_bytes: &[u8],
    alpha: &[u8; 10],
    beta: &[u8; 54],
    temp: &TempKey,
) -> Result<Modern> {
    let server = license::derive_key(&license::parse(license_bytes)?)?;
    let mut signed = temp.public.to_vec();
    signed.extend_from_slice(beta);
    let proof = STANDARD.encode(identity.sign(&signed));
    let ek = STANDARD.encode(temp.public);
    let clientek = build("clientek", &[("ek", Some(&ek)), ("proof", Some(&proof))]);
    let mut iv = Zeroizing::new(temp.shared_secret(&server)?);
    for (a, b) in iv[..10].iter_mut().zip(alpha) {
        *a ^= *b;
    }
    for (a, b) in iv[10..].iter_mut().zip(beta) {
        *a ^= *b;
    }
    Ok(Modern { clientek, iv })
}
