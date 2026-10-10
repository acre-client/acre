//! The output device — ADR 0011: `cpal`, raw device output only. `audio/sound.md` §3.1's
//! `SoundSetup` opens the default device; everything above it (the voices, the volume
//! product, the pan) is the mixer's and the manager's.
//!
//! **No device is not an error** (§3.1, §3.7.1): no host device, no usable config, or a
//! stream that will not build answers `None`, and the manager takes the no-device arm.
//! The primary buffer's 11025 Hz stereo 16-bit request (§3.1 step 4) is one Windows' own
//! mixer ignores since Vista (`dat/wave.md` §4); the stream runs at the device's default
//! rate and channels and the mixer converts every Wave from its own rate.
//!
//! **The stream is `f32`** (`audio/sound.md` §3.5.6): DirectSound hands the OS its voices'
//! float sum unclamped, and whatever limiting the endpoint applies above full scale it
//! applies to that sum — so ours hands the same unclamped float sum to a float shared-mode
//! stream. An integer stream would convert in our code and bring back the clamp §3.5.6 says
//! retail never applies; it is taken only when the device offers no `f32` format at all
//! ([`float_config`]).

use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, SupportedStreamConfig};

use crate::mixer::{Mixer, SharedMixer};

/// The open device and its stream. Dropping it stops the output (`ShutDown`).
pub struct Device {
    pub mixer: SharedMixer,
    pub name: String,
    pub rate: u32,
    pub channels: u16,
    pub format: String,
    _stream: cpal::Stream,
}

impl std::fmt::Debug for Device {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Device")
            .field("name", &self.name)
            .field("rate", &self.rate)
            .field("channels", &self.channels)
            .field("format", &self.format)
            .finish()
    }
}

impl Device {
    /// `DirectSoundCreate(NULL)` + the primary buffer (§3.1 steps 2–4): the default output
    /// device at its default config. Any failure → `Err(reason)`, which the manager turns
    /// into the no-device arm.
    pub fn open() -> Result<Device, String> {
        let host = cpal::default_host();
        let dev = host
            .default_output_device()
            .ok_or_else(|| "no default output device".to_string())?;
        let name = dev
            .description()
            .map(|d| d.name().to_string())
            .unwrap_or_else(|_| "?".into());
        let default = dev
            .default_output_config()
            .map_err(|e| format!("no default output config: {e}"))?;
        let supported = float_config(&dev, default);
        let format = supported.sample_format();
        let config = supported.config();
        let (rate, channels) = (config.sample_rate, config.channels);
        let mixer: SharedMixer = Arc::new(Mutex::new(Mixer::new(rate)));
        let stream = match format {
            SampleFormat::F32 => build::<f32>(&dev, config, mixer.clone()),
            SampleFormat::I16 => build::<i16>(&dev, config, mixer.clone()),
            SampleFormat::U16 => build::<u16>(&dev, config, mixer.clone()),
            SampleFormat::I32 => build::<i32>(&dev, config, mixer.clone()),
            other => Err(format!("unsupported sample format {other:?}")),
        }?;
        stream
            .play()
            .map_err(|e| format!("the stream would not start: {e}"))?;
        Ok(Device {
            mixer,
            name,
            rate,
            channels,
            format: format!("{format:?}"),
            _stream: stream,
        })
    }
}

/// §3.5.6's float stream: the default config when it is already `f32` (WASAPI shared mode's
/// mix format on every Windows since Vista), else an `f32` config the device offers at the
/// default's rate and channels, else the default as it is. [DERIVED — the integer fallback:
/// §3.5.6 states the float path and that an integer stream re-introduces the clamp; a device
/// with no `f32` format at all gets that clamp (`T::from_sample` saturates) rather than no sound.]
fn float_config(dev: &cpal::Device, default: SupportedStreamConfig) -> SupportedStreamConfig {
    if default.sample_format() == SampleFormat::F32 {
        return default;
    }
    let (rate, channels) = (default.sample_rate(), default.channels());
    dev.supported_output_configs()
        .ok()
        .and_then(|mut all| {
            all.find_map(|c| {
                (c.sample_format() == SampleFormat::F32 && c.channels() == channels)
                    .then(|| c.try_with_sample_rate(rate))
                    .flatten()
            })
        })
        .unwrap_or(default)
}

fn build<T>(
    dev: &cpal::Device,
    config: cpal::StreamConfig,
    mixer: SharedMixer,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = usize::from(config.channels);
    let mut scratch: Vec<f32> = Vec::new();
    dev.build_output_stream::<T, _, _>(
        config,
        move |data: &mut [T], _| {
            scratch.resize(data.len(), 0.0);
            match mixer.lock() {
                Ok(mut m) => m.mix(&mut scratch, channels),
                Err(_) => scratch.fill(0.0),
            }
            for (o, s) in data.iter_mut().zip(scratch.iter()) {
                *o = T::from_sample(*s);
            }
        },
        |e| eprintln!("sound: device stream error: {e}"),
        None,
    )
    .map_err(|e| format!("the stream would not build: {e}"))
}
