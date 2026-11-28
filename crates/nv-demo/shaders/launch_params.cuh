// Shared 752-byte OptiX 9 launch parameters and CSG intersection helpers for `nv-demo`.
//
// Single source of truth for `struct Params` (C ABI verified against Rust `LaunchParams` in
// `src/renderer.rs`) and the shared device helpers (`make_csg_view`, `load_csg_instance_meta`,
// `nv_is_count`, `nv_sem_hidden`, `nv_filter_partial`) included by both `raytracer.cu` (fast-math
// `spans` hit groups) and `csg_sdf.cu` (strict IEEE-754 FP32 smooth-Boolean `sdf` hit groups).
//
// Requires `<optix.h>` and `csg_prelude.cuh` (directly or via `csg_eval.cuh`) included first.
// Zero FP64 (`double`) tokens anywhere in this header.

#ifndef NV_LAUNCH_PARAMS_CUH
#define NV_LAUNCH_PARAMS_CUH

struct Params {
    unsigned long long out_color_f32;
    unsigned long long out_albedo_f32;
    unsigned long long out_normal_f32;
    unsigned long long handle;
    unsigned int width;
    unsigned int height;
    unsigned int frame_index;
    unsigned int spp;
    float cam_pos[4];     // xyz, aperture in .w
    float cam_forward[4]; // xyz, pad
    float cam_right[4];   // xyz, focus_dist in .w
    float cam_up[4];      // xyz, tan_half_fov in .w
    float sun_dir[4];     // xyz, roughness in .w
    float fractal_p0[4];  // [power/scale, bailout, fold_limit/julia_mode, min_radius]
    float fractal_p1[4];  // [fixed_radius/rot1, rot2, max_iter, 0]
    float fractal_p2[4];  // [c.x, c.y, c.z, 0] (julia_c or kifs offset)
    float fractal_p3[4];  // formula-specific extra coefficients
    float env_from_lo[4];   // env_params[0..4] of the crossfade source sky_mode_from (0 outside a fade)
    float fractal_r0[4];  // [detail_eps, fudge, normal_eps, march_steps]
    float fractal_r1[4];  // [metallic, trap_scale, palette_shift, sun_intensity]
    float time;
    unsigned int enable_shadows;
    unsigned int fractal_kind; // 0=Mandelbulb, 1=Mandelbox, 2=KIFS Octahedron
    unsigned int bounces;
    float floor_params[4];     // [roughness, scratch, scale, metallic]
    float sky_params[4];       // [sky_intensity, sun_size, horizon_haze, sky_mode]
    unsigned int accum_count;
    unsigned int enable_ser;
    unsigned int sky_mode_from; // source sky_mode during smooth TOD crossfade
    float sky_blend;            // 0 = pure sky_mode, (0,1) = lerp(sky_mode_from, sky_mode, sky_blend)
    unsigned long long out_motion_f32;
    unsigned long long out_depth_f32;
    float prev_cam_pos[4];
    float prev_cam_forward[4];
    float prev_cam_right[4];
    float prev_cam_up[4];
    float env_from_hi[4];  // env_params[4..8] of the crossfade source sky_mode_from (0 outside a fade)
    float glass_params[4]; // [ior, absorption, roughness, enable]
    unsigned int aov_mode; // 0=Beauty, 1=Albedo, 2=Normal, 3=Depth, 4=Motion, 5=SemanticId, 6=InstanceId, ..., 11=AOV_WIREFRAME
    float jitter_x;
    float jitter_y;
    unsigned int pick_px;  // pixel to pick, x | y << 16; NV_PICK_NONE = no pick this launch (pick.rs)
    float env_params[8];
    unsigned long long out_diffuse_albedo_f32;
    unsigned long long out_spec_albedo_f32;
    // Render-time analytical CSG scene device pointers & controls
    unsigned long long csg_compounds;
    unsigned long long csg_ops;
    unsigned long long csg_prims;
    unsigned long long csg_aux_planes;
    unsigned long long csg_guard_aabbs;
    unsigned long long csg_repeats;
    unsigned long long csg_materials;
    unsigned long long csg_instances;
    unsigned int csg_instance_count;
    unsigned int csg_material_count;
    unsigned int csg_compound_count;
    unsigned int csg_flags;      // host-only: bit0=enabled, bit1=night, bit2=wet_asphalt, bit3=sunset (unread on device; sun tint follows the sky modes)
    float csg_wetness;           // 0..1 smooth asphalt wetness
    float csg_traffic_time;      // simulation clock for water waves / aviation beacons
    unsigned int camera_projection; // 0=Pinhole, 1=Fisheye180, 2=Equirect360, 3=SlitCam
    unsigned int probe_grid_wh;     // (grid_h << 16) | grid_w for __raygen__score_views
    unsigned long long probe_candidates; // device ptr to GpuProbeCandidate[num_candidates]
    unsigned long long probe_samples;    // device ptr to GpuProbeSample[num_candidates * grid_w * grid_h]
    unsigned long long csg_prev_xforms;  // device ptr to float[12] prev-frame 3x4 per visible CSG instance
    unsigned long long out_semantic_u32; // optional uint32[w*h] raw semantic ID AOV for SDG EXR capture
    unsigned long long out_instance_u32; // optional uint32[w*h] raw instance user_id AOV for SDG EXR capture
    unsigned long long sdg_ray_queries;  // device ptr to GpuSdgRayQuery[sdg_ray_count]
    unsigned long long sdg_ray_results;  // device ptr to uint32[sdg_ray_count] (0xFFFFFFFFu on miss)
    unsigned int sdg_ray_count;          // number of active rays for __raygen__sdg_keypoints
    unsigned int classic_motion_count;   // valid entries of classic_motion
    unsigned long long classic_motion;   // device ptr to float[12] row-major 3x4 current-world -> previous-world per classic instance (index = instance id bits 16..23)
    unsigned long long pick_record;      // device ptr to one NvPickRecord, written for `pick_px` (0 = none)
    unsigned long long is_counters;      // device ptr to u64[NV_IS_GROUPS * NV_IS_STRIPES]; 0 = counting off (uniform per launch)
    unsigned long long hidden_semantics; // bit s set = semantic id s is not rendered (semantic_filter.rs); 0 = all shown
    unsigned long long csg_sem_partial;  // device u32 bitset over CSG instance slots: bit set = partially hidden (per-hit reject); 0 = all partial
    unsigned long long csg_instance_text;   // device u32[csg_instance_count] packed procedural sign-text handles (0 = unlabeled/disabled)
    unsigned long long csg_sign_text_bytes; // device u8[csg_sign_text_len] flat deduplicated MUTCD ASCII sign text buffer (0 = empty)
    unsigned int csg_sign_text_len;         // byte length of csg_sign_text_bytes
    unsigned int _pad_sign_text;            // explicit 16-byte alignment padding
    unsigned long long ocean_cascades_ptr;  // device float4[3 * 256 * 256] cuFFT ocean cascades (height, sx, sz, foam); 0 = Analytical
    unsigned long long cache_desc_ptr;      // device ptr to 128 B NvCacheDesc (cache_desc.cuh); 0 = runtime RT caches disabled
    float ocean_params_a[4];                // [wind_speed, wind_dir_rad, choppiness, swell]
    float ocean_params_b[4];                // [foam, clarity, cascade_dim_f, mode_flags (1.0 = CuFft)]
};

