//! Reusable multi-buffered CUDA <-> `wgpu` shared frame ring with timeline sync.
//!
//! Why: Real-time CUDA/OptiX viewports presenting through `wgpu` (such as `nv-demo` and
//! interactive studios) all need the same zero-copy ring buffer pattern: 2–3 256-byte
//! row-aligned [`SharedBuffer`] slots synchronized by a single monotonic timeline
//! [`InteropSemaphore`], generation-tagged [`FrameTicket`]s so post-resize stale frames
//! are safely rejected, and bounded panic-free [`SharedFrameRing::drain`] /
//! [`SharedFrameRing::resize`] transitions.
//!
//! How it works:
//! 1. [`SharedFrameRing::acquire_for_cuda`] selects the next ring slot, emits a GPU-side
//!    `wait_in_cuda` on that slot's previous `wgpu` consumption timeline value (zero CPU
//!    stalls in steady state), and yields a [`CudaWriteSlot`] borrowing the slot's
//!    [`SharedBuffer`].
//! 2. After launching CUDA/OptiX kernels into [`CudaWriteSlot::cu_deviceptr`], the caller
//!    calls [`CudaWriteSlot::submit`], which signals the timeline semaphore from the CUDA
//!    stream and returns a `Copy` [`FrameTicket`]. Dropping [`CudaWriteSlot`] without
//!    calling `submit` leaves the ring cursor and timeline untouched.
//! 3. On the `wgpu` side, [`SharedFrameRing::copy_to_texture`] (or the general
//!    [`SharedFrameRing::present_to_wgpu_with`]) validates [`FrameTicket::generation`],
//!    stages the CUDA wait and a new `wgpu`-done timeline signal on `wgpu::Queue`, submits
//!    a single command encoder, and records the new `wgpu`-done value on that slot.
//! 4. On viewport resize, [`SharedFrameRing::resize`] validates the new layout first,
//!    drains in-flight GPU work with a bounded timeout, drops old VRAM before allocating
//!    replacement slots (avoiding 2× peak VRAM), and increments [`SharedFrameRing::generation`].
//!
//! Uses [`InteropContext`], [`SharedBuffer`], [`InteropSemaphore`], and [`crate::format`].

use std::time::Duration;

use ash::vk;
use cuda_core::Stream;

use crate::InteropContext;
use crate::buffer::{SharedBuffer, SharedBufferDescriptor, validate_buffer_descriptor};
use crate::error::{Error, Result};
use crate::format::aligned_row_pitch;
use crate::sync::InteropSemaphore;

/// Minimum ring depth (double-buffered so CUDA and `wgpu` can overlap).
pub const MIN_RING_DEPTH: usize = 2;

/// Maximum ring depth allowed by [`validate_frame_ring_descriptor`].
pub const MAX_RING_DEPTH: usize = 8;

/// Configuration for creating a [`SharedFrameRing`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameRingDescriptor {
    /// Optional debug label prefix applied to each slot's `wgpu::Buffer`.
    pub label: Option<String>,
    /// Frame width in pixels (`> 0`).
    pub width: u32,
    /// Frame height in pixels (`> 0`).
    pub height: u32,
    /// Pixel format of the frame (`wgpu::TextureFormat` supported by [`crate::format`]).
    pub format: wgpu::TextureFormat,
    /// Number of shared slots in the ring (`2..=8`, typically 2 or 3).
    pub depth: usize,
    /// `wgpu::BufferUsages` for every slot (must be non-empty and non-mappable).
    pub usage: wgpu::BufferUsages,
}

impl FrameRingDescriptor {
    /// Creates a descriptor with default `COPY_SRC | STORAGE` buffer usage.
    #[must_use]
    pub fn new(width: u32, height: u32, format: wgpu::TextureFormat, depth: usize) -> Self {
        Self {
            label: None,
            width,
            height,
            format,
            depth,
            usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::STORAGE,
        }
    }

