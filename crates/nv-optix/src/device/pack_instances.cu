// Zero-copy CUDA instance-packing and dynamic env-cell bounds kernels for `tars-render-cuda`.
//
// Reads resident GPU rigid-body poses directly from VRAM (`DevicePoseLayout::SplitTars`
// `STATE_SLOT_XPOS` + `STATE_SLOT_XQUAT` or `DevicePoseLayout::Packed`), optionally reduces
// conservative per-axis environment bounds into a 16-byte `EnvCellParams` record
// (`accum_env_cell_bounds`), composes each finite geom's static `local_pose` plus its 3D spatial
// cell origin, and writes 80-byte `OptixInstance` records into the contiguous instance buffer
// (`n_envs * n_tlas_geoms`) with 0 B host readback and zero 64-bit integer division.
//
// Regenerate PTX with:
//   nvcc --ptx -arch=sm_75 --std=c++17 -o pack_instances.ptx pack_instances.cu

#include <stddef.h>
#include <stdint.h>
#include <math.h>

static constexpr uint32_t POSE_LAYOUT_SPLIT_TARS = 0u;
static constexpr uint32_t OPTIX_INSTANCE_FLAG_DISABLE_ANYHIT_BIT = 4u;
static constexpr uint32_t ENV_POSE_STATUS_INVALID_POSE = 1u;
static constexpr uint32_t PACK_BLOCK_THREADS = 128u;

struct alignas(16) EnvCellParams {
    uint32_t max_abs_bits_x; // IEEE-754 bits of non-negative max |x| + radius
    uint32_t max_abs_bits_y; // IEEE-754 bits of non-negative max |y| + radius
    uint32_t max_abs_bits_z; // IEEE-754 bits of non-negative max |z| + radius
    uint32_t _pad;
};

static_assert(sizeof(EnvCellParams) == 16, "EnvCellParams size must be 16 B");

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

static_assert(sizeof(GpuGeomStatic) == 96, "GpuGeomStatic size must be 96 B");
static_assert(alignof(GpuGeomStatic) == 16, "GpuGeomStatic align must be 16 B");
static_assert(offsetof(GpuGeomStatic, gas_handle) == 0, "gas_handle offset");
static_assert(offsetof(GpuGeomStatic, body_id) == 8, "body_id offset");
static_assert(offsetof(GpuGeomStatic, sbt_offset) == 12, "sbt_offset offset");
static_assert(offsetof(GpuGeomStatic, local_pos) == 16, "local_pos offset");
static_assert(offsetof(GpuGeomStatic, local_quat_wxyz) == 32, "local_quat_wxyz offset");
static_assert(offsetof(GpuGeomStatic, prim_params) == 48, "prim_params offset");
static_assert(offsetof(GpuGeomStatic, base_color_roughness) == 64, "base_color_roughness offset");
static_assert(offsetof(GpuGeomStatic, instance_id) == 80, "instance_id offset");
static_assert(offsetof(GpuGeomStatic, semantic_id) == 84, "semantic_id offset");
static_assert(offsetof(GpuGeomStatic, geom_kind) == 88, "geom_kind offset");
static_assert(offsetof(GpuGeomStatic, metallic) == 92, "metallic offset");

// Layout-identical to `OptixInstance` (80 bytes, 16-byte aligned).
struct alignas(16) RawOptixInstance {
    float transform[12];
    uint32_t instanceId;
    uint32_t sbtOffset;
    uint32_t visibilityMask;
    uint32_t flags;
    uint64_t traversableHandle;
    uint32_t pad[2];
};

static_assert(sizeof(RawOptixInstance) == 80, "OptixInstance size must be 80 B");
static_assert(offsetof(RawOptixInstance, transform) == 0, "transform offset");
static_assert(offsetof(RawOptixInstance, instanceId) == 48, "instanceId offset");
static_assert(offsetof(RawOptixInstance, sbtOffset) == 52, "sbtOffset offset");
static_assert(offsetof(RawOptixInstance, visibilityMask) == 56, "visibilityMask offset");
static_assert(offsetof(RawOptixInstance, flags) == 60, "flags offset");
static_assert(offsetof(RawOptixInstance, traversableHandle) == 64, "traversableHandle offset");
static_assert(offsetof(RawOptixInstance, pad) == 72, "pad offset");

