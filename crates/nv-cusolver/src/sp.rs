//! Sparse cuSOLVER (`cusolverSp`) handle, matrix descriptor, QR linear solver (`csrlsvqr`),
//! and shift-invert eigensolver (`csreigvsi`).
//!
//! **What.**
//! - [`SpHandle`] — owns `cusolverSpHandle_t`, binds a `cuda_core::Stream`, and destroys on
//!   `Drop` (failed native destroy statuses go to `nv_cuda_ext::teardown`; a failed context bind
//!   stays on `cuda_core::Context`).
//! - [`MatDescr`] — owns `cusparseMatDescr_t` for `cusolverSp` routines.
//! - [`SpFloat`] — sealed trait for `f32` and `f64` dispatching `S*` / `D*` sparse solvers.

use crate::{Error, Result, check, ensure_loaded, sys, teardown_cusolver};
use cuda_core::{Context, DeviceBuffer, RawDeviceBuffer, Stream};
use nv_cuda_ext::lease::{Access, enqueue_leased};
use nv_cuda_ext::{same_context, teardown};
use std::sync::Arc;

/// Validates CSR sparse solver dimensions and buffer lengths.
pub fn validate_csr_solve(
    m: i32,
    nnz: i32,
    val_len: usize,
    row_ptr_len: usize,
    col_ind_len: usize,
    rhs_len: usize,
    sol_len: usize,
) -> Result<()> {
    if m < 0 || nnz < 0 {
        return Err(Error::InvalidInput(
            "sparse CSR matrix dimensions m and nnz must be non-negative",
        ));
    }
    let req_row = (m as usize)
        .checked_add(1)
        .ok_or(Error::InvalidInput("CSR row_ptr length overflow"))?;
    if row_ptr_len < req_row {
        return Err(Error::InvalidInput("CSR row_ptr buffer smaller than m + 1"));
    }
    if col_ind_len < nnz as usize || val_len < nnz as usize {
        return Err(Error::InvalidInput(
            "CSR col_ind or values buffer smaller than nnz",
        ));
    }
    if rhs_len < m as usize || sol_len < m as usize {
        return Err(Error::InvalidInput(
            "CSR solver vector buffer smaller than m",
        ));
    }
    Ok(())
}

/// Owning wrapper around `cusparseMatDescr_t` used by [`SpHandle`].
pub struct MatDescr {
    raw: nv_cusparse_sys::cusparseMatDescr_t,
    cuda: Arc<Context>,
}

// SAFETY: `cusparseMatDescr_t` is metadata; thread safety is governed by caller sync.
unsafe impl Send for MatDescr {}

fn check_cusparse(call: &'static str, code: nv_cusparse_sys::cusparseStatus_t) -> Result<()> {
    if code == nv_cusparse_sys::cusparseStatus_t_CUSPARSE_STATUS_SUCCESS {
        return Ok(());
    }
    // The cuSPARSE crate owns the status-name lookup.
    let name = nv_cusparse::Status(code).name();
    Err(Error::Cusparse { call, code, name })
}

/// Keeps a failed cuSPARSE teardown status (the descriptor is a cuSPARSE object) in the shared
/// teardown sink with its real code.
fn teardown_check_cusparse(op: &'static str, status: nv_cusparse_sys::cusparseStatus_t) {
    teardown::check(
        teardown::Library::Cusparse,
        op,
        i64::from(status),
        i64::from(nv_cusparse_sys::cusparseStatus_t_CUSPARSE_STATUS_SUCCESS),
    );
}

