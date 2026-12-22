//! Compact binary encoding for manifests: LEB128 integers, length-prefixed
//! byte strings, and a CRC-32 trailer on every file.

use crate::error::{Error, Result};

pub struct Enc(pub Vec<u8>);

impl Enc {
    pub fn new() -> Enc {
        Enc(Vec::with_capacity(4096))
    }
    pub fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    pub fn var(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.0.push((v as u8) | 0x80);
            v >>= 7;
        }
        self.0.push(v as u8);
    }
    pub fn int(&mut self, v: i64) {
        self.var(((v << 1) ^ (v >> 63)) as u64);
    }
    pub fn bytes(&mut self, b: &[u8]) {
        self.var(b.len() as u64);
        self.0.extend_from_slice(b);
    }
}

impl Default for Enc {
    fn default() -> Self {
        Enc::new()
    }
}

pub struct Dec<'a> {
    buf: &'a [u8],
    pos: usize,
}

fn short() -> Error {
    Error::corrupt("truncated manifest")
}

impl<'a> Dec<'a> {
    pub fn new(buf: &'a [u8]) -> Dec<'a> {
        Dec { buf, pos: 0 }
    }
    pub fn done(&self) -> bool {
        self.pos >= self.buf.len()
    }
    pub fn u8(&mut self) -> Result<u8> {
        let b = *self.buf.get(self.pos).ok_or_else(short)?;
        self.pos += 1;
        Ok(b)
    }
    pub fn var(&mut self) -> Result<u64> {
        let mut v = 0u64;
        let mut shift = 0;
        loop {
            let b = self.u8()?;
            if shift >= 64 {
                return Err(Error::corrupt("integer overflow in manifest"));
            }
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
            shift += 7;
        }
    }
    pub fn int(&mut self) -> Result<i64> {
        let u = self.var()?;
        Ok(((u >> 1) as i64) ^ -((u & 1) as i64))
    }
    pub fn bytes(&mut self) -> Result<&'a [u8]> {
        let n = self.var()? as usize;
        let end = self.pos.checked_add(n).ok_or_else(short)?;
        let s = self.buf.get(self.pos..end).ok_or_else(short)?;
        self.pos = end;
        Ok(s)
    }
}

pub fn crc32(data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, e) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            *e = c;
        }
        t
    });
    let mut c = !0u32;
    for &b in data {
        c = t[((c ^ u32::from(b)) & 0xff) as usize] ^ (c >> 8);
    }
    !c
}

/// Magic, payload, CRC-32 of both.
pub fn seal(magic: &[u8; 8], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 12);
    out.extend_from_slice(magic);
    out.extend_from_slice(payload);
    let c = crc32(&out);
    out.extend_from_slice(&c.to_le_bytes());
    out
}

/// Check magic and CRC, return the payload.
pub fn unseal<'a>(magic: &[u8; 8], data: &'a [u8], what: &str) -> Result<&'a [u8]> {
    if data.len() < 12 || &data[..8] != magic {
        return Err(Error::corrupt(format!("{what}: bad header")));
    }
    let (body, tail) = data.split_at(data.len() - 4);
    let want = u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]);
    if crc32(body) != want {
        return Err(Error::corrupt(format!("{what}: checksum mismatch")));
    }
    Ok(&body[8..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let mut e = Enc::new();
        e.var(0);
        e.var(u64::MAX);
        e.int(-5);
        e.int(i64::MIN);
        e.bytes(b"a\xffb");
        let mut d = Dec::new(&e.0);
        assert_eq!(d.var().unwrap(), 0);
        assert_eq!(d.var().unwrap(), u64::MAX);
        assert_eq!(d.int().unwrap(), -5);
        assert_eq!(d.int().unwrap(), i64::MIN);
        assert_eq!(d.bytes().unwrap(), b"a\xffb");
        assert!(d.done());
        assert!(d.u8().is_err());
    }

    #[test]
    fn crc_known_value() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn seal_detects_damage() {
        let s = seal(b"SGTEST01", b"hello");
        assert_eq!(unseal(b"SGTEST01", &s, "t").unwrap(), b"hello");
        let mut bad = s.clone();
        bad[9] ^= 1;
        assert!(unseal(b"SGTEST01", &bad, "t").is_err());
        assert!(unseal(b"SGTEST01", &s[..s.len() - 1], "t").is_err());
        assert!(unseal(b"OTHER000", &s, "t").is_err());
    }
}