struct RigidPose {
    float px, py, pz;
    float qw, qx, qy, qz;
};

__device__ __forceinline__ RigidPose load_body_pose(
    uint64_t pose_ptr_a,
    uint64_t pose_ptr_b,
    uint32_t pose_layout,
    uint32_t stride_a,
    uint32_t stride_b,
    uint32_t env_id,
    uint32_t n_bodies,
    uint32_t body_id
) {
    const size_t body_idx = static_cast<size_t>(env_id) * static_cast<size_t>(n_bodies)
        + static_cast<size_t>(body_id);
    RigidPose p;
    if (pose_layout == POSE_LAYOUT_SPLIT_TARS) {
        const float* xpos = reinterpret_cast<const float*>(pose_ptr_a) + body_idx * static_cast<size_t>(stride_a);
        const float* xquat = reinterpret_cast<const float*>(pose_ptr_b) + body_idx * static_cast<size_t>(stride_b);
        p.px = xpos[0];
        p.py = xpos[1];
        p.pz = xpos[2];
        p.qw = xquat[0];
        p.qx = xquat[1];
        p.qy = xquat[2];
        p.qz = xquat[3];
    } else {
        const float* packed = reinterpret_cast<const float*>(pose_ptr_a) + body_idx * static_cast<size_t>(stride_a);
        p.px = packed[0];
        p.py = packed[1];
        p.pz = packed[2];
        p.qw = packed[3];
        p.qx = packed[4];
        p.qy = packed[5];
        p.qz = packed[6];
    }
    return p;
}

__device__ __forceinline__ void quat_rotate(
    float qw, float qx, float qy, float qz,
    float vx, float vy, float vz,
    float& ox, float& oy, float& oz
) {
    // Matches `tars_render_core::math::quat_rotate`.
    const float tx = 2.0f * (qy * vz - qz * vy);
    const float ty = 2.0f * (qz * vx - qx * vz);
    const float tz = 2.0f * (qx * vy - qy * vx);
    ox = vx + qw * tx + (qy * tz - qz * ty);
    oy = vy + qw * ty + (qz * tx - qx * tz);
    oz = vz + qw * tz + (qx * ty - qy * tx);
}

__device__ __forceinline__ bool pose_is_valid(const RigidPose& p) {
    if (!isfinite(p.px) || !isfinite(p.py) || !isfinite(p.pz)) {
        return false;
    }
    if (!isfinite(p.qw) || !isfinite(p.qx) || !isfinite(p.qy) || !isfinite(p.qz)) {
        return false;
    }
    const float len = sqrtf(p.qw * p.qw + p.qx * p.qx + p.qy * p.qy + p.qz * p.qz);
    return isfinite(len) && len > 1e-12f;
}

__device__ __forceinline__ RigidPose compose_pose(const RigidPose& parent, const RigidPose& child) {
    // Normalize `parent` quaternion before rotating `child.pos` (caller validated `pose_is_valid`).
    const float plen = sqrtf(parent.qw * parent.qw + parent.qx * parent.qx + parent.qy * parent.qy + parent.qz * parent.qz);
    const float pinv = 1.0f / plen;
    const float pqw = parent.qw * pinv;
    const float pqx = parent.qx * pinv;
    const float pqy = parent.qy * pinv;
    const float pqz = parent.qz * pinv;

    float rx, ry, rz;
    quat_rotate(pqw, pqx, pqy, pqz, child.px, child.py, child.pz, rx, ry, rz);

    float w = pqw * child.qw - pqx * child.qx - pqy * child.qy - pqz * child.qz;
    float x = pqw * child.qx + pqx * child.qw + pqy * child.qz - pqz * child.qy;
    float y = pqw * child.qy - pqx * child.qz + pqy * child.qw + pqz * child.qx;
    float z = pqw * child.qz + pqx * child.qy - pqy * child.qx + pqz * child.qw;

    const float len = sqrtf(w * w + x * x + y * y + z * z);
    const float inv = 1.0f / len;
    w *= inv;
    x *= inv;
    y *= inv;
    z *= inv;

    RigidPose out;
    out.px = parent.px + rx;
    out.py = parent.py + ry;
    out.pz = parent.pz + rz;
    out.qw = w;
    out.qx = x;
    out.qy = y;
    out.qz = z;
    return out;
}

