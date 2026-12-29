//! Stream-ordered transfers. A pool keeps pinned staging memory across batches.
//! The only DMA endpoints are owned by this module or covered by the raw media
//! entry points' caller contracts. No caller slice is exposed to pending DMA.

use bytemuck::Pod;
use cuda_core::{
    AllocationLease, DeviceBuffer, DriverError, IntoResult, PinnedHostBuffer, Stream, sys,
};
use smallvec::SmallVec;
use std::ffi::c_void;
use std::sync::Arc;

mod render;
pub use render::{ReadbackError, ReadbackPlane, UploadSlot, readback};

/// A tight host block and a possibly pitched device surface. Only the raw media
/// entry points and the checked, lease-owning queues below construct copies.
struct Copy2d(sys::CUDA_MEMCPY2D);

impl Copy2d {
    fn new(width: usize, rows: usize) -> Self {
        // SAFETY: an all-zero bit pattern is valid for CUDA_MEMCPY2D.
        let mut copy: sys::CUDA_MEMCPY2D = unsafe { std::mem::zeroed() };
        copy.WidthInBytes = width;
        copy.Height = rows;
        Self(copy)
    }

    fn download(mut self, src: u64, pitch: usize, dst: *mut c_void) -> Self {
        self.0.srcMemoryType = sys::CUmemorytype_enum_CU_MEMORYTYPE_DEVICE;
        self.0.srcDevice = src;
        self.0.srcPitch = pitch;
        self.0.dstMemoryType = sys::CUmemorytype_enum_CU_MEMORYTYPE_HOST;
        self.0.dstHost = dst;
        self.0.dstPitch = self.0.WidthInBytes;
        self
    }

    fn upload(mut self, src: *const c_void, dst: u64, pitch: usize) -> Self {
        self.0.srcMemoryType = sys::CUmemorytype_enum_CU_MEMORYTYPE_HOST;
        self.0.srcHost = src;
        self.0.srcPitch = self.0.WidthInBytes;
        self.0.dstMemoryType = sys::CUmemorytype_enum_CU_MEMORYTYPE_DEVICE;
        self.0.dstDevice = dst;
        self.0.dstPitch = pitch;
        self
    }

    fn submit(self, stream: &Stream) -> Result<(), DriverError> {
        // SAFETY: the queues keep both checked endpoints alive through completion.
        // The raw media entry points require the same from their callers.
        unsafe { sys::cuMemcpy2DAsync_v2(&self.0, stream.cu_stream()) }.result()
    }
}

fn upload_bytes(stream: &Stream, address: u64, src: &[u8]) -> Result<(), DriverError> {
    Copy2d::new(src.len(), 1)
        .upload(src.as_ptr().cast(), address, src.len())
        .submit(stream)
}

fn download_bytes(stream: &Stream, address: u64, dst: &mut [u8]) -> Result<(), DriverError> {
    Copy2d::new(dst.len(), 1)
        .download(address, dst.len(), dst.as_mut_ptr().cast())
        .submit(stream)
}

/// Copies `rows` rows of `width_bytes` from a device surface (`src_pitch` bytes per row) into
/// tightly packed host memory at `dst`, and waits for `stream`.
///
/// # Safety
///
/// `src` addresses `rows` rows of `src_pitch >= width_bytes` bytes in `stream`'s context; `dst` is
/// writable for `width_bytes * rows` bytes; neither is used by another thread meanwhile.
pub unsafe fn copy_2d_device_to_host(
    stream: &Stream,
    src: sys::CUdeviceptr,
    src_pitch: usize,
    dst: *mut c_void,
    width_bytes: usize,
    rows: usize,
) -> Result<(), DriverError> {
    stream.context().bind_to_thread()?;
    Copy2d::new(width_bytes, rows)
        .download(src, src_pitch, dst)
        .submit(stream)?;
    stream.synchronize()
}

/// Copies `rows` rows of `width_bytes` from tightly packed host memory at `src` into a device
/// surface (`dst_pitch` bytes per row), and waits for `stream`.
///
/// # Safety
///
/// `src` is readable for `width_bytes * rows` bytes; `dst` addresses `rows` rows of
/// `dst_pitch >= width_bytes` bytes in `stream`'s context; neither is used by another thread
/// meanwhile.
pub unsafe fn copy_2d_host_to_device(
    stream: &Stream,
    src: *const c_void,
    dst: sys::CUdeviceptr,
    dst_pitch: usize,
    width_bytes: usize,
    rows: usize,
) -> Result<(), DriverError> {
    stream.context().bind_to_thread()?;
    Copy2d::new(width_bytes, rows)
        .upload(src, dst, dst_pitch)
        .submit(stream)?;
    stream.synchronize()
}

struct Slot {
    host: PinnedHostBuffer<u8>,
    lease: Option<AllocationLease>,
}