static_assert(sizeof(Params) == 752, "Params size must match LaunchParams (752 B)");
static_assert(__builtin_offsetof(Params, ocean_params_b) == 736, "Params::ocean_params_b offset must be 736");
static_assert(__builtin_offsetof(Params, ocean_params_a) == 720, "Params::ocean_params_a offset must be 720");
static_assert(__builtin_offsetof(Params, cache_desc_ptr) == 712, "Params::cache_desc_ptr offset must be 712");
static_assert(__builtin_offsetof(Params, ocean_cascades_ptr) == 704, "Params::ocean_cascades_ptr offset must be 704");
static_assert(__builtin_offsetof(Params, csg_sign_text_len) == 696, "Params::csg_sign_text_len offset must be 696");
static_assert(__builtin_offsetof(Params, csg_sign_text_bytes) == 688, "Params::csg_sign_text_bytes offset must be 688");
static_assert(__builtin_offsetof(Params, csg_instance_text) == 680, "Params::csg_instance_text offset must be 680");
static_assert(__builtin_offsetof(Params, csg_sem_partial) == 672, "Params::csg_sem_partial offset must be 672");
static_assert(__builtin_offsetof(Params, hidden_semantics) == 664, "Params::hidden_semantics offset must be 664");
static_assert(__builtin_offsetof(Params, is_counters) == 656, "Params::is_counters offset must be 656");
static_assert(__builtin_offsetof(Params, pick_px) == 428, "Params::pick_px offset must be 428");
static_assert(__builtin_offsetof(Params, pick_record) == 648, "Params::pick_record offset must be 648");
static_assert(__builtin_offsetof(Params, csg_prev_xforms) == 592, "Params::csg_prev_xforms offset must be 592");
static_assert(__builtin_offsetof(Params, out_semantic_u32) == 600, "Params::out_semantic_u32 offset must be 600");
static_assert(__builtin_offsetof(Params, out_instance_u32) == 608, "Params::out_instance_u32 offset must be 608");
static_assert(__builtin_offsetof(Params, sdg_ray_queries) == 616, "Params::sdg_ray_queries offset must be 616");
static_assert(__builtin_offsetof(Params, sdg_ray_results) == 624, "Params::sdg_ray_results offset must be 624");
static_assert(__builtin_offsetof(Params, sdg_ray_count) == 632, "Params::sdg_ray_count offset must be 632");
static_assert(__builtin_offsetof(Params, classic_motion_count) == 636, "Params::classic_motion_count offset must be 636");
static_assert(__builtin_offsetof(Params, classic_motion) == 640, "Params::classic_motion offset must be 640");
static_assert(__builtin_offsetof(Params, env_from_lo) == 192, "Params::env_from_lo offset must be 192");
static_assert(__builtin_offsetof(Params, env_from_hi) == 384, "Params::env_from_hi offset must be 384");

