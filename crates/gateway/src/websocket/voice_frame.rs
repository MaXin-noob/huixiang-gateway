//! Browser-facing envelope, separate from TS UDP packet framing.
use tsproto::transport::voice::OpusCodec;

#[derive(Debug, PartialEq, Eq)]
pub struct UplinkVoice<'a> {
    pub codec: OpusCodec,
    pub opus: &'a [u8],
}

pub fn parse_uplink(bytes: &[u8]) -> Option<UplinkVoice<'_>> {
    let (header, opus) = bytes.split_at_checked(2)?;
    if header[0] != 1 {
        return None;
    }
    Some(UplinkVoice {
        codec: OpusCodec::try_from(header[1]).ok()?,
        opus,
    })
}

// Kotlin forwards the TS codec byte unchanged; client-facing payload is not transcoded.
pub fn downlink(codec: u8, client_id: u16, opus: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(4 + opus.len());
    bytes.extend_from_slice(&[2, codec]);
    bytes.extend_from_slice(&client_id.to_be_bytes());
    bytes.extend_from_slice(opus);
    bytes
}
pub fn downlink_bytes(codec: u8, client_id: u16, opus: &[u8]) -> bytes::Bytes {
    use bytes::{BufMut, BytesMut};
    let mut data = BytesMut::with_capacity(4 + opus.len());
    data.put_u8(2);
    data.put_u8(codec);
    data.put_u16(client_id);
    data.extend_from_slice(opus);
    data.freeze()
}
