use super::{crypto, ed25519};
use crate::error::{ProtocolError as E, Result};
use rand_core::{OsRng, RngCore};
use zeroize::Zeroizing;

const ROOT_KEY: [u8; 32] = [
    0xcd, 0x0d, 0xe2, 0xae, 0xd4, 0x63, 0x45, 0x50, 0x9a, 0x7e, 0x3c, 0xfd, 0x8f, 0x68, 0xb3, 0xdc,
    0x75, 0x55, 0xb2, 0x9d, 0xcc, 0xec, 0x73, 0xcd, 0x18, 0x75, 0x0f, 0x99, 0x38, 0x12, 0x40, 0x8a,
];
pub struct Block {
    pub key: [u8; 32],
    pub hash: [u8; 32],
    pub kind: u8,
}

pub fn parse(data: &[u8]) -> Result<Vec<Block>> {
    if data.first() != Some(&1) || data.len() > 65536 {
        return Err(E::InvalidLicense);
    }
    let mut pos = 1;
    let mut blocks = Vec::new();
    while pos < data.len() {
        if data.len() - pos < 42 || data[pos] != 0 || blocks.len() >= 64 {
            return Err(E::InvalidLicense);
        }
        let key = data[pos + 1..pos + 33]
            .try_into()
            .map_err(|_| E::InvalidLicense)?;
        let kind = data[pos + 33];
        let end = match kind {
            0 | 2 => {
                let start = pos + if kind == 0 { 46 } else { 47 };
                let tail = data.get(start..).ok_or(E::InvalidLicense)?;
                start + tail.iter().position(|b| *b == 0).ok_or(E::InvalidLicense)? + 1
            }
            8 => {
                let props = *data.get(pos + 43).ok_or(E::InvalidLicense)? as usize;
                let mut p = pos + 44;
                for _ in 0..props {
                    let size = *data.get(p).ok_or(E::InvalidLicense)? as usize;
                    p = p
                        .checked_add(1 + size)
                        .filter(|n| *n <= data.len())
                        .ok_or(E::InvalidLicense)?;
                }
                p
            }
            32 => pos + 42,
            _ => return Err(E::InvalidLicense),
        };
        if end > data.len() {
            return Err(E::InvalidLicense);
        }
        let hash = crypto::sha512(&data[pos + 1..end]);
        blocks.push(Block {
            key,
            hash: hash[..32].try_into().map_err(|_| E::InvalidLicense)?,
            kind,
        });
        pos = end;
    }
    if blocks.is_empty() {
        return Err(E::InvalidLicense);
    }
    Ok(blocks)
}
pub fn derive_key(blocks: &[Block]) -> Result<[u8; 32]> {
    if blocks.is_empty() || blocks.len() > 64 {
        return Err(E::InvalidLicense);
    }
    let mut parent = ROOT_KEY;
    for b in blocks {
        let mut scalar = b.hash;
        scalar[0] &= 0xf8;
        scalar[31] = (scalar[31] & 0x3f) | 0x40;
        parent = ed25519::add(&ed25519::scalar_mul(&scalar, &b.key)?, &parent)?;
    }
    Ok(parent)
}
pub struct TempKey {
    pub public: [u8; 32],
    private: Zeroizing<[u8; 32]>,
}
impl TempKey {
    pub fn generate() -> Result<Self> {
        let mut raw = Zeroizing::new([0; 32]);
        OsRng.fill_bytes(&mut *raw);
        Self::from_seed(*raw)
    }
    pub fn from_seed(seed: [u8; 32]) -> Result<Self> {
        let mut private = Zeroizing::new(seed);
        private[0] &= 248;
        private[31] = (private[31] & 127) | 64;
        Ok(Self {
            public: ed25519::scalar_mul_base(&private)?,
            private,
        })
    }
    pub fn shared_secret(&self, server_key: &[u8; 32]) -> Result<[u8; 64]> {
        shared_secret(server_key, &self.private)
    }
}
pub fn shared_secret(server_key: &[u8; 32], private: &[u8; 32]) -> Result<[u8; 64]> {
    let mut scalar = Zeroizing::new(*private);
    scalar[31] &= 0x7f;
    Ok(crypto::sha512(&ed25519::scalar_mul(&scalar, server_key)?))
}
