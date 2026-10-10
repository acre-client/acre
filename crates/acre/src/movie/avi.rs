//! The AVI (RIFF) container as `turbine_logo_ac.avi` uses it — `media/avi.md` (A·R281).
//!
//! §3.1: every chunk is `FOURCC id` + `u32 size` (LE, the payload) + the payload + one pad
//! byte when `size` is odd; `RIFF` / `LIST` payloads open with a 4-byte type. §3.2: an unknown
//! chunk is skipped by its size (the `JUNK` pad, the five trailing After Effects chunks).
//! §3.8: `idx1` may be ignored — the `movi` list is walked in order (§3.7).

/// One stream's `strh` fields the player reads (§3.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StreamHeader {
    pub fcc_type: [u8; 4],
    pub fcc_handler: [u8; 4],
    pub scale: u32,
    pub rate: u32,
    pub length: u32,
}

/// The audio `WAVEFORMATEX` (§3.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WaveFormat {
    pub format_tag: u16,
    pub channels: u16,
    pub samples_per_sec: u32,
    pub block_align: u16,
    pub bits_per_sample: u16,
}

/// The parsed file: the video frames' byte ranges (in `movi` order) and the audio bytes.
#[derive(Debug, Clone, Default)]
pub struct Avi {
    pub width: u32,
    pub height: u32,
    pub video: StreamHeader,
    pub audio: StreamHeader,
    pub wave: WaveFormat,
    /// Each `##dc` chunk's payload, as `(start, len)` into the file bytes — frame k is the
    /// k-th (§3.7).
    pub frames: Vec<(usize, usize)>,
    /// Every `##wb` payload, concatenated in file order (§3.7: whole sample frames each).
    pub pcm: Vec<u8>,
}

fn u32le(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn u16le(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn fourcc(b: &[u8], at: usize) -> Option<[u8; 4]> {
    b.get(at..at + 4)?.try_into().ok()
}

/// Walk the chunks in `[start, end)`: `(id, payload start, payload len)`, the §3.1 pad rule
/// applied between them.
fn chunks(b: &[u8], start: usize, end: usize) -> Result<Vec<([u8; 4], usize, usize)>, String> {
    let mut out = Vec::new();
    let mut at = start;
    while at + 8 <= end {
        let id = fourcc(b, at).ok_or("short chunk id")?;
        let size = u32le(b, at + 4).ok_or("short chunk size")? as usize;
        let body = at + 8;
        if body + size > end {
            return Err(format!(
                "chunk {} at {at:#x} runs past its parent ({size} bytes)",
                String::from_utf8_lossy(&id)
            ));
        }
        out.push((id, body, size));
        at = body + size + (size & 1);
    }
    Ok(out)
}

impl Avi {
    /// Parse the whole file (§3.2's tree). Anything this file does not carry — an unknown
    /// chunk — is skipped by its size.
    pub fn parse(b: &[u8]) -> Result<Avi, String> {
        if b.get(0..4) != Some(b"RIFF") || b.get(8..12) != Some(b"AVI ") {
            return Err("not a RIFF 'AVI ' file".into());
        }
        let riff_end = (8 + u32le(b, 4).ok_or("short RIFF")? as usize).min(b.len());
        let mut avi = Avi::default();
        let mut streams: Vec<StreamHeader> = Vec::new();
        for (id, body, size) in chunks(b, 12, riff_end)? {
            if &id != b"LIST" {
                continue; // `JUNK`, `idx1`, the After Effects chunks
            }
            let ty = fourcc(b, body).ok_or("short LIST type")?;
            let (lstart, lend) = (body + 4, body + size);
            match &ty {
                b"hdrl" => {
                    for (cid, cbody, csize) in chunks(b, lstart, lend)? {
                        match &cid {
                            b"avih" if csize >= 40 => {
                                avi.width = u32le(b, cbody + 32).unwrap_or(0);
                                avi.height = u32le(b, cbody + 36).unwrap_or(0);
                            }
                            b"LIST" if fourcc(b, cbody) == Some(*b"strl") => {
                                let mut sh = StreamHeader::default();
                                for (sid, sbody, ssize) in chunks(b, cbody + 4, cbody + csize)? {
                                    match &sid {
                                        b"strh" if ssize >= 36 => {
                                            sh.fcc_type = fourcc(b, sbody).unwrap_or_default();
                                            sh.fcc_handler =
                                                fourcc(b, sbody + 4).unwrap_or_default();
                                            sh.scale = u32le(b, sbody + 20).unwrap_or(0);
                                            sh.rate = u32le(b, sbody + 24).unwrap_or(0);
                                            sh.length = u32le(b, sbody + 32).unwrap_or(0);
                                        }
                                        b"strf" if &sh.fcc_type == b"auds" && ssize >= 16 => {
                                            avi.wave = WaveFormat {
                                                format_tag: u16le(b, sbody).unwrap_or(0),
                                                channels: u16le(b, sbody + 2).unwrap_or(0),
                                                samples_per_sec: u32le(b, sbody + 4).unwrap_or(0),
                                                block_align: u16le(b, sbody + 12).unwrap_or(0),
                                                bits_per_sample: u16le(b, sbody + 14).unwrap_or(0),
                                            };
                                        }
                                        _ => {}
                                    }
                                }
                                streams.push(sh);
                            }
                            _ => {}
                        }
                    }
                }
                b"movi" => {
                    for (cid, cbody, csize) in chunks(b, lstart, lend)? {
                        // `##dc` / `##wb`: the stream number, then the type (§3.7).
                        let n = match (cid[0], cid[1]) {
                            (a @ b'0'..=b'9', c @ b'0'..=b'9') => {
                                usize::from(a - b'0') * 10 + usize::from(c - b'0')
                            }
                            _ => continue,
                        };
                        let kind = streams.get(n).map(|s| s.fcc_type);
                        match (&cid[2..4], kind.as_ref().map(|k| &k[..])) {
                            (b"dc", Some(b"vids")) | (b"db", Some(b"vids")) => {
                                avi.frames.push((cbody, csize))
                            }
                            (b"wb", Some(b"auds")) => {
                                avi.pcm.extend_from_slice(&b[cbody..cbody + csize])
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        for s in &streams {
            match &s.fcc_type {
                b"vids" => avi.video = *s,
                b"auds" => avi.audio = *s,
                _ => {}
            }
        }
        if &avi.video.fcc_handler != b"cvid" {
            return Err(format!(
                "video handler {:?} is not cvid",
                String::from_utf8_lossy(&avi.video.fcc_handler)
            ));
        }
        Ok(avi)
    }

    /// §3.9: frame k is presented at `k · scale / rate` seconds.
    pub fn frame_time(&self, k: usize) -> f64 {
        k as f64 * f64::from(self.video.scale) / f64::from(self.video.rate.max(1))
    }

    /// The video's duration, `frames · scale / rate`.
    pub fn duration(&self) -> f64 {
        self.frame_time(self.frames.len())
    }
}
