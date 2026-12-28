// OptiX 9.1 device programs for `tars-render-cuda` (R1 + R2).
//
// Provides:
// - `__raygen__camera`: tiled multi-environment camera raygen supporting:
//   - R1 deterministic CPU-parity mode (`DEPTH`, `NORMALS`, `INSTANCE_ID`, `SEMANTIC_ID`,
//     Lambertian `RGB` with on-GPU Visual DR),
//   - R2 `FastPbrSer` mode: OptiX 9 SER (`optixTraverse` -> `optixReorder` by material/geom
//     bucket -> `optixInvoke`), 1-spp Metallic-Roughness GGX PBR + Schlick Fresnel + 1-bounce
//     hard directional shadow ray (`OPTIX_RAY_FLAG_TERMINATE_ON_FIRST_HIT`) + procedural
//     sky/hemisphere IBL,
//   - Policy-ready packed `RGBD` (`[r, g, b, linear_depth]` FP32 and/or FP16 NHWC) planes,
//   - Optional 2D screen-space Optical-Flow AOV (`[du, dv]` pixels) from `prev_poses_vram`.
// - `__raygen__lidar`: batched 3D multi-environment LiDAR sweep writing Euclidean ranges
//   and hit instance IDs directly into device memory.
// - `__miss__primary`: marks primary miss sentinel (`p0 = 0`).
// - `__miss__shadow`: marks directional shadow ray unoccluded (`p0 = 0`).
// - `__closesthit__tri`: triangle GAS closest-hit computing exact face-forward world normal.
// - `__closesthit__custom`: custom analytical primitive closest-hit transforming reported
//   object-space normal to face-forward world normal.
// - `__intersection__sphere`, `__intersection__box`, `__intersection__capsule`,
//   `__intersection__plane`: exact closed-form ray-primitive intersections matching
//   `tars-render-cpu/src/intersect.rs`.
//
// Regenerate PTX with:
//   nvcc --ptx -arch=sm_75 --std=c++17 -I "<OPTIX_ROOT>/include" -o optix_programs.ptx optix_programs.cu

#include <optix.h>
#include <cuda_fp16.h>
#include <stddef.h>
#include <stdint.h>
#include <math.h>

static constexpr uint32_t POSE_LAYOUT_SPLIT_TARS = 0u;
static constexpr uint32_t CHANNEL_DEPTH = 1u << 0;
static constexpr uint32_t CHANNEL_NORMALS = 1u << 1;
static constexpr uint32_t CHANNEL_INSTANCE_ID = 1u << 2;
static constexpr uint32_t CHANNEL_SEMANTIC_ID = 1u << 3;
static constexpr uint32_t CHANNEL_RGB = 1u << 4;

static constexpr uint32_t RENDER_FLAG_PBR_MODE = 1u << 0;
static constexpr uint32_t RENDER_FLAG_ENABLE_SER = 1u << 1;
static constexpr uint32_t RENDER_FLAG_OPTICAL_FLOW = 1u << 2;
static constexpr uint32_t RENDER_FLAG_RGBD_FP32 = 1u << 3;
static constexpr uint32_t RENDER_FLAG_RGBD_FP16 = 1u << 4;

static constexpr float PI_F = 3.14159265359f;
static constexpr float TWO_PI_F = 6.283185307179586f;
static constexpr float FP16_MAX_FINITE = 65504.0f;
static constexpr uint32_t ENV_POSE_STATUS_INVALID_POSE = 1u;

struct alignas(16) GpuGeomStatic {
    uint64_t gas_handle;
    uint32_t body_id;
    uint32_t sbt_offset;
    float local_pos[4];
    float local_quat_wxyz[4];
    float prim_params[4];
    float base_color_roughness[4];
    uint32_t instance_id;
    uint32_t semantic_id;
    uint32_t geom_kind;
    float metallic;
};

struct alignas(16) HitGroupSbtData {
    uint32_t geom_idx;
    uint32_t geom_kind;
    uint32_t instance_id;
    uint32_t semantic_id;
    float prim_params[4];
};

struct alignas(16) EnvCellParams {
    uint32_t max_abs_bits_x;
    uint32_t max_abs_bits_y;
    uint32_t max_abs_bits_z;
    uint32_t _pad;
};

struct alignas(16) OptixLaunchParams {
    uint64_t env_ias_handles_ptr;
    uint64_t geoms_ptr;
    uint64_t pose_ptr_a;
    uint64_t pose_ptr_b;
    uint32_t pose_layout;
    uint32_t pose_stride_a;
    uint32_t pose_stride_b;
    uint32_t n_envs;
    uint32_t n_bodies;
    uint32_t n_geoms;
    uint32_t mount_body;
    uint32_t channels_mask;
    uint32_t width;
    uint32_t height;
    uint32_t tile_cols;
    uint32_t episode_id_lo;
    float sensor_local_pos[4];
    float sensor_local_quat_wxyz[4];
    float sensor_params_a[4];
    float sensor_params_b[4];
    uint64_t out_depth_or_range_ptr;
    uint64_t out_normals_ptr;
    uint64_t out_instance_id_ptr;
    uint64_t out_semantic_id_ptr;
    uint64_t out_rgb_ptr;
    uint64_t dr_seed;
    float light_dir_and_dr_enabled[4];
    float light_color_and_albedo_jitter[4];
    float light_ambient_and_rough_jitter[4];
    float dr_light_ranges[4];
    float dr_cam_and_noise[4];
    float dr_extra[4];
    // R2 extensions (64 B, starting at offset 288)
    uint64_t out_rgbd_fp32_ptr;
    uint64_t out_rgbd_fp16_ptr;
    uint64_t out_optical_flow_ptr;
    uint64_t prev_pose_ptr_a;
    uint64_t prev_pose_ptr_b;
    uint32_t prev_pose_layout;
    uint32_t prev_pose_stride_a;
    uint32_t prev_pose_stride_b;
    uint32_t render_flags;
    uint32_t episode_id_hi;
    uint32_t _pad_r2_1;
    // RENDER-05 extension (16 B, starting at offset 352)
    uint64_t out_env_status_ptr;
    uint64_t env_cell_params_ptr;
    // Scalable 1-TLAS + analytical per-env plane extension (48 B, starting at offset 368)
    uint64_t plane_indices_ptr;
    uint32_t n_planes;
    uint32_t n_tlas_geoms;
    uint32_t envs_per_tlas;
    uint32_t layers_per_cell;
    uint32_t grid_x;
    uint32_t grid_y;
    uint32_t grid_z;
    uint32_t _pad_r4_0;
    uint64_t _pad_r4_1;
};

static_assert(sizeof(EnvCellParams) == 16, "EnvCellParams must be 16 B");
static_assert(sizeof(GpuGeomStatic) == 96, "GpuGeomStatic must be 96 B");
static_assert(sizeof(HitGroupSbtData) == 32, "HitGroupSbtData must be 32 B");
static_assert(sizeof(OptixLaunchParams) == 416, "OptixLaunchParams must be 416 B");
static_assert(offsetof(OptixLaunchParams, env_ias_handles_ptr) == 0, "env_ias_handles_ptr offset");
static_assert(offsetof(OptixLaunchParams, geoms_ptr) == 8, "geoms_ptr offset");
static_assert(offsetof(OptixLaunchParams, pose_ptr_a) == 16, "pose_ptr_a offset");
static_assert(offsetof(OptixLaunchParams, pose_ptr_b) == 24, "pose_ptr_b offset");
static_assert(offsetof(OptixLaunchParams, pose_layout) == 32, "pose_layout offset");
static_assert(offsetof(OptixLaunchParams, width) == 64, "width offset");
static_assert(offsetof(OptixLaunchParams, sensor_local_pos) == 80, "sensor_local_pos offset");
static_assert(offsetof(OptixLaunchParams, out_depth_or_range_ptr) == 144, "out_depth_or_range_ptr offset");
static_assert(offsetof(OptixLaunchParams, dr_seed) == 184, "dr_seed offset");
static_assert(offsetof(OptixLaunchParams, light_dir_and_dr_enabled) == 192, "light_dir_and_dr_enabled offset");
static_assert(offsetof(OptixLaunchParams, dr_extra) == 272, "dr_extra offset");
static_assert(offsetof(OptixLaunchParams, out_rgbd_fp32_ptr) == 288, "out_rgbd_fp32_ptr offset");
static_assert(offsetof(OptixLaunchParams, out_rgbd_fp16_ptr) == 296, "out_rgbd_fp16_ptr offset");
static_assert(offsetof(OptixLaunchParams, out_optical_flow_ptr) == 304, "out_optical_flow_ptr offset");
static_assert(offsetof(OptixLaunchParams, prev_pose_ptr_a) == 312, "prev_pose_ptr_a offset");
static_assert(offsetof(OptixLaunchParams, prev_pose_ptr_b) == 320, "prev_pose_ptr_b offset");
static_assert(offsetof(OptixLaunchParams, prev_pose_layout) == 328, "prev_pose_layout offset");
static_assert(offsetof(OptixLaunchParams, render_flags) == 340, "render_flags offset");
static_assert(offsetof(OptixLaunchParams, episode_id_hi) == 344, "episode_id_hi offset");
static_assert(offsetof(OptixLaunchParams, out_env_status_ptr) == 352, "out_env_status_ptr offset");
static_assert(offsetof(OptixLaunchParams, env_cell_params_ptr) == 360, "env_cell_params_ptr offset");
static_assert(offsetof(OptixLaunchParams, plane_indices_ptr) == 368, "plane_indices_ptr offset");
static_assert(offsetof(OptixLaunchParams, n_planes) == 376, "n_planes offset");
static_assert(offsetof(OptixLaunchParams, n_tlas_geoms) == 380, "n_tlas_geoms offset");
static_assert(offsetof(OptixLaunchParams, envs_per_tlas) == 384, "envs_per_tlas offset");
static_assert(offsetof(OptixLaunchParams, layers_per_cell) == 388, "layers_per_cell offset");
static_assert(offsetof(OptixLaunchParams, grid_x) == 392, "grid_x offset");
static_assert(offsetof(OptixLaunchParams, grid_y) == 396, "grid_y offset");
static_assert(offsetof(OptixLaunchParams, grid_z) == 400, "grid_z offset");

