//! 1D signal operations (`npps`) with stream context and two-phase scratch sizing.
//!
//! **What.** Wraps `nppsSet_32f_Ctx`, `nppsAdd_32f_Ctx`, `nppsMul_32f_Ctx`, and two-phase
//! `nppsSumGetBufferSize_32f_Ctx` + `nppsSum_32f_Ctx` using caller-owned reusable scratch.

use crate::{Error, NppContext, Result, Scratch, check, sys};
use cuda_core::{Context, DeviceBuffer};
use nv_cuda_ext::lease::{Access, enqueue_leased};
use nv_cuda_ext::same_context;
use std::sync::Arc;

fn check_signal_contexts(ctx: &NppContext, bufs: &[&Arc<Context>]) -> Result<()> {
    let stream_ctx = ctx.stream().context();
    if bufs.iter().any(|c| !same_context(c, stream_ctx)) {
        return Err(Error::InvalidInput(
            "signal buffer belongs to a different CUDA context than NppContext",
        ));
    }
    Ok(())
}

/// Fills `dst` with `value` (`nppsSet_32f_Ctx`).
pub fn set_32f(ctx: &NppContext, value: f32, dst: &mut DeviceBuffer<f32>) -> Result<()> {
    sys::npps::load().map_err(|e| Error::Unavailable(e.to_string()))?;
    if dst.is_empty() {
        return Err(Error::InvalidInput("signal buffer must be non-empty"));
    }
    check_signal_contexts(ctx, &[dst.context()])?;
    let dst_ptr = dst.cu_deviceptr() as *mut f32;
    let dst_len = dst.len();
    enqueue_leased(ctx.stream(), [(dst.storage(), Access::Write)], || {
        // SAFETY: `dst` is a live device buffer of `dst_len` `f32` elements on `ctx`'s CUDA
        // context and is leased on `ctx.stream()` until completion.
        check("nppsSet_32f_Ctx", unsafe {
            sys::nppsSet_32f_Ctx(value, dst_ptr, dst_len, ctx.raw())
        })
    })
}

/// Elementwise `dst[i] = src1[i] + src2[i]` (`nppsAdd_32f_Ctx`).
pub fn add_32f(
    ctx: &NppContext,
    src1: &DeviceBuffer<f32>,
    src2: &DeviceBuffer<f32>,
    dst: &mut DeviceBuffer<f32>,
) -> Result<()> {
    sys::npps::load().map_err(|e| Error::Unavailable(e.to_string()))?;
    let n = src1.len();
    if n == 0 || src2.len() != n || dst.len() != n {
        return Err(Error::InvalidInput(
            "signal buffers must be non-empty and equal length",
        ));
    }
    check_signal_contexts(ctx, &[src1.context(), src2.context(), dst.context()])?;
    let src1_ptr = src1.cu_deviceptr() as *const f32;
    let src2_ptr = src2.cu_deviceptr() as *const f32;
    let dst_ptr = dst.cu_deviceptr() as *mut f32;
    enqueue_leased(
        ctx.stream(),
        [
            (src1.storage(), Access::Read),
            (src2.storage(), Access::Read),
            (dst.storage(), Access::Write),
        ],
        || {
            // SAFETY: all three device buffers have `n` `f32` elements on `ctx`'s CUDA context and
            // are leased on `ctx.stream()` until completion.
            check("nppsAdd_32f_Ctx", unsafe {
                sys::nppsAdd_32f_Ctx(src1_ptr, src2_ptr, dst_ptr, n, ctx.raw())
            })
        },
    )
}

/// Elementwise `dst[i] = src1[i] * src2[i]` (`nppsMul_32f_Ctx`).
pub fn mul_32f(
    ctx: &NppContext,
    src1: &DeviceBuffer<f32>,
    src2: &DeviceBuffer<f32>,
    dst: &mut DeviceBuffer<f32>,
) -> Result<()> {
    sys::npps::load().map_err(|e| Error::Unavailable(e.to_string()))?;
    let n = src1.len();
    if n == 0 || src2.len() != n || dst.len() != n {
        return Err(Error::InvalidInput(
            "signal buffers must be non-empty and equal length",
        ));
    }
    check_signal_contexts(ctx, &[src1.context(), src2.context(), dst.context()])?;
    let src1_ptr = src1.cu_deviceptr() as *const f32;
    let src2_ptr = src2.cu_deviceptr() as *const f32;
    let dst_ptr = dst.cu_deviceptr() as *mut f32;
    enqueue_leased(
        ctx.stream(),
        [
            (src1.storage(), Access::Read),
            (src2.storage(), Access::Read),
            (dst.storage(), Access::Write),
        ],
        || {
            // SAFETY: all three device buffers have `n` `f32` elements on `ctx`'s CUDA context and
            // are leased on `ctx.stream()` until completion.
            check("nppsMul_32f_Ctx", unsafe {
                sys::nppsMul_32f_Ctx(src1_ptr, src2_ptr, dst_ptr, n, ctx.raw())
            })
        },
    )
}

