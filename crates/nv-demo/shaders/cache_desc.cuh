// Shared 128-byte runtime GPU cache descriptor and inline device helpers for `nv-demo`.
//
// Single source of truth for `struct NvCacheDesc` (C ABI verified against Rust `NvCacheDescPod`
// in `src/cuda_cache.rs`) and the L1.1 World-Space Multi-Res Radiance Hash Cache + L1.2 Coarse
// Analytical Sun-Visibility Cache device helpers included by both `raytracer.cu` and
// `cache_kernels.cu`.
//
// Zero external header dependencies (works in both `nvcc` and standalone NVRTC) and zero FP64
// (`double`) tokens anywhere in this header.

#ifndef NV_CACHE_DESC_CUH
#define NV_CACHE_DESC_CUH

// Feature enable bits in `NvCacheDesc::rc_flags`.
#define NV_CACHE_FLAG_RC 1u
#define NV_CACHE_FLAG_SUN_VIS 2u

// L1.1 World-Space Multi-Res Radiance Hash Cache constants (2^19 = 524,288 slots = 20 MiB VRAM).
#define NV_RC_CAPACITY (1u << 19u)
#define NV_RC_CAPACITY_MASK (NV_RC_CAPACITY - 1u)
#define NV_RC_PROBE_LEN 4u
#define NV_RC_FIXED_SCALE 2048.0f
#define NV_RC_WARM_COUNT 4u
#define NV_RC_INVALID_SLOT 0xFFFFFFFFu
#define NV_RC_MAX_SAMPLE_RADIANCE 64.0f
#define NV_RC_MAX_FRAME_SAMPLES 8192u

// L1.2 Coarse Analytical Sun-Visibility Cache constants (512x512 cols = 2 MiB; 256x32x256 2-bit = 512 KiB).
#define NV_SUN_GRID_XZ 256u
#define NV_SUN_GRID_Y 32u
#define NV_SUN_COL_DIM 512u
#define NV_SUN_VIS_LIT 0u
#define NV_SUN_VIS_OCCLUDED 1u
#define NV_SUN_VIS_BOUNDARY 2u
#define NV_SUN_VIS_DYNAMIC_CORRIDOR 3u
// Exact power-of-two IEEE-754 f16 sentinel below any world terrain altitude.
#define NV_SUN_COL_EMPTY_Y (-16384.0f)

struct __align__(16) NvCacheDesc {
    // --- Radiance Hash Cache (L1.1) ---
    unsigned long long rc_keys_ptr;      // uint64_t[rc_capacity_mask + 1] (0 = empty)
    unsigned long long rc_resolved_ptr;  // uint4[N]: (.xyz = float3 L_out_diffuse bits, .w = count_u16 | (age_u16 << 16))
    unsigned long long rc_accum_ptr;     // uint4[N]: (.xyz = fixed-point RGB * 2048, .w = frame sample count)
    unsigned int       rc_capacity_mask; // (1u << 19) - 1 = 524,287
    unsigned int       rc_flags;         // bit 0 = rc_enabled, bit 1 = sun_vis_enabled
    float              rc_base_cell_m;   // base world cell size in meters (default 0.25f)
    float              rc_pixel_angle;   // approx 2 * tan(vfov / 2) / height
    float              rc_cam_x;         // camera world X
    float              rc_cam_y;         // camera world Y
    float              rc_cam_z;         // camera world Z
    unsigned int       rc_frame_idx;     // monotonically advancing frame counter

    // --- Sun-Visibility Cache (L1.2) ---
    unsigned long long sun_cols_ptr;     // uint2[512 * 512]: 4 x f16 (y_ground, y_top, y_ov0, y_ov1)
    unsigned long long sun_vis_ptr;      // uint32_t[(256 * 32 * 256) / 16]: 2-bit macro-cell visibility
    float              sun_origin_x;     // macro-grid world min X
    float              sun_origin_y;     // macro-grid world min Y
    float              sun_origin_z;     // macro-grid world min Z
    float              sun_cell_xz;      // macro-cell XZ extent in meters (256 cells)
    float              sun_cell_y;       // macro-cell Y extent in meters (32 cells)
    float              sun_col_cell_xz;  // column-span XZ extent in meters (512 cols = sun_cell_xz * 0.5f)
    float              sun_col_y_top;    // downward bake ray start Y (above tallest static geometry)
    float              sun_col_y_min;    // downward bake ray bottom Y (below lowest static geometry)
    unsigned int       sun_grid_xz;      // 256u
    unsigned int       sun_grid_y;       // 32u
    unsigned int       sun_col_dim;      // 512u
    unsigned int       _pad0;            // explicit alignment padding (0)
    unsigned int       _pad1;            // explicit alignment padding (0)
    unsigned int       _pad2;            // explicit alignment padding (0)
};