extern "C" {
__constant__ OptixLaunchParams params;
}

struct RigidPose {
    float3 pos;
    float4 quat_wxyz; // x=w, y=x, z=y, w=z
};

static __forceinline__ __device__ float clampf(float x, float lo, float hi) {
    return fminf(fmaxf(x, lo), hi);
}

static __forceinline__ __device__ float dot3(float3 a, float3 b) {
    return a.x * b.x + a.y * b.y + a.z * b.z;
}

static __forceinline__ __device__ float3 sub3(float3 a, float3 b) {
    return make_float3(a.x - b.x, a.y - b.y, a.z - b.z);
}

static __forceinline__ __device__ float3 add3(float3 a, float3 b) {
    return make_float3(a.x + b.x, a.y + b.y, a.z + b.z);
}

static __forceinline__ __device__ float3 scale3(float3 v, float s) {
    return make_float3(v.x * s, v.y * s, v.z * s);
}

static __forceinline__ __device__ float3 cross3(float3 a, float3 b) {
    return make_float3(
        a.y * b.z - a.z * b.y,
        a.z * b.x - a.x * b.z,
        a.x * b.y - a.y * b.x
    );
}

static __forceinline__ __device__ bool try_normalize3(float3 v, float3& out) {
    const float len = sqrtf(dot3(v, v));
    if (isfinite(len) && len > 1e-12f) {
        const float inv = 1.0f / len;
        out = make_float3(v.x * inv, v.y * inv, v.z * inv);
        return true;
    }
    return false;
}

static __forceinline__ __device__ float3 face_forward(float3 n, float3 rd) {
    if (dot3(n, rd) > 0.0f) {
        return make_float3(-n.x, -n.y, -n.z);
    }
    return n;
}

static __forceinline__ __device__ float3 quat_rotate_wxyz(float4 q, float3 v) {
    // q.x = w, q.y = x, q.z = y, q.w = z
    const float3 u = make_float3(q.y, q.z, q.w);
    const float3 t = scale3(cross3(u, v), 2.0f);
    return add3(add3(v, scale3(t, q.x)), cross3(u, t));
}

static __forceinline__ __device__ float4 quat_mul_wxyz(float4 a, float4 b) {
    return make_float4(
        a.x * b.x - a.y * b.y - a.z * b.z - a.w * b.w,
        a.x * b.y + a.y * b.x + a.z * b.w - a.w * b.z,
        a.x * b.z - a.y * b.w + a.z * b.x + a.w * b.y,
        a.x * b.w + a.y * b.z - a.z * b.y + a.w * b.x
    );
}

static __forceinline__ __device__ float4 quat_normalize_wxyz(float4 q) {
    const float len = sqrtf(q.x * q.x + q.y * q.y + q.z * q.z + q.w * q.w);
    if (isfinite(len) && len > 1e-12f) {
        const float inv = 1.0f / len;
        return make_float4(q.x * inv, q.y * inv, q.z * inv, q.w * inv);
    }
    return make_float4(1.0f, 0.0f, 0.0f, 0.0f);
}

static __forceinline__ __device__ float4 quat_conj_wxyz(float4 q) {
    return make_float4(q.x, -q.y, -q.z, -q.w);
}

static __forceinline__ __device__ bool poses_equal(const RigidPose& a, const RigidPose& b) {
    return a.pos.x == b.pos.x && a.pos.y == b.pos.y && a.pos.z == b.pos.z
        && a.quat_wxyz.x == b.quat_wxyz.x && a.quat_wxyz.y == b.quat_wxyz.y
        && a.quat_wxyz.z == b.quat_wxyz.z && a.quat_wxyz.w == b.quat_wxyz.w;
}

static __forceinline__ __device__ bool pose_is_valid(const RigidPose& p) {
    if (!isfinite(p.pos.x) || !isfinite(p.pos.y) || !isfinite(p.pos.z)) {
        return false;
    }
    if (!isfinite(p.quat_wxyz.x) || !isfinite(p.quat_wxyz.y)
        || !isfinite(p.quat_wxyz.z) || !isfinite(p.quat_wxyz.w)) {
        return false;
    }
    const float len = sqrtf(
        p.quat_wxyz.x * p.quat_wxyz.x + p.quat_wxyz.y * p.quat_wxyz.y
        + p.quat_wxyz.z * p.quat_wxyz.z + p.quat_wxyz.w * p.quat_wxyz.w
    );
    return isfinite(len) && len > 1e-12f;
}

static __forceinline__ __device__ void flag_invalid_pose(uint32_t env_id) {
    if (params.out_env_status_ptr != 0ull) {
        atomicOr(
            reinterpret_cast<uint32_t*>(params.out_env_status_ptr) + env_id,
            ENV_POSE_STATUS_INVALID_POSE
        );
    }
}

static __forceinline__ __device__ RigidPose compose_pose(const RigidPose& a, const RigidPose& b) {
    const float4 qa = quat_normalize_wxyz(a.quat_wxyz);
    RigidPose out;
    out.pos = add3(a.pos, quat_rotate_wxyz(qa, b.pos));
    out.quat_wxyz = quat_normalize_wxyz(quat_mul_wxyz(qa, b.quat_wxyz));
    return out;
}

static __forceinline__ __device__ RigidPose load_pose_from_raw(
    uint64_t ptr_a,
    uint64_t ptr_b,
    uint32_t layout,
    uint32_t stride_a,
    uint32_t stride_b,
    uint32_t env_id,
    uint32_t body_id
) {
    const size_t idx = static_cast<size_t>(env_id) * static_cast<size_t>(params.n_bodies)
        + static_cast<size_t>(body_id);
    RigidPose p;
    if (layout == POSE_LAYOUT_SPLIT_TARS) {
        const float* xpos = reinterpret_cast<const float*>(ptr_a)
            + idx * static_cast<size_t>(stride_a);
        const float* xquat = reinterpret_cast<const float*>(ptr_b)
            + idx * static_cast<size_t>(stride_b);
        p.pos = make_float3(xpos[0], xpos[1], xpos[2]);
        p.quat_wxyz = make_float4(xquat[0], xquat[1], xquat[2], xquat[3]);
    } else {
        const float* packed = reinterpret_cast<const float*>(ptr_a)
            + idx * static_cast<size_t>(stride_a);
        p.pos = make_float3(packed[0], packed[1], packed[2]);
        p.quat_wxyz = make_float4(packed[3], packed[4], packed[5], packed[6]);
    }
    return p;
}

static __forceinline__ __device__ RigidPose load_mount_pose(uint32_t env_id, uint32_t body_id) {
    return load_pose_from_raw(
        params.pose_ptr_a,
        params.pose_ptr_b,
        params.pose_layout,
        params.pose_stride_a,
        params.pose_stride_b,
        env_id,
        body_id
    );
}

static __forceinline__ __device__ RigidPose load_prev_pose(uint32_t env_id, uint32_t body_id) {
    return load_pose_from_raw(
        params.prev_pose_ptr_a,
        params.prev_pose_ptr_b,
        params.prev_pose_layout,
        params.prev_pose_stride_a,
        params.prev_pose_stride_b,
        env_id,
        body_id
    );
}

// Deterministic splitmix64 matching `tars-render-cpu` bit-for-bit.
static __forceinline__ __device__ uint64_t mix_u64(uint64_t a, uint64_t b) {
    uint64_t z = a + b * 0x9E3779B97F4A7C15ull;
    z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9ull;
    z = (z ^ (z >> 27)) * 0x94D049BB133111EBull;
    return z ^ (z >> 31);
}

static __forceinline__ __device__ float unit_f32(uint64_t bits) {
    return static_cast<float>(static_cast<uint32_t>(bits >> 40)) * (1.0f / static_cast<float>(1u << 24));
}

static __forceinline__ __device__ uint64_t env_dr_hash(uint32_t env_id) {
    uint64_t h = mix_u64(params.dr_seed, static_cast<uint64_t>(env_id));
    const uint64_t ep = (static_cast<uint64_t>(params.episode_id_hi) << 32)
        | static_cast<uint64_t>(params.episode_id_lo);
    if (ep != 0ull) {
        h = mix_u64(h, ep);
    }
    return h;
}

// Matches `tars_render_core::dr::perturb_unit_dir` and `tiled_sensors.wgsl` bit-for-bit.
static __forceinline__ __device__ float3 perturb_unit_dir(
    float3 base_dir,
    float max_angle,
    uint64_t h_env
) {
    if (max_angle <= 0.0f) {
        return base_dir;
    }
    const float u_phi = unit_f32(mix_u64(h_env, 3ull));
    const float u_theta = unit_f32(mix_u64(h_env, 4ull));
    const float phi = u_phi * TWO_PI_F;
    const float theta = u_theta * max_angle;
    const float3 ref_axis = fabsf(base_dir.x) < 0.9f
        ? make_float3(1.0f, 0.0f, 0.0f)
        : make_float3(0.0f, 1.0f, 0.0f);
    float3 t1;
    if (!try_normalize3(cross3(base_dir, ref_axis), t1)) {
        return base_dir;
    }
    const float3 t2 = cross3(base_dir, t1);
    const float3 tangent = add3(scale3(t1, cosf(phi)), scale3(t2, sinf(phi)));
    const float3 perturbed = add3(scale3(base_dir, cosf(theta)), scale3(tangent, sinf(theta)));
    float3 out_dir;
    if (try_normalize3(perturbed, out_dir)) {
        return out_dir;
    }
    return base_dir;
}

static __forceinline__ __device__ float3 sky_miss_rgb(float3 ray_dir_w) {
    const float sky = clampf(0.5f * (ray_dir_w.z + 1.0f), 0.0f, 1.0f);
    return make_float3(
        0.05f + 0.08f * sky,
        0.07f + 0.12f * sky,
        0.10f + 0.18f * sky
    );
}