/// Phase 1: queries the scratch buffer size in bytes required for [`sum_32f`] over `len` elements.
pub fn sum_32f_scratch_bytes(ctx: &NppContext, len: usize) -> Result<usize> {
    sys::npps::load().map_err(|e| Error::Unavailable(e.to_string()))?;
    if len == 0 {
        return Err(Error::InvalidInput("signal length must be non-zero"));
    }
    ctx.bind()?;
    let mut bytes = 0usize;
    // SAFETY: `bytes` is a valid host out-pointer.
    check("nppsSumGetBufferSize_32f_Ctx", unsafe {
        sys::nppsSumGetBufferSize_32f_Ctx(len, &mut bytes, ctx.raw())
    })?;
    Ok(bytes)
}

/// Phase 2: computes the sum of `src` into `sum_out[0]` using caller-owned `scratch`
/// (`nppsSum_32f_Ctx`).
pub fn sum_32f(
    ctx: &NppContext,
    src: &DeviceBuffer<f32>,
    sum_out: &mut DeviceBuffer<f32>,
    scratch: &mut DeviceBuffer<u8>,
) -> Result<()> {
    sys::npps::load().map_err(|e| Error::Unavailable(e.to_string()))?;
    if src.is_empty() || sum_out.is_empty() {
        return Err(Error::InvalidInput(
            "signal source and output must be non-empty",
        ));
    }
    check_signal_contexts(ctx, &[src.context(), sum_out.context(), scratch.context()])?;
    let needed = sum_32f_scratch_bytes(ctx, src.len())?;
    if scratch.len() < needed {
        return Err(Error::Budget {
            requested: needed,
            available: scratch.len(),
        });
    }
    let src_ptr = src.cu_deviceptr() as *const f32;
    let src_len = src.len();
    let sum_ptr = sum_out.cu_deviceptr() as *mut f32;
    let scratch_ptr = scratch.cu_deviceptr() as *mut u8;
    enqueue_leased(
        ctx.stream(),
        [
            (src.storage(), Access::Read),
            (sum_out.storage(), Access::Write),
            (scratch.storage(), Access::Write),
        ],
        || {
            // SAFETY: `src`, `sum_out`, and `scratch` (at least `needed` bytes) are valid device
            // buffers on `ctx`'s CUDA context and leased on `ctx.stream()` until completion.
            check("nppsSum_32f_Ctx", unsafe {
                sys::nppsSum_32f_Ctx(src_ptr, src_len, sum_ptr, scratch_ptr, ctx.raw())
            })
        },
    )
}

/// Computes the sum of `src` into `sum_out[0]` (`nppsSum_32f_Ctx`), sizing and reusing `scratch`
/// within `budget` bytes on `ctx.stream()`.
pub fn sum_32f_with_scratch(
    ctx: &NppContext,
    src: &DeviceBuffer<f32>,
    sum_out: &mut DeviceBuffer<f32>,
    scratch: &mut Scratch,
    budget: usize,
) -> Result<()> {
    sys::npps::load().map_err(|e| Error::Unavailable(e.to_string()))?;
    if src.is_empty() || sum_out.is_empty() {
        return Err(Error::InvalidInput(
            "signal source and output must be non-empty",
        ));
    }
    check_signal_contexts(ctx, &[src.context(), sum_out.context()])?;
    let needed = sum_32f_scratch_bytes(ctx, src.len())?;
    let (ws_ptr, _) = scratch.reserve(ctx.stream(), needed, Some(budget))?;
    let src_ptr = src.cu_deviceptr() as *const f32;
    let src_len = src.len();
    let sum_ptr = sum_out.cu_deviceptr() as *mut f32;
    enqueue_leased(
        ctx.stream(),
        [
            (src.storage(), Access::Read),
            (sum_out.storage(), Access::Write),
        ],
        || {
            // SAFETY: `src` and `sum_out` are valid device buffers on `ctx`'s CUDA context leased
            // until `ctx.stream()` completes; `ws_ptr` spans at least `needed` bytes owned by
            // `scratch` on `ctx.stream()`.
            check("nppsSum_32f_Ctx", unsafe {
                sys::nppsSum_32f_Ctx(src_ptr, src_len, sum_ptr, ws_ptr as *mut u8, ctx.raw())
            })
        },
    )
}
