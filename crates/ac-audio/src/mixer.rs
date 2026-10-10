//! The voice pool and the mix — `audio/sound.md` §3.2 (one voice per play, sharing the
//! master's samples) and §3.4 (the fixed 16-slot ring and its two scans).
//!
//! A voice is DirectSound's duplicate buffer: its own cursor, volume and pan over the
//! master's shared samples, played once from the start, never looped (§3.4), its volume and
//! pan fixed at trigger (§3.5.4). The device callback advances every voice and marks it
//! finished at its sample's end; the manager's next free-slot scan destroys it — exactly
//! when retail's `GetStatus` would stop answering `DSBSTATUS_PLAYING`.

use std::sync::Arc;

use crate::pcm::Pcm;

/// `playing_sounds_[16]` (§3.4).
pub const VOICES: usize = 16;

/// A duplicated buffer, playing.
#[derive(Debug, Clone)]
pub struct Voice {
    pub pcm: Arc<Pcm>,
    /// The play cursor: `k`, the output frames this voice has produced. Its input position is
    /// `p = k · rate / device_rate` at the exact ratio (`dat/wave.md` §4.1), never a running sum.
    pub out_frames: u64,
    /// The two channel gains §3.5.3 derives from the whole dB and pan.
    pub gain_l: f32,
    pub gain_r: f32,
    /// Past its last frame (`GetStatus` lacks `DSBSTATUS_PLAYING`).
    pub finished: bool,
}

/// `SoundPlayingData {SoundBuf* buffer, f32 priority, f64 start_time}` (§3.4).
#[derive(Debug, Clone, Default)]
pub struct Slot {
    pub voice: Option<Voice>,
    pub priority: f32,
    /// Written, never read (§3.4).
    pub start_time: f64,
}

/// Where `PlaySoundInternal(ref, pan, dB)` put the new voice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// A free slot (empty, or its voice finished and destroyed).
    Free(usize),
    /// The steal scan stopped a lower-priority voice (never, in retail: every priority is 0).
    Stolen(usize),
    /// All sixteen sounding and none lower — the new sound is dropped.
    Dropped,
}

/// The ring and the device's rate; shared between the manager and the device callback.
#[derive(Debug)]
pub struct Mixer {
    pub slots: [Slot; VOICES],
    /// `curr_playing_buffer_`.
    pub cursor: usize,
    /// The device's frame rate — every Wave is mixed from its own rate into this (the
    /// Vista+ DirectSound path, `dat/wave.md` §4).
    pub device_rate: u32,
}

impl Mixer {
    pub fn new(device_rate: u32) -> Mixer {
        Mixer {
            slots: Default::default(),
            cursor: 0,
            device_rate,
        }
    }

    /// Voices still sounding.
    pub fn sounding(&self) -> usize {
        self.slots
            .iter()
            .filter(|s| s.voice.as_ref().is_some_and(|v| !v.finished))
            .count()
    }

    /// §3.4 steps 2–4: the free-slot scan from the cursor (a finished voice is destroyed
    /// and its slot is free), else the steal scan (the first slot whose stored priority is
    /// STRICTLY less), else drop; the slot takes the voice, the priority and the start time,
    /// and the cursor moves past it.
    pub fn place(&mut self, voice: Voice, priority: f32, now: f64) -> Placement {
        let mut chosen = None;
        for k in 0..VOICES {
            let s = (self.cursor + k) % VOICES;
            let slot = &mut self.slots[s];
            let free = match &slot.voice {
                None => true,
                Some(v) => v.finished,
            };
            if free {
                slot.voice = None;
                chosen = Some(Placement::Free(s));
                break;
            }
        }
        if chosen.is_none() {
            for k in 0..VOICES {
                let s = (self.cursor + k) % VOICES;
                if self.slots[s].priority < priority {
                    self.slots[s].voice = None;
                    chosen = Some(Placement::Stolen(s));
                    break;
                }
            }
        }
        let s = match chosen {
            Some(Placement::Free(s)) | Some(Placement::Stolen(s)) => s,
            _ => return Placement::Dropped,
        };
        self.slots[s] = Slot {
            voice: Some(voice),
            priority,
            start_time: now,
        };
        self.cursor = (s + 1) % VOICES;
        chosen.unwrap_or(Placement::Dropped)
    }

