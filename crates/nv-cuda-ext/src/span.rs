//! Unified CUDA device memory span contracts shared across wrapper crates.
//!
//! **What.**
//! - [`DeviceSpan`] — read-only CUDA device memory span (`context`, `cu_deviceptr`, `num_bytes`).
//! - [`DeviceSpanMut`] — exclusively owned, writable CUDA device memory span extending
//!   [`DeviceSpan`].
//!
//! **Why.** Wrapper crates (`cudnn`, `nccl`, `cufile`) previously each declared their own sealed
//! copy of `DeviceSpan` / `DeviceSpanMut` with identical pointer/extent/context invariants.
//! Consolidating them here gives every wrapper a single source of truth so buffers and wrapper
//! types (such as `cufile::RegisteredBuffer<B>`) compose across crate boundaries while still
//! preventing safe downstream code from fabricating arbitrary device addresses.
//!
//! **Used by** `cudnn`, `nccl`, and `cufile` (all re-export `DeviceSpan`, and `cufile` also
//! re-exports `DeviceSpanMut` and implements both for `RegisteredBuffer<B>`).

use std::sync::Arc;

use cuda_core::{Context, DeviceBuffer, DeviceBufferView, RawDeviceBuffer};

/// Read-only CUDA device memory span accepted by native wrapper operations (`DeviceBuffer<T>`,
/// `DeviceBufferView<'_, T>`, `&T`, `&mut T`, `Arc<T>`, and vetted wrapper types such as
/// `cufile::RegisteredBuffer<B>`).
///
/// # Safety
/// Implementors MUST uphold all of the following invariants:
/// - **Allocation validity**: [`cu_deviceptr`](DeviceSpan::cu_deviceptr) points to a genuinely
///   allocated CUDA device memory region in [`context`](DeviceSpan::context) (or `0` only when
///   `num_bytes() == 0`).
/// - **Extent bounds**: The allocation contains at least [`num_bytes`](DeviceSpan::num_bytes)
///   contiguous, allocated bytes accessible to CUDA operations.
/// - **Lifetime**: The allocation remains alive and stationary for as long as `&self` is borrowed.
/// - **Context association**: [`context`](DeviceSpan::context) is the exact CUDA [`Context`] that
///   owns the allocation.
///
/// Safe downstream code cannot fabricate untrusted device spans with arbitrary addresses or lengths:
/// ```compile_fail
/// struct FabricatedSpan;
/// impl nv_cuda_ext::DeviceSpan for FabricatedSpan {
///     fn context(&self) -> &std::sync::Arc<cuda_core::Context> { unimplemented!() }
///     fn cu_deviceptr(&self) -> cuda_bindings::CUdeviceptr { 0xdeadbeef }
///     fn num_bytes(&self) -> usize { 1024 * 1024 }
/// }
/// ```
pub unsafe trait DeviceSpan {
    /// Owning CUDA context.
    fn context(&self) -> &Arc<Context>;
    /// Base CUDA device pointer.
    fn cu_deviceptr(&self) -> cuda_bindings::CUdeviceptr;
    /// Extent of the device memory region in bytes.
    fn num_bytes(&self) -> usize;
    /// Underlying `cuda-core` allocation handle when backed by a `DeviceBuffer` or
    /// `DeviceBufferView`, enabling completion leases ([`crate::lease::enqueue_leased`])
    /// and exclusive write leases.
    fn raw_storage(&self) -> Option<&RawDeviceBuffer> {
        None
    }
}

/// Exclusively owned, writable CUDA device memory span (`DeviceBuffer<T>`, `&mut` of a mutable
/// span, or vetted exclusive wrappers such as `cufile::RegisteredBuffer<B>`).
///
/// # Safety
/// Implementors MUST uphold [`DeviceSpan`] AND guarantee exclusive write access to the byte range
/// `cu_deviceptr()..cu_deviceptr() + num_bytes()`. Shared handles are deliberately excluded: a
/// `DeviceBufferView` borrows its parent through `&` and an [`Arc`] can be cloned, so DMA or
/// kernel writes through either could race with concurrent readers invisible to `cuda-core`.
///
/// ```compile_fail
/// fn assert_mut<T: nv_cuda_ext::DeviceSpanMut>() {}
/// assert_mut::<cuda_core::DeviceBufferView<'static, u8>>();
/// ```
///
/// ```compile_fail
/// fn assert_mut<T: nv_cuda_ext::DeviceSpanMut>() {}
/// assert_mut::<std::sync::Arc<cuda_core::DeviceBuffer<u8>>>();
/// ```
///
/// ```compile_fail
/// fn assert_mut<T: nv_cuda_ext::DeviceSpanMut>() {}
/// assert_mut::<&cuda_core::DeviceBuffer<u8>>();
/// ```
///
/// Safe downstream code cannot fabricate untrusted mutable device spans:
/// ```compile_fail
/// struct FabricatedSpanMut;
/// impl nv_cuda_ext::DeviceSpan for FabricatedSpanMut {
///     fn context(&self) -> &std::sync::Arc<cuda_core::Context> { unimplemented!() }
///     fn cu_deviceptr(&self) -> cuda_bindings::CUdeviceptr { 0xdeadbeef }
///     fn num_bytes(&self) -> usize { 1024 * 1024 }
/// }
/// impl nv_cuda_ext::DeviceSpanMut for FabricatedSpanMut {}
/// ```
pub unsafe trait DeviceSpanMut: DeviceSpan {}

