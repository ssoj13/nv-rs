//! Host memory the GPU can reach: page-locking memory the caller already owns, and managed
//! (unified) memory.
//!
//! **What.** [`HostRegistration`] page-locks a borrowed slice (`cuMemHostRegister`) for the length
//! of the borrow, optionally mapping it into the device address space; [`ManagedBuffer`] owns
//! `cuMemAllocManaged` memory readable from host and device.
//! **Why.** `cuda-core`'s pinned buffers allocate their own memory; decoders and file readers
//! (ffmpeg-rs, exr-rs) hand over buffers they already own, which registration pins in place.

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
        self.registered = false;
        self.ctx.bind_to_thread()?;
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
