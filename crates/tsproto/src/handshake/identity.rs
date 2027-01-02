//! TeamSpeak identity interoperability, P-256 and redacted private state.
use super::{
    crypto,
    der::{self, Part},
};
use crate::error::{ProtocolError as E, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use p256::{
    PublicKey, SecretKey,
    ecdh::diffie_hellman,
    ecdsa::{Signature, SigningKey, signature::Signer},
    elliptic_curve::sec1::ToEncodedPoint,
};
use rand_core::OsRng;
use zeroize::{Zeroize, Zeroizing};

const OBFUSCATION_KEY:&[u8]=b"b9dfaa7bee6ac57ac7b65f1094a1c155e747327bc2fe5d51c512023fe54a280201004e90ad1daaae1075d53b7d571c30e063b5a62a4a017bb394833aa0983e6e";
pub struct Identity {
    secret: SecretKey,
    pub key_offset: u64,
    pub public_key_string: String,
    pub uid: String,
    pub hwid: String,
}
impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Identity(redacted)")
    }
}

impl Identity {
    pub fn from_scalar(scalar: &[u8; 32], offset: u64) -> Result<Self> {
        Self::from_secret(
            SecretKey::from_slice(scalar).map_err(|_| E::InvalidKey)?,
            offset,
        )
    }
    fn from_secret(secret: SecretKey, offset: u64) -> Result<Self> {
        if offset > i64::MAX as u64 {
            return Err(E::InvalidKey);
        }
        let point = secret.public_key().to_encoded_point(false);
        let x = point.x().ok_or(E::InvalidKey)?;
        let y = point.y().ok_or(E::InvalidKey)?;
        let encoded = der::sequence(&[
            der::bits(0),
            der::integer(&[32]),
            der::integer(x),
            der::integer(y),
        ]);
        let public_key_string = STANDARD.encode(encoded);
        let uid = STANDARD.encode(crypto::sha1(public_key_string.as_bytes()));
        let hwid = hex(&crypto::sha1(format!("{uid}pocketts").as_bytes()))[..32].to_owned();
        Ok(Self {
            secret,
            key_offset: offset,
            public_key_string,
            uid,
            hwid,
        })
    }
    pub fn generate() -> Result<Self> {
        Self::from_secret(SecretKey::random(&mut OsRng), 0)
    }
    pub fn generate_with_level(
        level: u32,
        max_attempts: u64,
        cancelled: impl Fn() -> bool,
    ) -> Result<Self> {
        let mut id = Self::generate()?;
        if id.improve_to(level, max_attempts, cancelled) {
            Ok(id)
        } else {
            Err(E::Capacity)
        }
    }
    pub fn security_level(&self) -> u32 {
        security_level(&self.public_key_string, self.key_offset)
    }
    /// Bounded, cancellable search; caller can explicitly allow further work.
    pub fn improve_to(
        &mut self,
        level: u32,
        max_attempts: u64,
        cancelled: impl Fn() -> bool,
    ) -> bool {
        if level > 160 {
            return false;
        }
        let mut best = self.security_level();
        if best >= level {
            return true;
        }
        let start = self.key_offset.saturating_add(1);
        for i in 0..max_attempts.min(10_000_000) {
            if i % 256 == 0 && cancelled() {
                break;
            }
            let Some(offset) = start.checked_add(i).filter(|n| *n <= i64::MAX as u64) else {
                break;
            };
            let score = security_level(&self.public_key_string, offset);
            if score > best {
                best = score;
                self.key_offset = offset;
                if best >= level {
                    return true;
                }
            }
        }
        false
    }
    pub fn sign(&self, data: &[u8]) -> Vec<u8> {
        let signing = SigningKey::from(&self.secret);
        let signature: Signature = signing.sign(data);
        signature.to_der().as_bytes().to_vec()
    }
    pub fn shared_secret(&self, public_der: &[u8]) -> Result<[u8; 20]> {
        let parts = der::parse(public_der)?;
        let [
            Part::Bits(0),
            Part::Integer(size),
            Part::Integer(x),
            Part::Integer(y),
        ] = parts.as_slice()
        else {
            return Err(E::InvalidKey);
        };
        if *size != [32] {
            return Err(E::InvalidKey);
        }
        let public = public_from_xy(x, y)?;
        let secret = diffie_hellman(self.secret.to_nonzero_scalar(), public.as_affine());
        Ok(crypto::sha1(secret.raw_secret_bytes()))
    }
    pub fn public_key(&self) -> PublicKey {
        self.secret.public_key()
    }
    pub fn export(&self) -> Result<String> {
        let point = self.secret.public_key().to_encoded_point(false);
        let x = point.x().ok_or(E::InvalidKey)?;
        let y = point.y().ok_or(E::InvalidKey)?;
        let mut private = self.secret.to_bytes();
        let mut der = der::sequence(&[
            der::bits(0x80),
            der::integer(&[32]),
            der::integer(x),
            der::integer(y),
            der::integer(&private),
        ]);
        private.zeroize();
        let mut inner = Zeroizing::new(STANDARD.encode(&der).into_bytes());
        der.zeroize();
        scramble(&mut inner, true)?;
        Ok(format!("{}V{}", self.key_offset, STANDARD.encode(&*inner)))
    }
    pub fn import(input: &str) -> Result<Self> {
        if input.len() > 8192 {
            return Err(E::InvalidLength);
        }
        let input = input.trim().trim_start_matches('\u{feff}').trim();
        let bare = input
            .lines()
            .find_map(|line| {
                let (key, value) = line.split_once('=')?;
                key.trim()
                    .eq_ignore_ascii_case("identity")
                    .then_some(value.trim())
            })
            .unwrap_or(input)
            .trim()
            .trim_matches('"')
            .trim();
        let (offset, b64) = bare.split_once('V').ok_or(E::InvalidKey)?;
        if offset.is_empty() || !offset.bytes().all(|b| b.is_ascii_digit()) {
            return Err(E::InvalidKey);
        }
        let offset = offset.parse::<u64>().map_err(|_| E::InvalidKey)?;
        let mut inner = Zeroizing::new(STANDARD.decode(b64).map_err(|_| E::InvalidKey)?);
        scramble(&mut inner, false)?;
        let text = &inner[..inner.iter().position(|b| *b == 0).unwrap_or(inner.len())];
        let der_bytes = Zeroizing::new(STANDARD.decode(text).map_err(|_| E::InvalidKey)?);
        let parts = der::parse(&der_bytes)?;
        let (scalar, xy) = match parts.as_slice() {
            [
                Part::Bits(0x80),
                Part::Integer(size),
                Part::Integer(x),
                Part::Integer(y),
                Part::Integer(s),
            ] if *size == [32] => (s, Some((x, y))),
            [Part::Bits(0xc0), Part::Integer(size), Part::Integer(s)] if *size == [32] => (s, None),
            _ => return Err(E::InvalidKey),
        };
        let scalar = Zeroizing::new(der::fixed32(scalar)?);
        let identity = Self::from_scalar(&scalar, offset)?;
        if let Some((x, y)) = xy
            && public_from_xy(x, y)? != identity.public_key()
        {
            return Err(E::InvalidKey);
        }
        Ok(identity)
    }
    pub fn export_ini(&self, name: &str, nick: &str) -> Result<String> {
        fn clean(s: &str) -> String {
            s.replace(['\r', '\n', '"'], " ").trim().to_owned()
        }
        Ok(format!(
            "[Identity]\r\nid={}\r\nidentity=\"{}\"\r\nnickname={}\r\nphonetic_nickname=\r\n",
            clean(name),
            self.export()?,
            clean(nick)
        ))
    }
}
fn scramble(data: &mut [u8], export: bool) -> Result<()> {
    if data.len() < 20 {
        return Err(E::InvalidLength);
    }
    let first = |data: &mut [u8]| {
        for (a, b) in data.iter_mut().take(100).zip(OBFUSCATION_KEY) {
            *a ^= *b;
        }
    };
    let second = |data: &mut [u8]| {
        let end = data[20..]
            .iter()
            .position(|b| *b == 0)
            .map(|i| i + 20)
            .unwrap_or(data.len());
        let hash = crypto::sha1(&data[20..end]);
        for (a, b) in data.iter_mut().take(20).zip(hash) {
            *a ^= b;
        }
    };
    if export {
        first(data);
        second(data);
    } else {
        second(data);
        first(data);
    }
    Ok(())
}
fn public_from_xy(x: &[u8], y: &[u8]) -> Result<PublicKey> {
    let mut sec = [0; 65];
    sec[0] = 4;
    sec[1..33].copy_from_slice(&der::fixed32(x)?);
    sec[33..].copy_from_slice(&der::fixed32(y)?);
    PublicKey::from_sec1_bytes(&sec).map_err(|_| E::InvalidKey)
}
pub fn security_level(public_key: &str, offset: u64) -> u32 {
    let hash = crypto::sha1(format!("{public_key}{offset}").as_bytes());
    hash.iter().take_while(|b| **b == 0).count() as u32 * 8
        + hash
            .iter()
            .find(|b| **b != 0)
            .map_or(0, |b| b.trailing_zeros())
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