    /// Sets a debug label prefix for the ring's buffers.
    #[must_use]
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Overrides the `wgpu::BufferUsages` applied to each slot buffer.
    #[must_use]
    pub const fn with_usage(mut self, usage: wgpu::BufferUsages) -> Self {
        self.usage = usage;
        self
    }
}

/// Validated geometric and byte layout shared by all slots of a [`SharedFrameRing`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameRingLayout {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Pixel format.
    pub format: wgpu::TextureFormat,
    /// Row stride in bytes, aligned up to `wgpu::COPY_BYTES_PER_ROW_ALIGNMENT` (256 B).
    pub row_pitch: u32,
    /// Total byte size of each shared slot buffer (`row_pitch * height`).
    pub byte_size: u64,
    /// Number of ring slots.
    pub depth: usize,
}

/// Validates a [`FrameRingDescriptor`] and computes its 256-byte-aligned [`FrameRingLayout`].
pub fn validate_frame_ring_descriptor(desc: &FrameRingDescriptor) -> Result<FrameRingLayout> {
    if desc.depth < MIN_RING_DEPTH || desc.depth > MAX_RING_DEPTH {
        return Err(Error::InvalidInput("frame ring depth must be in 2..=8"));
    }
    if desc.width == 0 || desc.height == 0 {
        return Err(Error::InvalidInput(
            "frame ring width and height must be non-zero",
        ));
    }
    let row_pitch = aligned_row_pitch(desc.format, desc.width)?;
    // Allocate full `row_pitch * height` so CUDA pitched writes/memsets on the final row
    // never step past the buffer end (always >= wgpu's minimal `aligned_staging_bytes`).
    let byte_size = u64::from(row_pitch)
        .checked_mul(u64::from(desc.height))
        .ok_or(Error::InvalidInput("frame ring byte size overflow"))?;
    validate_buffer_descriptor(&SharedBufferDescriptor {
        label: desc.label.as_deref(),
        size: byte_size,
        usage: desc.usage,
    })?;
    Ok(FrameRingLayout {
        width: desc.width,
        height: desc.height,
        format: desc.format,
        row_pitch,
        byte_size,
        depth: desc.depth,
    })
}

/// Copyable handle identifying one CUDA-produced frame inside a [`SharedFrameRing`].
///
/// Pass this to [`SharedFrameRing::copy_to_texture`] or
/// [`SharedFrameRing::present_to_wgpu_with`]. If the ring has been resized since the
/// ticket was created, [`SharedFrameRing::is_current`] returns `false` and presentation
/// rejects it with [`Error::InvalidInput`] instead of reading mismatched memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameTicket {
    /// Index of the ring slot written by CUDA.
    pub slot_index: usize,
    /// Ring generation at the time this frame was produced.
    pub generation: u64,
    /// Timeline semaphore value signaled by the CUDA stream when writes finish.
    pub cuda_done_value: u64,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Row stride in bytes (256-byte aligned).
    pub row_pitch: u32,
    /// Pixel format.
    pub format: wgpu::TextureFormat,
}

/// Pure scheduling state machine separated from GPU handles so wraparound, timeline
/// monotonicity, and generation invalidation can be exhaustively unit-tested on any host.
#[derive(Clone, Debug)]
struct RingScheduler {
    depth: usize,
    generation: u64,
    cursor: usize,
    next_timeline: u64,
    highest_submitted: u64,
    slot_wgpu_done: Vec<u64>,
}

impl RingScheduler {
    fn new(depth: usize) -> Self {
        Self {
            depth,
            generation: 1,
            cursor: 0,
            next_timeline: 1,
            highest_submitted: 0,
            slot_wgpu_done: vec![0; depth],
        }
    }

    fn peek_next_cuda(&self) -> Result<(usize, u64, u64)> {
        if self.depth == 0 || self.slot_wgpu_done.len() != self.depth {
            return Err(Error::InvalidInput("frame ring has no allocated slots"));
        }
        let slot_index = self.cursor % self.depth;
        let wait_wgpu_done = self.slot_wgpu_done[slot_index];
        let signal_value = self.next_timeline;
        // Ensure a subsequent allocation cannot overflow u64.
        let _ = signal_value
            .checked_add(1)
            .ok_or(Error::InvalidInput("frame ring timeline value overflow"))?;
        Ok((slot_index, wait_wgpu_done, signal_value))
    }