/// Pinned staging and device leases reused on one stream. Capacity grows to the
/// high water mark of each copy in the batch. A failed wait never exposes the
/// pending slots, even if a caller forgets a batch.
pub struct TransferPool {
    stream: Arc<Stream>,
    slots: Vec<Slot>,
    used: usize,
}

impl TransferPool {
    /// Bind this pool to a single stream. No device or pinned memory is allocated yet.
    pub fn new(stream: &Arc<Stream>) -> Self {
        Self {
            stream: Arc::clone(stream),
            slots: Vec::new(),
            used: 0,
        }
    }

    /// Start a new batch, first draining any previous work without confirmed completion.
    pub fn begin<'p, 'a>(&'p mut self) -> Result<Batch<'p, 'a>, DriverError> {
        self.stream.context().bind_to_thread()?;
        if self.used != 0 {
            self.drain()?;
        }
        Ok(Batch {
            pool: self,
            downloads: SmallVec::new(),
            finished: false,
        })
    }

    fn drain(&mut self) -> Result<(), DriverError> {
        let result = self.stream.synchronize();
        if result.is_ok() || self.stream.context().synchronize().is_ok() {
            for slot in &mut self.slots[..self.used] {
                slot.lease = None;
            }
            self.used = 0;
        }
        result
    }

    fn reserve(&mut self, bytes: usize, lease: AllocationLease) -> Result<&mut [u8], DriverError> {
        let index = self.used;
        if index == self.slots.len() {
            self.slots.push(Slot {
                host: PinnedHostBuffer::zeroed(self.stream.context(), bytes)?,
                lease: None,
            });
        }
        let slot = &mut self.slots[index];
        if slot.host.len() < bytes {
            slot.host = PinnedHostBuffer::zeroed(self.stream.context(), bytes)?;
        }
        slot.lease = Some(lease);
        self.used += 1;
        Ok(&mut slot.host[..bytes])
    }
}

impl Drop for TransferPool {
    fn drop(&mut self) {
        if self.used != 0 {
            if let Err(err) = self.drain() {
                self.stream.context().record_err::<()>(Err(err));
            }
            for slot in self.slots.drain(..self.used) {
                // Neither the stream nor the context confirmed completion.
                std::mem::forget(slot);
            }
        }
    }
}

