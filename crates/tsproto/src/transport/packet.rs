//! Directional TeamSpeak packet envelopes and authenticated key generation rollover.
use crate::{
    error::{ProtocolError as E, Result},
    handshake::crypto::{self, KeyNonce},
};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

pub const MAX_PACKET: usize = 500;
pub const MAX_RECEIVED: usize = 4096;
pub const C2S_HEADER: usize = 5;
pub const S2C_HEADER: usize = 3;
pub const MAX_CONTENT: usize = MAX_PACKET - crypto::MAC_LEN - C2S_HEADER;
pub const FRAGMENTED: u8 = 0x10;
pub const NEW_PROTOCOL: u8 = 0x20;
pub const COMPRESSED: u8 = 0x40;
pub const UNENCRYPTED: u8 = 0x80;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketType {
    Voice = 0,
    VoiceWhisper = 1,
    Command = 2,
    CommandLow = 3,
    Ping = 4,
    Pong = 5,
    Ack = 6,
    AckLow = 7,
    Init = 8,
}
impl TryFrom<u8> for PacketType {
    type Error = E;
    fn try_from(v: u8) -> Result<Self> {
        match v {
            0 => Ok(Self::Voice),
            1 => Ok(Self::VoiceWhisper),
            2 => Ok(Self::Command),
            3 => Ok(Self::CommandLow),
            4 => Ok(Self::Ping),
            5 => Ok(Self::Pong),
            6 => Ok(Self::Ack),
            7 => Ok(Self::AckLow),
            8 => Ok(Self::Init),
            _ => Err(E::InvalidPacket),
        }
    }
}
impl PacketType {
    pub fn reliable(self) -> bool {
        matches!(self, Self::Command | Self::CommandLow)
    }
    pub fn ack_type(self) -> Option<Self> {
        match self {
            Self::Command => Some(Self::Ack),
            Self::CommandLow => Some(Self::AckLow),
            _ => None,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    ClientToServer,
    ServerToClient,
}
impl Direction {
    fn header_len(self) -> usize {
        match self {
            Self::ClientToServer => C2S_HEADER,
            Self::ServerToClient => S2C_HEADER,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub packet_id: u16,
    pub client_id: Option<u16>,
    pub kind: PacketType,
    pub flags: u8,
}
pub struct Parsed<'a> {
    pub header: Header,
    pub mac: [u8; 8],
    pub authenticated_header: &'a [u8],
    pub body: &'a [u8],
}

pub fn parse(raw: &[u8], direction: Direction) -> Result<Parsed<'_>> {
    let hlen = direction.header_len();
    let header_end = 8 + hlen;
    if raw.len() < header_end || raw.len() > MAX_RECEIVED {
        return Err(E::InvalidLength);
    }
    let bytes = &raw[8..header_end];
    let ty = bytes[hlen - 1];
    let header = Header {
        packet_id: u16::from_be_bytes([bytes[0], bytes[1]]),
        client_id: match direction {
            Direction::ClientToServer => Some(u16::from_be_bytes([bytes[2], bytes[3]])),
            Direction::ServerToClient => None,
        },
        kind: PacketType::try_from(ty & 0xf)?,
        flags: ty & 0xf0,
    };
    Ok(Parsed {
        header,
        mac: raw[..8].try_into().map_err(|_| E::InvalidLength)?,
        authenticated_header: bytes,
        body: &raw[header_end..],
    })
}

fn header_bytes(header: Header, direction: Direction) -> Result<Vec<u8>> {
    let mut bytes = header.packet_id.to_be_bytes().to_vec();
    match (direction, header.client_id) {
        (Direction::ClientToServer, Some(id)) => bytes.extend_from_slice(&id.to_be_bytes()),
        (Direction::ServerToClient, None) => {}
        _ => return Err(E::InvalidPacket),
    }
    bytes.push((header.flags & 0xf0) | header.kind as u8);
    Ok(bytes)
}

#[derive(Default)]
pub struct PacketCrypto {
    iv: Option<Zeroizing<Vec<u8>>>,
    fake_signature: [u8; 8],
    generations: [u32; 9],
    allow_dummy: bool,
}
pub struct Decoded {
    pub header: Header,
    pub generation: u32,
    pub body: Vec<u8>,
    pub used_dummy: bool,
}

impl PacketCrypto {
    pub fn install(&mut self, iv: &[u8]) -> Result<()> {
        if !matches!(iv.len(), 20 | 64) {
            return Err(E::InvalidLength);
        }
        self.fake_signature.copy_from_slice(&crypto::sha1(iv)[..8]);
        self.iv = Some(Zeroizing::new(iv.to_vec()));
        self.allow_dummy = true;
        Ok(())
    }
    /// Called immediately after authenticated initserver in the session actor.
    pub fn finish_transition(&mut self) {
        self.allow_dummy = false;
    }
    fn keys(
        &self,
        direction: Direction,
        header: Header,
        generation: u32,
        force_dummy: bool,
    ) -> Result<KeyNonce> {
        if force_dummy || self.iv.is_none() {
            return Ok(KeyNonce {
                key: crypto::DUMMY_KEY,
                nonce: crypto::DUMMY_NONCE,
            });
        }
        crypto::derive_key_nonce(
            direction == Direction::ServerToClient,
            header.packet_id,
            generation,
            header.kind as u8,
            self.iv.as_deref().ok_or(E::InvalidKey)?,
        )
    }
    pub fn encode(
        &self,
        direction: Direction,
        header: Header,
        generation: u32,
        body: &[u8],
    ) -> Result<Vec<u8>> {
        let bytes = header_bytes(header, direction)?;
        if 8 + bytes.len() + body.len() > MAX_PACKET {
            return Err(E::InvalidLength);
        }
        let (ct, mac) = if header.kind == PacketType::Init {
            (body.to_vec(), crypto::INIT_MAC)
        } else if header.flags & UNENCRYPTED != 0 {
            (body.to_vec(), self.fake_signature)
        } else {
            let keys = self.keys(direction, header, generation, false)?;
            crypto::eax_encrypt(&keys.key, &keys.nonce, &bytes, body)?
        };
        let mut raw = Vec::with_capacity(8 + bytes.len() + ct.len());
        raw.extend_from_slice(&mac);
        raw.extend(bytes);
        raw.extend(ct);
        Ok(raw)
    }
    pub fn decode(&mut self, direction: Direction, raw: &[u8]) -> Result<Decoded> {
        let p = parse(raw, direction)?;
        let index = p.header.kind as usize;
        let current = self.generations[index];
        if p.header.kind == PacketType::Init {
            if !bool::from(p.mac.ct_eq(&crypto::INIT_MAC)) {
                return Err(E::Authentication);
            }
            return Ok(Decoded {
                header: p.header,
                generation: current,
                body: p.body.to_vec(),
                used_dummy: true,
            });
        }
        if p.header.flags & UNENCRYPTED != 0 {
            if self.iv.is_some() && !bool::from(p.mac.ct_eq(&self.fake_signature)) {
                return Err(E::Authentication);
            }
            return Ok(Decoded {
                header: p.header,
                generation: current,
                body: p.body.to_vec(),
                used_dummy: true,
            });
        }
        // Authenticated generation rollover with no per-packet candidate allocation.
        // The immediately preceding generation covers reordered packets; a replay/window filter rejects duplicates.
        for generation in [
            Some(current),
            current.checked_add(1),
            current.checked_sub(1),
        ]
        .into_iter()
        .flatten()
        {
            let active = self.keys(direction, p.header, generation, false)?;
            if let Ok(body) = crypto::eax_decrypt(
                &active.key,
                &active.nonce,
                p.authenticated_header,
                p.body,
                &p.mac,
            ) {
                self.generations[index] = current.max(generation);
                return Ok(Decoded {
                    header: p.header,
                    generation,
                    body,
                    used_dummy: self.iv.is_none(),
                });
            }
            // The original permits dummy keys only around the transition; preserve initial fallback at generation 0,
            // not after successful rollover to prevent accepting untrusted late dummy-key commands.
            if self.allow_dummy
                && current == 0
                && generation == 0
                && matches!(
                    p.header.kind,
                    PacketType::Command
                        | PacketType::CommandLow
                        | PacketType::Ack
                        | PacketType::AckLow
                )
            {
                let dummy = self.keys(direction, p.header, generation, true)?;
                if let Ok(body) = crypto::eax_decrypt(
                    &dummy.key,
                    &dummy.nonce,
                    p.authenticated_header,
                    p.body,
                    &p.mac,
                ) {
                    return Ok(Decoded {
                        header: p.header,
                        generation,
                        body,
                        used_dummy: true,
                    });
                }
            }
        }
        Err(E::Authentication)
    }
}
#[derive(Default)]
pub struct Sequence {
    next: [u64; 9],
}
impl Sequence {
    pub fn take(&mut self, kind: PacketType) -> Result<(u16, u32)> {
        let slot = &mut self.next[kind as usize];
        let seq = *slot;
        let generation = u32::try_from(seq >> 16).map_err(|_| E::Capacity)?;
        *slot = seq.checked_add(1).ok_or(E::Capacity)?;
        Ok((seq as u16, generation))
    }
}
