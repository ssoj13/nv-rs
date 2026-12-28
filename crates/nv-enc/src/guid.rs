//! Authoritative NVENC codec, profile, and preset GUIDs from `nvEncodeAPI.h`.
//!
//! **What.** Defines [`sys::GUID`] constants for codecs (H.264, HEVC, AV1), codec profiles, and
//! presets (`P1`–`P7`) because `nvEncodeAPI.h` declares them as `static const GUID` variables that
//! bindgen does not emit as Rust constants.
//! **Used by** [`crate`] for session initialization, preset queries, and capability checks.

use nv_enc_sys as sys;

/// Helper to construct a [`sys::GUID`] at compile time.
pub const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> sys::GUID {
    sys::GUID {
        Data1: d1,
        Data2: d2,
        Data3: d3,
        Data4: d4,
    }
}

/// H.264 / AVC codec GUID (`NV_ENC_CODEC_H264_GUID`).
pub const CODEC_H264: sys::GUID = guid(
    0x6bc82762,
    0x4e63,
    0x4ca4,
    [0xaa, 0x85, 0x1e, 0x50, 0xf3, 0x21, 0xf6, 0xbf],
);
/// HEVC / H.265 codec GUID (`NV_ENC_CODEC_HEVC_GUID`).
pub const CODEC_HEVC: sys::GUID = guid(
    0x790cdc88,
    0x4522,
    0x4d7b,
    [0x94, 0x25, 0xbd, 0xa9, 0x97, 0x5f, 0x76, 0x03],
);
/// AV1 codec GUID (`NV_ENC_CODEC_AV1_GUID`).
pub const CODEC_AV1: sys::GUID = guid(
    0x0a352289,
    0x0aa7,
    0x4759,
    [0x86, 0x2d, 0x5d, 0x15, 0xcd, 0x16, 0xd2, 0x54],
);

/// Auto-select codec profile (`NV_ENC_CODEC_PROFILE_AUTOSELECT_GUID`).
pub const PROFILE_AUTOSELECT: sys::GUID = guid(
    0xbfd6f8e7,
    0x233c,
    0x4341,
    [0x8b, 0x3e, 0x48, 0x18, 0x52, 0x38, 0x03, 0xf4],
);

/// H.264 Baseline profile (`NV_ENC_H264_PROFILE_BASELINE_GUID`).
pub const H264_BASELINE: sys::GUID = guid(
    0x0727bcaa,
    0x78c4,
    0x4c83,
    [0x8c, 0x2f, 0xef, 0x3d, 0xff, 0x26, 0x7c, 0x6a],
);
/// H.264 Main profile (`NV_ENC_H264_PROFILE_MAIN_GUID`).
pub const H264_MAIN: sys::GUID = guid(
    0x60b5c1d4,
    0x67fe,
    0x4790,
    [0x94, 0xd5, 0xc4, 0x72, 0x6d, 0x7b, 0x6e, 0x6d],
);
/// H.264 High profile (`NV_ENC_H264_PROFILE_HIGH_GUID`).
pub const H264_HIGH: sys::GUID = guid(
    0xe7cbc309,
    0x4f7a,
    0x4b89,
    [0xaf, 0x2a, 0xd5, 0x37, 0xc9, 0x2b, 0xe3, 0x10],
);
/// H.264 High 10 profile (`NV_ENC_H264_PROFILE_HIGH_10_GUID`).
pub const H264_HIGH_10: sys::GUID = guid(
    0x8f0c337e,
    0x186c,
    0x48e9,
    [0xa6, 0x9d, 0x7a, 0x83, 0x34, 0x08, 0x97, 0x58],
);
/// H.264 High 4:2:2 profile (`NV_ENC_H264_PROFILE_HIGH_422_GUID`).
pub const H264_HIGH_422: sys::GUID = guid(
    0xff3242e9,
    0x613c,
    0x4295,
    [0xa1, 0xe8, 0x2a, 0x7f, 0xe9, 0x4d, 0x81, 0x33],
);
/// H.264 High 4:4:4 profile (`NV_ENC_H264_PROFILE_HIGH_444_GUID`).
pub const H264_HIGH_444: sys::GUID = guid(
    0x7ac663cb,
    0xa598,
    0x4960,
    [0xb8, 0x44, 0x33, 0x9b, 0x26, 0x1a, 0x7d, 0x52],
);
/// H.264 Progressive High profile (`NV_ENC_H264_PROFILE_PROGRESSIVE_HIGH_GUID`).
pub const H264_PROGRESSIVE_HIGH: sys::GUID = guid(
    0xb405afac,
    0xf32b,
    0x417b,
    [0x89, 0xc4, 0x9a, 0xbe, 0xed, 0x3e, 0x59, 0x78],
);
/// H.264 Constrained High profile (`NV_ENC_H264_PROFILE_CONSTRAINED_HIGH_GUID`).
pub const H264_CONSTRAINED_HIGH: sys::GUID = guid(
    0xaec1bd87,
    0xe85b,
    0x48f2,
    [0x84, 0xc3, 0x98, 0xbc, 0xa6, 0x28, 0x50, 0x72],
);

