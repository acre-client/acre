//! The intro movie's player — `ui/frontend.md` §3.7.3.2 / §3.7.7 step 5 (A·R269) over
//! `media/avi.md` and `media/cinepak.md` (A·R281); ADR 0012 (our own AVI + Cinepak), the
//! sound through ADR 0011's mixer.
//!
//! `MovieTheatre`: built on the Movie media's first update — the file opened by name against
//! the user's install directory (retail's working directory); any failure is the missing case
//! and the MediaMachine advances. Then polled every UI tick: the frames are decoded **in
//! order** (inter frames depend on the previous picture) and frame k is shown when the
//! **audio clock** reaches `k · scale / rate` (`media/avi.md` §3.9 — DirectShow presents on
//! the graph's clock, the audio renderer's). The end of both streams finishes it; dropping
//! it (a skip) stops picture and sound at once. No loop, no stretch.
//!
//! **Volume.** The theatre never touches `IBasicAudio` (§3.7.3.2) and `audio/sound.md` §3.7.9
//! says the movie's sound is not scaled by any `Sound.*` volume nor silenced by any
//! `*Disabled` box — so the PCM plays at full level (0 dB) regardless of the prefs.

pub mod avi;
pub mod cinepak;

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use ac_audio::device::Device;
use ac_audio::mixer::{Placement, Voice};
use ac_audio::pcm::Pcm;

use avi::Avi;
use cinepak::Cinepak;

/// A playing movie.
pub struct Theatre {
    pub name: String,
    avi: Avi,
    bytes: Vec<u8>,
    pub dec: Cinepak,
    /// The next frame to decode.
    next: usize,
    /// The frame currently in [`Cinepak::rgb`], if any.
    pub shown: Option<usize>,
    device: Option<Device>,
    slot: Option<usize>,
    audio_frames: usize,
    audio_rate: u32,
    started: Instant,
    /// Per-frame decode times, seconds (the report's measurement).
    pub decode_secs: Vec<f64>,
    /// `(frame, its time, the audio clock when it was shown)` — the A/V drift record.
    pub shows: Vec<(usize, f64, f64)>,
    pub finished: bool,
}

impl Theatre {
    /// `MovieTheatre::Init`: the file, the container, the decoder, the audio voice.
    pub fn open(dir: &Path, name: &str) -> Result<Theatre, String> {
        let path = dir.join(name);
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let avi = Avi::parse(&bytes)?;
        let dec = Cinepak::new(avi.width as usize, avi.height as usize);
        let w = avi.wave;
        let mut t = Theatre {
            name: name.to_string(),
            dec,
            next: 0,
            shown: None,
            device: None,
            slot: None,
            audio_frames: 0,
            audio_rate: w.samples_per_sec,
            started: Instant::now(),
            decode_secs: Vec::new(),
            shows: Vec::new(),
            finished: false,
            avi,
            bytes,
        };
        // The PCM (§3.6: tag 1, 16-bit signed LE, interleaved) as one voice at 0 dB.
        if w.format_tag == 1 && w.bits_per_sample == 16 && w.channels > 0 && w.samples_per_sec > 0 {
            let samples: Vec<f32> = t
                .avi
                .pcm
                .chunks_exact(2)
                .map(|c| f32::from(i16::from_le_bytes([c[0], c[1]])) / 32768.0)
                .collect();
            let pcm = Pcm {
                did: 0,
                rate: w.samples_per_sec,
                channels: w.channels,
                samples,
            };
            t.audio_frames = pcm.frames();
            match Device::open() {
                Ok(d) => {
                    let voice = Voice {
                        pcm: Arc::new(pcm),
                        out_frames: 0,
                        gain_l: 1.0,
                        gain_r: 1.0,
                        finished: false,
                    };
                    let placed = d.mixer.lock().ok().map(|mut m| m.place(voice, 0.0, 0.0));
                    if let Some(Placement::Free(s)) | Some(Placement::Stolen(s)) = placed {
                        t.slot = Some(s);
                    }
                    t.device = Some(d);
                }
                Err(e) => {
                    println!("movie: no audio device ({e}) — the picture runs on the wall clock")
                }
            }
        }
        t.started = Instant::now();
        Ok(t)
    }