impl MatDescr {
    /// Creates a general, zero-based `cusparseMatDescr_t` on `cuda`.
    pub fn new(cuda: &Arc<Context>) -> Result<Self> {
        nv_cusparse_sys::load().map_err(|e| Error::Unavailable(e.to_string()))?;
        cuda.bind_to_thread()?;
        let mut raw: nv_cusparse_sys::cusparseMatDescr_t = std::ptr::null_mut();
        // SAFETY: `cuda` is current and `raw` is a valid out-pointer.
        check_cusparse("cusparseCreateMatDescr", unsafe {
            nv_cusparse_sys::cusparseCreateMatDescr(&mut raw)
        })?;
        // SAFETY: `raw` was just created by `cusparseCreateMatDescr`.
        if let Err(err) = check_cusparse("cusparseSetMatType", unsafe {
            nv_cusparse_sys::cusparseSetMatType(
                raw,
                nv_cusparse_sys::cusparseMatrixType_t_CUSPARSE_MATRIX_TYPE_GENERAL,
            )
        }) {
            // SAFETY: clean up `raw` before returning the setter error; a destroy failure goes to
            // the teardown sink so it cannot replace `err`.
            let status = unsafe { nv_cusparse_sys::cusparseDestroyMatDescr(raw) };
            teardown_check_cusparse("cusparseDestroyMatDescr", status);
            return Err(err);
        }
        // SAFETY: `raw` is valid.
        if let Err(err) = check_cusparse("cusparseSetMatIndexBase", unsafe {
            nv_cusparse_sys::cusparseSetMatIndexBase(
                raw,
                nv_cusparse_sys::cusparseIndexBase_t_CUSPARSE_INDEX_BASE_ZERO,
            )
        }) {
            // SAFETY: clean up `raw` before returning the setter error; a destroy failure goes to
            // the teardown sink so it cannot replace `err`.
            let status = unsafe { nv_cusparse_sys::cusparseDestroyMatDescr(raw) };
            teardown_check_cusparse("cusparseDestroyMatDescr", status);
            return Err(err);
        }
        Ok(Self {
            raw,
            cuda: cuda.clone(),
        })
    }

    /// Casts to `nv_cusolver_sys::cusparseMatDescr_t` (identical C ABI opaque pointer).
    pub fn as_cusolver_raw(&self) -> sys::cusparseMatDescr_t {
        self.raw.cast()
    }
}

impl Drop for MatDescr {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            let raw = self.raw;
            self.raw = std::ptr::null_mut();
            if teardown::bind(&self.cuda) {
                // SAFETY: `raw` is owned by `self` and destroyed once.
                let status = unsafe { nv_cusparse_sys::cusparseDestroyMatDescr(raw) };
                teardown_check_cusparse("cusparseDestroyMatDescr", status);
            }
        }
    }
}

mod sealed {
    use super::*;

    pub trait Sealed: Sized {
        fn alloc_scalar(stream: &Stream, val: Self) -> Result<DeviceBuffer<Self>>;
        fn read_scalar(buf: &DeviceBuffer<Self>, stream: &Stream) -> Result<Self>;
    }

    impl Sealed for f32 {
        fn alloc_scalar(stream: &Stream, val: Self) -> Result<DeviceBuffer<Self>> {
            Ok(DeviceBuffer::from_host(stream, &[val])?)
        }

        fn read_scalar(buf: &DeviceBuffer<Self>, stream: &Stream) -> Result<Self> {
            let host = buf.to_host_vec(stream)?;
            Ok(host[0])
        }
    }

    impl Sealed for f64 {
        fn alloc_scalar(stream: &Stream, val: Self) -> Result<DeviceBuffer<Self>> {
            Ok(DeviceBuffer::from_host(stream, &[val])?)
        }

        fn read_scalar(buf: &DeviceBuffer<Self>, stream: &Stream) -> Result<Self> {
            let host = buf.to_host_vec(stream)?;
            Ok(host[0])
        }
    }
}

/// Real floating-point scalar supported by sparse cuSOLVER (`f32` and `f64`).
pub trait SpFloat: sealed::Sealed + Copy + 'static {
    /// Returns `true` if `self` is finite and `>= 0`.
    fn is_nonneg_finite(self) -> bool;

    /// Returns `true` if `self` is finite and `> 0`.
    fn is_pos_finite(self) -> bool;

    /// Solves `A * x = b` via sparse QR (`cusolverSp*csrlsvqr`), returning `singularity`.
    ///
    /// # Safety
    /// All device pointers and `descr` must be valid on `handle`'s stream.
    #[expect(clippy::too_many_arguments, reason = "matches NVIDIA C API signature")]
    unsafe fn csrlsvqr(
        handle: sys::cusolverSpHandle_t,
        m: i32,
        nnz: i32,
        descr: sys::cusparseMatDescr_t,
        csr_val: *const Self,
        csr_row_ptr: *const i32,
        csr_col_ind: *const i32,
        b: *const Self,
        tol: Self,
        reorder: i32,
        x: *mut Self,
        singularity: *mut i32,
    ) -> Result<()>;

    /// Computes an eigenvalue/eigenvector pair via shift-invert (`cusolverSp*csreigvsi`).
    ///
    /// # Safety
    /// All device pointers and `descr` must be valid on `handle`'s stream.
    #[expect(clippy::too_many_arguments, reason = "matches NVIDIA C API signature")]
    unsafe fn csreigvsi(
        handle: sys::cusolverSpHandle_t,
        m: i32,
        nnz: i32,
        descr: sys::cusparseMatDescr_t,
        csr_val: *const Self,
        csr_row_ptr: *const i32,
        csr_col_ind: *const i32,
        mu0: Self,
        x0: *const Self,
        maxite: i32,
        eps: Self,
        mu: *mut Self,
        x: *mut Self,
    ) -> Result<()>;
}