/// HEVC Main profile (`NV_ENC_HEVC_PROFILE_MAIN_GUID`).
pub const HEVC_MAIN: sys::GUID = guid(
    0xb514c39a,
    0xb55b,
    0x40fa,
    [0x87, 0x8f, 0xf1, 0x25, 0x3b, 0x4d, 0xfd, 0xec],
);
/// HEVC Main 10 profile (`NV_ENC_HEVC_PROFILE_MAIN10_GUID`).
pub const HEVC_MAIN10: sys::GUID = guid(
    0xfa4d2b6c,
    0x3a5b,
    0x411a,
    [0x80, 0x18, 0x0a, 0x3f, 0x5e, 0x3c, 0x9b, 0xe5],
);
/// HEVC Format Range Extensions profile (`NV_ENC_HEVC_PROFILE_FREXT_GUID`).
pub const HEVC_FREXT: sys::GUID = guid(
    0x51ec32b5,
    0x1b4c,
    0x453c,
    [0x9c, 0xbd, 0xb6, 0x16, 0xbd, 0x62, 0x13, 0x41],
);

/// AV1 Main profile (`NV_ENC_AV1_PROFILE_MAIN_GUID`).
pub const AV1_MAIN: sys::GUID = guid(
    0x5f2a39f5,
    0xf14e,
    0x4f95,
    [0x9a, 0x9e, 0xb7, 0x6d, 0x56, 0x8f, 0xcf, 0x97],
);

/// Preset P1 (fastest, lowest quality; `NV_ENC_PRESET_P1_GUID`).
pub const PRESET_P1: sys::GUID = guid(
    0xfc0a8d3e,
    0x45f8,
    0x4cf8,
    [0x80, 0xc7, 0x29, 0x88, 0x71, 0x59, 0x0e, 0xbf],
);
/// Preset P2 (`NV_ENC_PRESET_P2_GUID`).
pub const PRESET_P2: sys::GUID = guid(
    0xf581cfb8,
    0x88d6,
    0x4381,
    [0x93, 0xf0, 0xdf, 0x13, 0xf9, 0xc2, 0x7d, 0xab],
);
/// Preset P3 (`NV_ENC_PRESET_P3_GUID`).
pub const PRESET_P3: sys::GUID = guid(
    0x36850110,
    0x3a07,
    0x441f,
    [0x94, 0xd5, 0x36, 0x70, 0x63, 0x1f, 0x91, 0xf6],
);
/// Preset P4 (medium; `NV_ENC_PRESET_P4_GUID`).
pub const PRESET_P4: sys::GUID = guid(
    0x90a7b826,
    0xdf06,
    0x4862,
    [0xb9, 0xd2, 0xcd, 0x6d, 0x73, 0xa0, 0x86, 0x81],
);
/// Preset P5 (`NV_ENC_PRESET_P5_GUID`).
pub const PRESET_P5: sys::GUID = guid(
    0x21c6e6b4,
    0x297a,
    0x4cba,
    [0x99, 0x8f, 0xb6, 0xcb, 0xde, 0x72, 0xad, 0xe3],
);
/// Preset P6 (`NV_ENC_PRESET_P6_GUID`).
pub const PRESET_P6: sys::GUID = guid(
    0x8e75c279,
    0x6299,
    0x4ab6,
    [0x83, 0x02, 0x0b, 0x21, 0x5a, 0x33, 0x5c, 0xf5],
);
/// Preset P7 (slowest, highest quality; `NV_ENC_PRESET_P7_GUID`).
pub const PRESET_P7: sys::GUID = guid(
    0x84848c12,
    0x6f71,
    0x4c13,
    [0x93, 0x1b, 0x53, 0xe2, 0x83, 0xf5, 0x79, 0x74],
);
