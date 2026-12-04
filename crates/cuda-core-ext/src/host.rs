//! Host memory the GPU can reach: page-locking memory the caller already owns, owned mapped
//! pinned buffers (`cuMemHostAlloc` + `DEVICEMAP`), and managed (unified) memory.
//!
//! **What.** [`HostRegistration`] page-locks a borrowed slice (`cuMemHostRegister`) for the length
//! of the borrow, optionally mapping it into the device address space; [`MappedPinnedBuffer`]
//! owns `cuMemHostAlloc` page-locked memory mapped into the device address space (cached by
//! default for fast CPU reads of GPU-written seqlock mailboxes, or write-combined for CPU-write
//! ingress); [`ManagedBuffer`] owns `cuMemAllocManaged` memory readable from host and device.
//! **Why.** `cuda-core`'s pinned buffers allocate non-mapped host memory; real-time robotics
//! egress (`HostMappedSeqSlot<ActionChunk>`) needs owned, cached, `DEVICEMAP` pinned memory with
//! a stable `CUdeviceptr`, while decoders/file readers hand over caller-owned buffers via
//! [`HostRegistration`].

use crate::{invalid_value, teardown};
use cuda_core::sys;
use cuda_core::{Context, DeviceCopy, DriverError, IntoResult};
use std::marker::PhantomData;
use std::sync::Arc;

/// A slice page-locked for as long as this value lives.
///
/// Call [`Self::unregister`] to receive driver errors directly; [`Drop`] records any teardown
/// failure on the owning [`Context`] instead of panicking.
pub struct HostRegistration<'a, T> {
    ptr: *mut T,
    len: usize,
    device_ptr: Option<sys::CUdeviceptr>,
    ctx: Arc<Context>,
    registered: bool,
    _borrow: PhantomData<&'a mut [T]>,
}

impl<'a, T: DeviceCopy> HostRegistration<'a, T> {
    /// Page-locks `data`. With `map_to_device`, the memory is also mapped into the device address
    /// space ([`Self::device_ptr`]).
    pub fn new(
        ctx: &Arc<Context>,
        data: &'a mut [T],
        map_to_device: bool,
    ) -> Result<Self, DriverError> {
        let bytes = std::mem::size_of_val(data);
        if bytes == 0 {
            return Err(invalid_value());
        }
        ctx.bind_to_thread()?;
        let mut flags = sys::CU_MEMHOSTREGISTER_PORTABLE;
        if map_to_device {
            flags |= sys::CU_MEMHOSTREGISTER_DEVICEMAP;
        }
        // SAFETY: `data` is a live, exclusively borrowed host range of `bytes` bytes; it stays
        // borrowed (so neither freed nor moved) until `unregister` or `Drop` unregisters it.
        unsafe { sys::cuMemHostRegister_v2(data.as_mut_ptr().cast(), bytes, flags) }.result()?;
        let mut reg = Self {
            ptr: data.as_mut_ptr(),
            len: data.len(),
            device_ptr: None,
            ctx: ctx.clone(),
            registered: true,
            _borrow: PhantomData,
        };
        if map_to_device {
            let mut dptr: sys::CUdeviceptr = 0;
            // SAFETY: the range was registered with DEVICEMAP just above.
            unsafe { sys::cuMemHostGetDevicePointer_v2(&mut dptr, reg.ptr.cast(), 0) }.result()?;
            reg.device_ptr = Some(dptr);
        }
        Ok(reg)
    }

    /// The device address of the memory, when registered with `map_to_device`.
    pub fn device_ptr(&self) -> Option<sys::CUdeviceptr> {
        self.device_ptr
    }

    /// The registered slice.
    pub fn as_slice(&self) -> &[T] {
        // SAFETY: `ptr`/`len` come from the exclusive borrow held for `'a`.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    /// The registered slice, mutably.
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        // SAFETY: as above, and `&mut self` makes this access exclusive.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }

    /// Unregisters the page-locked slice (`cuMemHostUnregister`), returning any driver error.
    ///
    /// Equivalent to dropping the registration, except that a driver failure (including a failed
    /// context bind) is returned directly instead of being recorded on the owning [`Context`].
    /// Any device work reading or writing the registered memory must have completed first.
    pub fn unregister(mut self) -> Result<(), DriverError> {
        self.ctx.bind_to_thread()?;
        self.registered = false;
        // SAFETY: the range was registered by `new` and has not been unregistered yet; device work
        // touching it must have completed (the caller's stream contract).
        unsafe { sys::cuMemHostUnregister(self.ptr.cast()) }.result()
    }
}

impl<T> Drop for HostRegistration<'_, T> {
    fn drop(&mut self) {
        if !self.registered {
            return;
        }
        self.registered = false;
        let ptr = self.ptr;
        // SAFETY: the range was registered by `new`; device work touching it must have completed
        // (the caller's stream contract, as for any host memory handed to CUDA).
        teardown(&self.ctx, || unsafe {
            sys::cuMemHostUnregister(ptr.cast())
        });
    }
}