static_assert(sizeof(NvCacheDesc) == 128, "NvCacheDesc must be exactly 128 bytes");
#if !defined(__CUDACC_RTC__)
static_assert(__builtin_offsetof(NvCacheDesc, rc_keys_ptr) == 0, "NvCacheDesc::rc_keys_ptr offset");
static_assert(__builtin_offsetof(NvCacheDesc, rc_resolved_ptr) == 8, "NvCacheDesc::rc_resolved_ptr offset");
static_assert(__builtin_offsetof(NvCacheDesc, rc_accum_ptr) == 16, "NvCacheDesc::rc_accum_ptr offset");
static_assert(__builtin_offsetof(NvCacheDesc, rc_capacity_mask) == 24, "NvCacheDesc::rc_capacity_mask offset");
static_assert(__builtin_offsetof(NvCacheDesc, rc_flags) == 28, "NvCacheDesc::rc_flags offset");
static_assert(__builtin_offsetof(NvCacheDesc, rc_base_cell_m) == 32, "NvCacheDesc::rc_base_cell_m offset");
static_assert(__builtin_offsetof(NvCacheDesc, rc_pixel_angle) == 36, "NvCacheDesc::rc_pixel_angle offset");
static_assert(__builtin_offsetof(NvCacheDesc, rc_cam_x) == 40, "NvCacheDesc::rc_cam_x offset");
static_assert(__builtin_offsetof(NvCacheDesc, rc_cam_y) == 44, "NvCacheDesc::rc_cam_y offset");
static_assert(__builtin_offsetof(NvCacheDesc, rc_cam_z) == 48, "NvCacheDesc::rc_cam_z offset");
static_assert(__builtin_offsetof(NvCacheDesc, rc_frame_idx) == 52, "NvCacheDesc::rc_frame_idx offset");
static_assert(__builtin_offsetof(NvCacheDesc, sun_cols_ptr) == 56, "NvCacheDesc::sun_cols_ptr offset");
static_assert(__builtin_offsetof(NvCacheDesc, sun_vis_ptr) == 64, "NvCacheDesc::sun_vis_ptr offset");
static_assert(__builtin_offsetof(NvCacheDesc, sun_origin_x) == 72, "NvCacheDesc::sun_origin_x offset");
static_assert(__builtin_offsetof(NvCacheDesc, sun_origin_y) == 76, "NvCacheDesc::sun_origin_y offset");
static_assert(__builtin_offsetof(NvCacheDesc, sun_origin_z) == 80, "NvCacheDesc::sun_origin_z offset");
static_assert(__builtin_offsetof(NvCacheDesc, sun_cell_xz) == 84, "NvCacheDesc::sun_cell_xz offset");
static_assert(__builtin_offsetof(NvCacheDesc, sun_cell_y) == 88, "NvCacheDesc::sun_cell_y offset");
static_assert(__builtin_offsetof(NvCacheDesc, sun_col_cell_xz) == 92, "NvCacheDesc::sun_col_cell_xz offset");
static_assert(__builtin_offsetof(NvCacheDesc, sun_col_y_top) == 96, "NvCacheDesc::sun_col_y_top offset");
static_assert(__builtin_offsetof(NvCacheDesc, sun_col_y_min) == 100, "NvCacheDesc::sun_col_y_min offset");
static_assert(__builtin_offsetof(NvCacheDesc, sun_grid_xz) == 104, "NvCacheDesc::sun_grid_xz offset");
static_assert(__builtin_offsetof(NvCacheDesc, sun_grid_y) == 108, "NvCacheDesc::sun_grid_y offset");
static_assert(__builtin_offsetof(NvCacheDesc, sun_col_dim) == 112, "NvCacheDesc::sun_col_dim offset");
static_assert(__builtin_offsetof(NvCacheDesc, _pad2) == 124, "NvCacheDesc::_pad2 offset");
#endif

