use super::{
    compression,
    packet::{COMPRESSED, FRAGMENTED, MAX_CONTENT},
    reliable::Part,
};
use crate::error::{ProtocolError as E, Result};
use std::time::{Duration, Instant};

const MAX_COMMAND: usize = 1024 * 1024;
const MAX_FRAGMENTS: usize = 4096;
const MAX_AGE: Duration = Duration::from_secs(30);
pub fn split(data: &[u8]) -> Result<Vec<Part>> {
    if data.len() > MAX_COMMAND {
        return Err(E::Capacity);
    }
    if data.len() <= MAX_CONTENT {
        return Ok(vec![Part {
            data: data.to_vec(),
            flags: 0,
        }]);
    }
    let count = data.chunks(MAX_CONTENT).len();
    Ok(data
        .chunks(MAX_CONTENT)
        .enumerate()
        .map(|(i, d)| Part {
            data: d.to_vec(),
            flags: if i == 0 || i + 1 == count {
                FRAGMENTED
            } else {
                0
            },
        })
        .collect())
}
struct Assembly {
    data: Vec<u8>,
    flags: u8,
    count: usize,
    start: Instant,
}
#[derive(Default)]
pub struct Assembler {
    pending: Option<Assembly>,
}
impl Assembler {
    pub fn push(&mut self, part: Part, now: Instant) -> Result<Option<Vec<u8>>> {
        if part.data.len() > super::packet::MAX_RECEIVED {
            return Err(E::InvalidLength);
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|p| now.saturating_duration_since(p.start) >= MAX_AGE)
        {
            self.pending = None;
            return Err(E::Timeout);
        }
        match self.pending.take() {
            None if part.flags & FRAGMENTED != 0 => {
                self.pending = Some(Assembly {
                    data: part.data,
                    flags: part.flags,
                    count: 1,
                    start: now,
                });
                Ok(None)
            }
            None => decode(part.data, part.flags).map(Some),
            Some(mut state) => {
                if state.count >= MAX_FRAGMENTS || state.data.len() + part.data.len() > MAX_COMMAND
                {
                    return Err(E::Capacity);
                }
                state.count += 1;
                state.data.extend(part.data);
                if part.flags & FRAGMENTED != 0 {
                    decode(state.data, state.flags).map(Some)
                } else {
                    self.pending = Some(state);
                    Ok(None)
                }
            }
        }
    }
    pub fn clear(&mut self) {
        self.pending = None;
    }
}
fn decode(data: Vec<u8>, flags: u8) -> Result<Vec<u8>> {
    if flags & COMPRESSED != 0 {
        compression::decompress(&data)
    } else {
        Ok(data)
    }
}