/// Managed (unified) memory holding `len` values of `T`, accessible from host and device.
///
/// On platforms without concurrent managed access (including Windows WDDM, where
/// `CU_DEVICE_ATTRIBUTE_CONCURRENT_MANAGED_ACCESS == 0`), the host must not touch managed memory
/// while any device work on the owning context is in flight; synchronize the context before
/// calling [`Self::as_slice`] or [`Self::as_mut_slice`].
pub struct ManagedBuffer<T: DeviceCopy> {
    ptr: sys::CUdeviceptr,
    len: usize,
    ctx: Arc<Context>,
    _marker: PhantomData<T>,
}

// SAFETY: the memory is owned exclusively by this value; sending it moves ownership.
unsafe impl<T: DeviceCopy + Send> Send for ManagedBuffer<T> {}
// SAFETY: shared access only exposes metadata, the raw device address, and `unsafe fn as_slice`.
unsafe impl<T: DeviceCopy + Sync> Sync for ManagedBuffer<T> {}

impl<T: DeviceCopy> ManagedBuffer<T> {
    /// Allocates `len` zeroed values using `cuMemAllocManaged` and `cuMemsetD8_v2`.
    ///
    /// Zeroing runs through the CUDA driver rather than a host write, so allocating on Windows
    /// while kernels are running on other (non-blocking) streams does not trigger a managed-memory
    /// host page fault. The legacy default stream is synchronized before returning so the zeroing
    /// is complete.
    pub fn zeroed(ctx: &Arc<Context>, len: usize) -> Result<Self, DriverError> {
        let bytes = len
            .checked_mul(size_of::<T>())
            .filter(|b| *b > 0)
            .ok_or_else(invalid_value)?;
        ctx.bind_to_thread()?;
        let mut ptr: sys::CUdeviceptr = 0;
        #[cfg(windows)]
        let flags = sys::CUmemAttach_flags_enum_CU_MEM_ATTACH_GLOBAL as u32;
        #[cfg(not(windows))]
        let flags = sys::CUmemAttach_flags_enum_CU_MEM_ATTACH_GLOBAL;
        // SAFETY: valid out-pointer and size; globally attached so every stream may use it.
        unsafe { sys::cuMemAllocManaged(&mut ptr, bytes, flags) }.result()?;
        let buf = Self {
            ptr,
            len,
            ctx: ctx.clone(),
            _marker: PhantomData,
        };
        // SAFETY: `buf.ptr` is a freshly allocated managed buffer of `bytes` bytes on the bound
        // context. Using `cuMemsetD8_v2` avoids touching managed memory from the host on Windows
        // (`concurrentManagedAccess == 0`). If this fails, `buf`'s `Drop` frees the allocation.
        unsafe { sys::cuMemsetD8_v2(buf.ptr, 0, bytes) }.result()?;
        // SAFETY: null stream is the legacy default stream on the bound context; synchronizing it
        // ensures `cuMemsetD8_v2` has finished before returning without stalling non-blocking
        // streams or touching host memory.
        unsafe { sys::cuStreamSynchronize(std::ptr::null_mut()) }.result()?;
        Ok(buf)
    }

    /// The device address (also the host address: managed memory is unified).
    pub fn cu_deviceptr(&self) -> sys::CUdeviceptr {
        self.ptr
    }

    /// Number of values.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether the buffer is empty (never: allocation requires `len > 0`).
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The values, from the host.
    ///
    /// # Safety
    ///
    /// - No device work writing to this buffer may run for the lifetime of the returned slice.
    /// - On platforms without concurrent managed access (including Windows WDDM, where
    ///   `CU_DEVICE_ATTRIBUTE_CONCURRENT_MANAGED_ACCESS == 0`), **no** device work on the owning
    ///   CUDA context may be in flight for the lifetime of the returned slice (synchronize the
    ///   context first), or reading the slice causes a host access violation.
    pub unsafe fn as_slice(&self) -> &[T] {
        // SAFETY: unified memory of `len` initialised (zeroed, then written) values of
        // `T: DeviceCopy`; caller guarantees no conflicting device work is in flight.
        unsafe { std::slice::from_raw_parts(self.ptr as *const T, self.len) }
    }

