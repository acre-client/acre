//! Crate-private little-endian cursor over one record's stored bytes, shared
//! by the typed record readers. Every read is bounds-checked; a short read
//! reports where it happened via [`Short`], which each reader maps into its
//! own error type. Record-specific encodings (e.g. gfxobj's packed u32) live
//! in their reader modules, not here.

/// A read past the end of the record: `need` bytes at `off` of `have`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Short {
    pub off: usize,
    pub need: usize,
    pub have: usize,
}

pub(crate) struct Cur<'a> {
    pub b: &'a [u8],
    pub off: usize,
}

impl<'a> Cur<'a> {
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], Short> {
        match self.off.checked_add(n).filter(|&e| e <= self.b.len()) {
            Some(end) => {
                let s = &self.b[self.off..end];
                self.off = end;
                Ok(s)
            }
            None => Err(Short {
                off: self.off,
                need: n,
                have: self.b.len(),
            }),
        }
    }

    pub fn left(&self) -> usize {
        self.b.len() - self.off
    }

    pub fn u8(&mut self) -> Result<u8, Short> {
        Ok(self.take(1)?[0])
    }

    pub fn u16(&mut self) -> Result<u16, Short> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().expect("2")))
    }

    pub fn i16(&mut self) -> Result<i16, Short> {
        Ok(i16::from_le_bytes(self.take(2)?.try_into().expect("2")))
    }

    pub fn u32(&mut self) -> Result<u32, Short> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().expect("4")))
    }

    pub fn f32(&mut self) -> Result<f32, Short> {
        Ok(f32::from_bits(self.u32()?))
    }

    pub fn u64(&mut self) -> Result<u64, Short> {
        let lo = u64::from(self.u32()?);
        let hi = u64::from(self.u32()?);
        Ok(lo | (hi << 32))
    }

    pub fn f64(&mut self) -> Result<f64, Short> {
        Ok(f64::from_bits(self.u64()?))
    }

    pub fn vec3(&mut self) -> Result<[f32; 3], Short> {
        Ok([self.f32()?, self.f32()?, self.f32()?])
    }
}

/// `Unpack_AsDataIDOfKnownType` (`dat/chargen.md` §3.2,
/// `net/messages-inbound.md` §3.7.2): a `u16`, and on bit 15 a second one, the
/// pair carrying 14 high bits + 16 low, added to the type's base DID.
///
/// Shared because more than one record embeds it: the `CHAR_GEN` `ObjDesc`s
/// and `physics/animation.md` §3.4.1's `ReplaceObjectHook`.
pub(crate) fn packed_did(c: &mut Cur, base: u32) -> Result<ac_types::DataId, Short> {
    let v = u32::from(c.u16()?);
    if v & 0x8000 != 0 {
        let lo = u32::from(c.u16()?);
        Ok(ac_types::DataId(
            ((v & 0x3FFF) << 16 | lo).wrapping_add(base),
        ))
    } else {
        Ok(ac_types::DataId(v.wrapping_add(base)))
    }
}

/// `Pack_AsDataIDOfKnownType` (`dat/chargen.md` §3.2). **The short form is used
/// only below `0x4000`** — not below the reader's `0x8000` — so a value in
/// `[0x4000, 0x7FFF]` is written long, as retail writes it.
///
/// `Err(delta)` when the value does not fit either form; the caller names its
/// own error type over it.
pub(crate) fn put_packed_did(
    out: &mut Vec<u8>,
    id: ac_types::DataId,
    base: u32,
) -> Result<(), u32> {
    /// §3.2: the writer's short-form ceiling.
    const PACK_SHORT_MAX: u32 = 0x4000;
    /// §3.2: the long form's ceiling (14 bits of high word + 16 low).
    const PACK_LONG_MAX: u32 = 0x4000_0000;
    let v = id.0.wrapping_sub(base);
    if v < PACK_SHORT_MAX {
        out.extend_from_slice(&(v as u16).to_le_bytes());
        Ok(())
    } else if v < PACK_LONG_MAX {
        out.extend_from_slice(&(0x8000_u16 | (v >> 16) as u16).to_le_bytes());
        out.extend_from_slice(&(v as u16).to_le_bytes());
        Ok(())
    } else {
        Err(v)
    }
}