/// A stream-ordered group of checked copies. The host destinations stay borrowed
/// through the wait. Dropping a batch drains already submitted work on unwind.
pub struct Batch<'p, 'a> {
    pool: &'p mut TransferPool,
    downloads: SmallVec<[(usize, &'a mut [u8]); 8]>,
    finished: bool,
}

impl<'a> Batch<'_, 'a> {
    /// Stream used for each submission and the final wait.
    pub fn stream(&self) -> &Stream {
        &self.pool.stream
    }

    fn prepare<T: Pod>(
        &self,
        device: &DeviceBuffer<T>,
        offset: usize,
        count: usize,
        write: bool,
    ) -> Result<Option<(u64, AllocationLease)>, DriverError> {
        let invalid = DriverError(sys::cudaError_enum_CUDA_ERROR_INVALID_VALUE);
        if !crate::same_context(device.context(), self.stream().context()) {
            return Err(DriverError(sys::cudaError_enum_CUDA_ERROR_INVALID_CONTEXT));
        }
        if offset
            .checked_add(count)
            .is_none_or(|end| end > device.len())
        {
            return Err(invalid);
        }
        let bytes = offset.checked_mul(size_of::<T>()).ok_or(invalid)?;
        let address = device
            .cu_deviceptr()
            .checked_add(bytes as u64)
            .ok_or(invalid)?;
        if count == 0 || size_of::<T>() == 0 {
            return Ok(None);
        }
        // Rebind after any intervening caller work and reject active capture.
        self.stream().query()?;
        let lease = device.storage().acquire(self.stream(), write, false)?;
        Ok(Some((address, lease)))
    }

    /// Snapshot a slice into reusable pinned storage and enqueue a device write.
    pub fn upload<T: Pod>(
        &mut self,
        device: &DeviceBuffer<T>,
        offset: usize,
        src: &[T],
    ) -> Result<(), DriverError> {
        self.upload_rows(device, offset, src.len(), src.len(), src)
    }

    /// Upload tightly packed rows into a pitched allocation without writing padding.
    /// Offset, logical width and destination pitch are in elements. A nonempty
    /// source must contain an integral number of non-overlapping rows.
    pub fn upload_rows<T: Pod>(
        &mut self,
        device: &DeviceBuffer<T>,
        offset: usize,
        width: usize,
        pitch: usize,
        src: &[T],
    ) -> Result<(), DriverError> {
        if src.is_empty() {
            self.prepare(device, offset, 0, true)?;
            return Ok(());
        }
        if width == 0 || pitch < width || !src.len().is_multiple_of(width) {
            return Err(crate::invalid_value());
        }
        let rows = src.len() / width;
        let span = (rows - 1)
            .checked_mul(pitch)
            .and_then(|last| last.checked_add(width))
            .ok_or_else(crate::invalid_value)?;
        let pitch_bytes = pitch
            .checked_mul(size_of::<T>())
            .ok_or_else(crate::invalid_value)?;
        let Some((address, lease)) = self.prepare(device, offset, span, true)? else {
            return Ok(());
        };
        let bytes: &[u8] = bytemuck::cast_slice(src);
        let stream = Arc::clone(&self.pool.stream);
        let host = self.pool.reserve(bytes.len(), lease)?;
        host.copy_from_slice(bytes);
        Copy2d::new(bytes.len() / rows, rows)
            .upload(host.as_ptr().cast(), address, pitch_bytes)
            .submit(&stream)
    }

    /// Enqueue a device read. Only a successful wait publishes the staged data.
    pub fn download<T: Pod>(
        &mut self,
        device: &DeviceBuffer<T>,
        offset: usize,
        dst: &'a mut [T],
    ) -> Result<(), DriverError> {
        let Some((address, lease)) = self.prepare(device, offset, dst.len(), false)? else {
            return Ok(());
        };
        let bytes: &mut [u8] = bytemuck::cast_slice_mut(dst);
        let stream = Arc::clone(&self.pool.stream);
        let index = self.pool.used;
        let host = self.pool.reserve(bytes.len(), lease)?;
        download_bytes(&stream, address, host)?;
        self.downloads.push((index, bytes));
        Ok(())
    }

    /// Wait once for all submissions and publish successful reads.
    pub fn finish(mut self) -> Result<(), DriverError> {
        self.complete()
    }

    fn complete(&mut self) -> Result<(), DriverError> {
        self.finished = true;
        self.pool.drain()?;
        for (index, dst) in self.downloads.drain(..) {
            dst.copy_from_slice(&self.pool.slots[index].host[..dst.len()]);
        }
        Ok(())
    }
}

impl Drop for Batch<'_, '_> {
    fn drop(&mut self) {
        if !self.finished
            && let Err(err) = self.complete()
        {
            self.pool.stream.context().record_err::<()>(Err(err));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires CUDA device"]
    fn pitched_upload_checks_the_last_row_and_keeps_padding() -> Result<(), DriverError> {
        let ctx = cuda_core::Context::new(0)?;
        let stream = ctx.new_stream()?;
        let device = DeviceBuffer::from_host(&stream, &[99_u32; 9])?;
        let mut pool = TransferPool::new(&stream);
        let mut batch = pool.begin()?;
        let packed = [1, 2, 3, 4, 5, 6];
        for (offset, width, pitch) in [
            (2, 2, 3),
            (1, 0, 3),
            (1, 2, 1),
            (1, 4, 4),
            (1, 2, usize::MAX),
        ] {
            assert!(
                batch
                    .upload_rows(&device, offset, width, pitch, &packed)
                    .is_err()
            );
        }
        batch.upload_rows(&device, 1, 2, 3, &packed)?;
        batch.finish()?;
        assert_eq!(pool.slots.len(), 1);
        assert_eq!(device.to_host_vec(&stream)?, [99, 1, 2, 99, 3, 4, 99, 5, 6]);
        Ok(())
    }

    #[test]
    #[ignore = "requires CUDA device"]
    fn forgotten_batch_cannot_expose_or_reuse_in_flight_memory() -> Result<(), DriverError> {
        let ctx = cuda_core::Context::new(0)?;
        let stream = ctx.new_stream()?;
        let device = DeviceBuffer::from_host(&stream, &[3_u32, 5, 7, 11])?;
        let mut pool = TransferPool::new(&stream);
        let mut source = [13_u32, 17];
        let mut dst = [0; 2];
        let mut first = pool.begin()?;
        first.upload(&device, 1, &source)?;
        source.fill(0);
        first.download(&device, 1, &mut dst)?;
        std::mem::forget(first);
        // A forgotten batch has no right to publish or retain a caller borrow.
        assert_eq!(dst, [0, 0]);
        let pinned = pool.slots[0].host.as_ptr();
        assert_eq!(pool.used, 2);
        let mut next = pool.begin()?;
        next.download(&device, 1, &mut dst)?;
        assert!(next.upload(&device, usize::MAX, &[]).is_err());
        next.upload(&device, device.len(), &[])?;
        next.finish()?;
        assert_eq!(dst, [13, 17]);
        assert_eq!(pool.used, 0);
        assert_eq!(pool.slots[0].host.as_ptr(), pinned);
        assert!(pool.slots.iter().all(|slot| slot.lease.is_none()));
        Ok(())
    }
}