    /// The values, mutably, from the host.
    ///
    /// # Safety
    ///
    /// - No device work reading or writing this buffer may run for the lifetime of the returned
    ///   slice.
    /// - On platforms without concurrent managed access (including Windows WDDM, where
    ///   `CU_DEVICE_ATTRIBUTE_CONCURRENT_MANAGED_ACCESS == 0`), **no** device work on the owning
    ///   CUDA context may be in flight for the lifetime of the returned slice (synchronize the
    ///   context first), or accessing the slice causes a host access violation.
    pub unsafe fn as_mut_slice(&mut self) -> &mut [T] {
        // SAFETY: as above, exclusive through `&mut self`.
        unsafe { std::slice::from_raw_parts_mut(self.ptr as *mut T, self.len) }
    }
}

impl<T: DeviceCopy> Drop for ManagedBuffer<T> {
    fn drop(&mut self) {
        let ptr = self.ptr;
        // SAFETY: owned allocation from cuMemAllocManaged, freed with cuMemFree.
        teardown(&self.ctx, || unsafe { sys::cuMemFree_v2(ptr) });
    }
}

/// Owned page-locked host memory (`cuMemHostAlloc`) mapped into the CUDA device address space
/// (`CU_MEMHOSTALLOC_PORTABLE | CU_MEMHOSTALLOC_DEVICEMAP`).
///
/// Use [`Self::zeroed`] (cached, non-write-combined) whenever the CPU reads GPU-written payloads
/// (e.g., lock-free seqlock egress mailboxes). Use [`Self::zeroed_write_combined`] only for
/// host-write-only ingress buffers (CPU reads from write-combined memory are uncached and slow).
///
/// Call [`Self::free`] to receive driver teardown errors directly; [`Drop`] records any failure
/// on the owning [`Context`] instead of panicking.
pub struct MappedPinnedBuffer<T: DeviceCopy> {
    alloc_ptr: *mut std::ffi::c_void,
    ptr: *mut T,
    len: usize,
    device_ptr: sys::CUdeviceptr,
    ctx: Arc<Context>,
    freed: bool,
}

// SAFETY: this buffer exclusively owns its `cuMemHostAlloc` allocation; sending transfers ownership.
unsafe impl<T: DeviceCopy + Send> Send for MappedPinnedBuffer<T> {}
// SAFETY: shared access exposes only metadata, raw addresses, and `unsafe fn as_slice`.
unsafe impl<T: DeviceCopy + Sync> Sync for MappedPinnedBuffer<T> {}

impl<T: DeviceCopy> MappedPinnedBuffer<T> {
    /// Allocates `len` zeroed elements of `T` in cached (non-write-combined) page-locked host
    /// memory mapped into the device address space.
    pub fn zeroed(ctx: &Arc<Context>, len: usize) -> Result<Self, DriverError> {
        Self::alloc_with_flags(
            ctx,
            len,
            sys::CU_MEMHOSTALLOC_PORTABLE | sys::CU_MEMHOSTALLOC_DEVICEMAP,
        )
    }

    /// Allocates `len` zeroed elements of `T` in write-combined page-locked host memory mapped
    /// into the device address space (optimal for host-write / device-read ingress).
    pub fn zeroed_write_combined(ctx: &Arc<Context>, len: usize) -> Result<Self, DriverError> {
        Self::alloc_with_flags(
            ctx,
            len,
            sys::CU_MEMHOSTALLOC_PORTABLE
                | sys::CU_MEMHOSTALLOC_DEVICEMAP
                | sys::CU_MEMHOSTALLOC_WRITECOMBINED,
        )
    }