// SAFETY: `DeviceBuffer<T>` owns a valid, stationary CUDA allocation of `num_bytes()` bytes in
// `context()` for its lifetime.
unsafe impl<T> DeviceSpan for DeviceBuffer<T> {
    fn context(&self) -> &Arc<Context> {
        DeviceBuffer::context(self)
    }

    fn cu_deviceptr(&self) -> cuda_bindings::CUdeviceptr {
        DeviceBuffer::cu_deviceptr(self)
    }

    fn num_bytes(&self) -> usize {
        DeviceBuffer::num_bytes(self)
    }

    fn raw_storage(&self) -> Option<&RawDeviceBuffer> {
        Some(DeviceBuffer::storage(self))
    }
}

// SAFETY: `DeviceBuffer<T>` exclusively owns its device allocation.
unsafe impl<T> DeviceSpanMut for DeviceBuffer<T> {}

// SAFETY: `DeviceBufferView<'_, T>` borrows a valid, stationary CUDA allocation of `num_bytes()`
// bytes in `context()` for the view's lifetime.
unsafe impl<T> DeviceSpan for DeviceBufferView<'_, T> {
    fn context(&self) -> &Arc<Context> {
        DeviceBufferView::context(self)
    }

    fn cu_deviceptr(&self) -> cuda_bindings::CUdeviceptr {
        DeviceBufferView::cu_deviceptr(self)
    }

    fn num_bytes(&self) -> usize {
        DeviceBufferView::num_bytes(self)
    }

    fn raw_storage(&self) -> Option<&RawDeviceBuffer> {
        Some(DeviceBufferView::storage(self))
    }
}

// SAFETY: Delegates directly to `T: DeviceSpan`.
unsafe impl<T: DeviceSpan + ?Sized> DeviceSpan for &T {
    fn context(&self) -> &Arc<Context> {
        (**self).context()
    }

    fn cu_deviceptr(&self) -> cuda_bindings::CUdeviceptr {
        (**self).cu_deviceptr()
    }

    fn num_bytes(&self) -> usize {
        (**self).num_bytes()
    }

    fn raw_storage(&self) -> Option<&RawDeviceBuffer> {
        (**self).raw_storage()
    }
}

// SAFETY: Delegates directly to `T: DeviceSpan`.
unsafe impl<T: DeviceSpan + ?Sized> DeviceSpan for &mut T {
    fn context(&self) -> &Arc<Context> {
        (**self).context()
    }

    fn cu_deviceptr(&self) -> cuda_bindings::CUdeviceptr {
        (**self).cu_deviceptr()
    }

    fn num_bytes(&self) -> usize {
        (**self).num_bytes()
    }

    fn raw_storage(&self) -> Option<&RawDeviceBuffer> {
        (**self).raw_storage()
    }
}

// SAFETY: `&mut T` preserves exclusive write access when `T: DeviceSpanMut`.
unsafe impl<T: DeviceSpanMut + ?Sized> DeviceSpanMut for &mut T {}

// SAFETY: Delegates directly to `T: DeviceSpan` while `Arc` keeps `T` alive.
unsafe impl<T: DeviceSpan + ?Sized> DeviceSpan for Arc<T> {
    fn context(&self) -> &Arc<Context> {
        (**self).context()
    }

    fn cu_deviceptr(&self) -> cuda_bindings::CUdeviceptr {
        (**self).cu_deviceptr()
    }

    fn num_bytes(&self) -> usize {
        (**self).num_bytes()
    }

    fn raw_storage(&self) -> Option<&RawDeviceBuffer> {
        (**self).raw_storage()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn span_trait_implementations_compile() {
        fn assert_span<T: DeviceSpan>() {}
        fn assert_span_mut<T: DeviceSpanMut>() {}

        assert_span::<DeviceBuffer<u8>>();
        assert_span::<DeviceBuffer<f32>>();
        assert_span::<DeviceBufferView<'_, u8>>();
        assert_span::<&DeviceBuffer<u8>>();
        assert_span::<&mut DeviceBuffer<u8>>();
        assert_span::<Arc<DeviceBuffer<u8>>>();

        assert_span_mut::<DeviceBuffer<u8>>();
        assert_span_mut::<&mut DeviceBuffer<u8>>();
    }
}
