//! Kotlin Crypto.kt / PocketTS wire crypto. AES-EAX via RustCrypto, 64-bit TS MAC.
use crate::error::{ProtocolError as E, Result};
use aes::Aes128;
use base64::{Engine, engine::general_purpose::STANDARD};
use eax::{
    Eax,
    aead::{AeadInPlace, KeyInit, consts::U8},
};
use sha1::{Digest, Sha1};
use sha2::{Sha256, Sha512};
use zeroize::{Zeroize, ZeroizeOnDrop};

pub const MAC_LEN: usize = 8;
pub const INIT_MAC: [u8; 8] = *b"TS3INIT1";
pub const DUMMY_KEY: [u8; 16] = *b"c:\\windows\\syste";
pub const DUMMY_NONCE: [u8; 16] = *b"m\\firewall32.cpl";
pub const INIT_VERSION: u32 = 1566914096;

pub fn sha1(data: &[u8]) -> [u8; 20] {
    Sha1::digest(data).into()
}
pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}
pub fn sha512(data: &[u8]) -> [u8; 64] {
    Sha512::digest(data).into()
}
pub fn hash_password(password: &str) -> String {
    if password.is_empty() {
        String::new()
    } else {
        STANDARD.encode(sha1(password.as_bytes()))
    }
}
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct KeyNonce {
    pub key: [u8; 16],
    pub nonce: [u8; 16],
}

pub fn derive_key_nonce(
    from_server: bool,
    id: u16,
    generation: u32,
    packet_type: u8,
    iv: &[u8],
) -> Result<KeyNonce> {
    if !matches!(iv.len(), 20 | 64) {
        return Err(E::InvalidLength);
    }
    let mut tmp = [0u8; 70];
    tmp[0] = if from_server { 0x30 } else { 0x31 };
    tmp[1] = packet_type;
    tmp[2..6].copy_from_slice(&generation.to_be_bytes());
    tmp[6..6 + iv.len()].copy_from_slice(iv);
    let mut hashed = sha256(&tmp[..6 + iv.len()]);
    tmp.zeroize();
    let mut key = [0; 16];
    let mut nonce = [0; 16];
    key.copy_from_slice(&hashed[..16]);
    nonce.copy_from_slice(&hashed[16..]);
    hashed.zeroize();
    let id = id.to_be_bytes();
    key[0] ^= id[0];
    key[1] ^= id[1];
    Ok(KeyNonce { key, nonce })
}
type Eax8 = Eax<Aes128, U8>;
pub fn eax_encrypt(
    key: &[u8; 16],
    nonce: &[u8; 16],
    header: &[u8],
    plain: &[u8],
) -> Result<(Vec<u8>, [u8; 8])> {
    let cipher = Eax8::new(&(*key).into());
    let mut bytes = plain.to_vec();
    let mac = cipher
        .encrypt_in_place_detached(&(*nonce).into(), header, &mut bytes)
        .map_err(|_| E::Authentication)?;
    Ok((bytes, mac.into()))
}
pub fn eax_decrypt(
    key: &[u8; 16],
    nonce: &[u8; 16],
    header: &[u8],
    ct: &[u8],
    mac: &[u8; 8],
) -> Result<Vec<u8>> {
    let cipher = Eax8::new(&(*key).into());
    let mut bytes = ct.to_vec();
    cipher
        .decrypt_in_place_detached(&(*nonce).into(), header, &mut bytes, &(*mac).into())
        .map_err(|_| E::Authentication)?;
    Ok(bytes)
}