    fn commit_cuda(&mut self, signal_value: u64) {
        self.cursor = self.cursor.wrapping_add(1);
        self.next_timeline = signal_value + 1;
        if signal_value > self.highest_submitted {
            self.highest_submitted = signal_value;
        }
    }

    fn is_current(&self, ticket: FrameTicket) -> bool {
        ticket.generation == self.generation && ticket.slot_index < self.depth
    }

    fn reserve_wgpu_signal(&self, ticket: FrameTicket) -> Result<u64> {
        if !self.is_current(ticket) {
            return Err(Error::InvalidInput(
                "stale frame ticket does not match active frame ring generation",
            ));
        }
        let signal_value = self.next_timeline;
        let _ = signal_value
            .checked_add(1)
            .ok_or(Error::InvalidInput("frame ring timeline value overflow"))?;
        Ok(signal_value)
    }

    fn commit_wgpu(&mut self, slot_index: usize, signal_value: u64) {
        self.slot_wgpu_done[slot_index] = signal_value;
        self.next_timeline = signal_value + 1;
        if signal_value > self.highest_submitted {
            self.highest_submitted = signal_value;
        }
    }

    fn bump_generation_after_drain(&mut self, new_depth: usize) {
        self.depth = new_depth;
        self.generation = self.generation.saturating_add(1);
        self.cursor = 0;
        self.slot_wgpu_done.clear();
        self.slot_wgpu_done.resize(new_depth, 0);
    }
}

/// Borrowed ring slot ready for CUDA/OptiX writes.
///
/// Call [`Self::submit`] after enqueuing CUDA work on `stream` to signal the timeline
/// semaphore and obtain a [`FrameTicket`]. Dropping this value without calling `submit`
/// leaves the ring cursor and timeline unchanged.
pub struct CudaWriteSlot<'a> {
    ring: &'a mut SharedFrameRing,
    slot_index: usize,
    signal_value: u64,
}

impl CudaWriteSlot<'_> {
    /// Zero-copy [`SharedBuffer`] backing this ring slot.
    #[must_use]
    pub fn buffer(&self) -> &SharedBuffer {
        &self.ring.slots[self.slot_index]
    }

    /// Mutable reference to the [`SharedBuffer`] backing this ring slot.
    #[must_use]
    pub fn buffer_mut(&mut self) -> &mut SharedBuffer {
        &mut self.ring.slots[self.slot_index]
    }

    /// Raw CUDA device pointer (`CUdeviceptr`) for writing pixels into this slot.
    #[must_use]
    pub fn cu_deviceptr(&self) -> cuda_bindings::CUdeviceptr {
        self.ring.slots[self.slot_index].cu_deviceptr()
    }

    /// Ring slot index (`0..ring.depth()`).
    #[must_use]
    pub const fn slot_index(&self) -> usize {
        self.slot_index
    }

    /// Active ring generation when this slot was acquired.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.ring.sched.generation
    }

    /// Validated frame layout (dimensions, format, 256-byte-aligned row pitch, byte size).
    #[must_use]
    pub const fn layout(&self) -> FrameRingLayout {
        self.ring.layout
    }

    /// Signals the ring's timeline semaphore on `stream` and commits this frame, returning
    /// a [`FrameTicket`] to hand to `wgpu`.
    pub fn submit(self, stream: &Stream) -> Result<FrameTicket> {
        self.ring
            .semaphore
            .signal_from_cuda(stream, self.signal_value)?;
        self.ring.sched.commit_cuda(self.signal_value);
        let layout = self.ring.layout;
        Ok(FrameTicket {
            slot_index: self.slot_index,
            generation: self.ring.sched.generation,
            cuda_done_value: self.signal_value,
            width: layout.width,
            height: layout.height,
            row_pitch: layout.row_pitch,
            format: layout.format,
        })
    }
}

