//! Little-endian byte writer and bounds-checked reader. Every binary message goes through these, so a short or
//! malformed packet is an `Err`, never a panic.
use crate::lang::t;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WireError(pub &'static str);

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&crate::tf!("bozuk ileti: {}", "malformed message: {}", self.0))
    }
}

impl std::error::Error for WireError {}

pub type WireResult<T> = Result<T, WireError>;

#[derive(Default, Debug, Clone)]
pub struct Writer {
    pub buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with_capacity(n: usize) -> Self {
        Writer { buf: Vec::with_capacity(n) }
    }
    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.buf.push(v);
        self
    }
    pub fn u16(&mut self, v: u16) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn i32(&mut self, v: i32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn u64(&mut self, v: u64) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn bytes(&mut self, v: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(v);
        self
    }
    /// A string with a u16 length in front; longer strings are cut at a character boundary to `max` bytes.
    pub fn str(&mut self, s: &str, max: usize) -> &mut Self {
        let s = clip_utf8(s, max.min(u16::MAX as usize));
        self.u16(s.len() as u16);
        self.bytes(s.as_bytes())
    }
    pub fn len(&self) -> usize {
        self.buf.len()
    }
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
    pub fn into_vec(self) -> Vec<u8> {
        self.buf
    }
}

/// The longest prefix of `s` that fits in `max` bytes without splitting a character.
pub fn clip_utf8(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

pub struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Reader { b, pos: 0 }
    }
    fn take(&mut self, n: usize) -> WireResult<&'a [u8]> {
        let end = self.pos.checked_add(n).ok_or(WireError(t("uzunluk taşması", "length overflow")))?;
        if end > self.b.len() {
            return Err(WireError(t("ileti çok kısa", "message too short")));
        }
        let s = &self.b[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    pub fn u8(&mut self) -> WireResult<u8> {
        Ok(self.take(1)?[0])
    }
    pub fn u16(&mut self) -> WireResult<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap_or([0; 2])))
    }
    pub fn u32(&mut self) -> WireResult<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap_or([0; 4])))
    }
    pub fn i32(&mut self) -> WireResult<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap_or([0; 4])))
    }
    pub fn u64(&mut self) -> WireResult<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap_or([0; 8])))
    }
    pub fn bytes(&mut self, n: usize) -> WireResult<&'a [u8]> {
        self.take(n)
    }
    pub fn array<const N: usize>(&mut self) -> WireResult<[u8; N]> {
        let s = self.take(N)?;
        let mut a = [0u8; N];
        a.copy_from_slice(s);
        Ok(a)
    }
    pub fn str(&mut self, max: usize) -> WireResult<String> {
        let n = self.u16()? as usize;
        if n > max {
            return Err(WireError(t("yazı çok uzun", "string too long")));
        }
        let s = self.take(n)?;
        String::from_utf8(s.to_vec()).map_err(|_| WireError(t("yazı UTF-8 değil", "string is not UTF-8")))
    }
    pub fn rest(&mut self) -> &'a [u8] {
        let s = &self.b[self.pos..];
        self.pos = self.b.len();
        s
    }
    pub fn remaining(&self) -> usize {
        self.b.len() - self.pos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_all_types() {
        let mut w = Writer::new();
        w.u8(7).u16(0xBEEF).u32(0xDEAD_BEEF).i32(-5).u64(u64::MAX - 1).bytes(&[1, 2, 3]).str("Çağrı ğüşiöç", 64);
        let v = w.into_vec();
        let mut r = Reader::new(&v);
        assert_eq!(r.u8().unwrap(), 7);
        assert_eq!(r.u16().unwrap(), 0xBEEF);
        assert_eq!(r.u32().unwrap(), 0xDEAD_BEEF);
        assert_eq!(r.i32().unwrap(), -5);
        assert_eq!(r.u64().unwrap(), u64::MAX - 1);
        assert_eq!(r.bytes(3).unwrap(), &[1, 2, 3]);
        assert_eq!(r.str(64).unwrap(), "Çağrı ğüşiöç");
        assert_eq!(r.remaining(), 0);
        assert!(r.u8().is_err(), "reading past the end is an error, not a panic");
    }

    #[test]
    fn strings_are_clipped_at_a_character_boundary() {
        // "ğ" is two bytes: a 3-byte limit must not split the second one
        assert_eq!(clip_utf8("ğğ", 3), "ğ");
        let mut w = Writer::new();
        w.str("abcdef", 4);
        let v = w.into_vec();
        assert_eq!(Reader::new(&v).str(10).unwrap(), "abcd");
        // a reader limit below the stored length is refused
        assert!(Reader::new(&v).str(2).is_err());
    }

    #[test]
    fn truncated_input_is_an_error() {
        let mut r = Reader::new(&[1, 2, 3]);
        assert!(r.u32().is_err());
        let mut r = Reader::new(&[5, 0, b'a']);
        assert!(r.str(10).is_err(), "length says 5, only 1 byte follows");
        let mut r = Reader::new(&[0xFF, 0xFE]);
        assert!(r.array::<4>().is_err());
    }
}