static __forceinline__ __device__ void write_packed_rgbd(
    size_t idx,
    float3 rgb,
    float linear_depth
) {
    if ((params.render_flags & RENDER_FLAG_RGBD_FP32) && params.out_rgbd_fp32_ptr != 0ull) {
        reinterpret_cast<float4*>(params.out_rgbd_fp32_ptr)[idx] =
            make_float4(rgb.x, rgb.y, rgb.z, linear_depth);
    }
    if ((params.render_flags & RENDER_FLAG_RGBD_FP16) && params.out_rgbd_fp16_ptr != 0ull) {
        const float d_clamped = clampf(linear_depth, 0.0f, FP16_MAX_FINITE);
        ushort4 packed;
        packed.x = __half_as_ushort(__float2half_rn(rgb.x));
        packed.y = __half_as_ushort(__float2half_rn(rgb.y));
        packed.z = __half_as_ushort(__float2half_rn(rgb.z));
        packed.w = __half_as_ushort(__float2half_rn(d_clamped));
        reinterpret_cast<ushort4*>(params.out_rgbd_fp16_ptr)[idx] = packed;
    }
}

static __forceinline__ __device__ void write_optical_flow(
    size_t idx,
    float du,
    float dv
) {
    if ((params.render_flags & RENDER_FLAG_OPTICAL_FLOW) && params.out_optical_flow_ptr != 0ull) {
        float* flow_out = reinterpret_cast<float*>(params.out_optical_flow_ptr) + idx * 2;
        flow_out[0] = du;
        flow_out[1] = dv;
    }
}

static __forceinline__ __device__ void write_camera_miss(
    size_t idx,
    float far_plane,
    float3 ray_dir_w
) {
    const uint32_t mask = params.channels_mask;
    if ((mask & CHANNEL_DEPTH) && params.out_depth_or_range_ptr != 0ull) {
        reinterpret_cast<float*>(params.out_depth_or_range_ptr)[idx] = far_plane;
    }
    if ((mask & CHANNEL_NORMALS) && params.out_normals_ptr != 0ull) {
        float* n_out = reinterpret_cast<float*>(params.out_normals_ptr) + idx * 3;
        n_out[0] = 0.0f;
        n_out[1] = 0.0f;
        n_out[2] = 0.0f;
    }
    if ((mask & CHANNEL_INSTANCE_ID) && params.out_instance_id_ptr != 0ull) {
        reinterpret_cast<uint32_t*>(params.out_instance_id_ptr)[idx] = 0u;
    }
    if ((mask & CHANNEL_SEMANTIC_ID) && params.out_semantic_id_ptr != 0ull) {
        reinterpret_cast<uint32_t*>(params.out_semantic_id_ptr)[idx] = 0u;
    }
    const bool want_rgb = ((mask & CHANNEL_RGB) && params.out_rgb_ptr != 0ull);
    const bool want_rgbd = ((params.render_flags & (RENDER_FLAG_RGBD_FP32 | RENDER_FLAG_RGBD_FP16)) != 0u);
    if (want_rgb || want_rgbd) {
        const float3 rgb = sky_miss_rgb(ray_dir_w);
        if (want_rgb) {
            float* rgb_out = reinterpret_cast<float*>(params.out_rgb_ptr) + idx * 3;
            rgb_out[0] = rgb.x;
            rgb_out[1] = rgb.y;
            rgb_out[2] = rgb.z;
        }
        if (want_rgbd) {
            write_packed_rgbd(idx, rgb, far_plane);
        }
    }
    write_optical_flow(idx, 0.0f, 0.0f);
}

static __forceinline__ __device__ float3 eval_procedural_sky(
    float3 dir,
    float3 ambient_radiance
) {
    const float3 ground = make_float3(
        ambient_radiance.x * 0.45f,
        ambient_radiance.y * 0.42f,
        ambient_radiance.z * 0.38f
    );
    const float3 horizon = make_float3(
        ambient_radiance.x * 0.95f,
        ambient_radiance.y * 0.98f,
        ambient_radiance.z * 1.05f
    );
    const float3 zenith = make_float3(
        ambient_radiance.x * 0.75f,
        ambient_radiance.y * 0.95f,
        ambient_radiance.z * 1.35f
    );
    const float z = clampf(dir.z, -1.0f, 1.0f);
    if (z >= 0.0f) {
        const float t = sqrtf(z);
        return make_float3(
            horizon.x + (zenith.x - horizon.x) * t,
            horizon.y + (zenith.y - horizon.y) * t,
            horizon.z + (zenith.z - horizon.z) * t
        );
    }
    const float t = -z;
    return make_float3(
        horizon.x + (ground.x - horizon.x) * t,
        horizon.y + (ground.y - horizon.y) * t,
        horizon.z + (ground.z - horizon.z) * t
    );
}

static __forceinline__ __device__ float3 shade_lambertian(
    uint32_t env_id,
    uint32_t geom_idx,
    float3 normal_world
) {
    const GpuGeomStatic* geoms = reinterpret_cast<const GpuGeomStatic*>(params.geoms_ptr);
    const GpuGeomStatic g = geoms[geom_idx];
    float ar = g.base_color_roughness[0];
    float ag = g.base_color_roughness[1];
    float ab = g.base_color_roughness[2];

    float3 light_dir = make_float3(
        params.light_dir_and_dr_enabled[0],
        params.light_dir_and_dr_enabled[1],
        params.light_dir_and_dr_enabled[2]
    );
    float light_scale = 1.0f;
    float ambient_scale = 1.0f;

    if (params.light_dir_and_dr_enabled[3] > 0.5f) {
        const uint64_t h_env = env_dr_hash(env_id);
        const float u_light = unit_f32(mix_u64(h_env, 1ull));
        const float u_amb = unit_f32(mix_u64(h_env, 2ull));
        light_scale = params.dr_light_ranges[0]
            + (params.dr_light_ranges[1] - params.dr_light_ranges[0]) * u_light;
        ambient_scale = params.dr_light_ranges[2]
            + (params.dr_light_ranges[3] - params.dr_light_ranges[2]) * u_amb;

        const float albedo_jitter = params.light_color_and_albedo_jitter[3];
        if (albedo_jitter > 0.0f) {
            const uint64_t h_geom = mix_u64(h_env, static_cast<uint64_t>(geom_idx) + 16ull);
            const float s0 = unit_f32(mix_u64(h_geom, 0ull)) * 2.0f - 1.0f;
            const float s1 = unit_f32(mix_u64(h_geom, 1ull)) * 2.0f - 1.0f;
            const float s2 = unit_f32(mix_u64(h_geom, 2ull)) * 2.0f - 1.0f;
            ar = clampf(ar * clampf(1.0f + s0 * albedo_jitter, 0.0f, 2.0f), 0.0f, 1.0f);
            ag = clampf(ag * clampf(1.0f + s1 * albedo_jitter, 0.0f, 2.0f), 0.0f, 1.0f);
            ab = clampf(ab * clampf(1.0f + s2 * albedo_jitter, 0.0f, 2.0f), 0.0f, 1.0f);
        }

        const float light_dir_jitter = params.dr_cam_and_noise[0];
        if (light_dir_jitter > 0.0f) {
            light_dir = perturb_unit_dir(light_dir, light_dir_jitter, h_env);
        }
    }

    const float ndotl = fmaxf(dot3(normal_world, light_dir), 0.0f);
    const float lr = params.light_color_and_albedo_jitter[0] * (ndotl * light_scale);
    const float lg = params.light_color_and_albedo_jitter[1] * (ndotl * light_scale);
    const float lb = params.light_color_and_albedo_jitter[2] * (ndotl * light_scale);
    const float amr = params.light_ambient_and_rough_jitter[0] * ambient_scale;
    const float amg = params.light_ambient_and_rough_jitter[1] * ambient_scale;
    const float amb = params.light_ambient_and_rough_jitter[2] * ambient_scale;

    return make_float3(
        clampf(ar * (amr + lr), 0.0f, 1.0f),
        clampf(ag * (amg + lg), 0.0f, 1.0f),
        clampf(ab * (amb + lb), 0.0f, 1.0f)
    );
}

static __forceinline__ __device__ bool clip_ray_aabb_sym(
    float3 ro,
    float3 rd,
    float3 half,
    float t_min,
    float t_max,
    float& out_t_enter,
    float& out_t_exit
) {
    float t0 = t_min;
    float t1 = t_max;
    const float o_arr[3] = { ro.x, ro.y, ro.z };
    const float d_arr[3] = { rd.x, rd.y, rd.z };
    const float h_arr[3] = { half.x, half.y, half.z };
    for (int axis = 0; axis < 3; ++axis) {
        const float o = o_arr[axis];
        const float d = d_arr[axis];
        const float h = h_arr[axis];
        if (fabsf(d) < 1e-12f) {
            if (o < -h || o > h) {
                return false;
            }
            continue;
        }
        const float inv_d = 1.0f / d;
        float a = (-h - o) * inv_d;
        float b = (h - o) * inv_d;
        if (a > b) {
            const float tmp = a;
            a = b;
            b = tmp;
        }
        if (a > t0) t0 = a;
        if (b < t1) t1 = b;
        if (t0 > t1) {
            return false;
        }
    }
    out_t_enter = t0;
    out_t_exit = t1;
    return true;
}

