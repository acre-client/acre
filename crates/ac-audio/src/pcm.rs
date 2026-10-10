//! A Wave's samples as the mixer reads them — `dat/wave.md` §3.3's master buffer.
//!
//! **PCM only.** Retail builds a PCM record's buffer in the record's OWN format (rate,
//! channels, bits) and copies the data unchanged (§3.3 step 2); ours holds the same frames
//! as `f32`, interleaved, at the record's own rate — the device-rate conversion is the
//! mixer's (§4 "mixed rates are normal"). 8-bit PCM is unsigned (§4).

use ac_dat::wave::Wave;

/// One Wave's frames, ready to mix.
#[derive(Debug, Clone, PartialEq)]
pub struct Pcm {
    pub did: u32,
    pub rate: u32,
    pub channels: u16,
    /// Interleaved, `channels` per frame, in `[-1, 1)`.
    pub samples: Vec<f32>,
}

impl Pcm {
    /// `SoundBuf::Create` (§3.3) for a PCM record. Anything else answers `None`: the one
    /// non-PCM record in retail is the MPEG layer-3 `0x0A000393` (STABLE `0x20000048`
    /// `Sound_Scratch1`, a jet fly-by), and **ADR 0011's amendment (2026-09-26) rules that it is
    /// never decoded** — the row that names it plays nothing, silently,
    /// which is also what retail does on a machine without the ACM MP3 codec (§4).
    pub fn from_wave(w: &Wave) -> Option<Pcm> {
        if !w.is_pcm() || w.format.channels == 0 || w.format.samples_per_sec == 0 {
            return None;
        }
        let frames = w.frames();
        let n = frames * usize::from(w.format.channels);
        let samples: Vec<f32> = match w.format.bits_per_sample {
            8 => w.data[..n]
                .iter()
                .map(|&b| (f32::from(b) - 128.0) / 128.0)
                .collect(),
            16 => w.data[..n * 2]
                .chunks_exact(2)
                .map(|c| f32::from(i16::from_le_bytes([c[0], c[1]])) / 32768.0)
                .collect(),
            _ => return None,
        };
        Some(Pcm {
            did: w.did,
            rate: w.format.samples_per_sec,
            channels: w.format.channels,
            samples,
        })
    }

    pub fn frames(&self) -> usize {
        self.samples.len() / usize::from(self.channels.max(1))
    }

    /// The frame `i`'s (left, right): a mono frame feeds both (a DirectSound mono buffer
    /// plays centred at full level on both channels, §3.5.3); a stereo frame is L, R.
    pub fn frame(&self, i: usize) -> (f32, f32) {
        let c = usize::from(self.channels);
        let base = i * c;
        match c {
            1 => {
                let s = self.samples[base];
                (s, s)
            }
            _ => (self.samples[base], self.samples[base + 1]),
        }
    }
}
