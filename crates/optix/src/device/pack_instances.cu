// Zero-copy CUDA instance-packing kernel for `tars-render-cuda` (R1).
//
// Reads resident GPU rigid-body poses directly from VRAM (`DevicePoseLayout::SplitTars`
// `STATE_SLOT_XPOS` + `STATE_SLOT_XQUAT` or `DevicePoseLayout::Packed`), composes each
// geom's static `local_pose`, and writes 80-byte `OptixInstance` records into the
// persistent contiguous instance buffer (`n_envs * n_geoms`) with 0 B host readback.
//
// Regenerate PTX with:
//   nvcc --ptx -arch=sm_75 --std=c++17 -o pack_instances.ptx pack_instances.cu

#include <stddef.h>
#include <stdint.h>
#include <math.h>

static constexpr uint32_t POSE_LAYOUT_SPLIT_TARS = 0u;
static constexpr uint32_t OPTIX_INSTANCE_FLAG_DISABLE_ANYHIT_BIT = 4u;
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

extern "C" __global__ void pack_optix_instances(
    uint64_t instances_out_ptr,
    uint64_t geoms_ptr,
    uint64_t pose_ptr_a,
    uint64_t pose_ptr_b,
    uint32_t pose_layout,
    uint32_t pose_stride_a,
    uint32_t pose_stride_b,
    uint32_t n_envs,
    uint32_t n_bodies,
    uint32_t n_geoms,
    uint64_t env_status_ptr
) {
    const uint64_t total = static_cast<uint64_t>(n_envs) * static_cast<uint64_t>(n_geoms);
    const uint64_t tid = static_cast<uint64_t>(blockIdx.x) * static_cast<uint64_t>(blockDim.x)
        + static_cast<uint64_t>(threadIdx.x);
    if (tid >= total || n_geoms == 0u || n_bodies == 0u) {
        return;
    }

    const uint32_t env_id = static_cast<uint32_t>(tid / static_cast<uint64_t>(n_geoms));
    const uint32_t geom_idx = static_cast<uint32_t>(tid % static_cast<uint64_t>(n_geoms));

    const GpuGeomStatic* geoms = reinterpret_cast<const GpuGeomStatic*>(geoms_ptr);
    const GpuGeomStatic g = geoms[geom_idx];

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
        reinterpret_cast<RawOptixInstance*>(instances_out_ptr)[tid] = invalid_inst;
        return;
    }

    RigidPose local;
    local.px = g.local_pos[0];
    local.py = g.local_pos[1];
    local.pz = g.local_pos[2];
    local.qw = g.local_quat_wxyz[0];
    local.qx = g.local_quat_wxyz[1];
    local.qy = g.local_quat_wxyz[2];
    local.qz = g.local_quat_wxyz[3];

    const RigidPose w = compose_pose(body, local);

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
    inst.transform[3] = w.px;

    inst.transform[4] = 2.0f * (xy + wz);
    inst.transform[5] = 1.0f - 2.0f * (xx + zz);
    inst.transform[6] = 2.0f * (yz - wx);
    inst.transform[7] = w.py;

    inst.transform[8] = 2.0f * (xz - wy);
    inst.transform[9] = 2.0f * (yz + wx);
    inst.transform[10] = 1.0f - 2.0f * (xx + yy);
    inst.transform[11] = w.pz;

    inst.instanceId = geom_idx;
    inst.sbtOffset = g.sbt_offset;
    // Isolate up to 8 environments inside one shared IAS using hardware visibility bits.
    // Invalid poses keep visibilityMask = 0 so their geoms are skipped by every ray.
    inst.visibilityMask = 1u << (env_id & 7u);
    inst.flags = OPTIX_INSTANCE_FLAG_DISABLE_ANYHIT_BIT;
    inst.traversableHandle = g.gas_handle;
    inst.pad[0] = 0u;
    inst.pad[1] = 0u;

    RawOptixInstance* dst = reinterpret_cast<RawOptixInstance*>(instances_out_ptr);
    dst[tid] = inst;
}
