#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileHandleRegister(
    fh: *mut CUfileHandle_t,
    descr: *mut CUfileDescr_t,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileHandleRegister {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(fh, descr) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe fn cuFileHandleDeregister(
    fh: CUfileHandle_t,
) -> ::core::result::Result<(), nv_loader::CallError> {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileHandleDeregister {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)(fh) };
                    ::core::result::Result::Ok(())
                }
                Err(__nv_error) => {
                    ::core::result::Result::Err(
                        nv_loader::CallError::symbol(
                            "cufile",
                            stringify!(cuFileHandleDeregister),
                            Some(__nv_error),
                        ),
                    )
                }
            }
        }
        Err(__nv_error) => {
            ::core::result::Result::Err(nv_loader::CallError::Load(__nv_error))
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileBufRegister(
    bufPtr_base: *const ::std::os::raw::c_void,
    length: usize,
    flags: ::std::os::raw::c_int,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileBufRegister {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(bufPtr_base, length, flags) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileBufDeregister(
    bufPtr_base: *const ::std::os::raw::c_void,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileBufDeregister {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(bufPtr_base) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe fn cuFileRead(
    fh: CUfileHandle_t,
    bufPtr_base: *mut ::std::os::raw::c_void,
    size: usize,
    file_offset: off_t,
    bufPtr_offset: off_t,
) -> ::core::result::Result<isize, nv_loader::CallError> {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileRead {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    ::core::result::Result::Ok(unsafe {
                        (*__nv_fn)(fh, bufPtr_base, size, file_offset, bufPtr_offset)
                    })
                }
                Err(__nv_error) => {
                    ::core::result::Result::Err(
                        nv_loader::CallError::symbol(
                            "cufile",
                            stringify!(cuFileRead),
                            Some(__nv_error),
                        ),
                    )
                }
            }
        }
        Err(__nv_error) => {
            ::core::result::Result::Err(nv_loader::CallError::Load(__nv_error))
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe fn cuFileWrite(
    fh: CUfileHandle_t,
    bufPtr_base: *const ::std::os::raw::c_void,
    size: usize,
    file_offset: off_t,
    bufPtr_offset: off_t,
) -> ::core::result::Result<isize, nv_loader::CallError> {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileWrite {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    ::core::result::Result::Ok(unsafe {
                        (*__nv_fn)(fh, bufPtr_base, size, file_offset, bufPtr_offset)
                    })
                }
                Err(__nv_error) => {
                    ::core::result::Result::Err(
                        nv_loader::CallError::symbol(
                            "cufile",
                            stringify!(cuFileWrite),
                            Some(__nv_error),
                        ),
                    )
                }
            }
        }
        Err(__nv_error) => {
            ::core::result::Result::Err(nv_loader::CallError::Load(__nv_error))
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileDriverOpen() -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileDriverOpen {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)() }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileDriverClose() -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileDriverClose {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)() }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileDriverClose_v2() -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileDriverClose_v2 {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)() }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe fn cuFileUseCount() -> ::core::result::Result<
    ::std::os::raw::c_long,
    nv_loader::CallError,
> {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileUseCount {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => ::core::result::Result::Ok(unsafe { (*__nv_fn)() }),
                Err(__nv_error) => {
                    ::core::result::Result::Err(
                        nv_loader::CallError::symbol(
                            "cufile",
                            stringify!(cuFileUseCount),
                            Some(__nv_error),
                        ),
                    )
                }
            }
        }
        Err(__nv_error) => {
            ::core::result::Result::Err(nv_loader::CallError::Load(__nv_error))
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileDriverGetProperties(
    props: *mut CUfileDrvProps_t,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileDriverGetProperties {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(props) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileDriverSetPollMode(
    poll: bool,
    poll_threshold_size: usize,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileDriverSetPollMode {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(poll, poll_threshold_size) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileDriverSetMaxDirectIOSize(
    max_direct_io_size: usize,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileDriverSetMaxDirectIOSize {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(max_direct_io_size) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileDriverSetMaxCacheSize(
    max_cache_size: usize,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileDriverSetMaxCacheSize {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(max_cache_size) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileDriverSetMaxPinnedMemSize(
    max_pinned_size: usize,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileDriverSetMaxPinnedMemSize {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(max_pinned_size) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileBatchIOSetUp(
    batch_idp: *mut CUfileBatchHandle_t,
    nr: ::std::os::raw::c_uint,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileBatchIOSetUp {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(batch_idp, nr) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileBatchIOSubmit(
    batch_idp: CUfileBatchHandle_t,
    nr: ::std::os::raw::c_uint,
    iocbp: *mut CUfileIOParams_t,
    flags: ::std::os::raw::c_uint,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileBatchIOSubmit {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(batch_idp, nr, iocbp, flags) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileBatchIOGetStatus(
    batch_idp: CUfileBatchHandle_t,
    min_nr: ::std::os::raw::c_uint,
    nr: *mut ::std::os::raw::c_uint,
    iocbp: *mut CUfileIOEvents_t,
    timeout: *mut timespec,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileBatchIOGetStatus {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)(batch_idp, min_nr, nr, iocbp, timeout) }
                }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileBatchIOCancel(
    batch_idp: CUfileBatchHandle_t,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileBatchIOCancel {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(batch_idp) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe fn cuFileBatchIODestroy(
    batch_idp: CUfileBatchHandle_t,
) -> ::core::result::Result<(), nv_loader::CallError> {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileBatchIODestroy {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)(batch_idp) };
                    ::core::result::Result::Ok(())
                }
                Err(__nv_error) => {
                    ::core::result::Result::Err(
                        nv_loader::CallError::symbol(
                            "cufile",
                            stringify!(cuFileBatchIODestroy),
                            Some(__nv_error),
                        ),
                    )
                }
            }
        }
        Err(__nv_error) => {
            ::core::result::Result::Err(nv_loader::CallError::Load(__nv_error))
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileReadAsync(
    fh: CUfileHandle_t,
    bufPtr_base: *mut ::std::os::raw::c_void,
    size_p: *mut usize,
    file_offset_p: *mut off_t,
    bufPtr_offset_p: *mut off_t,
    bytes_read_p: *mut isize,
    stream: CUstream,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileReadAsync {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            fh,
                            bufPtr_base,
                            size_p,
                            file_offset_p,
                            bufPtr_offset_p,
                            bytes_read_p,
                            stream,
                        )
                    }
                }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileWriteAsync(
    fh: CUfileHandle_t,
    bufPtr_base: *mut ::std::os::raw::c_void,
    size_p: *mut usize,
    file_offset_p: *mut off_t,
    bufPtr_offset_p: *mut off_t,
    bytes_written_p: *mut isize,
    stream: CUstream,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileWriteAsync {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            fh,
                            bufPtr_base,
                            size_p,
                            file_offset_p,
                            bufPtr_offset_p,
                            bytes_written_p,
                            stream,
                        )
                    }
                }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileStreamRegister(
    stream: CUstream,
    flags: ::std::os::raw::c_uint,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileStreamRegister {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(stream, flags) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileStreamDeregister(stream: CUstream) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileStreamDeregister {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(stream) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileGetVersion(
    version: *mut ::std::os::raw::c_int,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileGetVersion {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(version) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileExportPCIeTopology(
    filename: *const ::std::os::raw::c_char,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileExportPCIeTopology {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(filename) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileGetParameterSizeT(
    param: CUFileSizeTConfigParameter_t,
    value: *mut usize,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileGetParameterSizeT {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(param, value) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileGetParameterBool(
    param: CUFileBoolConfigParameter_t,
    value: *mut bool,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileGetParameterBool {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(param, value) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileGetParameterString(
    param: CUFileStringConfigParameter_t,
    desc_str: *mut ::std::os::raw::c_char,
    len: ::std::os::raw::c_int,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileGetParameterString {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(param, desc_str, len) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileGetParameterMinMaxValue(
    param: CUFileSizeTConfigParameter_t,
    min_value: *mut usize,
    max_value: *mut usize,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileGetParameterMinMaxValue {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(param, min_value, max_value) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileSetParameterSizeT(
    param: CUFileSizeTConfigParameter_t,
    value: usize,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileSetParameterSizeT {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(param, value) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileSetParameterBool(
    param: CUFileBoolConfigParameter_t,
    value: bool,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileSetParameterBool {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(param, value) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileSetParameterString(
    param: CUFileStringConfigParameter_t,
    desc_str: *const ::std::os::raw::c_char,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileSetParameterString {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(param, desc_str) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileSetStatsLevel(
    level: ::std::os::raw::c_int,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileSetStatsLevel {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(level) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileGetStatsLevel(
    level: *mut ::std::os::raw::c_int,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileGetStatsLevel {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(level) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileStatsStart() -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileStatsStart {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)() }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileStatsStop() -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileStatsStop {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)() }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileStatsReset() -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileStatsReset {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)() }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileGetStatsL1(
    stats: *mut CUfileStatsLevel1_t,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileGetStatsL1 {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(stats) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileGetStatsL2(
    stats: *mut CUfileStatsLevel2_t,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileGetStatsL2 {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(stats) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileGetStatsL3(
    stats: *mut CUfileStatsLevel3_t,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileGetStatsL3 {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(stats) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileGetBARSizeInKB(
    gpuIndex: ::std::os::raw::c_int,
    barSize: *mut usize,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileGetBARSizeInKB {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(gpuIndex, barSize) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileSetParameterPosixPoolSlabArray(
    size_values: *const usize,
    count_values: *const usize,
    len: ::std::os::raw::c_int,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileSetParameterPosixPoolSlabArray {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(size_values, count_values, len) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileGetParameterPosixPoolSlabArray(
    size_values: *mut usize,
    count_values: *mut usize,
    len: ::std::os::raw::c_int,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileGetParameterPosixPoolSlabArray {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(size_values, count_values, len) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileSetParameterGpuBounceBufferSlabArray(
    size_values: *const usize,
    count_values: *const usize,
    len: ::std::os::raw::c_int,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileSetParameterGpuBounceBufferSlabArray {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(size_values, count_values, len) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileGetParameterGpuBounceBufferSlabArray(
    size_values: *mut usize,
    count_values: *mut usize,
    len: ::std::os::raw::c_int,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileGetParameterGpuBounceBufferSlabArray {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(size_values, count_values, len) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileDriverGetP2PFlags(
    status_flag: CUfileDriverStatusFlags_t,
    p2p_flags: *mut CUfileP2PFlags_t,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileDriverGetP2PFlags {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(status_flag, p2p_flags) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn cuFileDriverSetP2PFlags(
    status_flag: CUfileDriverStatusFlags_t,
    p2p_flags: CUfileP2PFlags_t,
) -> CUfileError_t {
    match cufile_api() {
        Ok(__nv_api) => {
            match &__nv_api.cuFileDriverSetP2PFlags {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(status_flag, p2p_flags) }
                Err(__nv_error) => {
                    CUfileError_t {
                        err: CUfileOpError_CU_FILE_PLATFORM_NOT_SUPPORTED,
                        cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
                    }
                }
            }
        }
        Err(__nv_error) => {
            CUfileError_t {
                err: CUfileOpError_CU_FILE_DRIVER_NOT_INITIALIZED,
                cu_err: cuda_bindings::cudaError_enum_CUDA_SUCCESS,
            }
        }
    }
}
