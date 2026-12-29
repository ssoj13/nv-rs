//! Umbrella facade crate for the `nv-rs` NVIDIA library ecosystem.
//!
//! **What.** Re-exports `cuda-core`, `cuda-bindings`, and any subset of the safe `nv-*` wrapper
//! crates behind fine-grained Cargo feature flags (`optix`, `cublas`, `cufft`, `curand`,
//! `cusolver`, `cusparse`, `cudnn`, `comp`, `cufile`, `nccl`, `rtc`, `cupti`, `ml`, `api`, `enc`,
//! `dec`, `ofa`, `npp`, `jpeg`, `ngx`, `wgpu`, `kit`, plus `kit-ngx` and `kit-wgpu` to forward
//! `nv-kit`'s optional `ngx` and `wgpu` features) and convenience bundle features (`math`, `media`,
//! `graphics`, `telemetry`).
//!
//! **Why.** Gives downstream applications a single crates.io dependency (`nv-rs`) with unified
//! versioning while paying zero compile-time or binary-size cost for unused NVIDIA SDKs.
//!
//! **Uses.** `cuda-core`, `cuda-bindings`, and whichever `nv-*` crates are enabled via features.
//! **Used by.** Downstream Rust GPU, VFX, simulation, and ML applications.

#![cfg_attr(docsrs, feature(doc_cfg))]

pub use cuda_bindings;
pub use cuda_core;

#[cfg(feature = "loader")]
#[cfg_attr(docsrs, doc(cfg(feature = "loader")))]
pub use nv_loader as loader;

#[cfg(feature = "cuda-ext")]
#[cfg_attr(docsrs, doc(cfg(feature = "cuda-ext")))]
pub use nv_cuda_ext as cuda_ext;

#[cfg(feature = "optix")]
#[cfg_attr(docsrs, doc(cfg(feature = "optix")))]
pub use nv_optix as optix;

#[cfg(feature = "cublas")]
#[cfg_attr(docsrs, doc(cfg(feature = "cublas")))]
pub use nv_cublas as cublas;

#[cfg(feature = "cufft")]
#[cfg_attr(docsrs, doc(cfg(feature = "cufft")))]
pub use nv_cufft as cufft;

#[cfg(feature = "curand")]
#[cfg_attr(docsrs, doc(cfg(feature = "curand")))]
pub use nv_curand as curand;

#[cfg(feature = "cusolver")]
#[cfg_attr(docsrs, doc(cfg(feature = "cusolver")))]
pub use nv_cusolver as cusolver;

#[cfg(feature = "cusparse")]
#[cfg_attr(docsrs, doc(cfg(feature = "cusparse")))]
pub use nv_cusparse as cusparse;

#[cfg(feature = "cudnn")]
#[cfg_attr(docsrs, doc(cfg(feature = "cudnn")))]
pub use nv_cudnn as cudnn;

#[cfg(feature = "comp")]
#[cfg_attr(docsrs, doc(cfg(feature = "comp")))]
pub use nv_comp as comp;

#[cfg(feature = "cufile")]
#[cfg_attr(docsrs, doc(cfg(feature = "cufile")))]
pub use nv_cufile as cufile;

#[cfg(feature = "nccl")]
#[cfg_attr(docsrs, doc(cfg(feature = "nccl")))]
pub use nv_nccl as nccl;

#[cfg(feature = "rtc")]
#[cfg_attr(docsrs, doc(cfg(feature = "rtc")))]
pub use nv_rtc as rtc;

#[cfg(feature = "cupti")]
#[cfg_attr(docsrs, doc(cfg(feature = "cupti")))]
pub use nv_cupti as cupti;

#[cfg(feature = "ml")]
#[cfg_attr(docsrs, doc(cfg(feature = "ml")))]
pub use nv_ml as ml;

#[cfg(feature = "api")]
#[cfg_attr(docsrs, doc(cfg(feature = "api")))]
pub use nv_api as api;

#[cfg(feature = "enc")]
#[cfg_attr(docsrs, doc(cfg(feature = "enc")))]
pub use nv_enc as enc;

#[cfg(feature = "dec")]
#[cfg_attr(docsrs, doc(cfg(feature = "dec")))]
pub use nv_dec as dec;

#[cfg(feature = "ofa")]
#[cfg_attr(docsrs, doc(cfg(feature = "ofa")))]
pub use nv_ofa as ofa;

#[cfg(feature = "npp")]
#[cfg_attr(docsrs, doc(cfg(feature = "npp")))]
pub use nv_npp as npp;

#[cfg(feature = "jpeg")]
#[cfg_attr(docsrs, doc(cfg(feature = "jpeg")))]
pub use nv_jpeg as jpeg;

#[cfg(feature = "ngx")]
#[cfg_attr(docsrs, doc(cfg(feature = "ngx")))]
pub use nv_ngx as ngx;

#[cfg(feature = "wgpu")]
#[cfg_attr(docsrs, doc(cfg(feature = "wgpu")))]
pub use nv_wgpu as wgpu;

#[cfg(feature = "kit")]
#[cfg_attr(docsrs, doc(cfg(feature = "kit")))]
pub use nv_kit as kit;
