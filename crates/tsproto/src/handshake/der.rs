//! Minimal checked DER codec for the TeamSpeak identity format (not PKCS#8).
use crate::error::{ProtocolError as E, Result};

pub enum Part<'a> {
    Bits(u8),
    Integer(&'a [u8]),
}

fn length(n: usize) -> Vec<u8> {
    if n < 128 {
        vec![n as u8]
    } else if n < 256 {
        vec![0x81, n as u8]
    } else {
        vec![0x82, (n >> 8) as u8, n as u8]
    }
}
fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut v = vec![tag];
    v.extend(length(body.len()));
    v.extend_from_slice(body);
    v
}
pub fn integer(raw: &[u8]) -> Vec<u8> {
    let raw = raw
        .iter()
        .position(|b| *b != 0)
        .map(|i| &raw[i..])
        .unwrap_or(&[0]);
    let mut body = Vec::with_capacity(raw.len() + 1);
    if raw[0] & 0x80 != 0 {
        body.push(0);
    }
    body.extend_from_slice(raw);
    tlv(2, &body)
}
pub fn bits(flags: u8) -> Vec<u8> {
    tlv(3, &[7, flags])
}
pub fn sequence(parts: &[Vec<u8>]) -> Vec<u8> {
    tlv(0x30, &parts.concat())
}

fn read_tlv<'a>(input: &mut &'a [u8]) -> Result<(u8, &'a [u8])> {
    let (&tag, rest) = input.split_first().ok_or(E::InvalidLength)?;
    let (&first, rest) = rest.split_first().ok_or(E::InvalidLength)?;
    let (len, rest) = if first < 0x80 {
        (first as usize, rest)
    } else {
        let count = (first & 0x7f) as usize;
        if !(1..=2).contains(&count) {
            return Err(E::InvalidLength);
        }
        let (len_bytes, rest) = rest.split_at_checked(count).ok_or(E::InvalidLength)?;
        let len = len_bytes.iter().fold(0usize, |n, b| n * 256 + *b as usize);
        if len < 128 || len_bytes[0] == 0 {
            return Err(E::InvalidLength);
        }
        (len, rest)
    };
    let (data, remaining) = rest.split_at_checked(len).ok_or(E::InvalidLength)?;
    *input = remaining;
    Ok((tag, data))
}
pub fn parse(data: &[u8]) -> Result<Vec<Part<'_>>> {
    if data.len() > 512 {
        return Err(E::InvalidLength);
    }
    let mut input = data;
    let (tag, mut seq) = read_tlv(&mut input)?;
    if tag != 0x30 || !input.is_empty() {
        return Err(E::InvalidKey);
    }
    let mut out = Vec::new();
    while !seq.is_empty() {
        let (tag, part) = read_tlv(&mut seq)?;
        match (tag, part) {
            (3, [7, flags]) => out.push(Part::Bits(*flags)),
            (2, bytes) if !bytes.is_empty() && bytes[0] & 0x80 == 0 => {
                out.push(Part::Integer(bytes))
            }
            _ => return Err(E::InvalidKey),
        }
        if out.len() > 5 {
            return Err(E::InvalidKey);
        }
    }
    Ok(out)
}
pub fn fixed32(bytes: &[u8]) -> Result<[u8; 32]> {
    let bytes = bytes
        .iter()
        .position(|b| *b != 0)
        .map(|i| &bytes[i..])
        .unwrap_or(&[]);
    if bytes.len() > 32 {
        return Err(E::InvalidKey);
    }
    let mut out = [0; 32];
    out[32 - bytes.len()..].copy_from_slice(bytes);
    Ok(out)
}
