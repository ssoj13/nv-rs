// Strict IEEE-754 FP32 OptiX 9 intersection module for smooth-Boolean CSG compounds.
//
// Isolated from `raytracer.cu` so `csg_bk_sdf.cuh` compiles unconditionally without
// `--use_fast_math` (`--ftz=false --prec-div=true --prec-sqrt=true --fmad=false`) while the
// production `spans` hit groups in `raytracer.cu` keep fast-math with zero register or stack
// regression. Linked into the same OptiX 9 pipeline at SBT offsets 14 (`__intersection__csg_sdf`
// + `__closesthit__csg`) and 15 (`__intersection__csg_sdf_shadow` + `__closesthit__shadow`).
//
// Zero FP64 (`double`) tokens anywhere in this compilation unit.

#include <optix.h>
#include "csg_prelude.cuh"
#include "csg_bk_sdf.cuh"
#include "launch_params.cuh"

// Smooth-Boolean compound: closest boundary whose semantic class is not hidden.
// Matches `nv_csg_trace_visible` in `raytracer.cu` (bounded re-trace past hidden parts).
static __forceinline__ __device__ CsgHit nv_csg_sdf_trace_visible(
    unsigned int compound_id, unsigned int flags, float3 orig, float3 dir, float tmin, float tmax
) {
    CsgHit hit = csg_bk_sdf_trace(make_csg_view(), compound_id, orig, dir, tmin, tmax, true);
    for (int k = 0; k < NV_HIDDEN_RETRACE_MAX && hit.t >= 0.0f
         && nv_sem_hidden(csg_instance_semantic(flags, hit.sem_id)); ++k) {
        const float t_next = hit.t + fmaxf(1e-4f, hit.t * 1e-5f);
        if (t_next >= tmax) {
            hit.t = -1.0f;
            break;
        }
        hit = csg_bk_sdf_trace(make_csg_view(), compound_id, orig, dir, t_next, tmax, true);
    }
    if (hit.t >= 0.0f && nv_sem_hidden(csg_instance_semantic(flags, hit.sem_id))) hit.t = -1.0f;
    return hit;
}

extern "C" __global__ void __intersection__csg_sdf() {
    nv_is_count(NV_IS_CSG_RPN);
    if (params.csg_instances == 0ull || params.csg_compounds == 0ull) return;
    unsigned int inst_idx = optixGetInstanceId();
    if (inst_idx >= params.csg_instance_count) return;

    uint4 meta = load_csg_instance_meta(inst_idx);
    unsigned int compound_id  = meta.x;
    unsigned int mat_override = meta.z;
    unsigned int flags        = meta.w;
    if ((flags & CSG_INST_FLAG_VISIBLE) == 0u) return;
    if (compound_id >= params.csg_compound_count) return;

    float3 orig = optixGetObjectRayOrigin();
    float3 dir  = optixGetObjectRayDirection();
    float tmin  = optixGetRayTmin();
    float tmax  = optixGetRayTmax();

    const bool filt = nv_filter_partial(inst_idx);
    CsgHit hit = filt
        ? nv_csg_sdf_trace_visible(compound_id, flags, orig, dir, tmin, tmax)
        : csg_bk_sdf_trace(make_csg_view(), compound_id, orig, dir, tmin, tmax, true);
    if (hit.t >= 0.0f) {
        unsigned int mat_id = (mat_override != CSG_MAT_OVERRIDE_NONE)
            ? (mat_override & 0xFFFFu)
            : (hit.mat_id & 0xFFFFu);
        unsigned int sem_id = csg_instance_semantic(flags, hit.sem_id);
        if (filt && nv_sem_hidden(sem_id)) return;
        unsigned int mat_sem = (mat_id & 0xFFFFu) | ((sem_id & 0xFFFFu) << 16u);
        optixReportIntersection(
            hit.t,
            1u,
            __float_as_uint(hit.normal.x),
            __float_as_uint(hit.normal.y),
            __float_as_uint(hit.normal.z),
            mat_sem,
            hit.part_id
        );
    }
}

extern "C" __global__ void __intersection__csg_sdf_shadow() {
    nv_is_count(NV_IS_CSG_RPN_SHADOW);
    if (params.csg_instances == 0ull || params.csg_compounds == 0ull) return;
    unsigned int inst_idx = optixGetInstanceId();
    if (inst_idx >= params.csg_instance_count) return;

    uint4 meta = load_csg_instance_meta(inst_idx);
    unsigned int compound_id = meta.x;
    unsigned int flags       = meta.w;
    if ((flags & (CSG_INST_FLAG_VISIBLE | CSG_INST_FLAG_CAST_SHADOW))
        != (CSG_INST_FLAG_VISIBLE | CSG_INST_FLAG_CAST_SHADOW)) {
        return;
    }
    if (compound_id >= params.csg_compound_count) return;

    float3 orig = optixGetObjectRayOrigin();
    float3 dir  = optixGetObjectRayDirection();
    float tmin  = optixGetRayTmin();
    float tmax  = optixGetRayTmax();

    if (nv_filter_partial(inst_idx)) {
        if (nv_csg_sdf_trace_visible(compound_id, flags, orig, dir, tmin, tmax).t >= 0.0f) {
            optixReportIntersection(tmin, 0u);
        }
        return;
    }
    if (csg_bk_sdf_shadow(make_csg_view(), compound_id, orig, dir, tmin, tmax, true)) {
        optixReportIntersection(tmin, 0u);
    }
}