    /// Fill `out` (interleaved, `channels` per frame) with the sum of every sounding voice.
    ///
    /// The voices add linearly and the sum is handed on **unclamped** — `audio/sound.md` §3.5.6:
    /// each voice's gain is ≤ 0 dB (§3.5.2), DirectSound sums them and passes a float sum above
    /// full scale to the OS as it is; retail never limits, clips or normalises the mix, and
    /// whatever the endpoint does above 1.0 FS it does to ours too (the float stream,
    /// [`crate::device`]). Each voice is read from its own rate into the device rate by the
    /// 4-point cubic Lagrange interpolator, `dat/wave.md` §4.1 (A·R411): per output frame
    /// `p = k · rate / device_rate` at the exact ratio, `i = floor(p)`, `μ = p − i`, and
    /// `out = w₋₁·x[i−1] + w₀·x[i] + w₁·x[i+1] + w₂·x[i+2]` ([`lagrange4`]) — continuous phase,
    /// gain exactly 1, a sample outside the record 0, no other filtering. §4.1 measured it at
    /// 11025 → 48000 only; using the same kernel at every other ratio is its stated INFERENCE
    /// (the kernel is a continuous function of position). The play stops at `i ≥ frames`, as
    /// before — §4.1's measured end (within the last two input samples) has no stated rule.
    pub fn mix(&mut self, out: &mut [f32], channels: usize) {
        out.fill(0.0);
        if channels == 0 {
            return;
        }
        let dev = u64::from(self.device_rate.max(1));
        for slot in &mut self.slots {
            let Some(v) = slot.voice.as_mut() else {
                continue;
            };
            if v.finished {
                continue;
            }
            let frames = v.pcm.frames();
            let src = u64::from(v.pcm.rate);
            let pcm = &v.pcm;
            // A sample outside the record counts as 0 (§4.1).
            let x = |j: i64| {
                if j >= 0 && (j as usize) < frames {
                    pcm.frame(j as usize)
                } else {
                    (0.0, 0.0)
                }
            };
            for frame in out.chunks_exact_mut(channels) {
                // p = k · src / dev, split exactly into its whole and fractional parts.
                let num = v.out_frames * src;
                let i = num / dev;
                if i >= frames as u64 {
                    v.finished = true;
                    break;
                }
                let mu = ((num % dev) as f64 / dev as f64) as f32;
                let w = lagrange4(mu);
                let i = i as i64;
                let (mut l, mut r) = (0.0f32, 0.0f32);
                for (n, wn) in w.iter().enumerate() {
                    let (xl, xr) = x(i - 1 + n as i64);
                    l += wn * xl;
                    r += wn * xr;
                }
                let l = l * v.gain_l;
                let r = r * v.gain_r;
                // [DERIVED — platform] a one-channel output device takes the two pans folded as
                // `0.5·(l + r)`: retail hands its buffers to DirectSound, and `audio/sound.md`'s
                // Mono setting only zeroes the pan — no fold to a mono endpoint is stated.
                match channels {
                    1 => frame[0] += 0.5 * (l + r),
                    _ => {
                        frame[0] += l;
                        frame[1] += r;
                    }
                }
                v.out_frames += 1;
            }
            if v.out_frames * src / dev >= frames as u64 {
                v.finished = true;
            }
        }
    }
}

/// The 4-point cubic Lagrange tap weights `[w₋₁, w₀, w₁, w₂]` for the input samples
/// `x[i−1 .. i+2]` at fractional position `μ ∈ [0, 1)` — `dat/wave.md` §4.1's `h` evaluated at
/// `μ+1, μ, μ−1, μ−2`.
pub fn lagrange4(mu: f32) -> [f32; 4] {
    let (a, b, c, d) = (mu + 1.0, mu, mu - 1.0, mu - 2.0);
    [
        -b * c * d / 6.0,
        a * c * d / 2.0,
        -a * b * d / 2.0,
        a * b * c / 6.0,
    ]
}

/// The shared handle.
pub type SharedMixer = Arc<std::sync::Mutex<Mixer>>;