    pub fn frame_count(&self) -> usize {
        self.avi.frames.len()
    }

    pub fn width(&self) -> usize {
        self.dec.width
    }

    pub fn height(&self) -> usize {
        self.dec.height
    }

    /// The presentation clock, seconds: the audio voice's play cursor (the graph's clock is
    /// the audio renderer's), else the wall clock since `open`. [DERIVED — with no audio
    /// device the graph has no audio renderer; the wall clock stands in for its reference clock.]
    pub fn clock(&self) -> f64 {
        let wall = self.started.elapsed().as_secs_f64();
        let (Some(d), Some(s)) = (self.device.as_ref(), self.slot) else {
            return wall;
        };
        let Ok(m) = d.mixer.lock() else {
            return wall;
        };
        match m.slots.get(s).and_then(|sl| sl.voice.as_ref()) {
            Some(v) if !v.finished => v.out_frames as f64 / f64::from(m.device_rate.max(1)),
            _ => self.audio_frames as f64 / f64::from(self.audio_rate.max(1)),
        }
    }

    /// The audio duration (the whole PCM track).
    pub fn audio_duration(&self) -> f64 {
        self.audio_frames as f64 / f64::from(self.audio_rate.max(1))
    }

    /// One poll: decode, in order, every frame whose time the clock has reached, and show
    /// the last of them; finish when every frame is shown and the clock has passed both
    /// streams' ends. Answers whether a new picture is up. A frame that fails to decode ends
    /// the movie (the undecodable case). [DERIVED — a frame whose time passed while the clock
    /// ran ahead is still decoded (inter frames need it) but only the newest due frame is
    /// shown; DirectShow's late-frame policy is UNKNOWN (`media/avi.md` §3.9).]
    pub fn update(&mut self) -> Result<bool, String> {
        let t = self.clock();
        let mut new = false;
        while self.next < self.frame_count() && t >= self.avi.frame_time(self.next) {
            let (start, len) = self.avi.frames[self.next];
            let t0 = Instant::now();
            self.dec
                .decode_frame(&self.bytes[start..start + len])
                .map_err(|e| format!("frame {}: {e}", self.next))?;
            self.decode_secs.push(t0.elapsed().as_secs_f64());
            self.shown = Some(self.next);
            self.next += 1;
            new = true;
        }
        if new {
            if let Some(k) = self.shown {
                self.shows.push((k, self.avi.frame_time(k), t));
            }
        }
        let end = self.avi.duration().max(self.audio_duration());
        if self.next >= self.frame_count() && t >= end {
            self.finished = true;
        }
        Ok(new)
    }

    /// The report: decode time per frame, and the drift of the last shown frame.
    pub fn summary(&self) -> String {
        let n = self.decode_secs.len().max(1);
        let mean = self.decode_secs.iter().sum::<f64>() / n as f64;
        let max = self.decode_secs.iter().cloned().fold(0.0, f64::max);
        let late: Vec<f64> = self.shows.iter().map(|(_, ft, at)| at - ft).collect();
        let worst = late.iter().cloned().fold(0.0, f64::max);
        let last = self.shows.last().copied();
        format!(
            "{} frames decoded ({} shown), decode mean {:.2} ms / max {:.2} ms; worst show lag {:.1} ms; last shown frame {:?} (its time {:.4} s at audio clock {:.4} s); audio {:.4} s, video {:.4} s",
            self.decode_secs.len(),
            self.shows.len(),
            mean * 1e3,
            max * 1e3,
            worst * 1e3,
            last.map(|l| l.0),
            last.map_or(0.0, |l| l.1),
            last.map_or(0.0, |l| l.2),
            self.audio_duration(),
            self.avi.duration()
        )
    }
}