// Must match `compute_cell_metrics` / `compute_cell_origin` in `optix_programs.cu`.
__device__ __forceinline__ void compute_cell_origin(
    const EnvCellParams* p,
    uint32_t cell_id,
    uint32_t grid_x,
    uint32_t grid_y,
    uint32_t grid_z,
    float& ox,
    float& oy,
    float& oz
) {
    const float mx = __uint_as_float(p->max_abs_bits_x);
    const float my = __uint_as_float(p->max_abs_bits_y);
    const float mz = __uint_as_float(p->max_abs_bits_z);
    // 5% + 0.05m slack keeps rotated geoms and f32 rounding strictly inside [-half, +half].
    const float hx = fmaxf(mx * 1.05f + 0.05f, 0.5f);
    const float hy = fmaxf(my * 1.05f + 0.05f, 0.5f);
    const float hz = fmaxf(mz * 1.05f + 0.05f, 0.5f);
    const float gx = fmaxf(hx * 0.04f, 0.05f);
    const float gy = fmaxf(hy * 0.04f, 0.05f);
    const float gz = fmaxf(hz * 0.04f, 0.05f);
    const float sx = 2.0f * hx + gx;
    const float sy = 2.0f * hy + gy;
    const float sz = 2.0f * hz + gz;

    const uint32_t cx = cell_id % grid_x;
    const uint32_t rem = cell_id / grid_x;
    const uint32_t cy = rem % grid_y;
    const uint32_t cz = rem / grid_y;

    ox = (static_cast<float>(cx) - 0.5f * static_cast<float>(grid_x - 1u)) * sx;
    oy = (static_cast<float>(cy) - 0.5f * static_cast<float>(grid_y - 1u)) * sy;
    oz = (static_cast<float>(cz) - 0.5f * static_cast<float>(grid_z - 1u)) * sz;
}