// Converts float32 -> IEEE-754 binary16 without `<cuda_fp16.h>` (NVRTC & nvcc compatible).
__forceinline__ __device__ unsigned short nv_cache_f32_to_f16(float v) {
    float c = isfinite(v) ? fminf(fmaxf(v, -65000.0f), 65000.0f) : NV_SUN_COL_EMPTY_Y;
    unsigned short h;
    asm("cvt.rn.f16.f32 %0, %1;" : "=h"(h) : "f"(c));
    return h;
}

// Converts IEEE-754 binary16 -> float32 without `<cuda_fp16.h>` (NVRTC & nvcc compatible).
__forceinline__ __device__ float nv_cache_f16_to_f32(unsigned short h) {
    float v;
    asm("cvt.f32.f16 %0, %1;" : "=f"(v) : "h"(h));
    return v;
}

// Packs one 512x512 sun-column span `(y_ground, y_top, y_ov0, y_ov1)` into 8 B (`uint2` = 4 x f16).
// Convention:
// - Empty column: all four values set to `NV_SUN_COL_EMPTY_Y`.
// - Solid column (no overhang): `y_ground = y_top = hit_y`, `y_ov0 = y_ov1 = NV_SUN_COL_EMPTY_Y`.
// - Overhang / bridge column: lower solid `(-inf, y_ground]`, upper solid `[y_ov0, y_ov1]` with
//   `y_ov1 > y_ov0` and `y_top = fmaxf(y_ground, y_ov1)`.
__forceinline__ __device__ uint2 nv_sun_col_pack(
    float y_ground,
    float y_top,
    float y_ov0,
    float y_ov1
) {
    const unsigned int h0 = (unsigned int)nv_cache_f32_to_f16(y_ground);
    const unsigned int h1 = (unsigned int)nv_cache_f32_to_f16(y_top);
    const unsigned int h2 = (unsigned int)nv_cache_f32_to_f16(y_ov0);
    const unsigned int h3 = (unsigned int)nv_cache_f32_to_f16(y_ov1);
    return make_uint2(h0 | (h1 << 16u), h2 | (h3 << 16u));
}

// Unpacks one 8 B sun-column span into `(y_ground, y_top, y_ov0, y_ov1)`.
__forceinline__ __device__ void nv_sun_col_unpack(
    uint2 packed,
    float* y_ground,
    float* y_top,
    float* y_ov0,
    float* y_ov1
) {
    *y_ground = nv_cache_f16_to_f32((unsigned short)(packed.x & 0xFFFFu));
    *y_top    = nv_cache_f16_to_f32((unsigned short)(packed.x >> 16u));
    *y_ov0    = nv_cache_f16_to_f32((unsigned short)(packed.y & 0xFFFFu));
    *y_ov1    = nv_cache_f16_to_f32((unsigned short)(packed.y >> 16u));
}