impl SpFloat for f32 {
    fn is_nonneg_finite(self) -> bool {
        self.is_finite() && self >= 0.0
    }

    fn is_pos_finite(self) -> bool {
        self.is_finite() && self > 0.0
    }

    unsafe fn csrlsvqr(
        handle: sys::cusolverSpHandle_t,
        m: i32,
        nnz: i32,
        descr: sys::cusparseMatDescr_t,
        csr_val: *const Self,
        csr_row_ptr: *const i32,
        csr_col_ind: *const i32,
        b: *const Self,
        tol: Self,
        reorder: i32,
        x: *mut Self,
        singularity: *mut i32,
    ) -> Result<()> {
        // SAFETY: caller guarantees valid handle, descriptor, and buffers.
        check("cusolverSpScsrlsvqr", unsafe {
            sys::cusolverSpScsrlsvqr(
                handle,
                m,
                nnz,
                descr,
                csr_val,
                csr_row_ptr,
                csr_col_ind,
                b,
                tol,
                reorder,
                x,
                singularity,
            )
        })
    }

    unsafe fn csreigvsi(
        handle: sys::cusolverSpHandle_t,
        m: i32,
        nnz: i32,
        descr: sys::cusparseMatDescr_t,
        csr_val: *const Self,
        csr_row_ptr: *const i32,
        csr_col_ind: *const i32,
        mu0: Self,
        x0: *const Self,
        maxite: i32,
        eps: Self,
        mu: *mut Self,
        x: *mut Self,
    ) -> Result<()> {
        // SAFETY: caller guarantees valid handle, descriptor, and buffers.
        check("cusolverSpScsreigvsi", unsafe {
            sys::cusolverSpScsreigvsi(
                handle,
                m,
                nnz,
                descr,
                csr_val,
                csr_row_ptr,
                csr_col_ind,
                mu0,
                x0,
                maxite,
                eps,
                mu,
                x,
            )
        })
    }
}

impl SpFloat for f64 {
    fn is_nonneg_finite(self) -> bool {
        self.is_finite() && self >= 0.0
    }

    fn is_pos_finite(self) -> bool {
        self.is_finite() && self > 0.0
    }

    unsafe fn csrlsvqr(
        handle: sys::cusolverSpHandle_t,
        m: i32,
        nnz: i32,
        descr: sys::cusparseMatDescr_t,
        csr_val: *const Self,
        csr_row_ptr: *const i32,
        csr_col_ind: *const i32,
        b: *const Self,
        tol: Self,
        reorder: i32,
        x: *mut Self,
        singularity: *mut i32,
    ) -> Result<()> {
        // SAFETY: caller guarantees valid handle, descriptor, and buffers.
        check("cusolverSpDcsrlsvqr", unsafe {
            sys::cusolverSpDcsrlsvqr(
                handle,
                m,
                nnz,
                descr,
                csr_val,
                csr_row_ptr,
                csr_col_ind,
                b,
                tol,
                reorder,
                x,
                singularity,
            )
        })
    }

    unsafe fn csreigvsi(
        handle: sys::cusolverSpHandle_t,
        m: i32,
        nnz: i32,
        descr: sys::cusparseMatDescr_t,
        csr_val: *const Self,
        csr_row_ptr: *const i32,
        csr_col_ind: *const i32,
        mu0: Self,
        x0: *const Self,
        maxite: i32,
        eps: Self,
        mu: *mut Self,
        x: *mut Self,
    ) -> Result<()> {
        // SAFETY: caller guarantees valid handle, descriptor, and buffers.
        check("cusolverSpDcsreigvsi", unsafe {
            sys::cusolverSpDcsreigvsi(
                handle,
                m,
                nnz,
                descr,
                csr_val,
                csr_row_ptr,
                csr_col_ind,
                mu0,
                x0,
                maxite,
                eps,
                mu,
                x,
            )
        })
    }
}

