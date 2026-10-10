//! The WAVE record — `dat/wave.md` (`DBWave`, DB type `0x0F`, DIDs `0x0A000000–0x0A00FFFF`).
//!
//! §3.1: a `WAVEFORMATEX` header (plus its `cbSize` extension) and the raw sample bytes,
//! **without** any RIFF chunk structure. `DBWave::UnPack` reads `fmt_size`, then
//! `data_size`, then copies both blocks verbatim — nothing validated, swapped or aligned —
//! and the record ends exactly at `12 + fmt_size + data_size`.
//!
//! What plays a Wave is `audio/sound.md` (the `ac-audio` crate). This file is the bytes.

use crate::cursor::{Cur, Short};

/// The DID range `MasterDBMap` registers for `.wav` (`dat/dataid.md` §3).
pub const WAVE_DID_LOW: u32 = 0x0A00_0000;
pub const WAVE_DID_HIGH: u32 = 0x0A00_FFFF;

/// `wFormatTag` 1 — PCM (785 of the 786 retail records, §3.2).
pub const WAVE_FORMAT_PCM: u16 = 1;
/// `wFormatTag` 0x55 — MPEG layer-3 (the one record `0x0A000393`, §3.2).
pub const WAVE_FORMAT_MPEGLAYER3: u16 = 0x55;

#[derive(Debug, thiserror::Error)]
pub enum WaveError {
    #[error("record truncated: need {need} bytes at offset {off}, record is {have}")]
    Truncated {
        off: usize,
        need: usize,
        have: usize,
    },
    #[error("record is {have} bytes, consumed {consumed}")]
    Surplus { consumed: usize, have: usize },
    #[error("fmt_size {0} is shorter than a WAVEFORMATEX (18)")]
    ShortFormat(u32),
}

impl From<Short> for WaveError {
    fn from(e: Short) -> Self {
        WaveError::Truncated {
            off: e.off,
            need: e.need,
            have: e.have,
        }
    }
}

/// `tWAVEFORMATEX` (0x12 bytes, §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaveFormat {
    pub format_tag: u16,
    pub channels: u16,
    pub samples_per_sec: u32,
    pub avg_bytes_per_sec: u32,
    pub block_align: u16,
    pub bits_per_sample: u16,
    pub cb_size: u16,
}

/// One WAVE record (§3.1).
#[derive(Debug, Clone, PartialEq)]
pub struct Wave {
    pub did: u32,
    pub format: WaveFormat,
    /// The `cbSize` extension bytes after the 18-byte header (the MP3's 12, §3.2).
    pub format_ext: Vec<u8>,
    /// The samples, verbatim (`m_pData`). 8-bit PCM is unsigned (§4).
    pub data: Vec<u8>,
}

impl Wave {
    /// `DBWave::UnPack` (§3.1), with the exact-consumption check `[D1]` states.
    pub fn parse(b: &[u8]) -> Result<Wave, WaveError> {
        let mut c = Cur { b, off: 0 };
        let did = c.u32()?;
        let fmt_size = c.u32()?;
        let data_size = c.u32()?;
        if fmt_size < 18 {
            return Err(WaveError::ShortFormat(fmt_size));
        }
        let fmt = c.take(fmt_size as usize)?;
        let mut f = Cur { b: fmt, off: 0 };
        let format = WaveFormat {
            format_tag: f.u16()?,
            channels: f.u16()?,
            samples_per_sec: f.u32()?,
            avg_bytes_per_sec: f.u32()?,
            block_align: f.u16()?,
            bits_per_sample: f.u16()?,
            cb_size: f.u16()?,
        };
        let format_ext = fmt[18..].to_vec();
        let data = c.take(data_size as usize)?.to_vec();
        if c.left() != 0 {
            return Err(WaveError::Surplus {
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(Wave {
            did,
            format,
            format_ext,
            data,
        })
    }

    /// `wFormatTag == 1` — the only records this client plays (ADR 0011's amendment).
    pub fn is_pcm(&self) -> bool {
        self.format.format_tag == WAVE_FORMAT_PCM
    }

    /// Whole frames of sample data (`data_size / nBlockAlign`).
    pub fn frames(&self) -> usize {
        match self.format.block_align {
            0 => 0,
            a => self.data.len() / usize::from(a),
        }
    }

    /// The length in seconds (`frames / nSamplesPerSec`).
    pub fn duration(&self) -> f64 {
        match self.format.samples_per_sec {
            0 => 0.0,
            r => self.frames() as f64 / f64::from(r),
        }
    }
}
