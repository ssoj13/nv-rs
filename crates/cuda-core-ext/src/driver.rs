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
    if !sys::is_cuda_driver_available() {
        return Err(DriverError(sys::cudaError_enum_CUDA_ERROR_NOT_INITIALIZED));
    }
    let mut free: usize = 0;
    let mut total: usize = 0;
    // SAFETY: `free` and `total` are valid writable `usize` outputs; `cuMemGetInfo_v2`
    // queries the calling thread's current CUDA context and returns an error if unbound.
    unsafe { sys::cuMemGetInfo_v2(&mut free, &mut total) }.result()?;
    Ok((free, total))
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