/// Owning handle to a sparse cuSOLVER context (`cusolverSpHandle_t`).
pub struct SpHandle {
    raw: sys::cusolverSpHandle_t,
    cuda: Arc<Context>,
}

// SAFETY: `cusolverSpHandle_t` can be moved across host threads when externally synchronized;
// `!Sync` prevents concurrent un-synchronized calls on one handle.
unsafe impl Send for SpHandle {}

impl SpHandle {
    /// Creates a new sparse cuSOLVER handle on `cuda`.
    pub fn new(cuda: &Arc<Context>) -> Result<Self> {
        ensure_loaded()?;
        cuda.bind_to_thread()?;
        let mut raw: sys::cusolverSpHandle_t = std::ptr::null_mut();
        // SAFETY: `cuda` is current and `raw` is a valid out-pointer.
        check("cusolverSpCreate", unsafe {
            sys::cusolverSpCreate(&mut raw)
        })?;
        Ok(Self {
            raw,
            cuda: cuda.clone(),
        })
    }

    /// Raw `cusolverSpHandle_t`.
    pub fn raw(&self) -> sys::cusolverSpHandle_t {
        self.raw
    }

    /// Owning CUDA context.
    pub fn cuda(&self) -> &Arc<Context> {
        &self.cuda
    }

    /// Binds `stream` to this handle and makes the handle's context current on the calling
    /// thread (the handle is `Send`; every operation calls this before reaching the library).
    pub fn set_stream(&self, stream: &Stream) -> Result<()> {
        if !same_context(&self.cuda, stream.context()) {
            return Err(Error::InvalidInput(
                "stream belongs to a different CUDA context than SpHandle",
            ));
        }
        self.cuda.bind_to_thread()?;
        // SAFETY: `self.raw` and `stream.cu_stream()` are valid on `self.cuda`, which is current.
        check("cusolverSpSetStream", unsafe {
            sys::cusolverSpSetStream(self.raw, stream.cu_stream())
        })
    }

    fn check_operands(&self, descr: &MatDescr, buffers: &[&RawDeviceBuffer]) -> Result<()> {
        if !same_context(&descr.cuda, &self.cuda) {
            return Err(Error::InvalidInput(
                "MatDescr belongs to a different CUDA context than SpHandle",
            ));
        }
        if buffers
            .iter()
            .any(|b| !same_context(b.context(), &self.cuda))
        {
            return Err(Error::InvalidInput(
                "device buffer belongs to a different CUDA context than SpHandle",
            ));
        }
        Ok(())
    }

    /// Solves sparse linear system `A * x = b` using QR factorization on `stream`.
    ///
    /// Returns `-1` if `A` is nonsingular within `tol`, or the zero-based index of the first
    /// singular row.
    #[expect(clippy::too_many_arguments, reason = "matches NVIDIA C API signature")]
    pub fn csrlsvqr<T: SpFloat>(
        &self,
        stream: &Stream,
        m: i32,
        nnz: i32,
        descr: &MatDescr,
        csr_val: &DeviceBuffer<T>,
        csr_row_ptr: &DeviceBuffer<i32>,
        csr_col_ind: &DeviceBuffer<i32>,
        b: &DeviceBuffer<T>,
        tol: T,
        reorder: i32,
        x: &mut DeviceBuffer<T>,
    ) -> Result<i32> {
        if !tol.is_nonneg_finite() {
            return Err(Error::InvalidInput("csrlsvqr requires finite tol >= 0"));
        }
        validate_csr_solve(
            m,
            nnz,
            csr_val.len(),
            csr_row_ptr.len(),
            csr_col_ind.len(),
            b.len(),
            x.len(),
        )?;
        self.check_operands(
            descr,
            &[
                csr_val.storage(),
                csr_row_ptr.storage(),
                csr_col_ind.storage(),
                b.storage(),
                x.storage(),
            ],
        )?;
        self.set_stream(stream)?;
        let mut singularity = -1i32;
        enqueue_leased(
            stream,
            [
                (csr_val.storage(), Access::Read),
                (csr_row_ptr.storage(), Access::Read),
                (csr_col_ind.storage(), Access::Read),
                (b.storage(), Access::Read),
                (x.storage(), Access::Write),
            ],
            || {
                // SAFETY: buffer lengths and contexts were validated above; operands are leased on
                // `stream`; `singularity` is a valid host out-pointer.
                unsafe {
                    T::csrlsvqr(
                        self.raw,
                        m,
                        nnz,
                        descr.as_cusolver_raw(),
                        csr_val.cu_deviceptr() as *const T,
                        csr_row_ptr.cu_deviceptr() as *const i32,
                        csr_col_ind.cu_deviceptr() as *const i32,
                        b.cu_deviceptr() as *const T,
                        tol,
                        reorder,
                        x.cu_deviceptr() as *mut T,
                        &mut singularity,
                    )
                }
            },
        )?;
        Ok(singularity)
    }