// Must match `compute_cell_origin` in `pack_instances.cu`.
static __forceinline__ __device__ void get_env_cell(
    uint32_t env_id,
    uint32_t& out_tlas_idx,
    OptixVisibilityMask& out_vis_mask,
    float3& out_origin,
    float3& out_half,
    bool& out_clipped
) {
    const uint32_t envs_per_tlas = params.envs_per_tlas > 0u ? params.envs_per_tlas : params.n_envs;
    const uint32_t layers = params.layers_per_cell > 0u ? params.layers_per_cell : 1u;
    out_tlas_idx = env_id / envs_per_tlas;
    const uint32_t local_env = env_id % envs_per_tlas;
    const uint32_t layer = local_env % layers;
    out_vis_mask = static_cast<OptixVisibilityMask>(1u << layer);

    const bool use_grid = (params.env_cell_params_ptr != 0ull)
        && (params.grid_x > 1u || params.grid_y > 1u || params.grid_z > 1u);
    if (!use_grid) {
        out_origin = make_float3(0.0f, 0.0f, 0.0f);
        out_half = make_float3(0.0f, 0.0f, 0.0f);
        out_clipped = false;
        return;
    }

    const EnvCellParams* p = reinterpret_cast<const EnvCellParams*>(params.env_cell_params_ptr);
    const float mx = __uint_as_float(p->max_abs_bits_x);
    const float my = __uint_as_float(p->max_abs_bits_y);
    const float mz = __uint_as_float(p->max_abs_bits_z);
    const float hx = fmaxf(mx * 1.05f + 0.05f, 0.5f);
    const float hy = fmaxf(my * 1.05f + 0.05f, 0.5f);
    const float hz = fmaxf(mz * 1.05f + 0.05f, 0.5f);
    const float gx = fmaxf(hx * 0.04f, 0.05f);
    const float gy = fmaxf(hy * 0.04f, 0.05f);
    const float gz = fmaxf(hz * 0.04f, 0.05f);
    const float sx = 2.0f * hx + gx;
    const float sy = 2.0f * hy + gy;
    const float sz = 2.0f * hz + gz;

    const uint32_t cell_id = local_env / layers;
    const uint32_t cx = cell_id % params.grid_x;
    const uint32_t rem = cell_id / params.grid_x;
    const uint32_t cy = rem % params.grid_y;
    const uint32_t cz = rem / params.grid_y;

    out_origin = make_float3(
        (static_cast<float>(cx) - 0.5f * static_cast<float>(params.grid_x - 1u)) * sx,
        (static_cast<float>(cy) - 0.5f * static_cast<float>(params.grid_y - 1u)) * sy,
        (static_cast<float>(cz) - 0.5f * static_cast<float>(params.grid_z - 1u)) * sz
    );
    out_half = make_float3(hx, hy, hz);
    out_clipped = true;
}

static __forceinline__ __device__ bool trace_env_planes(
    uint32_t env_id,
    float3 ro,
    float3 rd,
    float t_min,
    float t_max,
    uint32_t skip_geom_idx,
    bool any_hit,
    float& out_t,
    float3& out_n_world,
    uint32_t& out_geom_idx
) {
    if (params.n_planes == 0u || params.plane_indices_ptr == 0ull || params.geoms_ptr == 0ull) {
        return false;
    }
    const uint32_t* plane_indices = reinterpret_cast<const uint32_t*>(params.plane_indices_ptr);
    const GpuGeomStatic* geoms = reinterpret_cast<const GpuGeomStatic*>(params.geoms_ptr);
    bool found = false;
    float best_t = t_max;
    float3 best_n = make_float3(0.0f, 0.0f, 1.0f);
    uint32_t best_geom = 0u;

    for (uint32_t pi = 0u; pi < params.n_planes; ++pi) {
        const uint32_t geom_idx = plane_indices[pi];
        if (geom_idx == skip_geom_idx) {
            continue;
        }
        const GpuGeomStatic g = geoms[geom_idx];
        const RigidPose body = load_mount_pose(env_id, g.body_id);
        if (!pose_is_valid(body)) {
            flag_invalid_pose(env_id);
            continue;
        }
        RigidPose local;
        local.pos = make_float3(g.local_pos[0], g.local_pos[1], g.local_pos[2]);
        local.quat_wxyz = make_float4(
            g.local_quat_wxyz[0],
            g.local_quat_wxyz[1],
            g.local_quat_wxyz[2],
            g.local_quat_wxyz[3]
        );
        const RigidPose plane_w = compose_pose(body, local);
        const float4 q_inv = quat_conj_wxyz(plane_w.quat_wxyz);
        const float3 ro_l = quat_rotate_wxyz(q_inv, sub3(ro, plane_w.pos));
        const float3 rd_l = quat_rotate_wxyz(q_inv, rd);
        const float3 n_l = make_float3(g.prim_params[0], g.prim_params[1], g.prim_params[2]);
        const float dist = g.prim_params[3];

        const float denom = dot3(n_l, rd_l);
        if (!isfinite(denom) || fabsf(denom) < 1e-7f) {
            continue;
        }
        const float t = (dist - dot3(n_l, ro_l)) / denom;
        if (!isfinite(t) || t < t_min || t > best_t) {
            continue;
        }
        if (any_hit) {
            out_t = t;
            out_geom_idx = geom_idx;
            return true;
        }
        float3 unit_n_l;
        if (!try_normalize3(n_l, unit_n_l)) {
            continue;
        }
        float3 unit_n_w;
        if (!try_normalize3(quat_rotate_wxyz(plane_w.quat_wxyz, unit_n_l), unit_n_w)) {
            continue;
        }
        best_t = t;
        best_n = face_forward(unit_n_w, rd);
        best_geom = geom_idx;
        found = true;
    }

    if (found) {
        out_t = best_t;
        out_n_world = best_n;
        out_geom_idx = best_geom;
    }
    return found;
}