/// Multi-buffered zero-copy CUDA <-> `wgpu` shared frame ring with timeline synchronization.
pub struct SharedFrameRing {
    label: Option<String>,
    usage: wgpu::BufferUsages,
    layout: FrameRingLayout,
    slots: Vec<SharedBuffer>,
    semaphore: InteropSemaphore,
    sched: RingScheduler,
    last_submission: Option<wgpu::SubmissionIndex>,
}

impl SharedFrameRing {
    /// Allocates a new multi-buffered frame ring on `ctx`.
    pub fn new(ctx: &InteropContext, desc: &FrameRingDescriptor) -> Result<Self> {
        if ctx.is_device_lost() {
            return Err(Error::Vulkan {
                call: "SharedFrameRing::new",
                code: vk::Result::ERROR_DEVICE_LOST,
            });
        }
        let layout = validate_frame_ring_descriptor(desc)?;
        let semaphore = ctx.create_semaphore(0)?;
        let slots = Self::allocate_slots(ctx, desc.label.as_deref(), layout, desc.usage)?;
        Ok(Self {
            label: desc.label.clone(),
            usage: desc.usage,
            layout,
            slots,
            semaphore,
            sched: RingScheduler::new(layout.depth),
            last_submission: None,
        })
    }

    fn allocate_slots(
        ctx: &InteropContext,
        label: Option<&str>,
        layout: FrameRingLayout,
        usage: wgpu::BufferUsages,
    ) -> Result<Vec<SharedBuffer>> {
        let mut slots = Vec::with_capacity(layout.depth);
        for i in 0..layout.depth {
            let slot_label = label.map(|p| format!("{p}-slot-{i}"));
            let buf = ctx.create_buffer(&SharedBufferDescriptor {
                label: slot_label.as_deref(),
                size: layout.byte_size,
                usage,
            })?;
            slots.push(buf);
        }
        Ok(slots)
    }

    /// Returns the validated frame layout (width, height, format, aligned row pitch, byte size).
    #[must_use]
    pub const fn layout(&self) -> FrameRingLayout {
        self.layout
    }

