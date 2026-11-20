use anyhow::{Result, bail};

/// Reads protocol values from a byte slice.
pub struct Rd<'a> {
    pub b: &'a [u8],
}

macro_rules! be {
    ($name:ident, $t:ty, $n:expr) => {
        pub fn $name(&mut self) -> Result<$t> {
            Ok(<$t>::from_be_bytes(self.take($n)?.try_into()?))
        }
    };
}

impl<'a> Rd<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Self { b }
    }

    pub fn left(&self) -> usize {
        self.b.len()
    }

    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.b.len() < n {
            bail!("packet too short");
        }
        let (a, rest) = self.b.split_at(n);
        self.b = rest;
        Ok(a)
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub fn bool(&mut self) -> Result<bool> {
        Ok(self.u8()? != 0)
    }

    be!(i16, i16, 2);
    be!(u16, u16, 2);
    be!(i32, i32, 4);
    be!(i64, i64, 8);
    be!(f32, f32, 4);
    be!(f64, f64, 8);
    be!(u128, u128, 16);

    pub fn varint(&mut self) -> Result<i32> {
        let mut v = 0u32;
        for i in 0..5 {
            let b = self.u8()?;
            v |= ((b & 0x7f) as u32) << (7 * i);
            if b & 0x80 == 0 {
                return Ok(v as i32);
            }
        }
        bail!("varint too long")
    }

    pub fn varlong(&mut self) -> Result<i64> {
        let mut v = 0u64;
        for i in 0..10 {
            let b = self.u8()?;
            v |= ((b & 0x7f) as u64) << (7 * i);
            if b & 0x80 == 0 {
                return Ok(v as i64);
            }
        }
        bail!("varlong too long")
    }

    pub fn len(&mut self) -> Result<usize> {
        let n = self.varint()?;
        if n < 0 || n as usize > self.b.len() * 8 + 64 {
            bail!("bad length {n}");
        }
        Ok(n as usize)
    }

    pub fn str(&mut self) -> Result<&'a str> {
        let n = self.len()?;
        Ok(std::str::from_utf8(self.take(n)?)?)
    }

    pub fn block_pos(&mut self) -> Result<[i32; 3]> {
        let v = self.i64()?;
        Ok([
            (v >> 38) as i32,
            ((v << 52) >> 52) as i32,
            ((v << 26) >> 38) as i32,
        ])
    }

    /// Low precision vector used for velocities.
    pub fn lp_vec3(&mut self) -> Result<[f64; 3]> {
        let b0 = self.u8()? as i64;
        if b0 == 0 {
            return Ok([0.0; 3]);
        }
        let b1 = self.u8()? as i64;
        let hi = self.i32()? as u32 as i64;
        let buf = hi << 16 | b1 << 8 | b0;
        let mut scale = b0 & 3;
        if b0 & 4 != 0 {
            scale |= (self.varint()? as u32 as i64) << 2;
        }
        let s = scale as f64;
        let un = |v: i64| ((v & 0x7FFF).min(32766) as f64) * 2.0 / 32766.0 - 1.0;
        Ok([un(buf >> 3) * s, un(buf >> 18) * s, un(buf >> 33) * s])
    }
}

/// Builds one packet body, id first.
pub struct Pk(pub Vec<u8>);

impl Pk {
    pub fn new(id: i32) -> Self {
        let mut p = Pk(Vec::with_capacity(48));
        p.varint(id);
        p
    }

    pub fn varint(&mut self, v: i32) -> &mut Self {
        write_varint(&mut self.0, v);
        self
    }

    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }

    pub fn bool(&mut self, v: bool) -> &mut Self {
        self.u8(v as u8)
    }

    pub fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn i32(&mut self, v: i32) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn i64(&mut self, v: i64) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn f32(&mut self, v: f32) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn f64(&mut self, v: f64) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn u128(&mut self, v: u128) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn str(&mut self, s: &str) -> &mut Self {
        self.varint(s.len() as i32);
        self.0.extend_from_slice(s.as_bytes());
        self
    }

    pub fn raw(&mut self, b: &[u8]) -> &mut Self {
        self.0.extend_from_slice(b);
        self
    }
}

pub fn write_varint(v: &mut Vec<u8>, x: i32) {
    let mut x = x as u32;
    loop {
        if x & !0x7f == 0 {
            v.push(x as u8);
            return;
        }
        v.push((x as u8 & 0x7f) | 0x80);
        x >>= 7;
    }
}

pub fn varint_len(x: i32) -> usize {
    let x = x as u32;
    match x {
        0..=0x7f => 1,
        0x80..=0x3fff => 2,
        0x4000..=0x1f_ffff => 3,
        0x20_0000..=0xfff_ffff => 4,
        _ => 5,
    }
}

/// Offline mode UUID, same as Java nameUUIDFromBytes.
pub fn offline_uuid(name: &str) -> u128 {
    use md5::{Digest, Md5};
    let mut h: [u8; 16] = Md5::digest(format!("OfflinePlayer:{name}").as_bytes()).into();
    h[6] = (h[6] & 0x0f) | 0x30;
    h[8] = (h[8] & 0x3f) | 0x80;
    u128::from_be_bytes(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_roundtrip() {
        for v in [0, 1, 127, 128, 255, 25565, 2097151, i32::MAX, -1, i32::MIN] {
            let mut b = Vec::new();
            write_varint(&mut b, v);
            assert_eq!(b.len(), varint_len(v));
            assert_eq!(Rd::new(&b).varint().unwrap(), v);
        }
    }

    #[test]
    fn offline_uuid_matches_java() {
        // Known value for the name Notch in offline mode.
        assert_eq!(
            format!("{:032x}", offline_uuid("Notch")),
            "b50ad385829d3141a2167e7d7539ba7f"
        );
    }
}