static __forceinline__ __device__ float3 shade_fast_pbr(
    OptixTraversableHandle handle,
    OptixVisibilityMask vis_mask,
    float3 cell_origin,
    float3 cell_half,
    bool cell_clipped,
    uint32_t env_id,
    uint32_t geom_idx,
    float3 hit_pos_w,
    float hit_t,
    float3 normal_world,
    float3 ray_dir_w
) {
    const GpuGeomStatic* geoms = reinterpret_cast<const GpuGeomStatic*>(params.geoms_ptr);
    const GpuGeomStatic g = geoms[geom_idx];
    float ar = clampf(g.base_color_roughness[0], 0.0f, 1.0f);
    float ag = clampf(g.base_color_roughness[1], 0.0f, 1.0f);
    float ab = clampf(g.base_color_roughness[2], 0.0f, 1.0f);
    float roughness = clampf(g.base_color_roughness[3], 0.04f, 1.0f);
    const float metallic = clampf(g.metallic, 0.0f, 1.0f);

    float3 light_dir = make_float3(
        params.light_dir_and_dr_enabled[0],
        params.light_dir_and_dr_enabled[1],
        params.light_dir_and_dr_enabled[2]
    );
    float light_scale = 1.0f;
    float ambient_scale = 1.0f;

    if (params.light_dir_and_dr_enabled[3] > 0.5f) {
        const uint64_t h_env = env_dr_hash(env_id);
        const float u_light = unit_f32(mix_u64(h_env, 1ull));
        const float u_amb = unit_f32(mix_u64(h_env, 2ull));
        light_scale = params.dr_light_ranges[0]
            + (params.dr_light_ranges[1] - params.dr_light_ranges[0]) * u_light;
        ambient_scale = params.dr_light_ranges[2]
            + (params.dr_light_ranges[3] - params.dr_light_ranges[2]) * u_amb;

        const uint64_t h_geom = mix_u64(h_env, static_cast<uint64_t>(geom_idx) + 16ull);
        const float albedo_jitter = params.light_color_and_albedo_jitter[3];
        if (albedo_jitter > 0.0f) {
            const float s0 = unit_f32(mix_u64(h_geom, 0ull)) * 2.0f - 1.0f;
            const float s1 = unit_f32(mix_u64(h_geom, 1ull)) * 2.0f - 1.0f;
            const float s2 = unit_f32(mix_u64(h_geom, 2ull)) * 2.0f - 1.0f;
            ar = clampf(ar * clampf(1.0f + s0 * albedo_jitter, 0.0f, 2.0f), 0.0f, 1.0f);
            ag = clampf(ag * clampf(1.0f + s1 * albedo_jitter, 0.0f, 2.0f), 0.0f, 1.0f);
            ab = clampf(ab * clampf(1.0f + s2 * albedo_jitter, 0.0f, 2.0f), 0.0f, 1.0f);
        }

        const float rough_jitter = params.light_ambient_and_rough_jitter[3];
        if (rough_jitter > 0.0f) {
            const float sr = unit_f32(mix_u64(h_geom, 3ull)) * 2.0f - 1.0f;
            roughness = clampf(roughness + sr * rough_jitter, 0.04f, 1.0f);
        }

        const float light_dir_jitter = params.dr_cam_and_noise[0];
        if (light_dir_jitter > 0.0f) {
            light_dir = perturb_unit_dir(light_dir, light_dir_jitter, h_env);
        }
    }

    const float3 albedo = make_float3(ar, ag, ab);
    const float3 light_rad = make_float3(
        params.light_color_and_albedo_jitter[0] * light_scale,
        params.light_color_and_albedo_jitter[1] * light_scale,
        params.light_color_and_albedo_jitter[2] * light_scale
    );
    const float3 ambient_rad = make_float3(
        params.light_ambient_and_rough_jitter[0] * ambient_scale,
        params.light_ambient_and_rough_jitter[1] * ambient_scale,
        params.light_ambient_and_rough_jitter[2] * ambient_scale
    );

    const float3 N = normal_world;
    const float3 V = make_float3(-ray_dir_w.x, -ray_dir_w.y, -ray_dir_w.z);
    const float NdotV = fmaxf(dot3(N, V), 1e-4f);
    const float NdotL = fmaxf(dot3(N, light_dir), 0.0f);

    const float3 F0 = make_float3(
        0.04f * (1.0f - metallic) + albedo.x * metallic,
        0.04f * (1.0f - metallic) + albedo.y * metallic,
        0.04f * (1.0f - metallic) + albedo.z * metallic
    );

    float3 direct = make_float3(0.0f, 0.0f, 0.0f);
    if (NdotL > 1e-4f) {
        const float shadow_bias = fmaxf(1e-3f, 2e-4f * hit_t);
        const float3 shadow_origin = add3(hit_pos_w, scale3(N, shadow_bias));
        uint32_t occluded = 0u;
        float plane_t = 0.0f;
        float3 plane_n = make_float3(0.0f, 0.0f, 0.0f);
        uint32_t plane_g = 0u;
        if (trace_env_planes(
                env_id, shadow_origin, light_dir, 1e-4f, 1.0e5f, geom_idx, true,
                plane_t, plane_n, plane_g
            )) {
            occluded = 1u;
        } else if (handle != 0ull) {
            float st_min = 1e-4f;
            float st_max = 1.0e5f;
            const bool inside_cell = !cell_clipped
                || clip_ray_aabb_sym(
                    shadow_origin, light_dir, cell_half, st_min, st_max, st_min, st_max
                );
            if (inside_cell) {
                occluded = 1u;
                optixTrace(
                    handle,
                    add3(shadow_origin, cell_origin),
                    light_dir,
                    st_min,
                    st_max,
                    0.0f,
                    vis_mask,
                    OPTIX_RAY_FLAG_TERMINATE_ON_FIRST_HIT
                        | OPTIX_RAY_FLAG_DISABLE_CLOSESTHIT
                        | OPTIX_RAY_FLAG_DISABLE_ANYHIT,
                    0u,
                    1u,
                    1u,
                    occluded
                );
            }
        }

        if (occluded == 0u) {
            float3 H;
            if (try_normalize3(add3(V, light_dir), H)) {
                const float NdotH = fmaxf(dot3(N, H), 0.0f);
                const float VdotH = fmaxf(dot3(V, H), 0.0f);

                // Schlick Fresnel
                const float omv = clampf(1.0f - VdotH, 0.0f, 1.0f);
                const float omv2 = omv * omv;
                const float pow5 = omv2 * omv2 * omv;
                const float3 F = make_float3(
                    F0.x + (1.0f - F0.x) * pow5,
                    F0.y + (1.0f - F0.y) * pow5,
                    F0.z + (1.0f - F0.z) * pow5
                );

                // GGX / Trowbridge-Reitz NDF + height-correlated Smith-GGX visibility
                const float alpha = roughness * roughness;
                const float a2 = alpha * alpha;
                const float denom_d = (NdotH * NdotH) * (a2 - 1.0f) + 1.0f;
                const float D = a2 / fmaxf(PI_F * denom_d * denom_d, 1e-7f);

                const float ggx_v = NdotL * sqrtf(NdotV * NdotV * (1.0f - a2) + a2);
                const float ggx_l = NdotV * sqrtf(NdotL * NdotL * (1.0f - a2) + a2);
                const float vis = 0.5f / fmaxf(ggx_v + ggx_l, 1e-6f);
                const float spec_scalar = D * vis * PI_F;

                const float one_minus_m = 1.0f - metallic;
                const float3 kD = make_float3(
                    (1.0f - F.x) * one_minus_m,
                    (1.0f - F.y) * one_minus_m,
                    (1.0f - F.z) * one_minus_m
                );

                direct = make_float3(
                    light_rad.x * NdotL * (kD.x * albedo.x + F.x * spec_scalar),
                    light_rad.y * NdotL * (kD.y * albedo.y + F.y * spec_scalar),
                    light_rad.z * NdotL * (kD.z * albedo.z + F.z * spec_scalar)
                );
            }
        }
    }

    // Procedural sky/hemisphere IBL (diffuse + roughness-aware glossy reflection)
    const float omnv = clampf(1.0f - NdotV, 0.0f, 1.0f);
    const float omnv2 = omnv * omnv;
    const float pow5_nv = omnv2 * omnv2 * omnv;
    const float one_minus_r = 1.0f - roughness;
    const float3 F_ibl = make_float3(
        F0.x + (fmaxf(one_minus_r, F0.x) - F0.x) * pow5_nv,
        F0.y + (fmaxf(one_minus_r, F0.y) - F0.y) * pow5_nv,
        F0.z + (fmaxf(one_minus_r, F0.z) - F0.z) * pow5_nv
    );
    const float one_minus_m = 1.0f - metallic;
    const float3 sky_diff = eval_procedural_sky(N, ambient_rad);
    const float3 ibl_diff = make_float3(
        (1.0f - F_ibl.x) * one_minus_m * albedo.x * sky_diff.x,
        (1.0f - F_ibl.y) * one_minus_m * albedo.y * sky_diff.y,
        (1.0f - F_ibl.z) * one_minus_m * albedo.z * sky_diff.z
    );

    const float3 R = sub3(scale3(N, 2.0f * NdotV), V);
    const float blend = roughness * roughness;
    float3 R_rough;
    if (!try_normalize3(add3(scale3(R, 1.0f - blend), scale3(N, blend)), R_rough)) {
        R_rough = N;
    }
    const float3 sky_spec = eval_procedural_sky(R_rough, ambient_rad);
    const float spec_atten = 1.0f - 0.5f * roughness;
    const float3 ibl_spec = make_float3(
        F_ibl.x * sky_spec.x * spec_atten,
        F_ibl.y * sky_spec.y * spec_atten,
        F_ibl.z * sky_spec.z * spec_atten
    );

    const float rr = direct.x + ibl_diff.x + ibl_spec.x;
    const float rg = direct.y + ibl_diff.y + ibl_spec.y;
    const float rb = direct.z + ibl_diff.z + ibl_spec.z;

    return make_float3(
        isfinite(rr) ? clampf(rr, 0.0f, 1.0f) : 0.0f,
        isfinite(rg) ? clampf(rg, 0.0f, 1.0f) : 0.0f,
        isfinite(rb) ? clampf(rb, 0.0f, 1.0f) : 0.0f
    );
}

static __forceinline__ __device__ void compute_optical_flow(
    uint32_t env_id,
    uint32_t hit_body_id,
    float3 hit_pos_w,
    const RigidPose& cam_world_curr,
    const RigidPose& cam_world_prev,
    uint32_t px,
    uint32_t py,
    uint32_t width,
    uint32_t height,
    float aspect,
    float tan_half_fov,
    float& out_du,
    float& out_dv
) {
    out_du = 0.0f;
    out_dv = 0.0f;
    if (params.prev_pose_ptr_a == 0ull || hit_body_id >= params.n_bodies) {
        return;
    }

    const RigidPose body_curr = load_mount_pose(env_id, hit_body_id);
    const RigidPose body_prev = load_prev_pose(env_id, hit_body_id);
    if (!pose_is_valid(body_curr) || !pose_is_valid(body_prev)) {
        flag_invalid_pose(env_id);
        return;
    }
    if (poses_equal(body_curr, body_prev) && poses_equal(cam_world_curr, cam_world_prev)) {
        return;
    }

    // Transform hit point from world at step t -> body-local -> world at step t - 1.
    const float3 rel_curr = sub3(hit_pos_w, body_curr.pos);
    const float3 p_local = quat_rotate_wxyz(quat_conj_wxyz(quat_normalize_wxyz(body_curr.quat_wxyz)), rel_curr);
    const float3 p_world_prev = add3(body_prev.pos, quat_rotate_wxyz(quat_normalize_wxyz(body_prev.quat_wxyz), p_local));

    // Project previous world point into camera at step t - 1 (local -Z forward, +Y up, +X right).
    const float3 p_cam_prev = quat_rotate_wxyz(
        quat_conj_wxyz(quat_normalize_wxyz(cam_world_prev.quat_wxyz)),
        sub3(p_world_prev, cam_world_prev.pos)
    );
    const float depth_prev = -p_cam_prev.z;
    if (!isfinite(depth_prev) || depth_prev <= 1e-5f) {
        return;
    }

    const float denom_x = aspect * tan_half_fov;
    if (denom_x <= 1e-7f || tan_half_fov <= 1e-7f) {
        return;
    }

    const float inv_z = 1.0f / depth_prev;
    const float prev_ndc_x = (p_cam_prev.x * inv_z) / denom_x;
    const float prev_ndc_y = (p_cam_prev.y * inv_z) / tan_half_fov;
    const float prev_u = 0.5f * (prev_ndc_x + 1.0f) * static_cast<float>(width) - 0.5f;
    const float prev_v = 0.5f * (1.0f - prev_ndc_y) * static_cast<float>(height) - 0.5f;

    const float du = static_cast<float>(px) - prev_u;
    const float dv = static_cast<float>(py) - prev_v;
    if (isfinite(du) && isfinite(dv)) {
        out_du = du;
        out_dv = dv;
    }
}

// ============================================================================
// Raygen programs
// ============================================================================