// Computes a non-zero 64-bit multi-resolution spatial hash key for `(pos, normal, lod)`.
// LOD scales cell size with camera distance (`0.25 m` near camera up to `0.25 * 2^15` far away).
__forceinline__ __device__ unsigned long long nv_rc_compute_key(
    float3 pos,
    float3 normal,
    float3 cam_pos,
    float base_cell,
    float pixel_angle
) {
    const float dx = pos.x - cam_pos.x;
    const float dy = pos.y - cam_pos.y;
    const float dz = pos.z - cam_pos.z;
    const float dist = sqrtf(dx * dx + dy * dy + dz * dz);
    const float safe_base = fmaxf(base_cell, 1.0e-3f);
    const float target = dist * fmaxf(pixel_angle, 1.0e-5f) * 16.0f;
    const float lod_f = floorf(log2f(fmaxf(target / safe_base, 1.0f)));
    const unsigned int lod = (unsigned int)fminf(fmaxf(lod_f, 0.0f), 15.0f);
    const float cell = safe_base * exp2f((float)lod);
    const float inv_cell = 1.0f / cell;

    // Tiny normal offset prevents grid-plane Z-fighting on axis-aligned floors and walls.
    const float bias = 0.01f * cell;
    const int qx = (int)floorf((pos.x + normal.x * bias) * inv_cell);
    const int qy = (int)floorf((pos.y + normal.y * bias) * inv_cell);
    const int qz = (int)floorf((pos.z + normal.z * bias) * inv_cell);

    const float ax = fabsf(normal.x);
    const float ay = fabsf(normal.y);
    const float az = fabsf(normal.z);
    unsigned int face6;
    if (ax >= ay && ax >= az) {
        face6 = (normal.x >= 0.0f) ? 0u : 1u;
    } else if (ay >= az) {
        face6 = (normal.y >= 0.0f) ? 2u : 3u;
    } else {
        face6 = (normal.z >= 0.0f) ? 4u : 5u;
    }

    unsigned long long k = 0x9E3779B97F4A7C15ull;
    k ^= (unsigned long long)(unsigned int)qx * 0xBF58476D1CE4E5B9ull;
    k = (k ^ (k >> 30u)) * 0x94D049BB133111EBull;
    k ^= (unsigned long long)(unsigned int)qy * 0x9E3779B97F4A7C15ull;
    k = (k ^ (k >> 27u)) * 0xBF58476D1CE4E5B9ull;
    k ^= (unsigned long long)(unsigned int)qz * 0x94D049BB133111EBull;
    k = (k ^ (k >> 31u)) * 0xD6E8FEB86659FD93ull;
    k ^= (unsigned long long)((face6 << 4u) | (lod & 0xFu)) * 0xA0761D6478BD642Full;
    k ^= k >> 33u;
    k *= 0xFF51AFD7ED558CCDull;
    k ^= k >> 33u;
    k *= 0xC4CEB9FE1A85EC53ull;
    k ^= k >> 33u;
    return (k == 0ull) ? 1ull : k;
}

// Probes the L1.1 radiance hash table with a K=4 linear window (`__ldg` read-only cache path).
// Returns `true` iff a matching warm entry (`count >= NV_RC_WARM_COUNT`) with finite radiance is
// found; always writes the matched or first-empty candidate slot (or `NV_RC_INVALID_SLOT`) to
// `out_slot` when non-null.
__forceinline__ __device__ bool nv_rc_probe(
    const NvCacheDesc* desc,
    unsigned long long key,
    float3* out_radiance,
    unsigned int* out_slot
) {
    if (!desc
        || (desc->rc_flags & NV_CACHE_FLAG_RC) == 0u
        || desc->rc_keys_ptr == 0ull
        || desc->rc_resolved_ptr == 0ull
        || key == 0ull) {
        if (out_slot) *out_slot = NV_RC_INVALID_SLOT;
        return false;
    }

    const unsigned long long* keys =
        reinterpret_cast<const unsigned long long*>(desc->rc_keys_ptr);
    const uint4* resolved = reinterpret_cast<const uint4*>(desc->rc_resolved_ptr);
    const unsigned int mask = desc->rc_capacity_mask;
    const unsigned int base = ((unsigned int)key) & mask;
    unsigned int candidate = NV_RC_INVALID_SLOT;

    for (unsigned int p = 0u; p < NV_RC_PROBE_LEN; ++p) {
        const unsigned int slot = (base + p) & mask;
        const unsigned long long k = __ldg(&keys[slot]);
        if (k == key) {
            if (out_slot) *out_slot = slot;
            const uint4 raw = __ldg(&resolved[slot]);
            const unsigned int count = raw.w & 0xFFFFu;
            if (count >= NV_RC_WARM_COUNT) {
                const float rx = __uint_as_float(raw.x);
                const float ry = __uint_as_float(raw.y);
                const float rz = __uint_as_float(raw.z);
                if (isfinite(rx) && isfinite(ry) && isfinite(rz)) {
                    if (out_radiance) *out_radiance = make_float3(rx, ry, rz);
                    return true;
                }
            }
            return false;
        }
        if (k == 0ull && candidate == NV_RC_INVALID_SLOT) {
            candidate = slot;
        }
    }

    if (out_slot) *out_slot = candidate;
    return false;
}