    fn alloc_with_flags(ctx: &Arc<Context>, len: usize, flags: u32) -> Result<Self, DriverError> {
        let layout = std::alloc::Layout::array::<T>(len).map_err(|_| invalid_value())?;
        let data_bytes = layout.size();
        if data_bytes == 0 || data_bytes > isize::MAX as usize {
            return Err(invalid_value());
        }
        let alloc_bytes = data_bytes
            .checked_add(layout.align() - 1)
            .filter(|&b| b <= isize::MAX as usize)
            .ok_or_else(invalid_value)?;
        ctx.bind_to_thread()?;
        let mut alloc_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: valid out-pointer and non-zero byte count on the bound context.
        unsafe { sys::cuMemHostAlloc(&mut alloc_ptr, alloc_bytes, flags) }.result()?;
        let mut base_device_ptr: sys::CUdeviceptr = 0;
        // SAFETY: `alloc_ptr` was allocated with `CU_MEMHOSTALLOC_DEVICEMAP` just above.
        let dev_res =
            unsafe { sys::cuMemHostGetDevicePointer_v2(&mut base_device_ptr, alloc_ptr, 0) }
                .result();
        if let Err(e) = dev_res {
            // SAFETY: free the just-allocated buffer and record any teardown error on `ctx`.
            ctx.record_err(unsafe { sys::cuMemFreeHost(alloc_ptr) }.result());
            return Err(e);
        }
        let align_offset = alloc_ptr.cast::<u8>().align_offset(layout.align());
        debug_assert!(align_offset < layout.align());
        // SAFETY: `alloc_bytes >= data_bytes + (align - 1)`, so adding `align_offset` stays in
        // bounds and yields a pointer aligned to `align_of::<T>()`.
        let ptr = unsafe { alloc_ptr.cast::<u8>().add(align_offset) }.cast::<T>();
        // SAFETY: `ptr` is aligned, exclusive, and valid for `len` elements of `T`.
        unsafe { std::ptr::write_bytes(ptr, 0, len) };
        let device_ptr = base_device_ptr + align_offset as u64;
        Ok(Self {
            alloc_ptr,
            ptr,
            len,
            device_ptr,
            ctx: ctx.clone(),
            freed: false,
        })
    }

    /// Device address corresponding to the mapped host memory.
    pub fn device_ptr(&self) -> sys::CUdeviceptr {
        self.device_ptr
    }

    /// Raw host pointer for low-level atomic/seqlock readers.
    pub fn as_ptr(&self) -> *const T {
        self.ptr
    }

    /// Raw mutable host pointer for low-level atomic/seqlock writers.
    pub fn as_mut_ptr(&mut self) -> *mut T {
        self.ptr
    }

    /// Number of elements.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether the buffer is empty (never: allocation requires `len > 0`).
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Host view of the mapped buffer.
    ///
    /// # Safety
    ///
    /// No device kernel may concurrently write to this memory without an explicit synchronization
    /// or lock-free seqlock protocol covering the accessed range.
    pub unsafe fn as_slice(&self) -> &[T] {
        // SAFETY: `ptr` is aligned and valid for `len` initialized `T: DeviceCopy` elements
        // (`<= isize::MAX` bytes); caller ensures no unsynchronized concurrent device writes.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    /// Mutable host view of the mapped buffer.
    ///
    /// # Safety
    ///
    /// No device kernel may concurrently read or write this memory for the lifetime of the slice.
    pub unsafe fn as_mut_slice(&mut self) -> &mut [T] {
        // SAFETY: exclusive `&mut self` borrow; caller ensures no concurrent device access.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }

    /// Frees the page-locked buffer (`cuMemFreeHost`), returning any driver error directly.
    ///
    /// Any device work referencing [`Self::device_ptr`] must have completed first.
    pub fn free(mut self) -> Result<(), DriverError> {
        self.ctx.bind_to_thread()?;
        self.freed = true;
        // SAFETY: `self.alloc_ptr` was allocated by `cuMemHostAlloc` and has not been freed yet.
        unsafe { sys::cuMemFreeHost(self.alloc_ptr) }.result()
    }
}

impl<T: DeviceCopy> Drop for MappedPinnedBuffer<T> {
    fn drop(&mut self) {
        if self.freed {
            return;
        }
        self.freed = true;
        let ptr = self.alloc_ptr;
        // SAFETY: `ptr` was allocated by `cuMemHostAlloc` and not freed by `free()`.
        teardown(&self.ctx, || unsafe { sys::cuMemFreeHost(ptr) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires CUDA GPU"]
    fn gpu_mapped_pinned_buffer_round_trip() {
        let ctx = Context::new(0).expect("CUDA context 0");
        let mut buf = MappedPinnedBuffer::<u32>::zeroed(&ctx, 16).expect("zeroed mapped pinned");
        assert_eq!(buf.len(), 16);
        assert!(!buf.is_empty());
        assert_ne!(buf.device_ptr(), 0);
        // SAFETY: no device work is touching this fresh buffer.
        let slice = unsafe { buf.as_mut_slice() };
        assert!(slice.iter().all(|&v| v == 0));
        slice[0] = 0xDEAD_BEEF;
        // SAFETY: no device work is touching this buffer.
        assert_eq!(unsafe { buf.as_slice() }[0], 0xDEAD_BEEF);
        buf.free().expect("explicit free");

        let wc = MappedPinnedBuffer::<f32>::zeroed_write_combined(&ctx, 8)
            .expect("write-combined mapped pinned");
        assert_ne!(wc.device_ptr(), 0);
        drop(wc);
    }
}