extern "C" __global__ void __raygen__camera() {
    const uint3 launch_idx = optixGetLaunchIndex();
    const uint32_t width = params.width;
    const uint32_t height = params.height;
    const uint32_t px = launch_idx.x;
    const uint32_t py = launch_idx.y;
    const uint32_t env_id = launch_idx.z;
    if (px >= width || py >= height || env_id >= params.n_envs) {
        return;
    }

    const size_t per_env = static_cast<size_t>(width) * static_cast<size_t>(height);
    const size_t out_idx = static_cast<size_t>(env_id) * per_env
        + static_cast<size_t>(py) * static_cast<size_t>(width)
        + static_cast<size_t>(px);

    RigidPose local;
    local.pos = make_float3(
        params.sensor_local_pos[0],
        params.sensor_local_pos[1],
        params.sensor_local_pos[2]
    );
    local.quat_wxyz = make_float4(
        params.sensor_local_quat_wxyz[0],
        params.sensor_local_quat_wxyz[1],
        params.sensor_local_quat_wxyz[2],
        params.sensor_local_quat_wxyz[3]
    );
    const RigidPose mount_pose = load_mount_pose(env_id, params.mount_body);
    if (!pose_is_valid(mount_pose)) {
        flag_invalid_pose(env_id);
        write_camera_miss(out_idx, params.sensor_params_a[2], make_float3(0.0f, 0.0f, 0.0f));
        return;
    }
    RigidPose cam_world = compose_pose(mount_pose, local);
    const bool want_flow = ((params.render_flags & RENDER_FLAG_OPTICAL_FLOW) != 0u)
        && (params.out_optical_flow_ptr != 0ull);
    bool prev_mount_valid = true;
    RigidPose cam_world_prev = cam_world;
    if (want_flow && params.prev_pose_ptr_a != 0ull) {
        const RigidPose prev_mount_pose = load_prev_pose(env_id, params.mount_body);
        if (!pose_is_valid(prev_mount_pose)) {
            flag_invalid_pose(env_id);
            prev_mount_valid = false;
        } else {
            cam_world_prev = compose_pose(prev_mount_pose, local);
        }
    }

    float fov_y_rad = params.sensor_params_a[0];
    const float near_plane = params.sensor_params_a[1];
    const float far_plane = params.sensor_params_a[2];
    const float aspect = params.sensor_params_a[3];

    const bool dr_enabled = params.light_dir_and_dr_enabled[3] > 0.5f;
    uint64_t h_env = 0ull;
    if (dr_enabled) {
        h_env = env_dr_hash(env_id);
        const float pos_jit = params.dr_cam_and_noise[1];
        if (pos_jit > 0.0f) {
            const float dx = (unit_f32(mix_u64(h_env, 5ull)) * 2.0f - 1.0f) * pos_jit;
            const float dy = (unit_f32(mix_u64(h_env, 6ull)) * 2.0f - 1.0f) * pos_jit;
            const float dz = (unit_f32(mix_u64(h_env, 7ull)) * 2.0f - 1.0f) * pos_jit;
            cam_world.pos.x += dx;
            cam_world.pos.y += dy;
            cam_world.pos.z += dz;
            cam_world_prev.pos.x += dx;
            cam_world_prev.pos.y += dy;
            cam_world_prev.pos.z += dz;
        }
        const float rot_jit = params.dr_cam_and_noise[2];
        if (rot_jit > 0.0f) {
            const float uz = unit_f32(mix_u64(h_env, 8ull)) * 2.0f - 1.0f;
            const float phi = unit_f32(mix_u64(h_env, 9ull)) * TWO_PI_F;
            const float angle = (unit_f32(mix_u64(h_env, 10ull)) * 2.0f - 1.0f) * rot_jit;
            const float r_xy = sqrtf(fmaxf(1.0f - uz * uz, 0.0f));
            const float3 axis = make_float3(r_xy * cosf(phi), r_xy * sinf(phi), uz);
            const float half_ang = 0.5f * angle;
            const float s = sinf(half_ang);
            const float4 dq = make_float4(cosf(half_ang), axis.x * s, axis.y * s, axis.z * s);
            cam_world.quat_wxyz = quat_normalize_wxyz(quat_mul_wxyz(cam_world.quat_wxyz, dq));
            cam_world_prev.quat_wxyz = quat_normalize_wxyz(quat_mul_wxyz(cam_world_prev.quat_wxyz, dq));
        }
        const float fov_jit = params.dr_cam_and_noise[3];
        if (fov_jit > 0.0f) {
            const float dfov = (unit_f32(mix_u64(h_env, 11ull)) * 2.0f - 1.0f) * fov_jit;
            fov_y_rad = clampf(fov_y_rad + dfov, 0.05f, 3.09f);
        }
    }

    const float tan_half_fov = tanf(0.5f * fov_y_rad);
    const float ndc_x = 2.0f * ((static_cast<float>(px) + 0.5f) / static_cast<float>(width)) - 1.0f;
    const float ndc_y = 1.0f - 2.0f * ((static_cast<float>(py) + 0.5f) / static_cast<float>(height));
    const float3 dir_cam_raw = make_float3(ndc_x * aspect * tan_half_fov, ndc_y * tan_half_fov, -1.0f);

    float3 dir_cam;
    if (!try_normalize3(dir_cam_raw, dir_cam)) {
        write_camera_miss(out_idx, far_plane, make_float3(0.0f, 0.0f, 0.0f));
        return;
    }

    const float neg_z = fmaxf(-dir_cam.z, 1e-6f);
    const float t_min = near_plane / neg_z;
    const float t_max = far_plane / neg_z;

    float3 ray_dir_w;
    if (!try_normalize3(quat_rotate_wxyz(cam_world.quat_wxyz, dir_cam), ray_dir_w)) {
        write_camera_miss(out_idx, far_plane, make_float3(0.0f, 0.0f, 0.0f));
        return;
    }

    if (params.n_geoms == 0u) {
        write_camera_miss(out_idx, far_plane, ray_dir_w);
        return;
    }

    float plane_t = t_max;
    float3 plane_n = make_float3(0.0f, 0.0f, 1.0f);
    uint32_t plane_geom_idx = 0u;
    const bool hit_plane = trace_env_planes(
        env_id, cam_world.pos, ray_dir_w, t_min, t_max, 0xFFFFFFFFu, false,
        plane_t, plane_n, plane_geom_idx
    );
    const float trace_t_max = hit_plane ? plane_t : t_max;

    uint32_t tlas_idx = 0u;
    OptixVisibilityMask vis_mask = 1u;
    float3 cell_origin = make_float3(0.0f, 0.0f, 0.0f);
    float3 cell_half = make_float3(0.0f, 0.0f, 0.0f);
    bool cell_clipped = false;
    OptixTraversableHandle handle = 0ull;
    if (params.n_tlas_geoms > 0u && params.env_ias_handles_ptr != 0ull) {
        get_env_cell(env_id, tlas_idx, vis_mask, cell_origin, cell_half, cell_clipped);
        handle = reinterpret_cast<const OptixTraversableHandle*>(params.env_ias_handles_ptr)[tlas_idx];
    }

    uint32_t p0 = 0u;
    uint32_t p1 = 0u;
    uint32_t p2 = 0u;
    uint32_t p3 = 0u;
    uint32_t p4 = 0u;
    uint32_t p5 = 0u;
    uint32_t p6 = 0u;
    uint32_t p7 = 0u;

    const bool pbr_mode = (params.render_flags & RENDER_FLAG_PBR_MODE) != 0u;
    const bool use_ser = pbr_mode && ((params.render_flags & RENDER_FLAG_ENABLE_SER) != 0u);

    float ray_t_min = t_min;
    float ray_t_max = trace_t_max;
    const bool trace_tlas = (handle != 0ull)
        && (!cell_clipped
            || clip_ray_aabb_sym(
                cam_world.pos, ray_dir_w, cell_half, t_min, trace_t_max, ray_t_min, ray_t_max
            ));

    if (trace_tlas) {
        const float3 ro_tlas = add3(cam_world.pos, cell_origin);
        if (use_ser) {
            // OptiX 9 SER: separate traversal, warp-level material/geom coherence reorder, then invoke.
            optixTraverse(
                handle,
                ro_tlas,
                ray_dir_w,
                ray_t_min,
                ray_t_max,
                0.0f,
                vis_mask,
                OPTIX_RAY_FLAG_DISABLE_ANYHIT,
                0u,
                1u,
                0u,
                p0, p1, p2, p3, p4, p5, p6, p7
            );

            uint32_t coherence_hint = 0u;
            if (optixHitObjectIsHit()) {
                const uint32_t hit_geom_idx = optixHitObjectGetInstanceId();
                if (hit_geom_idx < params.n_geoms && params.geoms_ptr != 0ull) {
                    const GpuGeomStatic g =
                        reinterpret_cast<const GpuGeomStatic*>(params.geoms_ptr)[hit_geom_idx];
                    const uint32_t kind_bits = g.geom_kind & 0x7u;
                    const uint32_t metal_bit = (g.metallic >= 0.5f) ? 1u : 0u;
                    const uint32_t rough_bit = (g.base_color_roughness[3] >= 0.5f) ? 1u : 0u;
                    const uint32_t geom_bucket = hit_geom_idx & 0x7u;
                    coherence_hint = 0x100u | (kind_bits << 5u) | (metal_bit << 4u)
                        | (rough_bit << 3u) | geom_bucket;
                } else {
                    coherence_hint = 0x100u;
                }
            }
            optixReorder(coherence_hint, 9u);
            optixInvoke(p0, p1, p2, p3, p4, p5, p6, p7);
        } else {
            optixTrace(
                handle,
                ro_tlas,
                ray_dir_w,
                ray_t_min,
                ray_t_max,
                0.0f,
                vis_mask,
                OPTIX_RAY_FLAG_DISABLE_ANYHIT,
                0u,
                1u,
                0u,
                p0, p1, p2, p3, p4, p5, p6, p7
            );
        }
    }

    if (p0 == 0u && hit_plane && params.geoms_ptr != 0ull) {
        const GpuGeomStatic gp =
            reinterpret_cast<const GpuGeomStatic*>(params.geoms_ptr)[plane_geom_idx];
        p0 = plane_geom_idx + 1u;
        p1 = __float_as_uint(plane_t);
        p2 = __float_as_uint(plane_n.x);
        p3 = __float_as_uint(plane_n.y);
        p4 = __float_as_uint(plane_n.z);
        p5 = gp.instance_id;
        p6 = gp.semantic_id;
    }

    if (p0 == 0u) {
        write_camera_miss(out_idx, far_plane, ray_dir_w);
        return;
    }

    const uint32_t geom_idx = p0 - 1u;
    const float hit_t = __uint_as_float(p1);
    const float3 n_world = make_float3(
        __uint_as_float(p2),
        __uint_as_float(p3),
        __uint_as_float(p4)
    );
    const uint32_t inst_id = p5;
    const uint32_t sem_id = p6;

    float linear_depth = clampf(hit_t * neg_z, near_plane, far_plane);
    if (dr_enabled && params.dr_extra[0] > 0.0f) {
        // Box-Muller deterministic Gaussian depth noise matching `tars_render_core::dr::apply_depth_noise`.
        const uint64_t px_lo = static_cast<uint64_t>(static_cast<uint32_t>(out_idx));
        const uint64_t k1 = (0x517cc1b7ull << 32) | px_lo;
        const uint64_t k2 = (0x9e3779b9ull << 32) | px_lo;
        const float u1 = fmaxf(unit_f32(mix_u64(h_env, k1)), 1e-7f);
        const float u2 = unit_f32(mix_u64(h_env, k2));
        const float z0 = sqrtf(-2.0f * logf(u1)) * cosf(TWO_PI_F * u2);
        linear_depth = clampf(linear_depth + z0 * params.dr_extra[0], near_plane, far_plane);
    }

    const uint32_t mask = params.channels_mask;
    if ((mask & CHANNEL_DEPTH) && params.out_depth_or_range_ptr != 0ull) {
        reinterpret_cast<float*>(params.out_depth_or_range_ptr)[out_idx] = linear_depth;
    }
    if ((mask & CHANNEL_NORMALS) && params.out_normals_ptr != 0ull) {
        float* n_out = reinterpret_cast<float*>(params.out_normals_ptr) + out_idx * 3;
        n_out[0] = n_world.x;
        n_out[1] = n_world.y;
        n_out[2] = n_world.z;
    }
    if ((mask & CHANNEL_INSTANCE_ID) && params.out_instance_id_ptr != 0ull) {
        reinterpret_cast<uint32_t*>(params.out_instance_id_ptr)[out_idx] = inst_id;
    }
    if ((mask & CHANNEL_SEMANTIC_ID) && params.out_semantic_id_ptr != 0ull) {
        reinterpret_cast<uint32_t*>(params.out_semantic_id_ptr)[out_idx] = sem_id;
    }

    const float3 hit_pos_w = add3(cam_world.pos, scale3(ray_dir_w, hit_t));

    const bool want_rgb = ((mask & CHANNEL_RGB) && params.out_rgb_ptr != 0ull);
    const bool want_rgbd = ((params.render_flags & (RENDER_FLAG_RGBD_FP32 | RENDER_FLAG_RGBD_FP16)) != 0u);
    if (want_rgb || want_rgbd) {
        const float3 rgb = pbr_mode
            ? shade_fast_pbr(
                handle, vis_mask, cell_origin, cell_half, cell_clipped,
                env_id, geom_idx, hit_pos_w, hit_t, n_world, ray_dir_w
            )
            : shade_lambertian(env_id, geom_idx, n_world);
        if (want_rgb) {
            float* rgb_out = reinterpret_cast<float*>(params.out_rgb_ptr) + out_idx * 3;
            rgb_out[0] = rgb.x;
            rgb_out[1] = rgb.y;
            rgb_out[2] = rgb.z;
        }
        if (want_rgbd) {
            write_packed_rgbd(out_idx, rgb, linear_depth);
        }
    }

    if (want_flow) {
        float du = 0.0f;
        float dv = 0.0f;
        if (prev_mount_valid && geom_idx < params.n_geoms && params.geoms_ptr != 0ull) {
            const uint32_t hit_body_id =
                reinterpret_cast<const GpuGeomStatic*>(params.geoms_ptr)[geom_idx].body_id;
            compute_optical_flow(
                env_id,
                hit_body_id,
                hit_pos_w,
                cam_world,
                cam_world_prev,
                px,
                py,
                width,
                height,
                aspect,
                tan_half_fov,
                du,
                dv
            );
        }
        write_optical_flow(out_idx, du, dv);
    }
}