// Accumulates one outgoing diffuse radiance sample `L_out` into the K=4 window for `key` using
// L2-coherent `atomicCAS` key claim and fixed-point `atomicAdd` (zero read-write race with
// `rc_resolved_ptr`).
__forceinline__ __device__ void nv_rc_accum(
    const NvCacheDesc* desc,
    unsigned long long key,
    float3 L_out
) {
    if (!desc
        || (desc->rc_flags & NV_CACHE_FLAG_RC) == 0u
        || desc->rc_keys_ptr == 0ull
        || desc->rc_accum_ptr == 0ull
        || key == 0ull) {
        return;
    }
    if (!isfinite(L_out.x) || !isfinite(L_out.y) || !isfinite(L_out.z)) {
        return;
    }

    const float rx = fminf(fmaxf(L_out.x, 0.0f), NV_RC_MAX_SAMPLE_RADIANCE);
    const float ry = fminf(fmaxf(L_out.y, 0.0f), NV_RC_MAX_SAMPLE_RADIANCE);
    const float rz = fminf(fmaxf(L_out.z, 0.0f), NV_RC_MAX_SAMPLE_RADIANCE);
    const unsigned int qx = (unsigned int)(rx * NV_RC_FIXED_SCALE + 0.5f);
    const unsigned int qy = (unsigned int)(ry * NV_RC_FIXED_SCALE + 0.5f);
    const unsigned int qz = (unsigned int)(rz * NV_RC_FIXED_SCALE + 0.5f);

    unsigned long long* keys = reinterpret_cast<unsigned long long*>(desc->rc_keys_ptr);
    uint4* accum = reinterpret_cast<uint4*>(desc->rc_accum_ptr);
    const unsigned int mask = desc->rc_capacity_mask;
    const unsigned int base = ((unsigned int)key) & mask;

    for (unsigned int p = 0u; p < NV_RC_PROBE_LEN; ++p) {
        const unsigned int slot = (base + p) & mask;
        // Fast path: existing keys are immutable during RT, so a plain match skips `atomicCAS`.
        unsigned long long k = keys[slot];
        if (k != key) {
            if (k != 0ull) {
                continue;
            }
            const unsigned long long prev = atomicCAS(&keys[slot], 0ull, key);
            if (prev != 0ull && prev != key) {
                continue;
            }
        }
        // Cap per-frame sample count to prevent u32 fixed-point overflow and hot-cell contention.
        if (accum[slot].w < NV_RC_MAX_FRAME_SAMPLES) {
            atomicAdd(&accum[slot].x, qx);
            atomicAdd(&accum[slot].y, qy);
            atomicAdd(&accum[slot].z, qz);
            atomicAdd(&accum[slot].w, 1u);
        }
        return;
    }
}

// Queries the L1.2 2-bit macro-cell sun-visibility grid at world position `pos`.
// Returns: 0 = LIT, 1 = OCCLUDED, 2 = BOUNDARY, 3 = DYNAMIC_CORRIDOR.
// Always returns `NV_SUN_VIS_BOUNDARY` (2) when disabled or outside grid bounds.
__forceinline__ __device__ unsigned int nv_sun_vis_query(
    const NvCacheDesc* desc,
    float3 pos
) {
    if (!desc
        || (desc->rc_flags & NV_CACHE_FLAG_SUN_VIS) == 0u
        || desc->sun_vis_ptr == 0ull
        || desc->sun_grid_xz == 0u
        || desc->sun_grid_y == 0u) {
        return NV_SUN_VIS_BOUNDARY;
    }

    const float inv_xz = 1.0f / fmaxf(desc->sun_cell_xz, 1.0e-3f);
    const float inv_y = 1.0f / fmaxf(desc->sun_cell_y, 1.0e-3f);
    const int ix = (int)floorf((pos.x - desc->sun_origin_x) * inv_xz);
    const int iy = (int)floorf((pos.y - desc->sun_origin_y) * inv_y);
    const int iz = (int)floorf((pos.z - desc->sun_origin_z) * inv_xz);

    if (ix < 0 || ix >= (int)desc->sun_grid_xz
        || iy < 0 || iy >= (int)desc->sun_grid_y
        || iz < 0 || iz >= (int)desc->sun_grid_xz) {
        return NV_SUN_VIS_BOUNDARY;
    }

    const unsigned int cell_idx =
        (((unsigned int)iy * desc->sun_grid_xz + (unsigned int)iz) * desc->sun_grid_xz)
        + (unsigned int)ix;
    const unsigned int word_idx = cell_idx >> 4u;
    const unsigned int shift = (cell_idx & 15u) << 1u;
    const unsigned int* words = reinterpret_cast<const unsigned int*>(desc->sun_vis_ptr);
    return (__ldg(&words[word_idx]) >> shift) & 3u;
}

#endif // NV_CACHE_DESC_CUH
