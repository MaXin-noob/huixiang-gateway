/// Codec identifiers accepted from browser clients by the Kotlin gateway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum OpusCodec {
    Voice = 4,
    Music = 5,
}

impl TryFrom<u8> for OpusCodec {
    type Error = ();

    fn try_from(value: u8) -> std::result::Result<Self, Self::Error> {
        match value {
            4 => Ok(Self::Voice),
            5 => Ok(Self::Music),
            _ => Err(()),
        }
    }
}

use super::packet::{MAX_CONTENT, PacketType};
use crate::error::{ProtocolError as E, Result};

pub struct ServerVoice<'a> {
    pub packet_id: u16,
    pub client_id: u16,
    pub codec: u8,
    pub opus: &'a [u8],
    pub whisper: bool,
}
/// TS UDP voice body; server-supplied codec byte preserved for the browser.
pub fn parse_server_voice(kind: PacketType, body: &[u8]) -> Option<ServerVoice<'_>> {
    if !matches!(kind, PacketType::Voice | PacketType::VoiceWhisper) || body.len() < 5 {
        return None;
    }
    Some(ServerVoice {
        packet_id: u16::from_be_bytes([body[0], body[1]]),
        client_id: u16::from_be_bytes([body[2], body[3]]),
        codec: body[4],
        opus: &body[5..],
        whisper: kind == PacketType::VoiceWhisper,
    })
}
pub fn client_voice_body(packet_id: u16, codec: OpusCodec, opus: &[u8]) -> Result<Vec<u8>> {
    if opus.len() > MAX_CONTENT - 3 {
        return Err(E::InvalidLength);
    }
    let mut out = Vec::with_capacity(opus.len() + 3);
    out.extend_from_slice(&packet_id.to_be_bytes());
    out.push(codec as u8);
    out.extend_from_slice(opus);
    Ok(out)
}
