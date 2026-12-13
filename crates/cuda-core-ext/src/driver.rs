//! CUDA driver queries shared by hardware fingerprints, capacity planning and PTX caches.

use cuda_core::{DriverError, IntoResult, sys};

/// Returns the installed driver's supported CUDA version as `major * 1000 + minor * 10`.
///
/// This calls `cuDriverGetVersion` directly, without caching failures or loading the CUDA runtime.
pub fn version() -> Result<i32, DriverError> {
    let mut ver: i32 = 0;
    // SAFETY: `ver` is a valid writable `i32`; `cuDriverGetVersion` is thread-safe.
    unsafe { sys::cuDriverGetVersion(&mut ver) }.result()?;
    Ok(ver)
}

/// Returns (free, total) bytes for the CUDA context current on this thread.
///
/// Call [`cuda_core::Context::bind_to_thread`] first. The driver-level query does not create
/// a second context or select a device. An unbound thread receives a driver error.
pub fn current_memory_info() -> Result<(usize, usize), DriverError> {
    // Check the primary loader before invoking cudarc, whose loader panics on a missing driver.
    if !sys::is_cuda_driver_available() {
        return Err(DriverError(sys::cudaError_enum_CUDA_ERROR_NOT_INITIALIZED));
    }
    cudarc::driver::result::mem_get_info().map_err(|e| DriverError(e.0 as sys::CUresult))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a CUDA device"]
    fn memory_query_uses_the_calling_threads_context() {
        let ctx = cuda_core::Context::new(0).unwrap();
        let installed = version().unwrap();
        assert!(installed > 0);
        let (_, total) = current_memory_info().unwrap();
        assert!(total > 0);

        std::thread::spawn(move || {
            assert_eq!(
                current_memory_info(),
                Err(DriverError(sys::cudaError_enum_CUDA_ERROR_INVALID_CONTEXT))
            );
            ctx.bind_to_thread().unwrap();
            let (free, bound_total) = current_memory_info().unwrap();
            assert_eq!(bound_total, total);
            assert!(free <= bound_total);
            assert_eq!(version().unwrap(), installed);
        })
        .join()
        .unwrap();
    }
}
