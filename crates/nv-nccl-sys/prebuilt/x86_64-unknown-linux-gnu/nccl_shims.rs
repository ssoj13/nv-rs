#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclMemAlloc(
    ptr: *mut *mut ::std::os::raw::c_void,
    size: usize,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclMemAlloc {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(ptr, size) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclMemAlloc(
    ptr: *mut *mut ::std::os::raw::c_void,
    size: usize,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclMemAlloc {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(ptr, size) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclMemFree(ptr: *mut ::std::os::raw::c_void) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclMemFree {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(ptr) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclMemFree(ptr: *mut ::std::os::raw::c_void) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclMemFree {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(ptr) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclGetVersion(
    version: *mut ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclGetVersion {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(version) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclGetVersion(
    version: *mut ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclGetVersion {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(version) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclGetUniqueId(uniqueId: *mut ncclUniqueId) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclGetUniqueId {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(uniqueId) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclGetUniqueId(uniqueId: *mut ncclUniqueId) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclGetUniqueId {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(uniqueId) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommInitRankConfig(
    comm: *mut ncclComm_t,
    nranks: ::std::os::raw::c_int,
    commId: ncclUniqueId,
    rank: ::std::os::raw::c_int,
    config: *mut ncclConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommInitRankConfig {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, nranks, commId, rank, config) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommInitRankConfig(
    comm: *mut ncclComm_t,
    nranks: ::std::os::raw::c_int,
    commId: ncclUniqueId,
    rank: ::std::os::raw::c_int,
    config: *mut ncclConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommInitRankConfig {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, nranks, commId, rank, config) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommInitRank(
    comm: *mut ncclComm_t,
    nranks: ::std::os::raw::c_int,
    commId: ncclUniqueId,
    rank: ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommInitRank {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, nranks, commId, rank) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommInitRank(
    comm: *mut ncclComm_t,
    nranks: ::std::os::raw::c_int,
    commId: ncclUniqueId,
    rank: ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommInitRank {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, nranks, commId, rank) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommInitAll(
    comm: *mut ncclComm_t,
    ndev: ::std::os::raw::c_int,
    devlist: *const ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommInitAll {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, ndev, devlist) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommInitAll(
    comm: *mut ncclComm_t,
    ndev: ::std::os::raw::c_int,
    devlist: *const ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommInitAll {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, ndev, devlist) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommFinalize(comm: ncclComm_t) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommFinalize {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommFinalize(comm: ncclComm_t) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommFinalize {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommDestroy(comm: ncclComm_t) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommDestroy {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommDestroy(comm: ncclComm_t) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommDestroy {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommAbort(comm: ncclComm_t) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommAbort {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommAbort(comm: ncclComm_t) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommAbort {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommRevoke(
    comm: ncclComm_t,
    revokeFlags: ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommRevoke {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, revokeFlags) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommRevoke(
    comm: ncclComm_t,
    revokeFlags: ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommRevoke {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, revokeFlags) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommSplit(
    comm: ncclComm_t,
    color: ::std::os::raw::c_int,
    key: ::std::os::raw::c_int,
    newcomm: *mut ncclComm_t,
    config: *mut ncclConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommSplit {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, color, key, newcomm, config) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommSplit(
    comm: ncclComm_t,
    color: ::std::os::raw::c_int,
    key: ::std::os::raw::c_int,
    newcomm: *mut ncclComm_t,
    config: *mut ncclConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommSplit {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, color, key, newcomm, config) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommShrink(
    comm: ncclComm_t,
    excludeRanksList: *mut ::std::os::raw::c_int,
    excludeRanksCount: ::std::os::raw::c_int,
    newcomm: *mut ncclComm_t,
    config: *mut ncclConfig_t,
    shrinkFlags: ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommShrink {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            comm,
                            excludeRanksList,
                            excludeRanksCount,
                            newcomm,
                            config,
                            shrinkFlags,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommShrink(
    comm: ncclComm_t,
    excludeRanksList: *mut ::std::os::raw::c_int,
    excludeRanksCount: ::std::os::raw::c_int,
    newcomm: *mut ncclComm_t,
    config: *mut ncclConfig_t,
    shrinkFlags: ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommShrink {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            comm,
                            excludeRanksList,
                            excludeRanksCount,
                            newcomm,
                            config,
                            shrinkFlags,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommGetUniqueId(
    comm: ncclComm_t,
    uniqueId: *mut ncclUniqueId,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommGetUniqueId {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, uniqueId) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommGetUniqueId(
    comm: ncclComm_t,
    uniqueId: *mut ncclUniqueId,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommGetUniqueId {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, uniqueId) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommGrow(
    comm: ncclComm_t,
    nRanks: ::std::os::raw::c_int,
    uniqueId: *const ncclUniqueId,
    rank: ::std::os::raw::c_int,
    newcomm: *mut ncclComm_t,
    config: *mut ncclConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommGrow {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)(comm, nRanks, uniqueId, rank, newcomm, config) }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommGrow(
    comm: ncclComm_t,
    nRanks: ::std::os::raw::c_int,
    uniqueId: *const ncclUniqueId,
    rank: ::std::os::raw::c_int,
    newcomm: *mut ncclComm_t,
    config: *mut ncclConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommGrow {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)(comm, nRanks, uniqueId, rank, newcomm, config) }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommInitRankScalable(
    newcomm: *mut ncclComm_t,
    nranks: ::std::os::raw::c_int,
    myrank: ::std::os::raw::c_int,
    nId: ::std::os::raw::c_int,
    commIds: *mut ncclUniqueId,
    config: *mut ncclConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommInitRankScalable {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)(newcomm, nranks, myrank, nId, commIds, config) }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommInitRankScalable(
    newcomm: *mut ncclComm_t,
    nranks: ::std::os::raw::c_int,
    myrank: ::std::os::raw::c_int,
    nId: ::std::os::raw::c_int,
    commIds: *mut ncclUniqueId,
    config: *mut ncclConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommInitRankScalable {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)(newcomm, nranks, myrank, nId, commIds, config) }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclGetErrorString(
    result: ncclResult_t,
) -> *const ::std::os::raw::c_char {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclGetErrorString {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(result) }
                Err(__nv_error) => ::core::ptr::null(),
            }
        }
        Err(__nv_error) => ::core::ptr::null(),
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclGetErrorString(
    result: ncclResult_t,
) -> *const ::std::os::raw::c_char {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclGetErrorString {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(result) }
                Err(__nv_error) => ::core::ptr::null(),
            }
        }
        Err(__nv_error) => ::core::ptr::null(),
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclGetLastError(
    comm: ncclComm_t,
) -> *const ::std::os::raw::c_char {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclGetLastError {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm) }
                Err(__nv_error) => ::core::ptr::null(),
            }
        }
        Err(__nv_error) => ::core::ptr::null(),
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclGetLastError(
    comm: ncclComm_t,
) -> *const ::std::os::raw::c_char {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclGetLastError {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm) }
                Err(__nv_error) => ::core::ptr::null(),
            }
        }
        Err(__nv_error) => ::core::ptr::null(),
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe fn ncclResetDebugInit() -> ::core::result::Result<(), nv_loader::CallError> {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclResetDebugInit {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)() };
                    ::core::result::Result::Ok(())
                }
                Err(__nv_error) => {
                    ::core::result::Result::Err(
                        nv_loader::CallError::symbol(
                            "nccl",
                            stringify!(ncclResetDebugInit),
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
pub unsafe fn pncclResetDebugInit() -> ::core::result::Result<(), nv_loader::CallError> {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclResetDebugInit {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)() };
                    ::core::result::Result::Ok(())
                }
                Err(__nv_error) => {
                    ::core::result::Result::Err(
                        nv_loader::CallError::symbol(
                            "nccl",
                            stringify!(pncclResetDebugInit),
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
pub unsafe extern "C" fn ncclCommGetAsyncError(
    comm: ncclComm_t,
    asyncError: *mut ncclResult_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommGetAsyncError {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, asyncError) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommGetAsyncError(
    comm: ncclComm_t,
    asyncError: *mut ncclResult_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommGetAsyncError {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, asyncError) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommCount(
    comm: ncclComm_t,
    count: *mut ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommCount {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, count) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommCount(
    comm: ncclComm_t,
    count: *mut ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommCount {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, count) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommCuDevice(
    comm: ncclComm_t,
    device: *mut ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommCuDevice {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, device) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommCuDevice(
    comm: ncclComm_t,
    device: *mut ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommCuDevice {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, device) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommUserRank(
    comm: ncclComm_t,
    rank: *mut ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommUserRank {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, rank) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommUserRank(
    comm: ncclComm_t,
    rank: *mut ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommUserRank {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, rank) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommRegister(
    comm: ncclComm_t,
    buff: *mut ::std::os::raw::c_void,
    size: usize,
    handle: *mut *mut ::std::os::raw::c_void,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommRegister {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, buff, size, handle) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommRegister(
    comm: ncclComm_t,
    buff: *mut ::std::os::raw::c_void,
    size: usize,
    handle: *mut *mut ::std::os::raw::c_void,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommRegister {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, buff, size, handle) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommDeregister(
    comm: ncclComm_t,
    handle: *mut ::std::os::raw::c_void,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommDeregister {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, handle) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommDeregister(
    comm: ncclComm_t,
    handle: *mut ::std::os::raw::c_void,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommDeregister {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, handle) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommSuspend(
    comm: ncclComm_t,
    flags: ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommSuspend {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, flags) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommSuspend(
    comm: ncclComm_t,
    flags: ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommSuspend {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, flags) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommResume(comm: ncclComm_t) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommResume {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommResume(comm: ncclComm_t) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommResume {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommMemStats(
    comm: ncclComm_t,
    stat: ncclCommMemStat_t,
    value: *mut u64,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommMemStats {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, stat, value) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommMemStats(
    comm: ncclComm_t,
    stat: ncclCommMemStat_t,
    value: *mut u64,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommMemStats {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, stat, value) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommWindowRegister(
    comm: ncclComm_t,
    buff: *mut ::std::os::raw::c_void,
    size: usize,
    win: *mut ncclWindow_t,
    winFlags: ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommWindowRegister {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, buff, size, win, winFlags) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommWindowRegister(
    comm: ncclComm_t,
    buff: *mut ::std::os::raw::c_void,
    size: usize,
    win: *mut ncclWindow_t,
    winFlags: ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommWindowRegister {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, buff, size, win, winFlags) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCommWindowDeregister(
    comm: ncclComm_t,
    win: ncclWindow_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommWindowDeregister {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, win) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclCommWindowDeregister(
    comm: ncclComm_t,
    win: ncclWindow_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclCommWindowDeregister {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, win) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclWinGetUserPtr(
    comm: ncclComm_t,
    win: ncclWindow_t,
    outUserPtr: *mut *mut ::std::os::raw::c_void,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclWinGetUserPtr {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, win, outUserPtr) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclWinGetUserPtr(
    comm: ncclComm_t,
    win: ncclWindow_t,
    outUserPtr: *mut *mut ::std::os::raw::c_void,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclWinGetUserPtr {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, win, outUserPtr) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclRedOpCreatePreMulSum(
    op: *mut ncclRedOp_t,
    scalar: *mut ::std::os::raw::c_void,
    datatype: ncclDataType_t,
    residence: ncclScalarResidence_t,
    comm: ncclComm_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclRedOpCreatePreMulSum {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)(op, scalar, datatype, residence, comm) }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclRedOpCreatePreMulSum(
    op: *mut ncclRedOp_t,
    scalar: *mut ::std::os::raw::c_void,
    datatype: ncclDataType_t,
    residence: ncclScalarResidence_t,
    comm: ncclComm_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclRedOpCreatePreMulSum {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)(op, scalar, datatype, residence, comm) }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclRedOpDestroy(
    op: ncclRedOp_t,
    comm: ncclComm_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclRedOpDestroy {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(op, comm) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclRedOpDestroy(
    op: ncclRedOp_t,
    comm: ncclComm_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclRedOpDestroy {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(op, comm) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclReduce(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    op: ncclRedOp_t,
    root: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclReduce {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            count,
                            datatype,
                            op,
                            root,
                            comm,
                            stream,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclReduce(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    op: ncclRedOp_t,
    root: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclReduce {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            count,
                            datatype,
                            op,
                            root,
                            comm,
                            stream,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclBcast(
    buff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    root: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclBcast {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)(buff, count, datatype, root, comm, stream) }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclBcast(
    buff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    root: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclBcast {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)(buff, count, datatype, root, comm, stream) }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclBroadcast(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    root: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclBroadcast {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            count,
                            datatype,
                            root,
                            comm,
                            stream,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclBroadcast(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    root: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclBroadcast {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            count,
                            datatype,
                            root,
                            comm,
                            stream,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclAllReduce(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    op: ncclRedOp_t,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclAllReduce {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(sendbuff, recvbuff, count, datatype, op, comm, stream)
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclAllReduce(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    op: ncclRedOp_t,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclAllReduce {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(sendbuff, recvbuff, count, datatype, op, comm, stream)
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclReduceScatter(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    recvcount: usize,
    datatype: ncclDataType_t,
    op: ncclRedOp_t,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclReduceScatter {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            recvcount,
                            datatype,
                            op,
                            comm,
                            stream,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclReduceScatter(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    recvcount: usize,
    datatype: ncclDataType_t,
    op: ncclRedOp_t,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclReduceScatter {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            recvcount,
                            datatype,
                            op,
                            comm,
                            stream,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclAllGather(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    sendcount: usize,
    datatype: ncclDataType_t,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclAllGather {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(sendbuff, recvbuff, sendcount, datatype, comm, stream)
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclAllGather(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    sendcount: usize,
    datatype: ncclDataType_t,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclAllGather {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(sendbuff, recvbuff, sendcount, datatype, comm, stream)
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclAlltoAll(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclAlltoAll {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(sendbuff, recvbuff, count, datatype, comm, stream)
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclAlltoAll(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclAlltoAll {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(sendbuff, recvbuff, count, datatype, comm, stream)
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclGather(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    root: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclGather {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            count,
                            datatype,
                            root,
                            comm,
                            stream,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclGather(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    root: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclGather {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            count,
                            datatype,
                            root,
                            comm,
                            stream,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclScatter(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    root: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclScatter {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            count,
                            datatype,
                            root,
                            comm,
                            stream,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclScatter(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    root: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclScatter {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            count,
                            datatype,
                            root,
                            comm,
                            stream,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclAllReduceConfig(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    op: ncclRedOp_t,
    comm: ncclComm_t,
    stream: cudaStream_t,
    config: *const ncclCollConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclAllReduceConfig {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            count,
                            datatype,
                            op,
                            comm,
                            stream,
                            config,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclAllReduceConfig(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    op: ncclRedOp_t,
    comm: ncclComm_t,
    stream: cudaStream_t,
    config: *const ncclCollConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclAllReduceConfig {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            count,
                            datatype,
                            op,
                            comm,
                            stream,
                            config,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclBroadcastConfig(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    root: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
    config: *const ncclCollConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclBroadcastConfig {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            count,
                            datatype,
                            root,
                            comm,
                            stream,
                            config,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclBroadcastConfig(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    root: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
    config: *const ncclCollConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclBroadcastConfig {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            count,
                            datatype,
                            root,
                            comm,
                            stream,
                            config,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclReduceConfig(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    op: ncclRedOp_t,
    root: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
    config: *const ncclCollConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclReduceConfig {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            count,
                            datatype,
                            op,
                            root,
                            comm,
                            stream,
                            config,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclReduceConfig(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    op: ncclRedOp_t,
    root: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
    config: *const ncclCollConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclReduceConfig {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            count,
                            datatype,
                            op,
                            root,
                            comm,
                            stream,
                            config,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclAllGatherConfig(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    sendcount: usize,
    datatype: ncclDataType_t,
    comm: ncclComm_t,
    stream: cudaStream_t,
    config: *const ncclCollConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclAllGatherConfig {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            sendcount,
                            datatype,
                            comm,
                            stream,
                            config,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclAllGatherConfig(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    sendcount: usize,
    datatype: ncclDataType_t,
    comm: ncclComm_t,
    stream: cudaStream_t,
    config: *const ncclCollConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclAllGatherConfig {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            sendcount,
                            datatype,
                            comm,
                            stream,
                            config,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclReduceScatterConfig(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    recvcount: usize,
    datatype: ncclDataType_t,
    op: ncclRedOp_t,
    comm: ncclComm_t,
    stream: cudaStream_t,
    config: *const ncclCollConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclReduceScatterConfig {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            recvcount,
                            datatype,
                            op,
                            comm,
                            stream,
                            config,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclReduceScatterConfig(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    recvcount: usize,
    datatype: ncclDataType_t,
    op: ncclRedOp_t,
    comm: ncclComm_t,
    stream: cudaStream_t,
    config: *const ncclCollConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclReduceScatterConfig {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            recvcount,
                            datatype,
                            op,
                            comm,
                            stream,
                            config,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclAlltoAllConfig(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    comm: ncclComm_t,
    stream: cudaStream_t,
    config: *const ncclCollConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclAlltoAllConfig {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            count,
                            datatype,
                            comm,
                            stream,
                            config,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclAlltoAllConfig(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    comm: ncclComm_t,
    stream: cudaStream_t,
    config: *const ncclCollConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclAlltoAllConfig {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            count,
                            datatype,
                            comm,
                            stream,
                            config,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclGatherConfig(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    root: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
    config: *const ncclCollConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclGatherConfig {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            count,
                            datatype,
                            root,
                            comm,
                            stream,
                            config,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclGatherConfig(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    root: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
    config: *const ncclCollConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclGatherConfig {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            count,
                            datatype,
                            root,
                            comm,
                            stream,
                            config,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclScatterConfig(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    root: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
    config: *const ncclCollConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclScatterConfig {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            count,
                            datatype,
                            root,
                            comm,
                            stream,
                            config,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclScatterConfig(
    sendbuff: *const ::std::os::raw::c_void,
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    root: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
    config: *const ncclCollConfig_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclScatterConfig {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            sendbuff,
                            recvbuff,
                            count,
                            datatype,
                            root,
                            comm,
                            stream,
                            config,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclSend(
    sendbuff: *const ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    peer: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclSend {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)(sendbuff, count, datatype, peer, comm, stream) }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclSend(
    sendbuff: *const ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    peer: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclSend {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)(sendbuff, count, datatype, peer, comm, stream) }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclRecv(
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    peer: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclRecv {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)(recvbuff, count, datatype, peer, comm, stream) }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclRecv(
    recvbuff: *mut ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    peer: ::std::os::raw::c_int,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclRecv {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)(recvbuff, count, datatype, peer, comm, stream) }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclPutSignal(
    localbuff: *const ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    peer: ::std::os::raw::c_int,
    peerWin: ncclWindow_t,
    peerWinOffset: usize,
    sigIdx: ::std::os::raw::c_int,
    ctx: ::std::os::raw::c_int,
    flags: ::std::os::raw::c_uint,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclPutSignal {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            localbuff,
                            count,
                            datatype,
                            peer,
                            peerWin,
                            peerWinOffset,
                            sigIdx,
                            ctx,
                            flags,
                            comm,
                            stream,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclPutSignal(
    localbuff: *const ::std::os::raw::c_void,
    count: usize,
    datatype: ncclDataType_t,
    peer: ::std::os::raw::c_int,
    peerWin: ncclWindow_t,
    peerWinOffset: usize,
    sigIdx: ::std::os::raw::c_int,
    ctx: ::std::os::raw::c_int,
    flags: ::std::os::raw::c_uint,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclPutSignal {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(
                            localbuff,
                            count,
                            datatype,
                            peer,
                            peerWin,
                            peerWinOffset,
                            sigIdx,
                            ctx,
                            flags,
                            comm,
                            stream,
                        )
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclSignal(
    peer: ::std::os::raw::c_int,
    sigIdx: ::std::os::raw::c_int,
    ctx: ::std::os::raw::c_int,
    flags: ::std::os::raw::c_uint,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclSignal {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)(peer, sigIdx, ctx, flags, comm, stream) }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclSignal(
    peer: ::std::os::raw::c_int,
    sigIdx: ::std::os::raw::c_int,
    ctx: ::std::os::raw::c_int,
    flags: ::std::os::raw::c_uint,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclSignal {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)(peer, sigIdx, ctx, flags, comm, stream) }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclWaitSignal(
    nDesc: ::std::os::raw::c_int,
    signalDescs: *mut ncclWaitSignalDesc_t,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclWaitSignal {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(nDesc, signalDescs, comm, stream) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclWaitSignal(
    nDesc: ::std::os::raw::c_int,
    signalDescs: *mut ncclWaitSignalDesc_t,
    comm: ncclComm_t,
    stream: cudaStream_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclWaitSignal {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(nDesc, signalDescs, comm, stream) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclGroupStart() -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclGroupStart {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)() }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclGroupStart() -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclGroupStart {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)() }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclGroupEnd() -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclGroupEnd {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)() }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclGroupEnd() -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclGroupEnd {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)() }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclGroupSimulateEnd(
    simInfo: *mut ncclSimInfo_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclGroupSimulateEnd {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(simInfo) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclGroupSimulateEnd(
    simInfo: *mut ncclSimInfo_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclGroupSimulateEnd {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(simInfo) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclParamBind(
    out: *mut ncclParamHandle_t,
    key: *const ::std::os::raw::c_char,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclParamBind {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(out, key) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclParamBind(
    out: *mut ncclParamHandle_t,
    key: *const ::std::os::raw::c_char,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclParamBind {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(out, key) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclParamGetI8(
    h: ncclParamHandle_t,
    out: *mut i8,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclParamGetI8 {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(h, out) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclParamGetI8(
    h: ncclParamHandle_t,
    out: *mut i8,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclParamGetI8 {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(h, out) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclParamGetI16(
    h: ncclParamHandle_t,
    out: *mut i16,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclParamGetI16 {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(h, out) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclParamGetI16(
    h: ncclParamHandle_t,
    out: *mut i16,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclParamGetI16 {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(h, out) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclParamGetI32(
    h: ncclParamHandle_t,
    out: *mut i32,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclParamGetI32 {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(h, out) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclParamGetI32(
    h: ncclParamHandle_t,
    out: *mut i32,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclParamGetI32 {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(h, out) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclParamGetI64(
    h: ncclParamHandle_t,
    out: *mut i64,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclParamGetI64 {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(h, out) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclParamGetI64(
    h: ncclParamHandle_t,
    out: *mut i64,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclParamGetI64 {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(h, out) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclParamGetU8(
    h: ncclParamHandle_t,
    out: *mut u8,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclParamGetU8 {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(h, out) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclParamGetU8(
    h: ncclParamHandle_t,
    out: *mut u8,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclParamGetU8 {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(h, out) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclParamGetU16(
    h: ncclParamHandle_t,
    out: *mut u16,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclParamGetU16 {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(h, out) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclParamGetU16(
    h: ncclParamHandle_t,
    out: *mut u16,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclParamGetU16 {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(h, out) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclParamGetU32(
    h: ncclParamHandle_t,
    out: *mut u32,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclParamGetU32 {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(h, out) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclParamGetU32(
    h: ncclParamHandle_t,
    out: *mut u32,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclParamGetU32 {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(h, out) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclParamGetU64(
    h: ncclParamHandle_t,
    out: *mut u64,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclParamGetU64 {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(h, out) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclParamGetU64(
    h: ncclParamHandle_t,
    out: *mut u64,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclParamGetU64 {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(h, out) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclParamGetStr(
    h: ncclParamHandle_t,
    out: *mut *const ::std::os::raw::c_char,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclParamGetStr {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(h, out) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclParamGetStr(
    h: ncclParamHandle_t,
    out: *mut *const ::std::os::raw::c_char,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclParamGetStr {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(h, out) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclParamGet(
    h: ncclParamHandle_t,
    out: *mut ::std::os::raw::c_void,
    maxLen: ::std::os::raw::c_int,
    len: *mut ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclParamGet {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(h, out, maxLen, len) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclParamGet(
    h: ncclParamHandle_t,
    out: *mut ::std::os::raw::c_void,
    maxLen: ::std::os::raw::c_int,
    len: *mut ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclParamGet {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(h, out, maxLen, len) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclParamGetParameter(
    key: *const ::std::os::raw::c_char,
    value: *mut *const ::std::os::raw::c_char,
    valueLen: *mut ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclParamGetParameter {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(key, value, valueLen) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclParamGetParameter(
    key: *const ::std::os::raw::c_char,
    value: *mut *const ::std::os::raw::c_char,
    valueLen: *mut ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclParamGetParameter {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(key, value, valueLen) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclParamGetAllParameterKeys(
    table: *mut *mut *const ::std::os::raw::c_char,
    tableLen: *mut ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclParamGetAllParameterKeys {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(table, tableLen) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn pncclParamGetAllParameterKeys(
    table: *mut *mut *const ::std::os::raw::c_char,
    tableLen: *mut ::std::os::raw::c_int,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclParamGetAllParameterKeys {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(table, tableLen) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe fn ncclParamDumpAll() -> ::core::result::Result<(), nv_loader::CallError> {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclParamDumpAll {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)() };
                    ::core::result::Result::Ok(())
                }
                Err(__nv_error) => {
                    ::core::result::Result::Err(
                        nv_loader::CallError::symbol(
                            "nccl",
                            stringify!(ncclParamDumpAll),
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
pub unsafe fn pncclParamDumpAll() -> ::core::result::Result<(), nv_loader::CallError> {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.pncclParamDumpAll {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)() };
                    ::core::result::Result::Ok(())
                }
                Err(__nv_error) => {
                    ::core::result::Result::Err(
                        nv_loader::CallError::symbol(
                            "nccl",
                            stringify!(pncclParamDumpAll),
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
pub unsafe extern "C" fn ncclCommQueryProperties(
    comm: ncclComm_t,
    props: *mut ncclCommProperties_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCommQueryProperties {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, props) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclDevCommCreate(
    comm: ncclComm_t,
    reqs: *const ncclDevCommRequirements_t,
    outDevComm: *mut ncclDevComm_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclDevCommCreate {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, reqs, outDevComm) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclDevCommDestroy(
    comm: ncclComm_t,
    devComm: *const ncclDevComm_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclDevCommDestroy {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(comm, devComm) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclGetLsaMultimemDevicePointer(
    window: ncclWindow_t,
    offset: usize,
    outPtr: *mut *mut ::std::os::raw::c_void,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclGetLsaMultimemDevicePointer {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(window, offset, outPtr) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclGetMultimemDevicePointer(
    window: ncclWindow_t,
    offset: usize,
    multimem: ncclMultimemHandle_t,
    outPtr: *mut *mut ::std::os::raw::c_void,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclGetMultimemDevicePointer {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(window, offset, multimem, outPtr) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclGetLsaDevicePointer(
    window: ncclWindow_t,
    offset: usize,
    lsaRank: ::std::os::raw::c_int,
    outPtr: *mut *mut ::std::os::raw::c_void,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclGetLsaDevicePointer {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(window, offset, lsaRank, outPtr) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclGetPeerDevicePointer(
    window: ncclWindow_t,
    offset: usize,
    peer: ::std::os::raw::c_int,
    outPtr: *mut *mut ::std::os::raw::c_void,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclGetPeerDevicePointer {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(window, offset, peer, outPtr) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclGetMultimemDeviceLeInfo(
    window: ncclWindow_t,
    offset: usize,
    leId: *mut ncclCftLeId,
    leOffset: *mut usize,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclGetMultimemDeviceLeInfo {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(window, offset, leId, leOffset) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclGetCftDeviceLeInfo(
    window: ncclWindow_t,
    offset: usize,
    peerCft: ::std::os::raw::c_int,
    cftTeam: ncclTeam_t,
    leId: *mut ncclCftLeId,
    leOffset: *mut usize,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclGetCftDeviceLeInfo {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe {
                        (*__nv_fn)(window, offset, peerCft, cftTeam, leId, leOffset)
                    }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclGetPeerDeviceLeInfo(
    window: ncclWindow_t,
    offset: usize,
    peerWorld: ::std::os::raw::c_int,
    leId: *mut ncclCftLeId,
    leOffset: *mut usize,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclGetPeerDeviceLeInfo {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)(window, offset, peerWorld, leId, leOffset) }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe fn ncclTeamWorld(
    comm: ncclComm_t,
) -> ::core::result::Result<ncclTeam_t, nv_loader::CallError> {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclTeamWorld {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => ::core::result::Result::Ok(unsafe { (*__nv_fn)(comm) }),
                Err(__nv_error) => {
                    ::core::result::Result::Err(
                        nv_loader::CallError::symbol(
                            "nccl",
                            stringify!(ncclTeamWorld),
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
pub unsafe fn ncclTeamLsa(
    comm: ncclComm_t,
) -> ::core::result::Result<ncclTeam_t, nv_loader::CallError> {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclTeamLsa {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => ::core::result::Result::Ok(unsafe { (*__nv_fn)(comm) }),
                Err(__nv_error) => {
                    ::core::result::Result::Err(
                        nv_loader::CallError::symbol(
                            "nccl",
                            stringify!(ncclTeamLsa),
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
pub unsafe fn ncclTeamCft(
    comm: ncclComm_t,
    mode: ncclCftTeamMode_t,
) -> ::core::result::Result<ncclTeam_t, nv_loader::CallError> {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclTeamCft {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    ::core::result::Result::Ok(unsafe { (*__nv_fn)(comm, mode) })
                }
                Err(__nv_error) => {
                    ::core::result::Result::Err(
                        nv_loader::CallError::symbol(
                            "nccl",
                            stringify!(ncclTeamCft),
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
pub unsafe fn ncclTeamCftMultimem(
    comm: ncclComm_t,
) -> ::core::result::Result<ncclTeam_t, nv_loader::CallError> {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclTeamCftMultimem {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => ::core::result::Result::Ok(unsafe { (*__nv_fn)(comm) }),
                Err(__nv_error) => {
                    ::core::result::Result::Err(
                        nv_loader::CallError::symbol(
                            "nccl",
                            stringify!(ncclTeamCftMultimem),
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
pub unsafe fn ncclTeamRankToWorld(
    comm: ncclComm_t,
    team: ncclTeam_t,
    rank: ::std::os::raw::c_int,
) -> ::core::result::Result<::std::os::raw::c_int, nv_loader::CallError> {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclTeamRankToWorld {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    ::core::result::Result::Ok(unsafe { (*__nv_fn)(comm, team, rank) })
                }
                Err(__nv_error) => {
                    ::core::result::Result::Err(
                        nv_loader::CallError::symbol(
                            "nccl",
                            stringify!(ncclTeamRankToWorld),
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
pub unsafe fn ncclTeamRankToLsa(
    comm: ncclComm_t,
    team: ncclTeam_t,
    rank: ::std::os::raw::c_int,
) -> ::core::result::Result<::std::os::raw::c_int, nv_loader::CallError> {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclTeamRankToLsa {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    ::core::result::Result::Ok(unsafe { (*__nv_fn)(comm, team, rank) })
                }
                Err(__nv_error) => {
                    ::core::result::Result::Err(
                        nv_loader::CallError::symbol(
                            "nccl",
                            stringify!(ncclTeamRankToLsa),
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
pub unsafe fn ncclTeamRail(
    comm: ncclComm_t,
) -> ::core::result::Result<ncclTeam_t, nv_loader::CallError> {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclTeamRail {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => ::core::result::Result::Ok(unsafe { (*__nv_fn)(comm) }),
                Err(__nv_error) => {
                    ::core::result::Result::Err(
                        nv_loader::CallError::symbol(
                            "nccl",
                            stringify!(ncclTeamRail),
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
pub unsafe fn ncclLLA2ACalcSlots(
    maxElts: ::std::os::raw::c_int,
    maxEltSize: ::std::os::raw::c_int,
) -> ::core::result::Result<::std::os::raw::c_int, nv_loader::CallError> {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclLLA2ACalcSlots {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    ::core::result::Result::Ok(unsafe {
                        (*__nv_fn)(maxElts, maxEltSize)
                    })
                }
                Err(__nv_error) => {
                    ::core::result::Result::Err(
                        nv_loader::CallError::symbol(
                            "nccl",
                            stringify!(ncclLLA2ACalcSlots),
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
pub unsafe extern "C" fn ncclLLA2ACreateRequirement(
    nBlocks: ::std::os::raw::c_int,
    nSlots: ::std::os::raw::c_int,
    outHandle: *mut ncclLLA2AHandle_t,
    outReq: *mut ncclDevResourceRequirements_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclLLA2ACreateRequirement {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(nBlocks, nSlots, outHandle, outReq) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclLsaBarrierCreateRequirement(
    team: ncclTeam_t,
    nBarriers: ::std::os::raw::c_int,
    outHandle: *mut ncclLsaBarrierHandle_t,
    outReq: *mut ncclDevResourceRequirements_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclLsaBarrierCreateRequirement {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(team, nBarriers, outHandle, outReq) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclGinBarrierCreateRequirement(
    comm: ncclComm_t,
    team: ncclTeam_t,
    nBarriers: ::std::os::raw::c_int,
    outHandle: *mut ncclGinBarrierHandle_t,
    outReq: *mut ncclDevResourceRequirements_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclGinBarrierCreateRequirement {
                Ok(__nv_fn) => {
                    // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                    unsafe { (*__nv_fn)(comm, team, nBarriers, outHandle, outReq) }
                }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
#[inline]
pub unsafe extern "C" fn ncclCftBarrierCreateRequirement(
    team: ncclTeam_t,
    nBarriers: ::std::os::raw::c_int,
    outHandle: *mut ncclCftBarrierHandle_t,
    outReq: *mut ncclDevResourceRequirements_t,
) -> ncclResult_t {
    match nccl_api() {
        Ok(__nv_api) => {
            match &__nv_api.ncclCftBarrierCreateRequirement {
                // SAFETY: the caller upholds the native contract and the pointer's library remains loaded for the process.
                Ok(__nv_fn) => unsafe { (*__nv_fn)(team, nBarriers, outHandle, outReq) }
                Err(__nv_error) => ncclResult_t_ncclSystemError,
            }
        }
        Err(__nv_error) => ncclResult_t_ncclSystemError,
    }
}
