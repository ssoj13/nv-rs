// Standalone NVRTC CUDA maintenance kernels for `nv-demo`'s runtime GPU caches (`cuda_cache.rs`):
// 1. `rc_resolve_kernel`: merges per-frame fixed-point radiance accumulations (`rc_accum_ptr`) into
//    read-only EMA-filtered radiance slots (`rc_resolved_ptr`) and evicts stale entries (`age > max_age`).
// 2. `sun_vis_sweep_kernel`: sweeps the `512x512` analytical static column-span table (`sun_cols_ptr`)
//    along `sun_dir` into the `256x32x256` 2-bit macro-cell visibility grid (`sun_vis_ptr`) with
//    zero atomics via half-warp shuffle packing.
//
// Zero external header dependencies and zero FP64 (`double`) tokens.

#ifndef NV_CACHE_DESC_CUH
#include "cache_desc.cuh"
#endif

// Returns a 32-bit mask with bits `[lo..=hi]` set, clamped cleanly to `[0, 31]` (zero shift UB).
static __forceinline__ __device__ unsigned int nv_bit_range_mask(int lo, int hi) {
    if (hi < 0 || lo > 31 || lo > hi) {
        return 0u;
    }
    const unsigned int u_lo = (lo < 0) ? 0u : (unsigned int)lo;
    const unsigned int u_hi = (hi > 31) ? 31u : (unsigned int)hi;
    const unsigned int width = u_hi - u_lo + 1u;
    const unsigned int ones = (width >= 32u) ? 0xFFFFFFFFu : ((1u << width) - 1u);
    return ones << u_lo;
}

// Resolves one frame of L1.1 radiance hash accumulations (`accum -> resolved`) and ages/evicts
// untouched hash slots. 1D grid over `[0..=desc.rc_capacity_mask]`.
extern "C" __global__ void rc_resolve_kernel(
    NvCacheDesc desc,
    float alpha_min,
    unsigned int max_age
) {
    const unsigned int i = blockIdx.x * blockDim.x + threadIdx.x;
    if (i > desc.rc_capacity_mask) {
        return;
    }
    if (desc.rc_keys_ptr == 0ull || desc.rc_resolved_ptr == 0ull || desc.rc_accum_ptr == 0ull) {
        return;
    }

    unsigned long long* keys = reinterpret_cast<unsigned long long*>(desc.rc_keys_ptr);
    uint4* resolved = reinterpret_cast<uint4*>(desc.rc_resolved_ptr);
    uint4* accum = reinterpret_cast<uint4*>(desc.rc_accum_ptr);

    const uint4 a = accum[i];
    if (a.w > 0u) {
        const float inv = 1.0f / (NV_RC_FIXED_SCALE * (float)a.w);
        const float lx = (float)a.x * inv;
        const float ly = (float)a.y * inv;
        const float lz = (float)a.z * inv;

        const uint4 prev = resolved[i];
        const unsigned int old_count = prev.w & 0xFFFFu;
        const float px = __uint_as_float(prev.x);
        const float py = __uint_as_float(prev.y);
        const float pz = __uint_as_float(prev.z);

        const float a_min = fminf(fmaxf(alpha_min, 0.01f), 1.0f);
        const float alpha = fmaxf(1.0f / ((float)old_count + 1.0f), a_min);

        float nx, ny, nz;
        if (old_count == 0u || !isfinite(px) || !isfinite(py) || !isfinite(pz)) {
            nx = lx;
            ny = ly;
            nz = lz;
        } else {
            const float one_m_a = 1.0f - alpha;
            nx = px * one_m_a + lx * alpha;
            ny = py * one_m_a + ly * alpha;
            nz = pz * one_m_a + lz * alpha;
        }

        const unsigned int sum_count = old_count + a.w;
        const unsigned int new_count = (sum_count > 65535u) ? 65535u : sum_count;
        // Age resets to 0 in the upper 16 bits.
        resolved[i] = make_uint4(
            __float_as_uint(nx),
            __float_as_uint(ny),
            __float_as_uint(nz),
            new_count
        );
        accum[i] = make_uint4(0u, 0u, 0u, 0u);
    } else {
        const unsigned long long k = keys[i];
        if (k != 0ull) {
            const uint4 prev = resolved[i];
            const unsigned int count = prev.w & 0xFFFFu;
            const unsigned int age = (prev.w >> 16u) + 1u;
            if (age > max_age) {
                keys[i] = 0ull;
                resolved[i] = make_uint4(0u, 0u, 0u, 0u);
            } else {
                const unsigned int next_packed = count | (age << 16u);
                resolved[i] = make_uint4(prev.x, prev.y, prev.z, next_packed);
            }
        }
    }
}

