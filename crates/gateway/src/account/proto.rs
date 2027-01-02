//! Bounded protobuf subset used by myTeamSpeak RPCs. Unknown fixed-width fields are skipped.
use zeroize::ZeroizeOnDrop;
#[derive(ZeroizeOnDrop)]
pub struct Fields(Vec<(u32, Option<u64>, Vec<u8>)>);
pub type R<T> = Result<T, String>;
fn var(mut v: u64) -> Vec<u8> {
    let mut b = vec![];
    while v >= 128 {
        b.push(v as u8 | 128);
        v >>= 7
    }
    b.push(v as u8);
    b
}
pub fn int(k: u32, v: u64) -> Vec<u8> {
    [var((k as u64) << 3), var(v)].concat()
}
pub fn bytes(k: u32, v: &[u8]) -> Vec<u8> {
    [var(((k as u64) << 3) | 2), var(v.len() as u64), v.to_vec()].concat()
}
pub fn string(k: u32, v: &str) -> Vec<u8> {
    bytes(k, v.as_bytes())
}
pub fn envelope(method: &str, mut payload: Vec<u8>) -> Vec<u8> {
    let mut out = var(method.len() as u64);
    out.extend_from_slice(method.as_bytes());
    out.append(&mut payload);
    out
}
impl Fields {
    pub fn parse(buf: &[u8]) -> R<Self> {
        let err = || String::from("MYTS_INVALID_REPLY");
        if buf.len() > 4 * 1024 * 1024 {
            return Err(err());
        }
        fn take<'a>(r: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
            let (a, b) = r.split_at_checked(n)?;
            *r = b;
            Some(a)
        }
        fn read(r: &mut &[u8]) -> Option<u64> {
            let mut v = 0;
            for i in 0..10 {
                let b = *take(r, 1)?.first()?;
                if i == 9 && b > 1 {
                    return None;
                }
                v |= ((b & 127) as u64) << (i * 7);
                if b < 128 {
                    return Some(v);
                }
            }
            None
        }
        let mut r = buf;
        let mut f = Self(vec![]);
        while !r.is_empty() {
            if f.0.len() >= 10_000 {
                return Err(err());
            }
            let k = read(&mut r).ok_or_else(err)?;
            let n = u32::try_from(k >> 3)
                .ok()
                .filter(|n| (1..=0x1fffffff).contains(n))
                .ok_or_else(err)?;
            let (i, b) = match k & 7 {
                0 => (Some(read(&mut r).ok_or_else(err)?), vec![]),
                2 => {
                    let len = usize::try_from(read(&mut r).ok_or_else(err)?).map_err(|_| err())?;
                    (None, take(&mut r, len).ok_or_else(err)?.to_vec())
                }
                1 | 5 => {
                    take(&mut r, if k & 7 == 1 { 8 } else { 4 }).ok_or_else(err)?;
                    continue;
                }
                _ => return Err(err()),
            };
            f.0.push((n, i, b))
        }
        Ok(f)
    }
    pub fn n(&self, k: u32) -> Option<u64> {
        self.0.iter().find(|f| f.0 == k).and_then(|f| f.1)
    }
    pub fn items(&self, k: u32) -> impl Iterator<Item = &[u8]> {
        self.0
            .iter()
            .filter(move |f| f.0 == k && f.1.is_none())
            .map(|f| f.2.as_slice())
    }
    pub fn b(&self, k: u32) -> Option<&[u8]> {
        self.items(k).next()
    }
    pub fn s(&self, k: u32) -> &str {
        self.b(k)
            .and_then(|b| std::str::from_utf8(b).ok())
            .unwrap_or("")
    }
    pub fn sub(&self, k: u32) -> R<Fields> {
        Self::parse(self.b(k).ok_or("MYTS_INVALID_REPLY")?)
    }
}