extern "C" __global__ void __raygen__lidar() {
    const uint3 launch_idx = optixGetLaunchIndex();
    const uint32_t az_idx = launch_idx.x;
    const uint32_t ch = launch_idx.y;
    const uint32_t env_id = launch_idx.z;
    const uint32_t az_bins = params.width;
    const uint32_t channels = params.height;

    if (az_idx >= az_bins || ch >= channels || env_id >= params.n_envs) {
        return;
    }

    const size_t per_env = static_cast<size_t>(channels) * static_cast<size_t>(az_bins);
    const size_t out_idx = static_cast<size_t>(env_id) * per_env
        + static_cast<size_t>(ch) * static_cast<size_t>(az_bins)
        + static_cast<size_t>(az_idx);

    const float min_elev = params.sensor_params_a[0];
    const float max_elev = params.sensor_params_a[1];
    const float min_az = params.sensor_params_a[2];
    const float max_az = params.sensor_params_a[3];
    const float min_range = params.sensor_params_b[0];
    const float max_range = params.sensor_params_b[1];
    const float t_min = fmaxf(min_range, 1e-5f);
    const float t_max = max_range;

    float* ranges_out = reinterpret_cast<float*>(params.out_depth_or_range_ptr);
    uint32_t* inst_out = reinterpret_cast<uint32_t*>(params.out_instance_id_ptr);

    RigidPose local;
    local.pos = make_float3(
        params.sensor_local_pos[0],
        params.sensor_local_pos[1],
        params.sensor_local_pos[2]
    );
    local.quat_wxyz = make_float4(
        params.sensor_local_quat_wxyz[0],
        params.sensor_local_quat_wxyz[1],
        params.sensor_local_quat_wxyz[2],
        params.sensor_local_quat_wxyz[3]
    );
    const RigidPose mount_pose = load_mount_pose(env_id, params.mount_body);
    if (!pose_is_valid(mount_pose)) {
        flag_invalid_pose(env_id);
        if (ranges_out != nullptr) ranges_out[out_idx] = max_range;
        if (inst_out != nullptr) inst_out[out_idx] = 0u;
        return;
    }
    const RigidPose sensor_world = compose_pose(mount_pose, local);

    const float elev = (channels == 1u)
        ? 0.5f * (min_elev + max_elev)
        : (min_elev + (static_cast<float>(ch) / static_cast<float>(channels - 1u)) * (max_elev - min_elev));
    const float az = min_az + (static_cast<float>(az_idx) / static_cast<float>(az_bins)) * (max_az - min_az);

    const float sin_e = sinf(elev);
    const float cos_e = cosf(elev);
    const float sin_a = sinf(az);
    const float cos_a = cosf(az);

    const float3 dir_local = make_float3(cos_e * cos_a, cos_e * sin_a, sin_e);
    float3 dir_world;
    if (!try_normalize3(quat_rotate_wxyz(sensor_world.quat_wxyz, dir_local), dir_world)) {
        if (ranges_out != nullptr) ranges_out[out_idx] = max_range;
        if (inst_out != nullptr) inst_out[out_idx] = 0u;
        return;
    }

    if (params.n_geoms == 0u) {
        if (ranges_out != nullptr) ranges_out[out_idx] = max_range;
        if (inst_out != nullptr) inst_out[out_idx] = 0u;
        return;
    }

    float plane_t = t_max;
    float3 plane_n = make_float3(0.0f, 0.0f, 1.0f);
    uint32_t plane_geom_idx = 0u;
    const bool hit_plane = trace_env_planes(
        env_id, sensor_world.pos, dir_world, t_min, t_max, 0xFFFFFFFFu, false,
        plane_t, plane_n, plane_geom_idx
    );
    const float trace_t_max = hit_plane ? plane_t : t_max;

    uint32_t tlas_idx = 0u;
    OptixVisibilityMask vis_mask = 1u;
    float3 cell_origin = make_float3(0.0f, 0.0f, 0.0f);
    float3 cell_half = make_float3(0.0f, 0.0f, 0.0f);
    bool cell_clipped = false;
    OptixTraversableHandle handle = 0ull;
    if (params.n_tlas_geoms > 0u && params.env_ias_handles_ptr != 0ull) {
        get_env_cell(env_id, tlas_idx, vis_mask, cell_origin, cell_half, cell_clipped);
        handle = reinterpret_cast<const OptixTraversableHandle*>(params.env_ias_handles_ptr)[tlas_idx];
    }

    uint32_t p0 = 0u;
    uint32_t p1 = 0u;
    uint32_t p2 = 0u;
    uint32_t p3 = 0u;
    uint32_t p4 = 0u;
    uint32_t p5 = 0u;
    uint32_t p6 = 0u;
    uint32_t p7 = 0u;

    float ray_t_min = t_min;
    float ray_t_max = trace_t_max;
    const bool trace_tlas = (handle != 0ull)
        && (!cell_clipped
            || clip_ray_aabb_sym(
                sensor_world.pos, dir_world, cell_half, t_min, trace_t_max, ray_t_min, ray_t_max
            ));

    if (trace_tlas) {
        optixTrace(
            handle,
            add3(sensor_world.pos, cell_origin),
            dir_world,
            ray_t_min,
            ray_t_max,
            0.0f,
            vis_mask,
            OPTIX_RAY_FLAG_DISABLE_ANYHIT,
            0u,
            1u,
            0u,
            p0, p1, p2, p3, p4, p5, p6, p7
        );
    }

    if (p0 == 0u && hit_plane && params.geoms_ptr != 0ull) {
        const GpuGeomStatic gp =
            reinterpret_cast<const GpuGeomStatic*>(params.geoms_ptr)[plane_geom_idx];
        p0 = plane_geom_idx + 1u;
        p1 = __float_as_uint(plane_t);
        p5 = gp.instance_id;
    }

    if (p0 == 0u) {
        if (ranges_out != nullptr) ranges_out[out_idx] = max_range;
        if (inst_out != nullptr) inst_out[out_idx] = 0u;
    } else {
        const float hit_t = __uint_as_float(p1);
        if (ranges_out != nullptr) ranges_out[out_idx] = clampf(hit_t, min_range, max_range);
        if (inst_out != nullptr) inst_out[out_idx] = p5;
    }
}

// ============================================================================
// Miss & Closest-Hit programs
// ============================================================================

extern "C" __global__ void __miss__primary() {
    optixSetPayload_0(0u);
}

extern "C" __global__ void __miss__shadow() {
    // Shadow ray reached the directional light unobstructed.
    optixSetPayload_0(0u);
}