extern "C" __global__ void accum_env_cell_bounds(
    uint64_t cell_params_ptr,
    uint64_t geoms_ptr,
    uint64_t tlas_geom_indices_ptr,
    uint64_t tlas_geom_radii_ptr,
    uint64_t pose_ptr_a,
    uint64_t pose_ptr_b,
    uint32_t pose_layout,
    uint32_t pose_stride_a,
    uint32_t pose_stride_b,
    uint32_t n_envs,
    uint32_t n_bodies,
    uint32_t n_tlas_geoms
) {
    const uint32_t tlas_slot = blockIdx.x * blockDim.x + threadIdx.x;
    float mx = 0.0f;
    float my = 0.0f;
    float mz = 0.0f;

    if (tlas_slot < n_tlas_geoms && n_bodies > 0u) {
        const uint32_t geom_idx =
            reinterpret_cast<const uint32_t*>(tlas_geom_indices_ptr)[tlas_slot];
        const float radius =
            reinterpret_cast<const float*>(tlas_geom_radii_ptr)[tlas_slot];
        const uint32_t body_id =
            reinterpret_cast<const GpuGeomStatic*>(geoms_ptr)[geom_idx].body_id;

        for (uint32_t env_id = blockIdx.y; env_id < n_envs; env_id += gridDim.y) {
            const RigidPose body = load_body_pose(
                pose_ptr_a,
                pose_ptr_b,
                pose_layout,
                pose_stride_a,
                pose_stride_b,
                env_id,
                n_bodies,
                body_id
            );
            if (!pose_is_valid(body)) {
                continue;
            }
            const float ax = fabsf(body.px) + radius;
            const float ay = fabsf(body.py) + radius;
            const float az = fabsf(body.pz) + radius;
            if (isfinite(ax) && ax > mx) mx = ax;
            if (isfinite(ay) && ay > my) my = ay;
            if (isfinite(az) && az > mz) mz = az;
        }
    }

    // Warp-level max reduction followed by single shared-memory block reduction -> 3 atomicMax/block.
    for (int offset = 16; offset > 0; offset >>= 1) {
        mx = fmaxf(mx, __shfl_down_sync(0xffffffffu, mx, offset));
        my = fmaxf(my, __shfl_down_sync(0xffffffffu, my, offset));
        mz = fmaxf(mz, __shfl_down_sync(0xffffffffu, mz, offset));
    }

    __shared__ float smx[PACK_BLOCK_THREADS / 32u];
    __shared__ float smy[PACK_BLOCK_THREADS / 32u];
    __shared__ float smz[PACK_BLOCK_THREADS / 32u];

    const uint32_t lane = threadIdx.x & 31u;
    const uint32_t warp = threadIdx.x >> 5u;
    if (lane == 0u) {
        smx[warp] = mx;
        smy[warp] = my;
        smz[warp] = mz;
    }
    __syncthreads();

    if (warp == 0u) {
        const uint32_t n_warps = blockDim.x >> 5u;
        float bx = (lane < n_warps) ? smx[lane] : 0.0f;
        float by = (lane < n_warps) ? smy[lane] : 0.0f;
        float bz = (lane < n_warps) ? smz[lane] : 0.0f;
        for (int offset = 16; offset > 0; offset >>= 1) {
            bx = fmaxf(bx, __shfl_down_sync(0xffffffffu, bx, offset));
            by = fmaxf(by, __shfl_down_sync(0xffffffffu, by, offset));
            bz = fmaxf(bz, __shfl_down_sync(0xffffffffu, bz, offset));
        }
        if (lane == 0u && cell_params_ptr != 0ull) {
            uint32_t* dst = reinterpret_cast<uint32_t*>(cell_params_ptr);
            if (bx > 0.0f) atomicMax(&dst[0], __float_as_uint(bx));
            if (by > 0.0f) atomicMax(&dst[1], __float_as_uint(by));
            if (bz > 0.0f) atomicMax(&dst[2], __float_as_uint(bz));
        }
    }
}

