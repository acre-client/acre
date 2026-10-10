//! [DERIVED — platform] **Item UB1 — one upload per frame for a family of renderers.**
//! A platform mapping, declared in the client's index of readings (the UB1 row). Nothing
//! drawn changes.
//!
//! Retail writes an object's matrix and material state into D3D9 registers per draw
//! (`SetModelToWorldMatrix`, `render/pipeline.md` §3.10.6(e)). Ours keeps those words in
//! uniform buffers. Each `wgpu::Queue::write_buffer` call makes and destroys its own D3D12
//! staging resource: FP4 measured 225 of them a frame at the snow stance, 1.41 ms.
//!
//! A renderer given a [`SharedUploads`] hands its writes here instead, in call order.
//! [`FrameUploads::submit`] lands a frame's writes in **one** upload buffer made for them at
//! exactly the packed bytes (item MM6, `world/memory.md` S11.1 / §3.6 X8: nothing the frame's
//! transforms pass through is sized by a past frame; the arena's bytes go with it). It then
//! records one `copy_buffer_to_buffer` per run of the recorded writes, in the same order, into
//! one command buffer. The windowed frame
//! submits that buffer ahead of its own in ONE `submit` ([`FrameUploads::finish`]); every
//! other caller has it submitted on its own before the caller's frame ([`FrameUploads::submit`]).
//! Either way every write lands before any draw that reads it, as `write_buffer`'s "before the
//! next submit" did. Two writes to the same bytes keep their order, so the last one wins, as
//! before.
//!
//! The copies stay in call order, including across buffers: only a write that continues an
//! earlier copy in the same buffer is merged into it — the previous copy, or (item DW2) one of
//! the last [`MERGE_LOOKBACK`] copies when every copy after it is to the same buffer and none
//! of them touches the merged bytes (a frame chunk's words, override table and light sets are
//! three regions of one buffer, each landing a run in each: every region lands as one copy).
//! No two writes to the same bytes change order. So the destination bytes a draw reads are
//! the bytes the old calls left, byte for byte.

use std::sync::{Arc, Mutex};

/// The family's one arena, shared by every renderer that writes through it.
pub type SharedUploads = Arc<Mutex<FrameUploads>>;

/// A frame's recorded writes waiting to land. An arena never submitted still lands its
/// writes in order: it submits itself once it holds [`AUTO_SUBMIT`] bytes.
pub struct FrameUploads {
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// The bytes of every copy, packed in copy order at [`Self::finish`].
    bytes: usize,
    copies: Vec<Copy>,
    submits: u64,
}

struct Copy {
    dst: wgpu::Buffer,
    dst_off: u64,
    data: Vec<u8>,
}

/// Item DW2: how far back a write looks for the copy it continues (see the module docs).
const MERGE_LOOKBACK: usize = 4;

/// Past this many bytes the arena lands at once rather than wait for the frame's submit:
/// a frame that draws no world (the portal tunnel) still bounds it. **Item MM3 — the bound:**
/// the arena holds at most this plus the one write that crossed it. **Item MM6:** each landing
/// makes its upload buffer at exactly what it lands and lets the arena's bytes go — nothing is
/// kept from one landing to the next.
pub const AUTO_SUBMIT: usize = 32 << 20;

impl FrameUploads {
    pub fn shared(device: &wgpu::Device, queue: &wgpu::Queue) -> SharedUploads {
        Arc::new(Mutex::new(FrameUploads {
            device: device.clone(),
            queue: queue.clone(),
            bytes: 0,
            copies: Vec::new(),
            submits: 0,
        }))
    }

    /// `queue.write_buffer(buf, at, bytes)`, deferred to [`Self::submit`]. The same
    /// validation holds: `at` and the length are multiples of `COPY_BUFFER_ALIGNMENT`.
    pub fn write(&mut self, buf: &wgpu::Buffer, at: u64, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.bytes += bytes.len();
        let end = at + bytes.len() as u64;
        let mut into = None;
        for (k, c) in self.copies.iter().enumerate().rev().take(MERGE_LOOKBACK) {
            if c.dst != *buf {
                break;
            }
            if c.dst_off + c.data.len() as u64 == at {
                into = Some(k);
                break;
            }
            // A later copy touching these bytes keeps them after it: no earlier merge.
            if c.dst_off < end && at < c.dst_off + c.data.len() as u64 {
                break;
            }
        }
        match into {
            Some(k) => self.copies[k].data.extend_from_slice(bytes),
            None => self.copies.push(Copy {
                dst: buf.clone(),
                dst_off: at,
                data: bytes.to_vec(),
            }),
        }
        if self.bytes >= AUTO_SUBMIT {
            self.submit();
        }
    }

    /// Land every recorded write now: [`Self::finish`], submitted on its own.
    pub fn submit(&mut self) {
        if let Some(cb) = self.finish() {
            self.queue.submit([cb]);
        }
    }

    /// The recorded writes as ONE command buffer: the upload buffer made with the packed
    /// bytes (item MM6: at exactly their size, this landing's own), then the copies in call
    /// order. The caller submits it AHEAD of the frame's own command buffer, in the same
    /// `submit`. Nothing recorded, `None`.
    pub fn finish(&mut self) -> Option<wgpu::CommandBuffer> {
        if self.copies.is_empty() {
            return None;
        }
        let mut packed = Vec::with_capacity(self.bytes);
        for c in &self.copies {
            packed.extend_from_slice(&c.data);
        }
        let upload = wgpu::util::DeviceExt::create_buffer_init(
            &self.device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("frame-uploads"),
                contents: &packed,
                usage: wgpu::BufferUsages::COPY_SRC,
            },
        );
        let upload = &upload;
        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("frame-uploads"),
            });
        let mut src_off = 0;
        for c in &self.copies {
            let len = c.data.len() as u64;
            enc.copy_buffer_to_buffer(upload, src_off, &c.dst, c.dst_off, len);
            src_off += len;
        }
        // Item MM6: no capacity carried to the next landing.
        self.bytes = 0;
        self.copies = Vec::new();
        self.submits += 1;
        Some(enc.finish())
    }

    /// How many times the arena has landed (a counter for the consumption map).
    pub fn submits(&self) -> u64 {
        self.submits
    }
}

/// `queue.write_buffer(buf, at, bytes)` for a renderer that may be in a family: through the
/// family's arena when it has one, directly when it stands alone.
pub fn write(
    uploads: Option<&SharedUploads>,
    queue: &wgpu::Queue,
    buf: &wgpu::Buffer,
    at: u64,
    bytes: &[u8],
) {
    match uploads {
        Some(u) => u.lock().expect("frame uploads").write(buf, at, bytes),
        None => queue.write_buffer(buf, at, bytes),
    }
}