static __forceinline__ __device__ void commit_hit_payload(
    const HitGroupSbtData* sbt,
    float3 n_obj
) {
    const float3 n_world_raw = optixTransformNormalFromObjectToWorldSpace(n_obj);
    float3 n_world = make_float3(0.0f, 0.0f, 1.0f);
    if (try_normalize3(n_world_raw, n_world)) {
        n_world = face_forward(n_world, optixGetWorldRayDirection());
    }
    optixSetPayload_0(sbt->geom_idx + 1u);
    optixSetPayload_1(__float_as_uint(optixGetRayTmax()));
    optixSetPayload_2(__float_as_uint(n_world.x));
    optixSetPayload_3(__float_as_uint(n_world.y));
    optixSetPayload_4(__float_as_uint(n_world.z));
    optixSetPayload_5(sbt->instance_id);
    optixSetPayload_6(sbt->semantic_id);
    optixSetPayload_7(0u);
}

extern "C" __global__ void __closesthit__tri() {
    const HitGroupSbtData* sbt = reinterpret_cast<const HitGroupSbtData*>(optixGetSbtDataPointer());
    float3 v[3];
    optixGetTriangleVertexData(v);
    const float3 e1 = sub3(v[1], v[0]);
    const float3 e2 = sub3(v[2], v[0]);
    const float3 n_obj = cross3(e1, e2);
    commit_hit_payload(sbt, n_obj);
}

extern "C" __global__ void __closesthit__custom() {
    const HitGroupSbtData* sbt = reinterpret_cast<const HitGroupSbtData*>(optixGetSbtDataPointer());
    const float3 n_obj = make_float3(
        __uint_as_float(optixGetAttribute_0()),
        __uint_as_float(optixGetAttribute_1()),
        __uint_as_float(optixGetAttribute_2())
    );
    commit_hit_payload(sbt, n_obj);
}

// ============================================================================
// Analytical custom primitive intersection programs (matching render-cpu)
// ============================================================================

// Compute both parameter offsets from the closest point on the infinite line.
// Keeping the local radial vector avoids losing a small radius on long rays.
struct RayChord {
    float3 closest;
    float mid;
    float half_span;
};

static __forceinline__ __device__ bool ray_chord(float3 ro, float3 rd, float radius, RayChord& out) {
    const float speed2 = dot3(rd, rd);
    if (!isfinite(speed2) || speed2 <= 0.0f) {
        return false;
    }
    out.mid = -dot3(ro, rd) / speed2;
    out.closest = add3(ro, scale3(rd, out.mid));
    const float radial2 = radius * radius - dot3(out.closest, out.closest);
    if (!isfinite(radial2) || radial2 < 0.0f) {
        return false;
    }
    out.half_span = sqrtf(radial2 / speed2);
    return true;
}

static __forceinline__ __device__ void report_sphere(float3 ro, float3 rd, float radius,
                                                       float t_min, float t_max) {
    RayChord chord;
    if (!ray_chord(ro, rd, radius, chord)) {
        return;
    }
    const float delta = chord.mid - chord.half_span >= t_min ? -chord.half_span : chord.half_span;
    const float t = chord.mid + delta;
    if (!isfinite(t) || t < t_min || t > t_max) {
        return;
    }
    float3 n;
    if (!try_normalize3(add3(chord.closest, scale3(rd, delta)), n)) {
        return;
    }
    n = face_forward(n, rd);
    optixReportIntersection(t, 0u, __float_as_uint(n.x), __float_as_uint(n.y), __float_as_uint(n.z), 0u);
}

extern "C" __global__ void __intersection__sphere() {
    const HitGroupSbtData* sbt = reinterpret_cast<const HitGroupSbtData*>(optixGetSbtDataPointer());
    const float radius = sbt->prim_params[0];
    const float3 ro = optixGetObjectRayOrigin();
    const float3 rd = optixGetObjectRayDirection();
    const float t_min = optixGetRayTmin();
    const float t_max = optixGetRayTmax();

    report_sphere(ro, rd, radius, t_min, t_max);
}

extern "C" __global__ void __intersection__box() {
    const HitGroupSbtData* sbt = reinterpret_cast<const HitGroupSbtData*>(optixGetSbtDataPointer());
    const float he[3] = { sbt->prim_params[0], sbt->prim_params[1], sbt->prim_params[2] };
    const float3 ro_v = optixGetObjectRayOrigin();
    const float3 rd_v = optixGetObjectRayDirection();
    const float ro[3] = { ro_v.x, ro_v.y, ro_v.z };
    const float rd[3] = { rd_v.x, rd_v.y, rd_v.z };
    const float t_min = optixGetRayTmin();
    const float t_max = optixGetRayTmax();

    float t_enter = -1e30f;
    float t_exit = 1e30f;
    int enter_axis = 0;
    float enter_sign = 1.0f;
    int exit_axis = 0;
    float exit_sign = 1.0f;

    for (int axis = 0; axis < 3; ++axis) {
        const float h = he[axis];
        const float o = ro[axis];
        const float d = rd[axis];
        if (fabsf(d) < 1e-8f) {
            if (o < -h || o > h) {
                return;
            }
            continue;
        }
        const float inv_d = 1.0f / d;
        const float t0 = (-h - o) * inv_d;
        const float t1 = (h - o) * inv_d;
        float slab_near, near_sign, slab_far, far_sign;
        if (t0 <= t1) {
            slab_near = t0;
            near_sign = -1.0f;
            slab_far = t1;
            far_sign = 1.0f;
        } else {
            slab_near = t1;
            near_sign = 1.0f;
            slab_far = t0;
            far_sign = -1.0f;
        }
        if (slab_near > t_enter) {
            t_enter = slab_near;
            enter_axis = axis;
            enter_sign = near_sign;
        }
        if (slab_far < t_exit) {
            t_exit = slab_far;
            exit_axis = axis;
            exit_sign = far_sign;
        }
        if (t_enter > t_exit) {
            return;
        }
    }

    float t;
    int hit_axis;
    float hit_sign;
    if (t_enter >= t_min && t_enter <= t_max) {
        t = t_enter;
        hit_axis = enter_axis;
        hit_sign = enter_sign;
    } else if (t_exit >= t_min && t_exit <= t_max) {
        t = t_exit;
        hit_axis = exit_axis;
        hit_sign = exit_sign;
    } else {
        return;
    }

    float3 n = make_float3(0.0f, 0.0f, 0.0f);
    if (hit_axis == 0) n.x = hit_sign;
    else if (hit_axis == 1) n.y = hit_sign;
    else n.z = hit_sign;
    n = face_forward(n, rd_v);

    optixReportIntersection(
        t,
        0u,
        __float_as_uint(n.x),
        __float_as_uint(n.y),
        __float_as_uint(n.z),
        0u
    );
}

extern "C" __global__ void __intersection__capsule() {
    const HitGroupSbtData* sbt = reinterpret_cast<const HitGroupSbtData*>(optixGetSbtDataPointer());
    const float radius = sbt->prim_params[0];
    const float half_length = sbt->prim_params[1];
    const float3 ro = optixGetObjectRayOrigin();
    const float3 rd = optixGetObjectRayDirection();
    const float t_min = optixGetRayTmin();
    const float t_max = optixGetRayTmax();

    if (half_length == 0.0f) {
        report_sphere(ro, rd, radius, t_min, t_max);
        return;
    }
    bool found = false;
    float best_t = t_max;
    float3 best_n = make_float3(0.0f, 0.0f, 1.0f);

    // Circular chord of the shaft projected onto XY.
    const float3 planar_rd = make_float3(rd.x, rd.y, 0.0f);
    RayChord shaft;
    if (ray_chord(make_float3(ro.x, ro.y, 0.0f), planar_rd, radius, shaft)) {
        for (int i = 0; i < 2; ++i) {
            const float delta = i == 0 ? -shaft.half_span : shaft.half_span;
            const float t = shaft.mid + delta;
            if (isfinite(t) && t >= t_min && t <= best_t && fabsf(ro.z + t * rd.z) <= half_length) {
                float3 n;
                if (try_normalize3(add3(shaft.closest, scale3(planar_rd, delta)), n)) {
                    best_t = t;
                    best_n = face_forward(n, rd);
                    found = true;
                }
            }
        }
    }

    for (int cap = 0; cap < 2; ++cap) {
        const float side = cap == 0 ? -1.0f : 1.0f;
        const float3 shifted = make_float3(ro.x, ro.y, ro.z - side * half_length);
        RayChord chord;
        if (!ray_chord(shifted, rd, radius, chord)) {
            continue;
        }
        for (int i = 0; i < 2; ++i) {
            const float delta = i == 0 ? -chord.half_span : chord.half_span;
            const float t = chord.mid + delta;
            const float3 radial = add3(chord.closest, scale3(rd, delta));
            if (isfinite(t) && t >= t_min && t <= best_t && side * radial.z >= 0.0f) {
                float3 n;
                if (try_normalize3(radial, n)) {
                    best_t = t;
                    best_n = face_forward(n, rd);
                    found = true;
                }
            }
        }
    }


    if (found) {
        optixReportIntersection(
            best_t,
            0u,
            __float_as_uint(best_n.x),
            __float_as_uint(best_n.y),
            __float_as_uint(best_n.z),
            0u
        );
    }
}

extern "C" __global__ void __intersection__plane() {
    const HitGroupSbtData* sbt = reinterpret_cast<const HitGroupSbtData*>(optixGetSbtDataPointer());
    const float3 normal = make_float3(sbt->prim_params[0], sbt->prim_params[1], sbt->prim_params[2]);
    const float distance = sbt->prim_params[3];
    const float3 ro = optixGetObjectRayOrigin();
    const float3 rd = optixGetObjectRayDirection();
    const float t_min = optixGetRayTmin();
    const float t_max = optixGetRayTmax();

    const float denom = dot3(normal, rd);
    if (!isfinite(denom) || fabsf(denom) < 1e-7f) {
        return;
    }
    const float t = (distance - dot3(normal, ro)) / denom;
    if (!isfinite(t) || t < t_min || t > t_max) {
        return;
    }
    float3 unit_n;
    if (!try_normalize3(normal, unit_n)) {
        return;
    }
    unit_n = face_forward(unit_n, rd);
    optixReportIntersection(
        t,
        0u,
        __float_as_uint(unit_n.x),
        __float_as_uint(unit_n.y),
        __float_as_uint(unit_n.z),
        0u
    );
}