extern "C" __global__ void pack_optix_instances(
    uint64_t instances_out_ptr,
    uint64_t geoms_ptr,
    uint64_t tlas_geom_indices_ptr,
    uint64_t cell_params_ptr,
    uint64_t pose_ptr_a,
    uint64_t pose_ptr_b,
    uint32_t pose_layout,
    uint32_t pose_stride_a,
    uint32_t pose_stride_b,
    uint32_t n_envs,
    uint32_t n_bodies,
    uint32_t n_tlas_geoms,
    uint32_t envs_per_tlas,
    uint32_t layers_per_cell,
    uint32_t grid_x,
    uint32_t grid_y,
    uint32_t grid_z,
    uint64_t env_status_ptr
) {
    const uint32_t tlas_slot = blockIdx.x * blockDim.x + threadIdx.x;
    if (tlas_slot >= n_tlas_geoms || n_tlas_geoms == 0u || n_bodies == 0u) {
        return;
    }

    const uint32_t geom_idx =
        reinterpret_cast<const uint32_t*>(tlas_geom_indices_ptr)[tlas_slot];
    const GpuGeomStatic g = reinterpret_cast<const GpuGeomStatic*>(geoms_ptr)[geom_idx];
    RawOptixInstance* dst = reinterpret_cast<RawOptixInstance*>(instances_out_ptr);
    const EnvCellParams* cell_params = reinterpret_cast<const EnvCellParams*>(cell_params_ptr);
    const bool use_spatial_grid =
        (cell_params != nullptr) && (grid_x > 1u || grid_y > 1u || grid_z > 1u);

    RigidPose local;
    local.px = g.local_pos[0];
    local.py = g.local_pos[1];
    local.pz = g.local_pos[2];
    local.qw = g.local_quat_wxyz[0];
    local.qx = g.local_quat_wxyz[1];
    local.qy = g.local_quat_wxyz[2];
    local.qz = g.local_quat_wxyz[3];

    for (uint32_t env_id = blockIdx.y; env_id < n_envs; env_id += gridDim.y) {
        const size_t tid = static_cast<size_t>(env_id) * static_cast<size_t>(n_tlas_geoms)
            + static_cast<size_t>(tlas_slot);
        const RigidPose body = load_body_pose(
            pose_ptr_a,
            pose_ptr_b,
            pose_layout,
            pose_stride_a,
            pose_stride_b,
            env_id,
            n_bodies,
            g.body_id
        );

        if (!pose_is_valid(body)) {
            if (env_status_ptr != 0ull) {
                atomicOr(
                    reinterpret_cast<uint32_t*>(env_status_ptr) + env_id,
                    ENV_POSE_STATUS_INVALID_POSE
                );
            }
            RawOptixInstance invalid_inst = {};
            invalid_inst.instanceId = geom_idx;
            invalid_inst.sbtOffset = g.sbt_offset;
            invalid_inst.visibilityMask = 0u;
            invalid_inst.flags = OPTIX_INSTANCE_FLAG_DISABLE_ANYHIT_BIT;
            invalid_inst.traversableHandle = g.gas_handle;
            dst[tid] = invalid_inst;
            continue;
        }

        const RigidPose w = compose_pose(body, local);

        const uint32_t local_env = (envs_per_tlas > 0u) ? (env_id % envs_per_tlas) : env_id;
        const uint32_t layer = local_env % layers_per_cell;
        float ox = 0.0f;
        float oy = 0.0f;
        float oz = 0.0f;
        if (use_spatial_grid) {
            const uint32_t cell_id = local_env / layers_per_cell;
            compute_cell_origin(cell_params, cell_id, grid_x, grid_y, grid_z, ox, oy, oz);
        }

        const float xx = w.qx * w.qx;
        const float yy = w.qy * w.qy;
        const float zz = w.qz * w.qz;
        const float xy = w.qx * w.qy;
        const float xz = w.qx * w.qz;
        const float yz = w.qy * w.qz;
        const float wx = w.qw * w.qx;
        const float wy = w.qw * w.qy;
        const float wz = w.qw * w.qz;

        RawOptixInstance inst;
        inst.transform[0] = 1.0f - 2.0f * (yy + zz);
        inst.transform[1] = 2.0f * (xy - wz);
        inst.transform[2] = 2.0f * (xz + wy);
        inst.transform[3] = w.px + ox;

        inst.transform[4] = 2.0f * (xy + wz);
        inst.transform[5] = 1.0f - 2.0f * (xx + zz);
        inst.transform[6] = 2.0f * (yz - wx);
        inst.transform[7] = w.py + oy;

        inst.transform[8] = 2.0f * (xz - wy);
        inst.transform[9] = 2.0f * (yz + wx);
        inst.transform[10] = 1.0f - 2.0f * (xx + yy);
        inst.transform[11] = w.pz + oz;

        inst.instanceId = geom_idx;
        inst.sbtOffset = g.sbt_offset;
        // Isolate up to `layers_per_cell` environments per 3D spatial cell using hardware
        // visibility bits. Invalid poses keep visibilityMask = 0 so every ray skips them.
        inst.visibilityMask = 1u << layer;
        inst.flags = OPTIX_INSTANCE_FLAG_DISABLE_ANYHIT_BIT;
        inst.traversableHandle = g.gas_handle;
        inst.pad[0] = 0u;
        inst.pad[1] = 0u;

        dst[tid] = inst;
    }
}