    /// Computes an eigenvalue/eigenvector pair `(mu, x)` closest to `mu0` via shift-invert
    /// iteration on `stream`.
    #[expect(clippy::too_many_arguments, reason = "matches NVIDIA C API signature")]
    pub fn csreigvsi<T: SpFloat>(
        &self,
        stream: &Stream,
        m: i32,
        nnz: i32,
        descr: &MatDescr,
        csr_val: &DeviceBuffer<T>,
        csr_row_ptr: &DeviceBuffer<i32>,
        csr_col_ind: &DeviceBuffer<i32>,
        mu0: T,
        x0: &DeviceBuffer<T>,
        maxite: i32,
        eps: T,
        x: &mut DeviceBuffer<T>,
    ) -> Result<T> {
        if maxite <= 0 {
            return Err(Error::InvalidInput("csreigvsi requires maxite > 0"));
        }
        if !eps.is_pos_finite() {
            return Err(Error::InvalidInput("csreigvsi requires finite eps > 0"));
        }
        validate_csr_solve(
            m,
            nnz,
            csr_val.len(),
            csr_row_ptr.len(),
            csr_col_ind.len(),
            x0.len(),
            x.len(),
        )?;
        self.check_operands(
            descr,
            &[
                csr_val.storage(),
                csr_row_ptr.storage(),
                csr_col_ind.storage(),
                x0.storage(),
                x.storage(),
            ],
        )?;
        self.set_stream(stream)?;
        let d_mu = T::alloc_scalar(stream, mu0)?;
        enqueue_leased(
            stream,
            [
                (csr_val.storage(), Access::Read),
                (csr_row_ptr.storage(), Access::Read),
                (csr_col_ind.storage(), Access::Read),
                (x0.storage(), Access::Read),
                (d_mu.storage(), Access::Write),
                (x.storage(), Access::Write),
            ],
            || {
                // SAFETY: buffer lengths and contexts were validated above; `d_mu` is a 1-element
                // device buffer on `stream`; all operands are leased on `stream`.
                unsafe {
                    T::csreigvsi(
                        self.raw,
                        m,
                        nnz,
                        descr.as_cusolver_raw(),
                        csr_val.cu_deviceptr() as *const T,
                        csr_row_ptr.cu_deviceptr() as *const i32,
                        csr_col_ind.cu_deviceptr() as *const i32,
                        mu0,
                        x0.cu_deviceptr() as *const T,
                        maxite,
                        eps,
                        d_mu.cu_deviceptr() as *mut T,
                        x.cu_deviceptr() as *mut T,
                    )
                }
            },
        )?;
        T::read_scalar(&d_mu, stream)
    }
}

impl Drop for SpHandle {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            let raw = self.raw;
            self.raw = std::ptr::null_mut();
            teardown_cusolver(&self.cuda, "cusolverSpDestroy", || {
                // SAFETY: `raw` is owned by `self` and destroyed once.
                unsafe { sys::cusolverSpDestroy(raw) }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csr_solve_validation_rejects_bad_lengths() {
        assert!(validate_csr_solve(-1, 2, 2, 2, 2, 1, 1).is_err());
        assert!(validate_csr_solve(3, 4, 4, 3, 4, 3, 3).is_err());
        assert!(validate_csr_solve(3, 4, 3, 4, 4, 3, 3).is_err());
        assert!(validate_csr_solve(3, 4, 4, 4, 3, 3, 3).is_err());
        assert!(validate_csr_solve(3, 4, 4, 4, 4, 2, 3).is_err());
        assert!(validate_csr_solve(3, 4, 4, 4, 4, 3, 2).is_err());
        assert!(validate_csr_solve(3, 4, 4, 4, 4, 3, 3).is_ok());
    }
}