// Conservative 2D DDA sun-visibility sweep from the `512x512` static column-span table
// (`desc.sun_cols_ptr`) into the `256x32x256` 2-bit macro-cell grid (`desc.sun_vis_ptr`).
//
// Launch geometry: `blockDim = (32, 8, 1)`, `gridDim = (sun_grid_xz / 32, sun_grid_xz / 8, 1)`.
// Each thread sweeps all 32 Y cells of one `(ix, iz)` stack in a single 4-strip 2D DDA pass
// (2 interior strips + 2 one-column dilation strips, with +-2.5 degree sun-cone margins), then
// packs 16 adjacent X lanes into one coalesced `uint32_t` store via `__shfl_xor_sync` (zero atomics).
extern "C" __global__ void sun_vis_sweep_kernel(
    NvCacheDesc desc,
    float sun_dir_x,
    float sun_dir_y,
    float sun_dir_z
) {
    const unsigned int ix = blockIdx.x * blockDim.x + threadIdx.x;
    const unsigned int iz = blockIdx.y * blockDim.y + threadIdx.y;
    if (ix >= desc.sun_grid_xz || iz >= desc.sun_grid_xz) {
        return;
    }
    if (desc.sun_cols_ptr == 0ull || desc.sun_vis_ptr == 0ull) {
        return;
    }

    const uint2* cols = reinterpret_cast<const uint2*>(desc.sun_cols_ptr);
    unsigned int* vis_words = reinterpret_cast<unsigned int*>(desc.sun_vis_ptr);
    const unsigned int col_dim = desc.sun_col_dim;
    const unsigned int words_per_row = desc.sun_grid_xz >> 4u;
    const unsigned int lane16 = threadIdx.x & 15u;
    const unsigned int half_mask = (threadIdx.x < 16u) ? 0x0000FFFFu : 0xFFFF0000u;

    const float sun_len = sqrtf(
        sun_dir_x * sun_dir_x + sun_dir_y * sun_dir_y + sun_dir_z * sun_dir_z
    );
    const bool sun_below = (!isfinite(sun_len) || sun_len < 1.0e-5f || sun_dir_y <= 0.0f);
    const float inv_len = sun_below ? 0.0f : (1.0f / sun_len);
    const float sx = sun_dir_x * inv_len;
    const float sy = sun_dir_y * inv_len;
    const float sz = sun_dir_z * inv_len;

    // Fast path: night / below horizon -> OCCLUDED everywhere; extreme grazing horizon -> BOUNDARY.
    if (sun_below || sy <= 0.03f) {
        const unsigned int code = sun_below ? NV_SUN_VIS_OCCLUDED : NV_SUN_VIS_BOUNDARY;
        unsigned int w = code << (lane16 << 1u);
        w |= __shfl_xor_sync(half_mask, w, 1u);
        w |= __shfl_xor_sync(half_mask, w, 2u);
        w |= __shfl_xor_sync(half_mask, w, 4u);
        w |= __shfl_xor_sync(half_mask, w, 8u);
        if (lane16 == 0u) {
            for (unsigned int iy = 0u; iy < desc.sun_grid_y; ++iy) {
                const unsigned int word_idx =
                    ((iy * desc.sun_grid_xz + iz) * words_per_row) + (ix >> 4u);
                vis_words[word_idx] = w;
            }
        }
        return;
    }

    const float cell_y = fmaxf(desc.sun_cell_y, 0.1f);
    const float inv_cell_y = 1.0f / cell_y;
    const float col_cell = fmaxf(desc.sun_col_cell_xz, 0.1f);
    const float cell_diag = 1.41421356f * fmaxf(desc.sun_cell_xz, 0.2f);
    const float empty_thresh = NV_SUN_COL_EMPTY_Y + 1.0f;

    // Inspect the macro-cell's own 2x2 interior columns.
    const unsigned int cx0 = ix * 2u;
    const unsigned int cz0 = iz * 2u;
    float local_ground_min = 1.0e30f;
    float local_ground_max = NV_SUN_COL_EMPTY_Y;
    float local_top_max = NV_SUN_COL_EMPTY_Y;
    float local_solid_min_top = 1.0e30f;
    bool local_any_valid = false;
    bool local_all_solid = true;
    bool local_has_overhang = false;
    unsigned int local_ov_all_occ = 0xFFFFFFFFu;
    unsigned int local_ov_any_blk = 0u;

    for (unsigned int dz = 0u; dz < 2u; ++dz) {
        for (unsigned int dx = 0u; dx < 2u; ++dx) {
            const unsigned int c_x = cx0 + dx;
            const unsigned int c_z = cz0 + dz;
            if (c_x < col_dim && c_z < col_dim) {
                float yg, yt, yov0, yov1;
                nv_sun_col_unpack(__ldg(&cols[c_z * col_dim + c_x]), &yg, &yt, &yov0, &yov1);
                if (yt > empty_thresh) {
                    local_any_valid = true;
                    const bool has_ov = (yov1 > yov0 && yov0 > empty_thresh);
                    const float g_val = (yg > empty_thresh) ? yg : yt;
                    if (g_val < local_ground_min) local_ground_min = g_val;
                    if (g_val > local_ground_max) local_ground_max = g_val;
                    if (yt > local_top_max) local_top_max = yt;
                    const float solid_top = has_ov ? g_val : yt;
                    if (solid_top < local_solid_min_top) local_solid_min_top = solid_top;
                    if (has_ov) {
                        local_has_overhang = true;
                        // Any cell strictly below an overhead bridge/canopy inside this column.
                        const int blk_hi = (int)floorf((yov1 + 0.25f - desc.sun_origin_y) * inv_cell_y);
                        local_ov_any_blk |= nv_bit_range_mask(0, blk_hi);
                        const int occ_hi = (int)floorf((yov0 - 0.20f - desc.sun_origin_y) * inv_cell_y) - 1;
                        local_ov_all_occ &= nv_bit_range_mask(0, occ_hi);
                    } else {
                        local_ov_all_occ = 0u;
                    }
                } else {
                    local_all_solid = false;
                    local_ov_all_occ = 0u;
                }
            } else {
                local_all_solid = false;
                local_ov_all_occ = 0u;
            }
        }
    }
    if (!local_any_valid) {
        local_ground_min = NV_SUN_COL_EMPTY_Y;
    }

    unsigned int any_blk = local_ov_any_blk;
    unsigned int underground_occ = 0u;
    if (local_all_solid && local_solid_min_top < 1.0e20f) {
        const int ug_hi =
            (int)floorf((local_solid_min_top - 0.15f - desc.sun_origin_y) * inv_cell_y) - 1;
        underground_occ = nv_bit_range_mask(0, ug_hi);
    }
    // A steep height jump (> 1 m wall/cliff) inside the 4x4 m cell itself marks it BOUNDARY up to top.
    if (local_any_valid && (local_top_max - local_ground_min) > 1.0f) {
        const int step_hi = (int)floorf((local_top_max + 0.25f - desc.sun_origin_y) * inv_cell_y);
        any_blk |= nv_bit_range_mask(0, step_hi);
    }

    const float horiz = sqrtf(sx * sx + sz * sz);
    unsigned int all_occ = 0xFFFFFFFFu;

    if (horiz < 1.0e-4f) {
        // Sun directly overhead: only overhead overhangs or underground cells occlude; 1-col halo
        // guards tall adjacent walls for conservative LIT classification.
        all_occ = underground_occ | (local_has_overhang ? local_ov_all_occ : 0u);
        for (int oz = -1; oz <= 2; ++oz) {
            const int cz = (int)cz0 + oz;
            if (cz < 0 || cz >= (int)col_dim) continue;
            for (int ox = -1; ox <= 2; ++ox) {
                const int cx = (int)cx0 + ox;
                if (cx < 0 || cx >= (int)col_dim) continue;
                if (ox >= 0 && ox <= 1 && oz >= 0 && oz <= 1) continue;
                float yg, yt, yov0, yov1;
                nv_sun_col_unpack(__ldg(&cols[(unsigned int)cz * col_dim + (unsigned int)cx]), &yg, &yt, &yov0, &yov1);
                if (yt > empty_thresh && (!local_any_valid || yt > local_ground_max + 0.35f)) {
                    const int hi = (int)floorf((yt + 0.25f - desc.sun_origin_y) * inv_cell_y);
                    any_blk |= nv_bit_range_mask(0, hi);
                }
            }
        }
    } else {
        const float hx = sx / horiz;
        const float hz = sz / horiz;
        const float elev = atan2f(sy, horiz);
        // +-2.5 degree conservative sun-cone margin (0.04363323 rad).
        const float tan_hi = tanf(fminf(elev + 0.04363323f, 1.55334f));
        const float tan_lo = tanf(fmaxf(elev - 0.04363323f, 0.01f));

        const int step_x = (hx >= 0.0f) ? 1 : -1;
        const int step_z = (hz >= 0.0f) ? 1 : -1;
        const float t_delta_x = (fabsf(hx) > 1.0e-6f) ? (col_cell / fabsf(hx)) : 1.0e30f;
        const float t_delta_z = (fabsf(hz) > 1.0e-6f) ? (col_cell / fabsf(hz)) : 1.0e30f;
        const bool x_dominant = (fabsf(hx) >= fabsf(hz));

        const int local_ground_iy = local_any_valid
            ? (int)floorf((local_ground_min - desc.sun_origin_y) * inv_cell_y)
            : 0;

        // 4 parallel 2D DDA strips: strips {0, 1} cover the cell's 2x2 interior (test both OCCLUDED
        // and LIT); strips {-1, +2} provide 1-column conservative dilation on both sides (LIT only).
        for (int s = -1; s <= 2; ++s) {
            const bool is_interior = (s == 0 || s == 1);
            int cx = x_dominant
                ? ((hx >= 0.0f) ? (int)cx0 : (int)(cx0 + 1u))
                : ((int)cx0 + s);
            int cz = x_dominant
                ? ((int)cz0 + s)
                : ((hz >= 0.0f) ? (int)cz0 : (int)(cz0 + 1u));

            float t_max_x = 0.5f * t_delta_x;
            float t_max_z = 0.5f * t_delta_z;
            float d_curr = 0.0f;
            unsigned int strip_occ = 0u;

            for (unsigned int step = 0u; step < 512u; ++step) {
                if (cx < 0 || cx >= (int)col_dim || cz < 0 || cz >= (int)col_dim) {
                    break;
                }

                const float d_min = fmaxf(0.0f, d_curr - 0.75f * cell_diag);
                if (desc.sun_origin_y + d_min * tan_lo > desc.sun_col_y_top) {
                    break;
                }

                const bool is_own_col =
                    (cx >= (int)cx0 && cx <= (int)(cx0 + 1u)
                     && cz >= (int)cz0 && cz <= (int)(cz0 + 1u));

                if (!is_own_col) {
                    float yg, yt, yov0, yov1;
                    nv_sun_col_unpack(
                        __ldg(&cols[(unsigned int)cz * col_dim + (unsigned int)cx]),
                        &yg,
                        &yt,
                        &yov0,
                        &yov1
                    );

                    if (yt > empty_thresh) {
                        const bool has_ov = (yov1 > yov0 && yov0 > empty_thresh);
                        const float d_max = d_curr + 0.75f * cell_diag + col_cell;

                        // 1) Conservative LIT test (`any_blk`) across all 4 strips.
                        const bool flat_adjacent_ground =
                            (d_min <= 1.0e-3f && !has_ov && local_any_valid
                             && yt <= local_ground_max + 0.35f);
                        if (!flat_adjacent_ground) {
                            const float solid_h = has_ov ? yg : yt;
                            if (solid_h > empty_thresh) {
                                const float y_cut = solid_h + 0.25f - d_min * tan_lo;
                                if (!local_any_valid || y_cut >= local_ground_min - 0.05f) {
                                    const int blk_hi =
                                        (int)floorf((y_cut - desc.sun_origin_y) * inv_cell_y);
                                    any_blk |= nv_bit_range_mask(local_ground_iy, blk_hi);
                                }
                            }
                            if (has_ov) {
                                // Ray interval `[cell_y_min + d_min*tan_lo, cell_y_max + d_max*tan_hi]`
                                // overlaps `[yov0 - 0.25, yov1 + 0.25]`.
                                const int ov_lo =
                                    (int)floorf(((yov0 - 0.25f - d_max * tan_hi) - desc.sun_origin_y) * inv_cell_y) - 1;
                                const int ov_hi =
                                    (int)floorf(((yov1 + 0.25f - d_min * tan_lo) - desc.sun_origin_y) * inv_cell_y);
                                any_blk |= nv_bit_range_mask(ov_lo, ov_hi);
                            }
                        }

                        // 2) Conservative OCCLUDED test (`strip_occ`) on interior strips only.
                        if (is_interior) {
                            const float solid_h = has_ov ? yg : yt;
                            if (solid_h > empty_thresh) {
                                const float y_occ = solid_h - 0.20f - d_max * tan_hi;
                                const int occ_hi =
                                    (int)floorf((y_occ - desc.sun_origin_y) * inv_cell_y) - 1;
                                strip_occ |= nv_bit_range_mask(0, occ_hi);
                            }
                            if (has_ov) {
                                const int ov_lo =
                                    (int)ceilf(((yov0 + 0.20f - d_min * tan_lo) - desc.sun_origin_y) * inv_cell_y);
                                const int ov_hi =
                                    (int)floorf(((yov1 - 0.20f - d_max * tan_hi) - desc.sun_origin_y) * inv_cell_y) - 1;
                                strip_occ |= nv_bit_range_mask(ov_lo, ov_hi);
                            }
                        }
                    }
                }

                if (t_max_x < t_max_z) {
                    d_curr = t_max_x;
                    t_max_x += t_delta_x;
                    cx += step_x;
                } else {
                    d_curr = t_max_z;
                    t_max_z += t_delta_z;
                    cz += step_z;
                }
            }

            if (is_interior) {
                all_occ &= strip_occ;
            }
        }

        all_occ |= underground_occ;
        if (local_has_overhang) {
            all_occ |= local_ov_all_occ;
        }
    }

    // Pack 16 consecutive X lanes' 2-bit codes per Y slice into one coalesced uint32_t write.
    for (unsigned int iy = 0u; iy < desc.sun_grid_y; ++iy) {
        const unsigned int bit = 1u << iy;
        unsigned int code;
        if ((all_occ & bit) != 0u) {
            code = NV_SUN_VIS_OCCLUDED;
        } else if ((any_blk & bit) == 0u) {
            const float cell_y_min = desc.sun_origin_y + (float)iy * cell_y;
            if (local_any_valid && cell_y_min <= local_ground_max + 4.5f) {
                code = NV_SUN_VIS_DYNAMIC_CORRIDOR;
            } else {
                code = NV_SUN_VIS_LIT;
            }
        } else {
            code = NV_SUN_VIS_BOUNDARY;
        }

        unsigned int w = code << (lane16 << 1u);
        w |= __shfl_xor_sync(half_mask, w, 1u);
        w |= __shfl_xor_sync(half_mask, w, 2u);
        w |= __shfl_xor_sync(half_mask, w, 4u);
        w |= __shfl_xor_sync(half_mask, w, 8u);
        if (lane16 == 0u) {
            const unsigned int word_idx =
                ((iy * desc.sun_grid_xz + iz) * words_per_row) + (ix >> 4u);
            vis_words[word_idx] = w;
        }
    }
}