extern "C" {
__constant__ Params params;
}

#ifndef NV_IS_CSG_RPN
#define NV_IS_CSG_RPN 0u
#endif
#ifndef NV_IS_CSG_RPN_SHADOW
#define NV_IS_CSG_RPN_SHADOW 1u
#endif
#ifndef NV_IS_STRIPES
#define NV_IS_STRIPES 32u
#endif

static __forceinline__ __device__ void nv_is_count(unsigned int group) {
    if (params.is_counters != 0ull) {
        unsigned long long* c = reinterpret_cast<unsigned long long*>(params.is_counters);
        atomicAdd(c + group * NV_IS_STRIPES + (optixGetLaunchIndex().x & (NV_IS_STRIPES - 1u)), 1ull);
    }
}

// Viewport category filter (`semantic_filter.rs`, toolbar eye dropdown). A hit whose class
// (`csg_instance_semantic`: instance override, else primitive class) has its bit set in
// `params.hidden_semantics` is rejected by the intersection program, so every ray type (camera,
// bounce, shadow) continues to the next surface and the class vanishes from shadows and
// reflections too, per part. Mask 0: one uniform branch. csg-rs guarantees ids below 64.
#define NV_HIDDEN_RETRACE_MAX 8

static __forceinline__ __device__ bool nv_sem_hidden(unsigned int sem) {
    return params.hidden_semantics != 0ull && sem < 64u && ((params.hidden_semantics >> sem) & 1ull) != 0ull;
}

// Category filter fast path (`semantic_filter.rs classify`). Input: `params.csg_sem_partial`,
// one bit per CSG instance slot (bit set = partial), or 0 = every slot partial.
static __forceinline__ __device__ bool nv_filter_partial(unsigned int inst_idx) {
    if (params.hidden_semantics == 0ull) return false;
    if (params.csg_sem_partial == 0ull) return true;
    const unsigned int w = __ldg(reinterpret_cast<const unsigned int*>(params.csg_sem_partial) + (inst_idx >> 5u));
    return ((w >> (inst_idx & 31u)) & 1u) != 0u;
}

static __forceinline__ __device__ CsgSceneView make_csg_view() {
    return csg_make_scene_view(
        params.csg_compounds,
        params.csg_ops,
        params.csg_prims,
        params.csg_aux_planes,
        params.csg_guard_aabbs,
        params.csg_repeats,
        params.csg_materials,
        params.csg_instances,
        params.csg_compound_count,
        params.csg_material_count,
        params.csg_instance_count
    );
}

static_assert(__builtin_offsetof(CsgGpuInstance, xform) == 0, "CsgGpuInstance::xform offset");
static_assert(__builtin_offsetof(CsgGpuInstance, compound_id) == 48, "CsgGpuInstance::compound_id offset");
static_assert(__builtin_offsetof(CsgGpuInstance, user_id) == 52, "CsgGpuInstance::user_id offset");
static_assert(__builtin_offsetof(CsgGpuInstance, mat_override) == 56, "CsgGpuInstance::mat_override offset");
static_assert(__builtin_offsetof(CsgGpuInstance, flags) == 60, "CsgGpuInstance::flags offset");

// Loads (compound_id, user_id, mat_override, flags) in a single 16-byte read-only cache load.
static __forceinline__ __device__ uint4 load_csg_instance_meta(unsigned int inst_idx) {
    const uint4* base = reinterpret_cast<const uint4*>(params.csg_instances);
    return __ldg(base + ((size_t)inst_idx * 4u + 3u));
}

#endif // NV_LAUNCH_PARAMS_CUH