    /// Returns the current monotonic generation counter (incremented on every reallocation).
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.sched.generation
    }

    /// Returns the number of allocated ring slots (`0` only if a previous resize allocation failed).
    #[must_use]
    pub fn depth(&self) -> usize {
        self.slots.len()
    }

    /// Returns `true` if `ticket` belongs to the active generation and a live slot.
    #[must_use]
    pub fn is_current(&self, ticket: FrameTicket) -> bool {
        self.sched.is_current(ticket) && ticket.slot_index < self.slots.len()
    }

    /// Returns a reference to the underlying timeline [`InteropSemaphore`].
    #[must_use]
    pub const fn semaphore(&self) -> &InteropSemaphore {
        &self.semaphore
    }

    /// Returns a reference to slot `index`, if allocated.
    #[must_use]
    pub fn slot(&self, index: usize) -> Option<&SharedBuffer> {
        self.slots.get(index)
    }

    /// Acquires the next slot for CUDA writes.
    ///
    /// If `wgpu` previously consumed this slot, emits a GPU-side `wait_in_cuda` on `stream`
    /// so CUDA will not overwrite bytes that `wgpu` is still reading (zero host stalls).
    pub fn acquire_for_cuda(&mut self, stream: &Stream) -> Result<CudaWriteSlot<'_>> {
        let (slot_index, wait_wgpu_done, signal_value) = self.sched.peek_next_cuda()?;
        if slot_index >= self.slots.len() {
            return Err(Error::InvalidInput("frame ring has no allocated slots"));
        }
        if wait_wgpu_done > 0 {
            self.semaphore.wait_in_cuda(stream, wait_wgpu_done)?;
        }
        Ok(CudaWriteSlot {
            ring: self,
            slot_index,
            signal_value,
        })
    }

    /// Presents a CUDA-produced [`FrameTicket`] to `wgpu` by staging the CUDA-done timeline
    /// wait and a new `wgpu`-done timeline signal on `ctx.queue()`, recording user commands
    /// into a single `wgpu::CommandEncoder`, and submitting it.
    ///
    /// Rejects stale tickets from previous generations with [`Error::InvalidInput`].
    pub fn present_to_wgpu_with<F, R>(
        &mut self,
        ctx: &InteropContext,
        ticket: FrameTicket,
        encode: F,
    ) -> Result<(R, wgpu::SubmissionIndex)>
    where
        F: FnOnce(&SharedBuffer, &mut wgpu::CommandEncoder) -> R,
    {
        if ctx.is_device_lost() {
            return Err(Error::Vulkan {
                call: "SharedFrameRing::present_to_wgpu_with",
                code: vk::Result::ERROR_DEVICE_LOST,
            });
        }
        let wgpu_signal = self.sched.reserve_wgpu_signal(ticket)?;
        let slot = self
            .slots
            .get(ticket.slot_index)
            .ok_or(Error::InvalidInput("frame ticket slot index out of range"))?;

        let queue = ctx.queue();
        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: self.label.as_deref(),
            });
        let result = encode(slot, &mut encoder);
        let cmd = encoder.finish();

        // Stage wait + signal immediately around `queue.submit` so no fallible step sits
        // between staging and submission. If staging the signal fails, unstage the wait.
        self.semaphore
            .stage_wait_in_wgpu(queue, ticket.cuda_done_value)?;
        if let Err(err) = self.semaphore.stage_signal_in_wgpu(queue, wgpu_signal) {
            let _ = self.semaphore.unstage_wait_in_wgpu(queue);
            return Err(err);
        }

        let sub_idx = queue.submit(std::iter::once(cmd));
        self.sched.commit_wgpu(ticket.slot_index, wgpu_signal);
        self.last_submission = Some(sub_idx.clone());
        Ok((result, sub_idx))
    }

    /// Copies the 256-byte-aligned frame buffer referenced by `ticket` into `dst` on `ctx.queue()`,
    /// synchronized via the ring's timeline semaphore.
    ///
    /// Validates that `dst` matches `ticket`'s dimensions and pixel format before submitting.
    pub fn copy_to_texture(
        &mut self,
        ctx: &InteropContext,
        ticket: FrameTicket,
        dst: &wgpu::Texture,
    ) -> Result<wgpu::SubmissionIndex> {
        let dst_size = dst.size();
        if dst_size.width != ticket.width || dst_size.height != ticket.height {
            return Err(Error::InvalidInput(
                "destination texture dimensions do not match frame ticket",
            ));
        }
        if dst.format() != ticket.format {
            return Err(Error::InvalidInput(
                "destination texture format does not match frame ticket",
            ));
        }
        let (_, sub_idx) = self.present_to_wgpu_with(ctx, ticket, |shared_buf, encoder| {
            encoder.copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo {
                    buffer: shared_buf.wgpu_buffer(),
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(ticket.row_pitch),
                        rows_per_image: Some(ticket.height),
                    },
                },
                wgpu::TexelCopyTextureInfo {
                    texture: dst,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::Extent3d {
                    width: ticket.width,
                    height: ticket.height,
                    depth_or_array_layers: 1,
                },
            );
        })?;
        Ok(sub_idx)
    }

    /// Bounded, panic-free drain waiting for all submitted CUDA and `wgpu` work on this ring.
    pub fn drain(&mut self, ctx: &InteropContext, timeout: Duration) -> Result<()> {
        if ctx.is_device_lost() {
            return Err(Error::Vulkan {
                call: "SharedFrameRing::drain",
                code: vk::Result::ERROR_DEVICE_LOST,
            });
        }
        if self.sched.highest_submitted > 0 {
            let timeout_ns = u64::try_from(timeout.as_nanos()).unwrap_or(u64::MAX);
            self.semaphore
                .wait_on_host(self.sched.highest_submitted, timeout_ns)?;
        }
        if let Some(sub_idx) = self.last_submission.take() {
            ctx.wait_submission(Some(sub_idx), timeout, "SharedFrameRing::drain")?;
        }
        Ok(())
    }

    /// Resizes the ring to `(width, height, format)`.
    ///
    /// Returns `Ok(false)` without draining or reallocating when `(width, height, format)`
    /// already match the current layout and slots are allocated. Otherwise validates the
    /// new layout before mutating state, drains in-flight work within `drain_timeout`,
    /// frees old VRAM before allocating new slots, increments [`Self::generation`], and
    /// returns `Ok(true)`.
    pub fn resize(
        &mut self,
        ctx: &InteropContext,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
        drain_timeout: Duration,
    ) -> Result<bool> {
        if self.layout.width == width
            && self.layout.height == height
            && self.layout.format == format
            && !self.slots.is_empty()
        {
            return Ok(false);
        }

        let target_depth = self.layout.depth;
        let new_desc = FrameRingDescriptor {
            label: self.label.clone(),
            width,
            height,
            format,
            depth: target_depth,
            usage: self.usage,
        };
        let new_layout = validate_frame_ring_descriptor(&new_desc)?;

        self.drain(ctx, drain_timeout)?;

        // Drop old allocations before creating replacements so peak VRAM stays 1x.
        // Bump generation immediately so any stale ticket is rejected even if reallocation fails.
        self.slots.clear();
        self.sched.bump_generation_after_drain(0);

        let new_slots = Self::allocate_slots(ctx, self.label.as_deref(), new_layout, self.usage)?;
        self.layout = new_layout;
        self.slots = new_slots;
        self.sched.depth = new_layout.depth;
        self.sched.slot_wgpu_done.resize(new_layout.depth, 0);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_validation_rejects_bad_depth_dimensions_format_and_usage() {
        let base = FrameRingDescriptor::new(256, 128, wgpu::TextureFormat::Rgba8Unorm, 3);
        assert!(validate_frame_ring_descriptor(&base).is_ok());

        for bad_depth in [0, 1, 9, 100] {
            let mut d = base.clone();
            d.depth = bad_depth;
            assert!(
                matches!(
                    validate_frame_ring_descriptor(&d),
                    Err(Error::InvalidInput(_))
                ),
                "depth {bad_depth} must be rejected"
            );
        }

        let mut zero_w = base.clone();
        zero_w.width = 0;
        assert!(matches!(
            validate_frame_ring_descriptor(&zero_w),
            Err(Error::InvalidInput(_))
        ));

        let mut zero_h = base.clone();
        zero_h.height = 0;
        assert!(matches!(
            validate_frame_ring_descriptor(&zero_h),
            Err(Error::InvalidInput(_))
        ));

        let mut bad_fmt = base.clone();
        bad_fmt.format = wgpu::TextureFormat::Depth32Float;
        assert!(matches!(
            validate_frame_ring_descriptor(&bad_fmt),
            Err(Error::Unsupported { .. })
        ));

        let mut mappable = base.clone();
        mappable.usage = wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST;
        assert!(matches!(
            validate_frame_ring_descriptor(&mappable),
            Err(Error::InvalidInput(_))
        ));
    }

    #[test]
    fn descriptor_validation_computes_256_byte_aligned_pitch_and_size() {
        // 100 px * 4 B = 400 B -> aligned up to 512 B.
        let desc = FrameRingDescriptor::new(100, 64, wgpu::TextureFormat::Rgba8Unorm, 2);
        let layout = validate_frame_ring_descriptor(&desc).expect("valid layout");
        assert_eq!(layout.row_pitch, 512);
        assert_eq!(layout.byte_size, 512 * 64);
        assert_eq!(layout.depth, 2);

        // 128 px * 8 B (Rgba16Float) = 1024 B (already 256-aligned).
        let hdr = FrameRingDescriptor::new(128, 32, wgpu::TextureFormat::Rgba16Float, 3);
        let hdr_layout = validate_frame_ring_descriptor(&hdr).expect("valid HDR layout");
        assert_eq!(hdr_layout.row_pitch, 1024);
        assert_eq!(hdr_layout.byte_size, 1024 * 32);
    }

    #[test]
    fn ring_scheduler_tracks_wraparound_monotonic_timeline_and_generations() {
        let mut sched = RingScheduler::new(3);
        assert_eq!(sched.generation, 1);

        // Simulate 6 frames across a 3-slot ring.
        let mut last_wgpu_signals = [0u64; 3];
        let mut first_ticket = None;

        for frame in 0..6u32 {
            let (slot, wait_val, cuda_sig) = sched.peek_next_cuda().expect("peek");
            assert_eq!(slot, (frame as usize) % 3);
            assert_eq!(
                wait_val, last_wgpu_signals[slot],
                "CUDA must wait on prior wgpu completion for slot {slot}"
            );
            sched.commit_cuda(cuda_sig);

            let ticket = FrameTicket {
                slot_index: slot,
                generation: sched.generation,
                cuda_done_value: cuda_sig,
                width: 64,
                height: 64,
                row_pitch: 256,
                format: wgpu::TextureFormat::Rgba8Unorm,
            };
            if frame == 0 {
                first_ticket = Some(ticket);
            }
            assert!(sched.is_current(ticket));
            let wgpu_sig = sched.reserve_wgpu_signal(ticket).expect("reserve wgpu");
            assert!(wgpu_sig > cuda_sig);
            sched.commit_wgpu(slot, wgpu_sig);
            last_wgpu_signals[slot] = wgpu_sig;
        }

        // Unsubmitted peek must not advance cursor or timeline.
        let (slot_a, _, sig_a) = sched.peek_next_cuda().expect("peek a");
        let (slot_b, _, sig_b) = sched.peek_next_cuda().expect("peek b");
        assert_eq!((slot_a, sig_a), (slot_b, sig_b));

        // Bumping generation invalidates prior tickets.
        let old_ticket = first_ticket.expect("ticket 0");
        sched.bump_generation_after_drain(3);
        assert_eq!(sched.generation, 2);
        assert!(!sched.is_current(old_ticket));
        assert!(matches!(
            sched.reserve_wgpu_signal(old_ticket),
            Err(Error::InvalidInput(_))
        ));
    }

    #[test]
    #[ignore = "GPU: requires Vulkan external memory + CUDA interop on an NVIDIA GPU"]
    fn gpu_frame_ring_roundtrip_and_resize() {
        use std::future::Future;
        use std::pin::pin;
        use std::sync::Arc;
        use std::task::{Context as TaskContext, Poll, Wake, Waker};
        use std::thread::Thread;

        struct ThreadWake(Thread);
        impl Wake for ThreadWake {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.0.unpark();
            }
        }
        fn block_on<F: Future>(fut: F) -> F::Output {
            let waker = Waker::from(Arc::new(ThreadWake(std::thread::current())));
            let mut cx = TaskContext::from_waker(&waker);
            let mut fut = pin!(fut);
            loop {
                match fut.as_mut().poll(&mut cx) {
                    Poll::Ready(out) => return out,
                    Poll::Pending => std::thread::park(),
                }
            }
        }

        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapters = block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
        let ctx = adapters
            .into_iter()
            .find_map(|a| {
                InteropContext::open_vulkan(
                    &a,
                    wgpu::Features::empty(),
                    &wgpu::Limits::default(),
                    Some("nv-wgpu-frame-ring-test"),
                )
                .ok()
            })
            .expect("Vulkan interop context on NVIDIA GPU");

        let stream = ctx.cuda_context().default_stream();
        let desc = FrameRingDescriptor::new(100, 64, wgpu::TextureFormat::Rgba8Unorm, 3)
            .with_label("ring-test");
        let mut ring = SharedFrameRing::new(&ctx, &desc).expect("create ring");
        assert_eq!(ring.generation(), 1);
        assert_eq!(ring.depth(), 3);
        assert_eq!(ring.layout().row_pitch, 512);

        let dst_tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("ring-dst-100x64"),
            size: wgpu::Extent3d {
                width: 100,
                height: 64,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });

        let mut stale_ticket = None;
        for frame in 0..5u8 {
            let write = ring.acquire_for_cuda(&stream).expect("acquire cuda slot");
            let fill = 0x20u8 + frame;
            ctx.cuda_context().bind_to_thread().expect("bind cuda");
            // SAFETY: `write.cu_deviceptr()` points to `write.layout().byte_size` valid device
            // bytes owned by `ring` for the duration of this async memset on `stream`.
            let rc = unsafe {
                cuda_bindings::cuMemsetD8Async(
                    write.cu_deviceptr(),
                    fill,
                    write.layout().byte_size as usize,
                    stream.cu_stream(),
                )
            };
            assert_eq!(rc, cuda_bindings::cudaError_enum_CUDA_SUCCESS);
            let ticket = write.submit(&stream).expect("submit cuda slot");
            assert!(ring.is_current(ticket));
            stale_ticket = Some(ticket);
            ring.copy_to_texture(&ctx, ticket, &dst_tex)
                .expect("copy to texture");
        }

        // Idempotent resize is a no-op.
        assert!(
            !ring
                .resize(
                    &ctx,
                    100,
                    64,
                    wgpu::TextureFormat::Rgba8Unorm,
                    Duration::from_secs(5),
                )
                .expect("noop resize")
        );
        assert_eq!(ring.generation(), 1);

        // Real resize drains, reallocates, and invalidates previous tickets.
        assert!(
            ring.resize(
                &ctx,
                64,
                32,
                wgpu::TextureFormat::Rgba8Unorm,
                Duration::from_secs(5),
            )
            .expect("resize 64x32")
        );
        assert_eq!(ring.generation(), 2);
        let stale = stale_ticket.expect("stale ticket");
        assert!(!ring.is_current(stale));
        assert!(matches!(
            ring.copy_to_texture(&ctx, stale, &dst_tex),
            Err(Error::InvalidInput(_))
        ));

        // Write one frame at 64x32, copy to texture, and read back on CPU to prove end-to-end sync.
        let dst_small = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("ring-dst-64x32"),
            size: wgpu::Extent3d {
                width: 64,
                height: 32,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });

        let write = ring.acquire_for_cuda(&stream).expect("acquire small slot");
        ctx.cuda_context().bind_to_thread().expect("bind cuda");
        // SAFETY: `write.cu_deviceptr()` points to `write.layout().byte_size` valid device bytes
        // owned by `ring` for the duration of this async memset on `stream`.
        let rc = unsafe {
            cuda_bindings::cuMemsetD8Async(
                write.cu_deviceptr(),
                0xA5,
                write.layout().byte_size as usize,
                stream.cu_stream(),
            )
        };
        assert_eq!(rc, cuda_bindings::cudaError_enum_CUDA_SUCCESS);
        let ticket = write.submit(&stream).expect("submit small slot");
        ring.copy_to_texture(&ctx, ticket, &dst_small)
            .expect("copy small");
        ring.drain(&ctx, Duration::from_secs(5))
            .expect("drain ring");

        let readback = ctx.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("ring-readback"),
            size: ring.layout().byte_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &dst_small,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(ring.layout().row_pitch),
                    rows_per_image: Some(32),
                },
            },
            wgpu::Extent3d {
                width: 64,
                height: 32,
                depth_or_array_layers: 1,
            },
        );
        let sub = ctx.queue().submit(std::iter::once(enc.finish()));
        ctx.wait_submission(Some(sub), Duration::from_secs(5), "ring-readback")
            .expect("wait readback");

        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        ctx.wait_submission(None, Duration::from_secs(5), "ring-map")
            .expect("poll map");
        rx.recv().expect("map channel").expect("map ok");
        let bytes = slice.get_mapped_range().expect("mapped range");
        assert_eq!(bytes[0], 0xA5);
        assert_eq!(bytes[bytes.len() - 1], 0xA5);
        drop(bytes);
        readback.unmap();
    }
}
