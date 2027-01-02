//! Checked QuickLZ level 1 decompression, derived from Kotlin QuickLz.kt/PocketTS.
use crate::error::{ProtocolError as E, Result};
const MAX_SIZE: usize = 1024 * 1024;
fn byte(data: &[u8], i: usize) -> Result<u8> {
    data.get(i).copied().ok_or(E::InvalidCompression)
}
fn read32(data: &[u8], i: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(
        data.get(i..i + 4)
            .ok_or(E::InvalidCompression)?
            .try_into()
            .map_err(|_| E::InvalidCompression)?,
    ))
}
fn read24(data: &[u8], i: usize) -> Result<usize> {
    Ok(byte(data, i)? as usize
        | (byte(data, i + 1)? as usize) << 8
        | (byte(data, i + 2)? as usize) << 16)
}
fn hash(v: usize) -> usize {
    ((v >> 12) ^ v) & 0xfff
}
pub fn decompress(data: &[u8]) -> Result<Vec<u8>> {
    let flags = byte(data, 0)?;
    if (flags >> 2) & 3 != 1 {
        return Err(E::InvalidCompression);
    }
    let (header, compressed, size) = if flags & 2 != 0 {
        (9, read32(data, 1)? as usize, read32(data, 5)? as usize)
    } else {
        (3, byte(data, 1)? as usize, byte(data, 2)? as usize)
    };
    if size > MAX_SIZE || compressed != data.len() || compressed < header {
        return Err(E::InvalidCompression);
    }
    if flags & 1 == 0 {
        return data
            .get(header..header + size)
            .map(|x| x.to_vec())
            .ok_or(E::InvalidCompression);
    }
    if size == 0 {
        return Ok(vec![]);
    }
    let mut dest = Vec::with_capacity(size);
    let mut table = [None; 4096];
    let mut control = 1u32;
    let mut src = header;
    let mut next_hashed = 0;
    while dest.len() < size {
        if control == 1 {
            control = read32(data, src)?;
            src += 4;
            if control == 0 {
                return Err(E::InvalidCompression);
            }
        }
        if control & 1 != 0 {
            control >>= 1;
            let next = byte(data, src)? as usize;
            src += 1;
            let index = (next >> 4) | (byte(data, src)? as usize) << 4;
            src += 1;
            let len = if next & 0xf != 0 {
                (next & 0xf) + 2
            } else {
                let n = byte(data, src)? as usize;
                src += 1;
                n
            };
            let offset = table[index].ok_or(E::InvalidCompression)?;
            if len < 3 || offset >= dest.len() || dest.len() + len > size {
                return Err(E::InvalidCompression);
            }
            let start = dest.len();
            for i in 0..len {
                let b = *dest.get(offset + i).ok_or(E::InvalidCompression)?;
                dest.push(b);
            }
            for i in next_hashed..start + 1 {
                table[hash(read24(&dest, i)?)] = Some(i);
            }
            next_hashed = dest.len();
        } else if dest.len() >= size.saturating_sub(10) {
            while dest.len() < size {
                if control == 1 {
                    control = read32(data, src)?;
                    src += 4;
                    if control == 0 {
                        return Err(E::InvalidCompression);
                    }
                }
                control >>= 1;
                dest.push(byte(data, src)?);
                src += 1;
            }
        } else {
            dest.push(byte(data, src)?);
            src += 1;
            control >>= 1;
            let end = dest.len().saturating_sub(2);
            for i in next_hashed..end {
                table[hash(read24(&dest, i)?)] = Some(i);
            }
            next_hashed = next_hashed.max(end);
        }
    }
    Ok(dest)
}
