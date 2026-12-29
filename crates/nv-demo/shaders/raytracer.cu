// Self-contained Classic RTX Showcase OptiX 9 path tracer for `nv-demo`.
//
// Features:
// - 3 procedural Hero SDF Fractals (Mandelbulb, Mandelbox, KIFS Octahedron) with tetrahedral
//   normals, multi-scale cavity AO, orbit-trap cosine palette, and 4-step bisection refinement.
// - Procedural scratched brushed-metal stage floor (TriangleMesh with random_vertex_access).
// - Orbiting dielectric glass satellites (analytic sphere or triangle mesh, Beer-Lambert absorption,
//   Schlick Fresnel, TIR, and split glass-pass budget).
// - Emissive pulsing neon accent ring.
// - Dual-GAS Opacity Micro-Map (OMM) parametric NURBS astral rain veil with 32-phase live refit & matching `__anyhit__omm`.
// - OptiX 9 Shader Execution Reordering (`optixTraverse` / `optixReorder` / `optixInvoke`).
// - 5 procedural HDR skies, thin-lens Depth of Field, per-instance classic motion vectors, and
//   full AOV outputs (Beauty, Albedo, Normal, Depth, Motion, Diffuse/Specular Albedo) for OptiX
//   AI Denoiser and NGX DLSS SR / RR.

#include <optix.h>

struct Params {
    unsigned long long out_color_f32;          // offset 0
    unsigned long long out_albedo_f32;         // offset 8
    unsigned long long out_normal_f32;         // offset 16
    unsigned long long handle;                 // offset 24
    unsigned long long out_motion_f32;         // offset 32
    unsigned long long out_depth_f32;          // offset 40
    unsigned long long out_diffuse_albedo_f32; // offset 48
    unsigned long long out_spec_albedo_f32;    // offset 56
    unsigned long long classic_motion;         // offset 64
    unsigned int width;                        // offset 72
    unsigned int height;                       // offset 76
    unsigned int frame_index;                  // offset 80
    unsigned int spp;                          // offset 84
    unsigned int bounces;                      // offset 88
    unsigned int accum_count;                  // offset 92
    unsigned int enable_shadows;               // offset 96
    unsigned int enable_ser;                   // offset 100
    unsigned int fractal_kind;                 // offset 104 (0=Mandelbulb, 1=Mandelbox, 2=KIFS)
    unsigned int aov_mode;                     // offset 108 (0=Beauty, 1=Albedo, 2=Normal, 3=Depth, 4=Motion)
    unsigned int classic_motion_count;         // offset 112
    float time;                                // offset 116
    float jitter_x;                            // offset 120
    float jitter_y;                            // offset 124
    float cam_pos[4];                          // offset 128 (xyz, aperture in .w)
    float cam_forward[4];                      // offset 144 (xyz, pad)
    float cam_right[4];                        // offset 160 (xyz, focus_dist in .w)
    float cam_up[4];                           // offset 176 (xyz, tan_half_fov in .w)
    float prev_cam_pos[4];                     // offset 192
    float prev_cam_forward[4];                 // offset 208
    float prev_cam_right[4];                   // offset 224
    float prev_cam_up[4];                      // offset 240 (tan_half_fov in .w)
    float fractal_p0[4];                       // offset 256 [power/scale, bailout, fold/julia, min_r]
    float fractal_p1[4];                       // offset 272 [fixed_r/rot1, rot2, max_iter, 0]
    float fractal_p2[4];                       // offset 288 [c.x, c.y, c.z, 0]
    float fractal_p3[4];                       // offset 304 [extra0..3]
    float fractal_r0[4];                       // offset 320 [detail_eps, fudge, norm_eps, march_steps]
    float fractal_r1[4];                       // offset 336 [metallic, trap_scale, palette_shift, sun_intensity]
    float sun_dir[4];                          // offset 352 (xyz, fractal roughness in .w)
    float floor_params[4];                     // offset 368 [roughness, scratch, scale, metallic]
    float sky_params[4];                       // offset 384 [sky_intensity, 0, horizon_haze, sky_mode]
    float glass_params[4];                     // offset 400 [ior, absorption, roughness, omm_phase]
    float env_params[8];                       // offset 416
};

static_assert(sizeof(Params) == 448, "Params size must match Rust LaunchParams (448 B)");
static_assert(__builtin_offsetof(Params, classic_motion) == 64, "Params::classic_motion offset");
static_assert(__builtin_offsetof(Params, width) == 72, "Params::width offset");
static_assert(__builtin_offsetof(Params, jitter_x) == 120, "Params::jitter_x offset");
static_assert(__builtin_offsetof(Params, cam_pos) == 128, "Params::cam_pos offset");
static_assert(__builtin_offsetof(Params, prev_cam_pos) == 192, "Params::prev_cam_pos offset");
static_assert(__builtin_offsetof(Params, fractal_p0) == 256, "Params::fractal_p0 offset");
static_assert(__builtin_offsetof(Params, sun_dir) == 352, "Params::sun_dir offset");
static_assert(__builtin_offsetof(Params, env_params) == 416, "Params::env_params offset");

extern "C" {
__constant__ Params params;
}

static __forceinline__ __device__ unsigned int pcg_hash(unsigned int v) {
    unsigned int state = v * 747796405u + 2891336453u;
    unsigned int word = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
    return (word >> 22u) ^ word;
}

static __forceinline__ __device__ float rand01(unsigned int& seed) {
    seed = pcg_hash(seed);
    return (float)(seed & 0x00FFFFFFu) * (1.0f / 16777216.0f);
}

static __forceinline__ __device__ float3 make_f3(const float a[4]) {
    return make_float3(a[0], a[1], a[2]);
}
static __forceinline__ __device__ float3 f3_add(float3 a, float3 b) {
    return make_float3(a.x + b.x, a.y + b.y, a.z + b.z);
}
static __forceinline__ __device__ float3 f3_sub(float3 a, float3 b) {
    return make_float3(a.x - b.x, a.y - b.y, a.z - b.z);
}
static __forceinline__ __device__ float3 f3_mul(float3 a, float s) {
    return make_float3(a.x * s, a.y * s, a.z * s);
}
static __forceinline__ __device__ float3 f3_mul3(float3 a, float3 b) {
    return make_float3(a.x * b.x, a.y * b.y, a.z * b.z);
}
static __forceinline__ __device__ float f3_dot(float3 a, float3 b) {
    return a.x * b.x + a.y * b.y + a.z * b.z;
}
static __forceinline__ __device__ float3 f3_cross(float3 a, float3 b) {
    return make_float3(a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x);
}
static __forceinline__ __device__ float f3_len(float3 a) {
    return sqrtf(f3_dot(a, a));
}
static __forceinline__ __device__ float3 f3_norm(float3 a) {
    float len = f3_len(a);
    return (len > 1e-8f) ? f3_mul(a, 1.0f / len) : make_float3(0.0f, 1.0f, 0.0f);
}
static __forceinline__ __device__ float3 f3_reflect(float3 v, float3 n) {
    return f3_sub(v, f3_mul(n, 2.0f * f3_dot(v, n)));
}

static __forceinline__ __device__ float3 xform_pt_ldg(const float* __restrict__ m, float3 p) {
    const float4* rows = reinterpret_cast<const float4*>(m);
    float4 r0 = __ldg(rows + 0);
    float4 r1 = __ldg(rows + 1);
    float4 r2 = __ldg(rows + 2);
    return make_float3(
        r0.x * p.x + r0.y * p.y + r0.z * p.z + r0.w,
        r1.x * p.x + r1.y * p.y + r1.z * p.z + r1.w,
        r2.x * p.x + r2.y * p.y + r2.z * p.z + r2.w
    );
}

// --- 3D Fractal SDFs ---

static __forceinline__ __device__ float3 rot_y(float3 p, float a) {
    float c = cosf(a);
    float s = sinf(a);
    return make_float3(c * p.x + s * p.z, p.y, -s * p.x + c * p.z);
}
static __forceinline__ __device__ float3 rot_x(float3 p, float a) {
    float c = cosf(a);
    float s = sinf(a);
    return make_float3(p.x, c * p.y - s * p.z, s * p.y + c * p.z);
}

static __forceinline__ __device__ float2 sdf_mandelbulb(float3 q) {
    float power = params.fractal_p0[0];
    float bailout = fmaxf(2.0f, params.fractal_p0[1]);
    bool julia = params.fractal_p0[2] > 0.5f;
    int max_iter = (int)fmaxf(2.0f, fminf(32.0f, params.fractal_p1[2]));
    float3 c_add = julia ? make_f3(params.fractal_p2) : q;
    float theta_mult = params.fractal_p3[0];
    float phi_mult = params.fractal_p3[1];
    float theta_phase = params.fractal_p3[2];
    float phi_phase = params.fractal_p3[3];
    float ang_scale = fmaxf(1.0f, fmaxf(fabsf(theta_mult), fabsf(phi_mult)));
    float dr_add = julia ? 0.0f : 1.0f;

    float3 z = q;
    float dr = 1.0f;
    float r = f3_len(z);
    float trap = 1e6f;
    for (int i = 0; i < 32; ++i) {
        if (i >= max_iter || r > bailout || dr > 1e20f) break;
        if (r < 1e-6f) return make_float2(0.0f, trap);
        float theta = acosf(fmaxf(-1.0f, fminf(1.0f, z.z / r))) * theta_mult + theta_phase;
        float phi = atan2f(z.y, z.x) * phi_mult + phi_phase;
        float rp = powf(r, power - 1.0f);
        dr = rp * power * ang_scale * dr + dr_add;
        float zr = rp * r;
        theta *= power;
        phi *= power;
        float sin_t = sinf(theta);
        z = f3_add(make_float3(zr * sin_t * cosf(phi), zr * sin_t * sinf(phi), zr * cosf(theta)), c_add);
        r = f3_len(z);
        trap = fminf(trap, r);
    }
    return make_float2(0.5f * logf(fmaxf(r, 1e-6f)) * r / fmaxf(dr, 1e-6f), trap);
}

static __forceinline__ __device__ float2 sdf_mandelbox(float3 q) {
    float scale = params.fractal_p0[0];
    float bailout2 = params.fractal_p0[1] * params.fractal_p0[1];
    float fold = fmaxf(0.1f, params.fractal_p0[2]);
    float min_r = fmaxf(0.05f, params.fractal_p0[3]);
    float fixed_r = fmaxf(min_r + 0.05f, params.fractal_p1[0]);
    int max_iter = (int)fmaxf(2.0f, fminf(32.0f, params.fractal_p1[2]));
    float fold_mult = params.fractal_p3[0];
    float iter_rot = params.fractal_p3[1];
    float min_r2 = min_r * min_r;
    float fixed_r2 = fixed_r * fixed_r;
    float abs_scale = fabsf(scale);

    float3 z = q;
    float dr = 1.0f;
    float trap = 1e6f;
    for (int i = 0; i < 32; ++i) {
        if (i >= max_iter) break;
        if (fabsf(iter_rot) > 1e-5f) {
            z = rot_y(z, iter_rot);
        }
        z.x = fmaxf(-fold, fminf(fold, z.x)) * fold_mult - z.x;
        z.y = fmaxf(-fold, fminf(fold, z.y)) * fold_mult - z.y;
        z.z = fmaxf(-fold, fminf(fold, z.z)) * fold_mult - z.z;
        float r2 = f3_dot(z, z);
        if (r2 < min_r2) {
            float k = fixed_r2 / min_r2;
            z = f3_mul(z, k);
            dr *= k;
        } else if (r2 < fixed_r2) {
            float k = fixed_r2 / r2;
            z = f3_mul(z, k);
            dr *= k;
        }
        z = f3_add(f3_mul(z, scale), q);
        dr = dr * abs_scale + 1.0f;
        trap = fminf(trap, r2);
        if (f3_dot(z, z) > bailout2 || dr > 1e20f) break;
    }
    float c1 = fabsf(scale - 1.0f);
    float c2 = (abs_scale > 1.05f) ? powf(abs_scale, (float)(1 - max_iter)) : 0.0f;
    float de = (f3_len(z) - c1) / fmaxf(fabsf(dr), 1e-6f) - c2;
    return make_float2(de, sqrtf(fmaxf(trap, 0.0f)));
}

static __forceinline__ __device__ float2 sdf_kifs_octahedron(float3 q) {
    float sc = fmaxf(1.2f, fabsf(params.fractal_p0[0]));
    float bailout2 = params.fractal_p0[1] * params.fractal_p0[1];
    float a1 = params.fractal_p1[0];
    float a2 = params.fractal_p1[1];
    int max_iter = (int)fmaxf(2.0f, fminf(32.0f, params.fractal_p1[2]));
    float3 off = make_f3(params.fractal_p2);
    float thickness = fmaxf(0.005f, params.fractal_p3[0]);
    float z_bias = params.fractal_p3[1];

    float3 z = q;
    float s = 1.0f;
    float trap = 1e6f;
    for (int i = 0; i < 32; ++i) {
        if (i >= max_iter) break;
        z = rot_y(z, a1);
        z.x = fabsf(z.x);
        z.y = fabsf(z.y);
        z.z = fabsf(z.z);
        if (z.x - z.y < 0.0f) { float t = z.x; z.x = z.y; z.y = t; }
        if (z.x - z.z < 0.0f) { float t = z.x; z.x = z.z; z.z = t; }
        if (z.y - z.z < 0.0f) { float t = z.y; z.y = z.z; z.z = t; }
        z = rot_x(z, a2);
        z.x = z.x * sc - off.x * (sc - 1.0f);
        z.y = z.y * sc - off.y * (sc - 1.0f);
        z.z = z.z * sc;
        if (z.z > z_bias * off.z * (sc - 1.0f)) {
            z.z -= off.z * (sc - 1.0f);
        }
        s *= sc;
        float r2 = f3_dot(z, z);
        trap = fminf(trap, r2);
        if (r2 > bailout2 || s > 1e18f) break;
    }
    float ox = fmaxf(0.1f, fabsf(off.x));
    float oy = fmaxf(0.1f, fabsf(off.y));
    float oz = fmaxf(0.1f, fabsf(off.z));
    float bevel = fminf(thickness, fminf(ox, fminf(oy, oz)) * 0.45f);
    float bx = fabsf(z.x) - (ox - bevel);
    float by = fabsf(z.y) - (oy - bevel);
    float bz = fabsf(z.z) - (oz - bevel);
    float d_box = fminf(fmaxf(bx, fmaxf(by, bz)), 0.0f)
        + f3_len(make_float3(fmaxf(bx, 0.0f), fmaxf(by, 0.0f), fmaxf(bz, 0.0f)))
        - bevel;
    return make_float2(d_box / s, sqrtf(fmaxf(trap, 0.0f)));
}

static __forceinline__ __device__ float2 eval_fractal(float3 q) {
    if (params.fractal_kind == 1u) {
        float2 r = sdf_mandelbox(f3_mul(q, 2.2f));
        return make_float2(r.x * (1.0f / 2.2f), r.y);
    } else if (params.fractal_kind == 2u) {
        return sdf_kifs_octahedron(q);
    } else {
        return sdf_mandelbulb(q);
    }
}

static __forceinline__ __device__ float fractal_hit_eps(float path_dist) {
    float detail_eps = fmaxf(0.00001f, params.fractal_r0[0]);
    float pixel_angle = (2.0f * fmaxf(params.cam_up[3], 0.05f)) / fmaxf((float)params.height, 64.0f);
    float cone = detail_eps * 400.0f * pixel_angle;
    return fmaxf(2.0e-6f, path_dist * cone);
}

static __forceinline__ __device__ float3 fractal_normal(float3 p, float eps) {
    float e = fmaxf(eps, 2.0e-6f * fmaxf(1.0f, f3_len(p)));
    float d0 = eval_fractal(make_float3(p.x + e, p.y - e, p.z - e)).x;
    float d1 = eval_fractal(make_float3(p.x - e, p.y - e, p.z + e)).x;
    float d2 = eval_fractal(make_float3(p.x - e, p.y + e, p.z - e)).x;
    float d3 = eval_fractal(make_float3(p.x + e, p.y + e, p.z + e)).x;
    return f3_norm(make_float3(
        d0 - d1 - d2 + d3,
       -d0 - d1 + d2 + d3,
       -d0 + d1 - d2 + d3
    ));
}

static __forceinline__ __device__ float fractal_ao(float3 p, float3 n, float base_eps) {
    float h0 = fmaxf(base_eps * 5.0f, 0.00005f);
    float h1 = h0 * 3.0f;
    float h2 = fmaxf(h1 * 3.0f, 0.015f);
    float occ = 0.0f;
    float d0 = eval_fractal(f3_add(p, f3_mul(n, h0))).x;
    occ += 0.45f * fmaxf(0.0f, fminf(1.0f, (h0 - d0) / h0));
    float d1 = eval_fractal(f3_add(p, f3_mul(n, h1))).x;
    occ += 0.35f * fmaxf(0.0f, fminf(1.0f, (h1 - d1) / h1));
    float d2 = eval_fractal(f3_add(p, f3_mul(n, h2))).x;
    occ += 0.20f * fmaxf(0.0f, fminf(1.0f, (h2 - d2) / h2));
    return fmaxf(0.45f, fminf(1.0f, 1.0f - occ * 0.55f));
}

static __forceinline__ __device__ float3 trap_palette(float trap) {
    float t = fmaxf(0.0f, fminf(1.0f, trap * params.fractal_r1[1])) + params.fractal_r1[2];
    float3 a = make_float3(0.45f, 0.52f, 0.42f);
    float3 b = make_float3(0.42f, 0.40f, 0.38f);
    float3 c = make_float3(1.0f, 1.0f, 1.0f);
    float3 d = make_float3(0.05f, 0.25f, 0.55f);
    return make_float3(
        fmaxf(0.05f, fminf(0.98f, a.x + b.x * cosf(6.28318f * (c.x * t + d.x)))),
        fmaxf(0.05f, fminf(0.98f, a.y + b.y * cosf(6.28318f * (c.y * t + d.y)))),
        fmaxf(0.05f, fminf(0.98f, a.z + b.z * cosf(6.28318f * (c.z * t + d.z))))
    );
}

static __forceinline__ __device__ float3 sample_cosine_hemisphere(float3 n, unsigned int& seed) {
    float r1 = rand01(seed);
    float r2 = rand01(seed);
    float phi = 6.28318530718f * r1;
    float cos_theta = sqrtf(r2);
    float sin_theta = sqrtf(fmaxf(0.0f, 1.0f - r2));

    float3 up = (fabsf(n.y) < 0.99f) ? make_float3(0.0f, 1.0f, 0.0f) : make_float3(1.0f, 0.0f, 0.0f);
    float3 tangent = f3_norm(f3_cross(up, n));
    float3 bitangent = f3_cross(n, tangent);

    return f3_norm(f3_add(
        f3_add(f3_mul(tangent, cosf(phi) * sin_theta), f3_mul(bitangent, sinf(phi) * sin_theta)),
        f3_mul(n, cos_theta)
    ));
}

// --- Procedural Noise & Floor Scratches ---

static __forceinline__ __device__ float hash21(float x, float y) {
    float h = sinf(x * 127.1f + y * 311.7f) * 43758.5453123f;
    return h - floorf(h);
}

static __forceinline__ __device__ float value_noise2(float x, float y) {
    float ix = floorf(x);
    float iy = floorf(y);
    float fx = x - ix;
    float fy = y - iy;
    float ux = fx * fx * (3.0f - 2.0f * fx);
    float uy = fy * fy * (3.0f - 2.0f * fy);
    float a = hash21(ix, iy);
    float b = hash21(ix + 1.0f, iy);
    float c = hash21(ix, iy + 1.0f);
    float d = hash21(ix + 1.0f, iy + 1.0f);
    return (a + (b - a) * ux) + (c - a) * uy + (a - b - c + d) * ux * uy;
}

static __forceinline__ __device__ float fbm2(float x, float y) {
    float v = 0.0f;
    float amp = 0.5f;
    for (int i = 0; i < 4; ++i) {
        v += amp * value_noise2(x, y);
        float nx = 1.6f * x - 1.2f * y;
        float ny = 1.2f * x + 1.6f * y;
        x = nx;
        y = ny;
        amp *= 0.5f;
    }
    return v;
}

static __forceinline__ __device__ float scratch_layer(float x, float y, float ca, float sa, float freq, float warp) {
    float rx = x * ca - y * sa;
    float ry = x * sa + y * ca;
    float w = value_noise2(rx * 0.65f, ry * 0.65f) * warp;
    float cell = floorf((ry + w) * freq);
    float mask = hash21(cell, freq * 13.7f);
    if (mask < 0.55f) return 0.0f;
    float dist = fabsf(sinf((ry + w) * freq * 3.14159265f));
    float streak = powf(fmaxf(0.0f, 1.0f - dist * 14.0f), 3.0f);
    float seg = value_noise2(rx * 0.45f + cell * 1.7f, cell * 3.1f);
    return streak * fmaxf(0.0f, (seg - 0.35f) * 1.54f);
}

static __noinline__ __device__ float floor_height(float x, float z, float scale, float scratch_amt) {
    float sx = x * scale;
    float sz = z * scale;
    float macro = fbm2(sx * 0.55f, sz * 0.55f) - 0.5f;
    float micro = value_noise2(sx * 6.5f, sz * 6.5f) - 0.5f;
    float s0 = scratch_layer(sx, sz, 0.9659f, 0.2588f, 3.8f, 0.45f);
    float s1 = scratch_layer(sx, sz, 0.5000f, -0.8660f, 5.4f, 0.35f);
    float s2 = scratch_layer(sx, sz, -0.7071f, 0.7071f, 7.2f, 0.28f);
    float scratches = fminf(1.0f, s0 * 0.9f + s1 * 0.75f + s2 * 0.6f);
    return macro * 0.55f + micro * 0.14f - scratches * 0.42f * scratch_amt;
}

// --- Procedural Skies (0=Day, 1=Sunset, 2=Studio, 3=Nebula, 4=CyberGrid) ---

static __forceinline__ __device__ float sky_hash3(float3 p) {
    float3 q = make_float3(
        fmodf(fabsf(p.x) * 17.31f + fabsf(p.y) * 53.17f + fabsf(p.z) * 97.43f, 1.0f),
        fmodf(fabsf(p.y) * 31.71f + fabsf(p.z) * 19.83f + fabsf(p.x) * 67.19f, 1.0f),
        fmodf(fabsf(p.z) * 43.29f + fabsf(p.x) * 71.53f + fabsf(p.y) * 23.11f, 1.0f)
    );
    float d = q.x * 12.9898f + q.y * 78.233f + q.z * 37.719f;
    float s = sinf(d) * 43758.5453f;
    return s - floorf(s);
}

static __forceinline__ __device__ float sky_smoothstep(float e0, float e1, float x) {
    float t = fmaxf(0.0f, fminf(1.0f, (x - e0) / fmaxf(e1 - e0, 1e-5f)));
    return t * t * (3.0f - 2.0f * t);
}

static __forceinline__ __device__ float3 elevated_noised(float x, float z) {
    float ix = floorf(x);
    float iz = floorf(z);
    float fx = x - ix;
    float fz = z - iz;
    float ux = fx * fx * fx * (fx * (fx * 6.0f - 15.0f) + 10.0f);
    float uz = fz * fz * fz * (fz * (fz * 6.0f - 15.0f) + 10.0f);
    float dux = 30.0f * fx * fx * (fx * (fx - 2.0f) + 1.0f);
    float duz = 30.0f * fz * fz * (fz * (fz - 2.0f) + 1.0f);
    float a = hash21(ix, iz);
    float b = hash21(ix + 1.0f, iz);
    float c = hash21(ix, iz + 1.0f);
    float d = hash21(ix + 1.0f, iz + 1.0f);
    float k1 = b - a;
    float k2 = c - a;
    float k3 = a - b - c + d;
    return make_float3(a + k1 * ux + k2 * uz + k3 * ux * uz, dux * (k1 + k3 * uz), duz * (k2 + k3 * ux));
}

static __forceinline__ __device__ float sky_noise3(float3 p) {
    float3 i = make_float3(floorf(p.x), floorf(p.y), floorf(p.z));
    float3 f = make_float3(p.x - i.x, p.y - i.y, p.z - i.z);
    float3 u = make_float3(
        f.x * f.x * f.x * (f.x * (f.x * 6.0f - 15.0f) + 10.0f),
        f.y * f.y * f.y * (f.y * (f.y * 6.0f - 15.0f) + 10.0f),
        f.z * f.z * f.z * (f.z * (f.z * 6.0f - 15.0f) + 10.0f)
    );
    float n000 = sky_hash3(make_float3(i.x, i.y, i.z));
    float n100 = sky_hash3(make_float3(i.x + 1.0f, i.y, i.z));
    float n010 = sky_hash3(make_float3(i.x, i.y + 1.0f, i.z));
    float n110 = sky_hash3(make_float3(i.x + 1.0f, i.y + 1.0f, i.z));
    float n001 = sky_hash3(make_float3(i.x, i.y, i.z + 1.0f));
    float n101 = sky_hash3(make_float3(i.x + 1.0f, i.y, i.z + 1.0f));
    float n011 = sky_hash3(make_float3(i.x, i.y + 1.0f, i.z + 1.0f));
    float n111 = sky_hash3(make_float3(i.x + 1.0f, i.y + 1.0f, i.z + 1.0f));
    float nx00 = n000 + (n100 - n000) * u.x;
    float nx10 = n010 + (n110 - n010) * u.x;
    float nx01 = n001 + (n101 - n001) * u.x;
    float nx11 = n011 + (n111 - n011) * u.x;
    float nxy0 = nx00 + (nx10 - nx00) * u.y;
    float nxy1 = nx01 + (nx11 - nx01) * u.y;
    return nxy0 + (nxy1 - nxy0) * u.z;
}

static __forceinline__ __device__ float sky_fbm3(float3 p, int octaves) {
    float val = 0.0f;
    float amp = 0.5f;
    float norm = 0.0f;
    for (int i = 0; i < octaves; ++i) {
        val += amp * sky_noise3(p);
        norm += amp;
        p = make_float3(
            1.62f * p.x - 1.18f * p.z + 1.37f,
            2.01f * p.y + 0.73f,
            1.18f * p.x + 1.62f * p.z - 0.91f
        );
        amp *= 0.5f;
    }
    return val / fmaxf(norm, 1e-4f);
}

static __forceinline__ __device__ float3 sky_starfield(float3 dir, float density, float brightness, float dust_occ) {
    if (density <= 0.001f || brightness <= 0.001f) return make_float3(0.0f, 0.0f, 0.0f);
    float ax = fabsf(dir.x), ay = fabsf(dir.y), az = fabsf(dir.z);
    float u, v, face;
    if (ax >= ay && ax >= az) {
        u = dir.z / ax; v = dir.y / ax; face = (dir.x >= 0.0f) ? 0.0f : 1.0f;
    } else if (ay >= ax && ay >= az) {
        u = dir.x / ay; v = dir.z / ay; face = (dir.y >= 0.0f) ? 2.0f : 3.0f;
    } else {
        u = dir.x / az; v = dir.y / az; face = (dir.z >= 0.0f) ? 4.0f : 5.0f;
    }
    float3 stars = make_float3(0.0f, 0.0f, 0.0f);
    const float scales[3] = { 105.0f, 210.0f, 410.0f };
    const float probs[3]  = { 0.018f, 0.030f, 0.045f };
    const float gains[3]  = { 3.2f, 1.45f, 0.65f };
    for (int l = 0; l < 3; ++l) {
        float sc = scales[l];
        float px = (u * 0.5f + 0.5f) * sc;
        float py = (v * 0.5f + 0.5f) * sc;
        float ix = floorf(px);
        float iy = floorf(py);
        float fx = px - ix;
        float fy = py - iy;
        float h0 = sky_hash3(make_float3(ix, iy, face * 17.0f + (float)l * 53.0f));
        float thresh = 1.0f - fminf(0.45f, probs[l] * density);
        if (h0 > thresh) {
            float h1 = sky_hash3(make_float3(ix + 11.3f, iy + 7.1f, face * 23.0f + (float)l * 31.0f));
            float h2 = sky_hash3(make_float3(ix + 29.7f, iy + 19.3f, face * 37.0f + (float)l * 13.0f));
            float h3 = sky_hash3(make_float3(ix + 43.1f, iy + 3.7f, face * 41.0f + (float)l * 7.0f));
            float dx = fx - (0.22f + 0.56f * h1);
            float dy = fy - (0.22f + 0.56f * h2);
            float d2 = dx * dx + dy * dy;
            float mag = (h0 - thresh) / fmaxf(1.0f - thresh, 1e-4f);
            float lum = powf(mag, 2.2f) * gains[l] * (expf(-d2 * 52.0f) + 0.14f * expf(-sqrtf(d2) * 9.5f));
            float3 tint = (h3 < 0.28f)
                ? make_float3(0.68f, 0.84f, 1.35f)
                : ((h3 < 0.72f) ? make_float3(1.00f, 0.99f, 0.96f) : make_float3(1.32f, 0.84f, 0.50f));
            stars = f3_add(stars, f3_mul(tint, lum));
        }
    }
    return f3_mul(stars, brightness * expf(-dust_occ));
}

static __noinline__ __device__ float3 sky_color(float3 dir, float3 sun_dir, bool is_camera_ray) {
    int mode = (int)(params.sky_params[3] + 0.5f);
    float sky_i = fmaxf(0.05f, params.sky_params[0]);
    float haze_k = fmaxf(0.5f, params.sky_params[2]);
    const float* env = params.env_params;
    float y = fmaxf(0.0f, dir.y);
    float horizon_band = expf(-fabsf(dir.y) * (6.0f / haze_k));

    if (mode == 1) {
        // Golden Sunset
        float3 zenith  = make_float3(0.05f, 0.07f, 0.22f);
        float3 horizon = make_float3(0.85f, 0.36f, 0.18f);
        float t = powf(y, 0.45f);
        float3 col = f3_add(f3_mul(horizon, 1.0f - t), f3_mul(zenith, t));
        col = f3_add(col, f3_mul(make_float3(1.0f, 0.62f, 0.28f), horizon_band * 0.42f));
        float sun_dot = fmaxf(0.0f, f3_dot(dir, sun_dir));
        if (dir.y > 0.015f && env[0] > 0.01f) {
            float ct = 620.0f / (dir.y + 0.04f);
            float n1 = elevated_noised(dir.x * ct * 0.0007f, dir.z * ct * 0.0007f).x;
            float n2 = elevated_noised(dir.x * ct * 0.0019f + 4.3f, dir.z * ct * 0.0019f - 2.1f).x;
            float thresh = 0.78f - 0.50f * fmaxf(0.0f, fminf(1.0f, env[0]));
            float cloud = sky_smoothstep(thresh, thresh + 0.26f, n1 * 0.65f + n2 * 0.35f)
                        * sky_smoothstep(0.015f, 0.12f, dir.y) * fminf(1.5f, env[1]);
            float rim = powf(sun_dot, 4.0f) * 0.85f + (1.0f - n2) * 0.35f;
            float3 ccol = f3_add(make_float3(0.18f, 0.10f, 0.16f), f3_mul(make_float3(1.25f, 0.56f, 0.24f), rim));
            col = f3_add(f3_mul(col, 1.0f - cloud * 0.80f), f3_mul(ccol, cloud * 0.80f));
        }
        if (dir.y < 0.0f) {
            float g = fminf(1.0f, -dir.y * 4.0f);
            col = f3_add(f3_mul(col, 1.0f - g), f3_mul(make_float3(0.08f, 0.05f, 0.07f), g));
        }
        float mie = powf(sun_dot, 5.0f) * 0.35f + powf(sun_dot, 48.0f) * 0.65f;
        float disc_t = fmaxf(0.0f, fminf(1.0f, (sun_dot - 0.9985f) / 0.0008f));
        float sun_disc = disc_t * disc_t * (3.0f - 2.0f * disc_t) * (is_camera_ray ? 4.0f : 1.3f);
        col = f3_add(col, f3_mul(make_float3(1.0f, 0.55f, 0.25f), mie + sun_disc));
        return f3_mul(col, sky_i);
    }

    if (mode == 2) {
        // Studio Softbox
        float3 top = make_float3(0.14f, 0.15f, 0.17f);
        float3 mid = make_float3(0.06f, 0.065f, 0.075f);
        float3 bot = make_float3(0.03f, 0.032f, 0.036f);
        float3 col = (dir.y >= 0.0f)
            ? f3_add(f3_mul(mid, 1.0f - y), f3_mul(top, y))
            : f3_add(f3_mul(mid, 1.0f + dir.y), f3_mul(bot, -dir.y));
        float soft = fmaxf(0.02f, env[1]);
        float box_top = sky_smoothstep(0.68f - soft, 0.68f + soft, dir.y)
                      * (1.0f - sky_smoothstep(0.45f - soft, 0.45f + soft, fabsf(dir.x)))
                      * (1.0f - sky_smoothstep(0.45f - soft, 0.45f + soft, fabsf(dir.z)));
        float box_l = sky_smoothstep(0.62f - soft, 0.62f + soft, -dir.x)
                    * (1.0f - sky_smoothstep(0.32f - soft, 0.32f + soft, fabsf(dir.y - 0.18f)))
                    * (1.0f - sky_smoothstep(0.48f - soft, 0.48f + soft, fabsf(dir.z)));
        float box_r = sky_smoothstep(0.62f - soft, 0.62f + soft, dir.x)
                    * (1.0f - sky_smoothstep(0.28f - soft, 0.28f + soft, fabsf(dir.y - 0.12f)))
                    * (1.0f - sky_smoothstep(0.44f - soft, 0.44f + soft, fabsf(dir.z)));
        float panel_gain = (is_camera_ray ? 1.15f : 2.2f) * env[0];
        col = f3_add(col, f3_mul(make_float3(0.95f, 0.97f, 1.0f), box_top * panel_gain));
        col = f3_add(col, f3_mul(make_float3(0.65f, 0.82f, 1.0f), box_l * panel_gain * 0.85f));
        col = f3_add(col, f3_mul(make_float3(1.0f, 0.86f, 0.70f), box_r * panel_gain * 0.75f));
        return f3_mul(col, sky_i);
    }

    if (mode == 3) {
        // Deep Nebula
        float neb_dens = env[0];
        float neb_cont = env[1];
        float neb_dust = env[2];
        float neb_scale = fmaxf(0.4f, env[3]);
        float star_dens = env[4];
        float star_bright = env[5];
        float3 p = f3_mul(dir, neb_scale);
        float band = expf(-fabsf(dir.y * 0.82f + dir.x * 0.48f - 0.08f) * 2.1f);
        float wx = sky_fbm3(f3_add(p, make_float3(1.7f, 9.2f, 3.1f)), 4);
        float wy = sky_fbm3(f3_add(p, make_float3(8.3f, 2.8f, 6.4f)), 4);
        float wz = sky_fbm3(f3_add(p, make_float3(4.5f, 6.1f, 0.9f)), 4);
        float3 q = f3_add(p, f3_mul(make_float3(wx - 0.5f, wy - 0.5f, wz - 0.5f), 2.4f));
        float f_base = sky_fbm3(q, 5);
        float f_ridge = powf(fmaxf(0.0f, 1.0f - fabsf(sky_fbm3(f3_mul(q, 1.65f), 4) * 2.0f - 1.0f)), 2.2f);
        float cloud = powf(fminf(1.8f, fmaxf(0.0f, (f_base * 0.72f + f_ridge * 0.38f) * (0.45f + 0.75f * band) - 0.24f) * neb_dens), neb_cont);
        float dust = sky_smoothstep(0.44f, 0.74f, sky_fbm3(f3_add(f3_mul(q, 1.85f), make_float3(12.4f, -3.7f, 5.2f)), 4))
                   * neb_dust * (0.35f + 0.65f * band);
        float3 gas = f3_mul(make_float3(0.22f, 0.06f, 0.42f), cloud * 0.85f);
        gas = f3_add(gas, f3_mul(make_float3(0.68f, 0.12f, 0.36f), powf(fmaxf(0.0f, f_base - 0.32f) * 2.1f, 1.5f) * neb_dens * 0.65f));
        gas = f3_add(gas, f3_mul(make_float3(0.06f, 0.56f, 0.74f), f_ridge * cloud * 0.95f));
        gas = f3_add(gas, f3_mul(make_float3(1.10f, 0.72f, 0.42f), powf(f_ridge, 2.4f) * band * neb_dens * 0.55f));
        float3 col = f3_add(make_float3(0.002f, 0.003f, 0.008f), f3_mul(gas, expf(-dust * 2.4f)));
        if (is_camera_ray) {
            col = f3_add(col, sky_starfield(dir, star_dens, star_bright, dust * 2.6f));
        }
        return f3_mul(col, sky_i);
    }

    if (mode == 4) {
        // Cyber Grid
        float3 zenith = make_float3(0.015f, 0.025f, 0.07f);
        float3 horiz  = make_float3(0.045f, 0.09f, 0.18f);
        float3 col = f3_add(f3_mul(horiz, 1.0f - powf(y, 0.6f)), f3_mul(zenith, powf(y, 0.6f)));
        float freq = fmaxf(4.0f, env[1]);
        float lon = atan2f(dir.z, dir.x) * (freq / 3.14159265f);
        float lat = asinf(fmaxf(-1.0f, fminf(1.0f, dir.y))) * (freq / 3.14159265f);
        float gx = fabsf(lon - floorf(lon + 0.5f));
        float gy = fabsf(lat - floorf(lat + 0.5f));
        float cos_lat = fmaxf(0.15f, sqrtf(fmaxf(0.0f, 1.0f - dir.y * dir.y)));
        float line = fmaxf(
            1.0f - sky_smoothstep(0.015f / cos_lat, 0.055f / cos_lat, gx),
            1.0f - sky_smoothstep(0.015f, 0.055f, gy)
        );
        col = f3_add(col, f3_mul(make_float3(0.12f, 0.68f, 0.95f), line * (is_camera_ray ? 0.55f : 0.30f) * env[0]));
        col = f3_add(col, f3_mul(make_float3(0.10f, 0.45f, 0.75f), horizon_band * 0.25f));
        return f3_mul(col, sky_i);
    }

    // Mode 0 (default): Balanced Rayleigh Day Sky + Clouds
    float3 zenith  = make_float3(0.08f, 0.21f, 0.52f);
    float3 horizon = make_float3(0.46f, 0.59f, 0.76f);
    float3 col = f3_add(f3_mul(horizon, 1.0f - powf(y, 0.55f)), f3_mul(zenith, powf(y, 0.55f)));
    col = f3_add(col, f3_mul(make_float3(0.72f, 0.68f, 0.62f), horizon_band * 0.22f));
    float sun_dot = fmaxf(0.0f, f3_dot(dir, sun_dir));
    if (dir.y > 0.015f && env[0] > 0.01f) {
        float ct = 560.0f / (dir.y + 0.04f);
        float n1 = elevated_noised(dir.x * ct * 0.0008f, dir.z * ct * 0.0008f).x;
        float n2 = elevated_noised(dir.x * ct * 0.0021f + 2.7f, dir.z * ct * 0.0021f - 1.3f).x;
        float thresh = 0.78f - 0.50f * fmaxf(0.0f, fminf(1.0f, env[0]));
        float cloud = sky_smoothstep(thresh, thresh + 0.25f, n1 * 0.65f + n2 * 0.35f)
                    * sky_smoothstep(0.015f, 0.14f, dir.y) * fminf(1.5f, env[1]);
        float3 cloud_col = f3_add(make_float3(0.88f, 0.91f, 0.96f), f3_mul(make_float3(0.30f, 0.24f, 0.16f), powf(sun_dot, 8.0f)));
        col = f3_add(f3_mul(col, 1.0f - cloud * 0.72f), f3_mul(cloud_col, cloud * 0.72f));
    }
    if (dir.y < 0.0f) {
        float g = fminf(1.0f, -dir.y * 4.0f);
        col = f3_add(f3_mul(col, 1.0f - g), f3_mul(make_float3(0.11f, 0.12f, 0.14f), g));
    }
    float mie = powf(sun_dot, 8.0f) * 0.16f + powf(sun_dot, 64.0f) * 0.45f;
    float disc_t = fmaxf(0.0f, fminf(1.0f, (sun_dot - 0.9990f) / 0.0006f));
    float sun_disc = disc_t * disc_t * (3.0f - 2.0f * disc_t) * (is_camera_ray ? 3.5f : 1.1f);
    col = f3_add(col, f3_mul(make_float3(1.0f, 0.90f, 0.74f), mie + sun_disc));
    return f3_mul(col, sky_i);
}

static __forceinline__ __device__ float3 sun_radiance(float sun_i) {
    int mode = (int)(params.sky_params[3] + 0.5f);
    if (mode == 1) return make_float3(sun_i * 1.15f, sun_i * 0.68f, sun_i * 0.36f);
    if (mode == 3) return make_float3(sun_i * 0.85f, sun_i * 0.90f, sun_i * 1.10f);
    return make_float3(sun_i, sun_i * 0.94f, sun_i * 0.84f);
}

// --- Ray Trace Helpers (OptiX 9 SER + Shadow) ---

static __forceinline__ __device__ void trace_primary(
    float3 origin, float3 dir, float tmin,
    unsigned int& p0, unsigned int& p1, unsigned int& p2, unsigned int& p3,
    unsigned int& p4, unsigned int& p5, unsigned int& p6, unsigned int& p7
) {
    if (params.enable_ser != 0u) {
        optixTraverse(
            (OptixTraversableHandle)params.handle,
            origin, dir,
            tmin, 1e16f, 0.0f,
            OptixVisibilityMask(0xFFu),
            OPTIX_RAY_FLAG_NONE,
            0, 2, 0,
            p0, p1, p2, p3, p4, p5, p6, p7
        );
        unsigned int hint = optixHitObjectIsHit()
            ? (1u + (optixHitObjectGetInstanceId() & 0x7u))
            : 0u;
        optixReorder(hint, 4u);
        optixInvoke(p0, p1, p2, p3, p4, p5, p6, p7);
    } else {
        optixTrace(
            (OptixTraversableHandle)params.handle,
            origin, dir,
            tmin, 1e16f, 0.0f,
            OptixVisibilityMask(0xFFu),
            OPTIX_RAY_FLAG_NONE,
            0, 2, 0,
            p0, p1, p2, p3, p4, p5, p6, p7
        );
    }
}

static __forceinline__ __device__ bool trace_shadow(float3 origin, float3 dir, float max_t) {
    unsigned int hit = 1u;
    optixTrace(
        (OptixTraversableHandle)params.handle,
        origin, dir,
        1.0e-5f, max_t, 0.0f,
        OptixVisibilityMask(0xFFu),
        OPTIX_RAY_FLAG_TERMINATE_ON_FIRST_HIT | OPTIX_RAY_FLAG_DISABLE_CLOSESTHIT,
        1, 2, 1,
        hit
    );
    return hit != 0u;
}

static __forceinline__ __device__ bool project_prev_pinhole(
    float3 d, float3 fwd, float3 rgt, float3 up, float tan_fov, float aspect, float2& out
) {
    float z = f3_dot(d, fwd);
    if (z <= 1e-4f) return false;
    float px_ndc = f3_dot(d, rgt) / (z * aspect * tan_fov);
    float py_ndc = f3_dot(d, up) / (z * tan_fov);
    out = make_float2(
        (px_ndc * 0.5f + 0.5f) * (float)params.width,
        (0.5f - py_ndc * 0.5f) * (float)params.height
    );
    return true;
}

// --- Raygen Program ---

extern "C" __global__ void __raygen__render() {
    const uint3 idx = optixGetLaunchIndex();
    if (idx.x >= params.width || idx.y >= params.height) return;

    unsigned int seed = pcg_hash(idx.x ^ pcg_hash(idx.y ^ pcg_hash(params.frame_index)));

    float3 cam_pos = make_f3(params.cam_pos);
    float3 cam_fwd = make_f3(params.cam_forward);
    float3 cam_rgt = make_f3(params.cam_right);
    float3 cam_up  = make_f3(params.cam_up);
    float3 sun_dir = f3_norm(make_f3(params.sun_dir));
    float aspect = (float)params.width / (float)params.height;
    float tan_fov = params.cam_up[3];
    unsigned int spp = (params.spp > 0u) ? params.spp : 1u;

    float3 prev_pos = make_f3(params.prev_cam_pos);
    float3 prev_fwd = make_f3(params.prev_cam_forward);
    float3 prev_rgt = make_f3(params.prev_cam_right);
    float3 prev_up  = make_f3(params.prev_cam_up);
    float prev_tan_fov = params.prev_cam_up[3];
    bool has_prev_cam = (prev_tan_fov > 1e-5f);

    float3 accum_col = make_float3(0.0f, 0.0f, 0.0f);
    float3 first_albedo = make_float3(0.0f, 0.0f, 0.0f);
    float3 first_diffuse = make_float3(0.0f, 0.0f, 0.0f);
    float3 first_specular = make_float3(0.0f, 0.0f, 0.0f);
    float3 first_normal = make_float3(0.0f, 0.0f, 1.0f);
    float first_roughness = 1.0f;
    float first_depth = 1e6f;
    float2 first_motion = make_float2(0.0f, 0.0f);

    bool aov_only = (params.aov_mode != 0u);
    unsigned int loop_spp = aov_only ? 1u : spp;

    for (unsigned int s = 0u; s < loop_spp; ++s) {
        float jx = 0.0f;
        float jy = 0.0f;
        if (!aov_only) {
            bool use_dlss_jitter = (s == 0u) && (params.jitter_x != 0.0f || params.jitter_y != 0.0f);
            jx = use_dlss_jitter ? params.jitter_x : (rand01(seed) - 0.5f + params.jitter_x);
            jy = use_dlss_jitter ? params.jitter_y : (rand01(seed) - 0.5f + params.jitter_y);
        }
        float px = (float)idx.x + 0.5f + jx;
        float py = (float)idx.y + 0.5f + jy;
        float u = (px / (float)params.width) * 2.0f - 1.0f;
        float v = 1.0f - (py / (float)params.height) * 2.0f;

        float3 dir = f3_norm(f3_add(
            cam_fwd,
            f3_add(f3_mul(cam_rgt, u * aspect * tan_fov), f3_mul(cam_up, v * tan_fov))
        ));
        float3 origin = cam_pos;
        float aperture = params.cam_pos[3];
        float focus_dist = params.cam_right[3];
        if (!aov_only && aperture > 1e-5f && focus_dist > 0.05f) {
            float r = sqrtf(rand01(seed)) * aperture;
            float phi = 6.28318530718f * rand01(seed);
            float3 lens_off = f3_add(
                f3_mul(cam_rgt, r * cosf(phi)),
                f3_mul(cam_up, r * sinf(phi))
            );
            float3 focus_pt = f3_add(cam_pos, f3_mul(dir, focus_dist));
            origin = f3_add(cam_pos, lens_off);
            dir = f3_norm(f3_sub(focus_pt, origin));
        }

        float3 throughput = make_float3(1.0f, 1.0f, 1.0f);
        float3 sample_col = make_float3(0.0f, 0.0f, 0.0f);
        int max_bounces = aov_only ? 1 : (int)params.bounces;
        int bounce = 0;
        int glass_passes = 0;

        for (int step = 0; step < 20; ++step) {
            if (bounce >= max_bounces) break;
            if (bounce >= 2) {
                float p_survive = fmaxf(0.05f, fminf(0.95f, fmaxf(throughput.x, fmaxf(throughput.y, throughput.z))));
                if (rand01(seed) > p_survive) break;
                throughput = f3_mul(throughput, 1.0f / p_survive);
            }

            unsigned int p0 = 0, p1 = 0, p2 = 0, p3 = 0, p4 = 0, p5 = 0, p6 = 0, p7 = 0;
            trace_primary(origin, dir, (step == 0) ? 1.0e-4f : 1.0e-5f, p0, p1, p2, p3, p4, p5, p6, p7);

            if (p0 == 0u) {
                float3 sky = sky_color(dir, sun_dir, step == 0);
                sample_col = f3_add(sample_col, f3_mul3(throughput, sky));
                if (step == 0 && s == 0u) {
                    first_albedo = make_float3(
                        fmaxf(0.0f, fminf(1.0f, sky.x)),
                        fmaxf(0.0f, fminf(1.0f, sky.y)),
                        fmaxf(0.0f, fminf(1.0f, sky.z))
                    );
                    if (params.out_diffuse_albedo_f32 != 0ull && params.aov_mode == 0u) {
                        first_diffuse = make_float3(0.5f, 0.5f, 0.5f);
                        first_specular = make_float3(0.0f, 0.0f, 0.0f);
                        first_normal = make_float3(0.0f, 0.0f, 0.0f);
                        first_roughness = 0.0f;
                    } else {
                        first_diffuse = make_float3(0.0f, 0.0f, 0.0f);
                        first_specular = make_float3(0.0f, 0.0f, 0.0f);
                        first_normal = make_float3(-dir.x, -dir.y, -dir.z);
                        first_roughness = 1.0f;
                    }
                    first_depth = 1e6f;
                    float2 prev_px;
                    if (has_prev_cam && project_prev_pinhole(dir, prev_fwd, prev_rgt, prev_up, prev_tan_fov, aspect, prev_px)) {
                        // Ray passed through jittered (px, py); prev_px - px yields unjittered MV ((0, 0) when static).
                        first_motion = make_float2(prev_px.x - px, prev_px.y - py);
                    }
                }
                break;
            }

            float hit_t = __uint_as_float(p1);
            float3 geom_n = make_float3(__uint_as_float(p2), __uint_as_float(p3), __uint_as_float(p4));
            bool entering = f3_dot(geom_n, dir) < 0.0f;
            float3 n = entering ? geom_n : f3_mul(geom_n, -1.0f);
            float3 base_col = make_float3(
                (float)(p5 & 0xFFu) / 255.0f,
                (float)((p5 >> 8u) & 0xFFu) / 255.0f,
                (float)((p5 >> 16u) & 0xFFu) / 255.0f
            );
            unsigned int inst_id = p6 & 0xFFu;
            float3 hit_pos = f3_add(origin, f3_mul(dir, hit_t));

            if (step == 0 && s == 0u) {
                first_depth = fmaxf(0.0f, f3_dot(f3_sub(hit_pos, cam_pos), cam_fwd));
                float3 prev_world_pos = hit_pos;
                unsigned int classic_slot = (p6 >> 16u) & 0xFFu;
                if (has_prev_cam && params.classic_motion != 0ull && classic_slot < params.classic_motion_count) {
                    const float* to_prev = reinterpret_cast<const float*>(params.classic_motion)
                        + ((unsigned long long)classic_slot * 12ull);
                    prev_world_pos = xform_pt_ldg(to_prev, hit_pos);
                }
                float2 prev_px;
                if (has_prev_cam
                    && project_prev_pinhole(f3_sub(prev_world_pos, prev_pos), prev_fwd, prev_rgt, prev_up, prev_tan_fov, aspect, prev_px))
                {
                    // Ray passed through jittered (px, py); prev_px - px yields unjittered MV ((0, 0) when static).
                    first_motion = make_float2(prev_px.x - px, prev_px.y - py);
                }
            }

            if (inst_id == 2u) {
                // Dielectric glass satellite sphere
                float ior = fmaxf(1.05f, params.glass_params[0]);
                float absorb = fmaxf(0.0f, params.glass_params[1]);
                float g_rough = fmaxf(0.0f, fminf(0.5f, params.glass_params[2]));
                float r0 = (1.0f - ior) / (1.0f + ior);
                r0 = r0 * r0;
                if (step == 0 && s == 0u) {
                    first_albedo = make_float3(0.92f, 0.97f, 1.0f);
                    first_diffuse = make_float3(0.0f, 0.0f, 0.0f);
                    first_specular = make_float3(r0, r0, r0);
                    first_normal = n;
                    first_roughness = g_rough;
                }
                if (aov_only) break;
                if (!entering && absorb > 0.0f) {
                    float hue = (float)((p6 >> 8u) & 0xFFu) * (1.0f / 255.0f);
                    float h6 = fmodf(hue * 6.0f, 6.0f);
                    float r = fminf(1.0f, fmaxf(0.0f, fabsf(h6 - 3.0f) - 1.0f));
                    float g = fminf(1.0f, fmaxf(0.0f, 2.0f - fabsf(h6 - 2.0f)));
                    float b = fminf(1.0f, fmaxf(0.0f, 2.0f - fabsf(h6 - 4.0f)));
                    throughput = f3_mul3(throughput, make_float3(
                        expf(-(1.05f - r) * absorb * hit_t),
                        expf(-(1.05f - g) * absorb * hit_t),
                        expf(-(1.05f - b) * absorb * hit_t)
                    ));
                }
                float eta = entering ? (1.0f / ior) : ior;
                float cos_i = fminf(1.0f, fmaxf(0.0f, -f3_dot(dir, n)));
                float fresnel = r0 + (1.0f - r0) * powf(1.0f - cos_i, 5.0f);
                float sin2_t = eta * eta * (1.0f - cos_i * cos_i);
                bool tir = sin2_t > 1.0f;
                if (tir || rand01(seed) < fresnel) {
                    float3 refl = f3_reflect(dir, n);
                    if (g_rough > 1e-4f) {
                        refl = f3_norm(f3_add(refl, f3_mul(sample_cosine_hemisphere(n, seed), g_rough)));
                    }
                    dir = refl;
                    origin = f3_add(hit_pos, f3_mul(n, 0.002f));
                    ++bounce;
                } else {
                    float cos_t = sqrtf(fmaxf(0.0f, 1.0f - sin2_t));
                    float3 refr = f3_norm(f3_add(f3_mul(dir, eta), f3_mul(n, eta * cos_i - cos_t)));
                    if (g_rough > 1e-4f) {
                        refr = f3_norm(f3_add(refr, f3_mul(sample_cosine_hemisphere(refr, seed), g_rough)));
                    }
                    dir = refr;
                    origin = f3_sub(hit_pos, f3_mul(n, 0.002f));
                    if (glass_passes < 6) {
                        ++glass_passes;
                    } else {
                        ++bounce;
                    }
                }
                continue;
            }

            if (inst_id == 3u) {
                // Emissive pulsing neon accent ring
                float pulse = 0.85f + 0.15f * sinf(params.time * 2.5f);
                float angle = atan2f(hit_pos.z, hit_pos.x);
                float mix_t = 0.5f + 0.5f * sinf(angle * 2.0f + params.time * 1.2f);
                float3 neon_a = make_float3(0.15f, 1.85f, 1.45f);
                float3 neon_b = make_float3(1.65f, 0.35f, 1.85f);
                float3 emission = f3_mul(f3_add(f3_mul(neon_a, 1.0f - mix_t), f3_mul(neon_b, mix_t)), pulse * 2.2f);
                sample_col = f3_add(sample_col, f3_mul3(throughput, emission));
                if (step == 0 && s == 0u) {
                    first_albedo = make_float3(
                        fminf(1.0f, emission.x * 0.45f),
                        fminf(1.0f, emission.y * 0.45f),
                        fminf(1.0f, emission.z * 0.45f)
                    );
                    first_diffuse = make_float3(0.0f, 0.0f, 0.0f);
                    first_specular = make_float3(0.0f, 0.0f, 0.0f);
                    first_normal = n;
                    first_roughness = 1.0f;
                }
                break;
            }

            float metallic = 0.0f;
            float rough = params.sun_dir[3];
            if (inst_id == 0u) {
                // Scratched brushed-metal stage floor
                float f_rough = params.floor_params[0];
                float f_scratch = params.floor_params[1];
                float f_scale = fmaxf(0.1f, params.floor_params[2]);
                float f_metal = params.floor_params[3];

                float h0 = floor_height(hit_pos.x, hit_pos.z, f_scale, f_scratch);
                float bump_eps = 0.006f;
                float hx = floor_height(hit_pos.x + bump_eps, hit_pos.z, f_scale, f_scratch);
                float hz = floor_height(hit_pos.x, hit_pos.z + bump_eps, f_scale, f_scratch);
                float bump_strength = 0.04f + 0.16f * f_scratch;
                n = f3_norm(make_float3(
                    n.x - (hx - h0) / bump_eps * bump_strength,
                    n.y,
                    n.z - (hz - h0) / bump_eps * bump_strength
                ));

                float patina = fbm2(hit_pos.x * f_scale * 0.45f + 11.3f, hit_pos.z * f_scale * 0.45f - 7.1f);
                float groove = fmaxf(0.0f, -h0 * 1.4f);
                float3 steel_dark = make_float3(0.14f, 0.15f, 0.17f);
                float3 steel_bright = make_float3(0.36f, 0.38f, 0.42f);
                float3 warm_tint = make_float3(0.28f, 0.25f, 0.22f);
                base_col = f3_add(f3_mul(steel_dark, 1.0f - patina), f3_mul(steel_bright, patina));
                base_col = f3_add(f3_mul(base_col, 1.0f - groove * 0.45f), f3_mul(warm_tint, groove * 0.45f));
                rough = fmaxf(0.03f, fminf(0.88f, f_rough + 0.18f * (1.0f - patina) + 0.22f * groove));
                metallic = fmaxf(0.0f, fminf(1.0f, f_metal * (1.0f - groove * 0.25f)));
            } else if (inst_id == 4u) {
                // Parametric NURBS hyperboloid with cascading luminous astral rain (OMM / Any-Hit)
                float cell_u = (float)(p5 & 0xFFFFu) * (1.0f / 65535.0f);
                float cell_v = (float)((p5 >> 16u) & 0xFFFFu) * (1.0f / 65535.0f);
                unsigned int quad = p7 >> 1u;
                unsigned int col = quad % 48u;
                unsigned int row = quad / 48u;
                unsigned int base_phase = ((unsigned int)params.glass_params[3]) & 31u;
                unsigned int col_off = (col * 13u + col * col * 5u) & 31u;
                float phase_norm = (float)((base_phase + col_off) & 31u) * (1.0f / 32.0f);
                float vs = cell_v + phase_norm;
                vs -= floorf(vs);

                // Measure proximity to each falling droplet's leading head for hot luminous tips.
                float h0 = vs - 0.12f; h0 -= floorf(h0);
                float h1 = vs - 0.48f; h1 -= floorf(h1);
                float h2 = vs - 0.78f; h2 -= floorf(h2);
                float head_t = (cell_u < 0.35f) ? h0 : ((cell_u < 0.68f) ? h1 : h2);
                float head_hot = expf(-head_t * 14.0f);
                float tail_fade = expf(-head_t * 3.2f);
                float v_global = ((float)row + cell_v) * (1.0f / 12.0f);
                float env_fade = sinf(fminf(1.0f, fmaxf(0.0f, v_global)) * 3.14159265f);
                float ndotv = fmaxf(0.0f, f3_dot(n, f3_mul(dir, -1.0f)));
                float fres = powf(1.0f - ndotv, 2.2f);

                // Iridescent astral palette: deep sapphire-violet -> electric cyan/emerald -> hot white-gold tips.
                float hue_wave = 0.5f + 0.5f * sinf((float)col * 0.42f - params.time * 1.3f + v_global * 4.5f);
                float3 col_sapphire = make_float3(0.18f, 0.45f, 1.35f);
                float3 col_emerald  = make_float3(0.12f, 1.45f, 1.15f);
                float3 col_tip      = make_float3(2.40f, 2.05f, 1.25f);
                float3 body_col = f3_add(f3_mul(col_sapphire, 1.0f - hue_wave), f3_mul(col_emerald, hue_wave));
                float3 rain_rad = f3_add(
                    f3_mul(body_col, (0.55f + 1.35f * tail_fade + 0.85f * fres) * (0.45f + 0.55f * env_fade)),
                    f3_mul(col_tip, head_hot * 2.10f)
                );

                sample_col = f3_add(sample_col, f3_mul3(throughput, rain_rad));
                base_col = make_float3(
                    fminf(1.0f, rain_rad.x * 0.42f),
                    fminf(1.0f, rain_rad.y * 0.42f),
                    fminf(1.0f, rain_rad.z * 0.42f)
                );
                metallic = 0.72f;
                rough = 0.12f;
            } else {
                // Hero SDF fractal
                metallic = params.fractal_r1[0];
            }

            if (step == 0 && s == 0u) {
                float inv_m = 1.0f - metallic;
                first_albedo = base_col;
                first_diffuse = f3_mul(base_col, inv_m);
                first_specular = f3_add(
                    make_float3(0.04f * inv_m, 0.04f * inv_m, 0.04f * inv_m),
                    f3_mul(base_col, metallic)
                );
                first_normal = n;
                first_roughness = fmaxf(0.0f, fminf(1.0f, rough));
            }
            if (aov_only) break;

            float ray_bias = (inst_id == 1u)
                ? fmaxf(2.5e-5f, fractal_hit_eps(f3_len(f3_sub(hit_pos, cam_pos))) * 5.0f)
                : fmaxf(0.0005f, hit_t * 0.0003f);
            float3 biased_origin = f3_add(hit_pos, f3_mul(n, ray_bias));

            float ndotl = fmaxf(0.0f, f3_dot(n, sun_dir));
            if (ndotl > 0.0f) {
                bool occluded = false;
                if (params.enable_shadows != 0u) {
                    float3 jitter = make_float3(rand01(seed) - 0.5f, rand01(seed) - 0.5f, rand01(seed) - 0.5f);
                    float3 sdir = f3_norm(f3_add(sun_dir, f3_mul(jitter, 0.028f)));
                    occluded = trace_shadow(biased_origin, sdir, 1000.0f);
                }
                if (!occluded) {
                    float3 sun_rad = sun_radiance(params.fractal_r1[3]);
                    float3 diff_term = f3_mul(f3_mul3(base_col, sun_rad), ndotl * 0.318309886f * (1.0f - metallic * 0.75f));
                    float3 half_v = f3_norm(f3_sub(sun_dir, dir));
                    float ndoth = fmaxf(0.0f, f3_dot(n, half_v));
                    float spec_exp = fmaxf(4.0f, 2.0f / (rough * rough + 0.002f) - 2.0f);
                    float spec_norm = (spec_exp + 2.0f) * 0.125f * 0.318309886f;
                    float spec_val = powf(ndoth, fminf(spec_exp, 512.0f)) * fminf(spec_norm, 6.0f);
                    float3 spec_tint = f3_add(make_float3(0.04f, 0.04f, 0.04f), f3_mul(base_col, metallic));
                    float3 direct = f3_add(diff_term, f3_mul(f3_mul3(spec_tint, sun_rad), spec_val * ndotl));
                    sample_col = f3_add(sample_col, f3_mul3(throughput, direct));
                }
            }

            float3 diff_dir = sample_cosine_hemisphere(n, seed);
            float3 refl_dir = f3_reflect(dir, n);
            float3 spec_dir = f3_norm(f3_add(refl_dir, f3_mul(diff_dir, rough)));
            bool do_spec = (rand01(seed) < (0.15f + 0.75f * metallic));
            dir = do_spec ? spec_dir : diff_dir;
            origin = biased_origin;
            throughput = f3_mul3(throughput, base_col);
            ++bounce;
        }

        accum_col = f3_add(accum_col, sample_col);
    }

    float3 final_col;
    if (params.aov_mode == 1u) {
        final_col = first_albedo;
    } else if (params.aov_mode == 2u) {
        final_col = first_normal;
    } else if (params.aov_mode == 3u) {
        float dv = (first_depth > 1e5f) ? 0.0f : (1.0f / (1.0f + first_depth * 0.15f));
        final_col = make_float3(dv, dv, dv);
    } else if (params.aov_mode == 4u) {
        float mag = sqrtf(first_motion.x * first_motion.x + first_motion.y * first_motion.y);
        final_col = make_float3(
            fmaxf(0.0f, fminf(1.0f, 0.5f + first_motion.x * 0.05f)),
            fmaxf(0.0f, fminf(1.0f, 0.5f + first_motion.y * 0.05f)),
            fminf(1.0f, mag * 0.05f)
        );
    } else {
        final_col = f3_mul(accum_col, 1.0f / (float)spp);
    }

    unsigned int out_idx = idx.y * params.width + idx.x;
    if (params.out_motion_f32 != 0ull) {
        reinterpret_cast<float2*>(params.out_motion_f32)[out_idx] = first_motion;
    }
    if (params.out_depth_f32 != 0ull) {
        reinterpret_cast<float*>(params.out_depth_f32)[out_idx] = first_depth;
    }
    if (params.out_diffuse_albedo_f32 != 0ull) {
        reinterpret_cast<float4*>(params.out_diffuse_albedo_f32)[out_idx] =
            make_float4(first_diffuse.x, first_diffuse.y, first_diffuse.z, 1.0f);
    }
    if (params.out_spec_albedo_f32 != 0ull) {
        reinterpret_cast<float4*>(params.out_spec_albedo_f32)[out_idx] =
            make_float4(first_specular.x, first_specular.y, first_specular.z, 1.0f);
    }

    float4* color_buf  = reinterpret_cast<float4*>(params.out_color_f32);
    float4* albedo_buf = reinterpret_cast<float4*>(params.out_albedo_f32);
    float4* normal_buf = reinterpret_cast<float4*>(params.out_normal_f32);
    if (params.accum_count == 0u || aov_only) {
        color_buf[out_idx]  = make_float4(final_col.x, final_col.y, final_col.z, 1.0f);
        albedo_buf[out_idx] = make_float4(first_albedo.x, first_albedo.y, first_albedo.z, 1.0f);
        normal_buf[out_idx] = make_float4(first_normal.x, first_normal.y, first_normal.z, first_roughness);
    } else {
        float w = 1.0f / (float)(params.accum_count + 1u);
        float4 pc = color_buf[out_idx];
        float4 pa = albedo_buf[out_idx];
        float4 pn = normal_buf[out_idx];
        color_buf[out_idx] = make_float4(
            pc.x + (final_col.x - pc.x) * w,
            pc.y + (final_col.y - pc.y) * w,
            pc.z + (final_col.z - pc.z) * w,
            1.0f
        );
        albedo_buf[out_idx] = make_float4(
            pa.x + (first_albedo.x - pa.x) * w,
            pa.y + (first_albedo.y - pa.y) * w,
            pa.z + (first_albedo.z - pa.z) * w,
            1.0f
        );
        float3 n_acc = make_float3(
            pn.x + (first_normal.x - pn.x) * w,
            pn.y + (first_normal.y - pn.y) * w,
            pn.z + (first_normal.z - pn.z) * w
        );
        float n_len = f3_len(n_acc);
        if (n_len > 1e-4f) n_acc = f3_mul(n_acc, 1.0f / n_len);
        float r_acc = pn.w + (first_roughness - pn.w) * w;
        normal_buf[out_idx] = make_float4(n_acc.x, n_acc.y, n_acc.z, r_acc);
    }
}

// --- Miss / Closest-Hit / Any-Hit / Intersection Programs ---

extern "C" __global__ void __miss__miss() {
    optixSetPayload_0(0u);
}

extern "C" __global__ void __miss__shadow() {
    optixSetPayload_0(0u);
}

extern "C" __global__ void __closesthit__shadow() {
    optixSetPayload_0(1u);
}

// Periodic cubic B-spline basis matching `nurbs_veil_eval` in renderer.rs.
static __forceinline__ __device__ void cubic_bspline_weights_dev(float t, float w[4]) {
    float t2 = t * t;
    float t3 = t2 * t;
    float omt = 1.0f - t;
    w[0] = (omt * omt * omt) * (1.0f / 6.0f);
    w[1] = (3.0f * t3 - 6.0f * t2 + 4.0f) * (1.0f / 6.0f);
    w[2] = (-3.0f * t3 + 3.0f * t2 + 3.0f * t + 1.0f) * (1.0f / 6.0f);
    w[3] = t3 * (1.0f / 6.0f);
}

// Exact rational bicubic NURBS hyperboloid in noisy space; matches `nurbs_veil_eval` in renderer.rs.
static __forceinline__ __device__ float3 nurbs_veil_eval_dev(float u, float v) {
    const int NC_U = 12;
    const int NC_V = 5;
    const float PROF_Y[5] = { -1.22f, -0.55f, 0.18f, 0.98f, 1.85f };
    const float PROF_R[5] = {  2.62f,  2.06f, 1.88f, 2.22f, 2.86f };
    const float PROF_W[5] = {  1.00f,  1.15f, 1.48f, 1.15f, 1.00f };
    const float TAU = 6.28318530718f;

    float uf = u - floorf(u);
    float su = uf * (float)NC_U;
    int seg_u = ((int)floorf(su)) % NC_U;
    float bu[4];
    cubic_bspline_weights_dev(su - floorf(su), bu);

    float vc = fminf(1.0f, fmaxf(0.0f, v));
    float sv = vc * (float)(NC_V - 1);
    int seg_v = (int)floorf(sv);
    if (seg_v > NC_V - 2) seg_v = NC_V - 2;
    float bv[4];
    cubic_bspline_weights_dev(sv - (float)seg_v, bv);

    float3 num = make_float3(0.0f, 0.0f, 0.0f);
    float den = 0.0f;
    for (int ku = 0; ku < 4; ++ku) {
        int iu = (seg_u + NC_U - 1 + ku) % NC_U;
        float cu = (float)iu * (1.0f / (float)NC_U);
        float theta_base = TAU * cu;
        for (int kv = 0; kv < 4; ++kv) {
            int iv = seg_v + kv - 1;
            if (iv < 0) iv = 0;
            if (iv > NC_V - 1) iv = NC_V - 1;
            float cv = (float)iv * (1.0f / (float)(NC_V - 1));
            float twist = 0.42f * (cv - 0.5f) + 0.12f * sinf(2.0f * theta_base + 3.0f * cv);
            float theta = theta_base + twist;
            float noise_r = 0.24f * sinf(3.0f * theta_base + 2.4f * cv)
                + 0.12f * cosf(5.0f * theta_base - 4.1f * cv)
                + 0.06f * sinf(2.0f * theta_base - 5.2f * cv);
            float noise_y = 0.13f * cosf(3.0f * theta_base - 2.2f * cv)
                + 0.06f * sinf(4.0f * theta_base + 3.5f * cv);
            float r = PROF_R[iv] + noise_r;
            float y = PROF_Y[iv] + noise_y * (0.35f + 0.65f * (1.0f - fabsf(2.0f * cv - 1.0f)));
            float w = bu[ku] * bv[kv] * PROF_W[iv];
            num.x += r * cosf(theta) * w;
            num.y += y * w;
            num.z += r * sinf(theta) * w;
            den += w;
        }
    }
    float inv = (den > 1e-6f) ? (1.0f / den) : 1.0f;
    return f3_mul(num, inv);
}

extern "C" __global__ void __closesthit__hit() {
    OptixTraversableHandle gas = optixGetGASTraversableHandle();
    unsigned int prim_idx = optixGetPrimitiveIndex();
    unsigned int sbt_idx = optixGetSbtGASIndex();
    unsigned int raw_inst = optixGetInstanceId();
    unsigned int inst_id = raw_inst & 0xFFu;

    float3 obj_n;
    unsigned int packed_p5 = 0xFFE0E0E0u;
    if (inst_id == 4u) {
        // Smooth analytical C^2 normal from the parametric NURBS hyperboloid + pack cell (u, v).
        float2 bary = optixGetTriangleBarycentrics();
        unsigned int odd = prim_idx & 1u;
        float u_cell = odd ? bary.x : (bary.x + bary.y);
        float v_cell = odd ? (bary.x + bary.y) : bary.y;
        unsigned int quad = prim_idx >> 1u;
        unsigned int col = quad % 48u;
        unsigned int row = quad / 48u;
        float ug = ((float)col + u_cell) * (1.0f / 48.0f);
        float vg = ((float)row + v_cell) * (1.0f / 12.0f);
        const float eps = 0.002f;
        float3 du = f3_sub(nurbs_veil_eval_dev(ug + eps, vg), nurbs_veil_eval_dev(ug - eps, vg));
        float3 dv = f3_sub(
            nurbs_veil_eval_dev(ug, fminf(1.0f, vg + eps)),
            nurbs_veil_eval_dev(ug, fmaxf(0.0f, vg - eps))
        );
        obj_n = f3_norm(f3_cross(du, dv));
        unsigned int pu = (unsigned int)(fminf(1.0f, fmaxf(0.0f, u_cell)) * 65535.0f + 0.5f);
        unsigned int pv = (unsigned int)(fminf(1.0f, fmaxf(0.0f, v_cell)) * 65535.0f + 0.5f);
        packed_p5 = (pu & 0xFFFFu) | ((pv & 0xFFFFu) << 16u);
    } else {
        float3 tri[3];
        optixGetTriangleVertexData(gas, prim_idx, sbt_idx, 0.0f, tri);
        float3 e1 = f3_sub(tri[1], tri[0]);
        float3 e2 = f3_sub(tri[2], tri[0]);
        obj_n = f3_norm(f3_cross(e1, e2));
    }
    float3 world_n = f3_norm(optixTransformNormalFromObjectToWorldSpace(obj_n));

    optixSetPayload_0(1u);
    optixSetPayload_1(__float_as_uint(optixGetRayTmax()));
    optixSetPayload_2(__float_as_uint(world_n.x));
    optixSetPayload_3(__float_as_uint(world_n.y));
    optixSetPayload_4(__float_as_uint(world_n.z));
    optixSetPayload_5(packed_p5);
    optixSetPayload_6(raw_inst);
    optixSetPayload_7(prim_idx);
}

// Exact 1-Lipschitz periodic tapered raindrop SDF; matches `rain_streak_sdf` in renderer.rs.
static __forceinline__ __device__ float rain_streak_sdf(
    float u, float v, float u_c, float v_head, float len, float r_head, float r_tail
) {
    float du = u - u_c;
    float dv = v - v_head;
    dv -= floorf(dv);
    float t0 = fminf(len, fmaxf(0.0f, dv));
    float rad0 = r_head + (r_tail - r_head) * (t0 / len);
    float dy0 = dv - t0;
    float d0 = sqrtf(du * du + dy0 * dy0) - rad0;

    float y1 = dv - 1.0f;
    float t1 = fminf(len, fmaxf(0.0f, y1));
    float rad1 = r_head + (r_tail - r_head) * (t1 / len);
    float dy1 = y1 - t1;
    float d1 = sqrtf(du * du + dy1 * dy1) - rad1;
    return fminf(d0, d1);
}

// Exact 1-Lipschitz 2D SDF for cascading mystical astral rain; matches `astral_rain_sdf` in renderer.rs.
static __forceinline__ __device__ float astral_rain_sdf(float u, float v, float phase_norm) {
    float vs = v + phase_norm;
    vs -= floorf(vs);
    float d0 = rain_streak_sdf(u, vs, 0.18f, 0.12f, 0.50f, 0.052f, 0.013f);
    float d1 = rain_streak_sdf(u, vs, 0.52f, 0.48f, 0.44f, 0.048f, 0.012f);
    float d2 = rain_streak_sdf(u, vs, 0.84f, 0.78f, 0.48f, 0.046f, 0.012f);

    float du0 = u - 0.35f;
    float sv0 = vs - 0.82f; sv0 -= floorf(sv0); if (sv0 > 0.5f) sv0 -= 1.0f;
    float s0 = sqrtf(du0 * du0 + sv0 * sv0) - 0.028f;

    float du1 = u - 0.68f;
    float sv1 = vs - 0.24f; sv1 -= floorf(sv1); if (sv1 > 0.5f) sv1 -= 1.0f;
    float s1 = sqrtf(du1 * du1 + sv1 * sv1) - 0.026f;

    return fminf(fminf(d0, d1), fminf(d2, fminf(s0, s1)));
}

extern "C" __global__ void __anyhit__omm() {
    float2 bary = optixGetTriangleBarycentrics();
    unsigned int prim_idx = optixGetPrimitiveIndex();
    unsigned int odd = prim_idx & 1u;
    float u = odd ? bary.x : (bary.x + bary.y);
    float v = odd ? (bary.x + bary.y) : bary.y;
    unsigned int col = (prim_idx >> 1u) % 48u;
    unsigned int base_phase = ((unsigned int)params.glass_params[3]) & 31u;
    unsigned int col_off = (col * 13u + col * col * 5u) & 31u;
    float phase_norm = (float)((base_phase + col_off) & 31u) * (1.0f / 32.0f);
    if (astral_rain_sdf(u, v, phase_norm) > 0.0f) {
        optixIgnoreIntersection();
    }
}

extern "C" __global__ void __intersection__fractal() {
    float3 orig    = optixGetObjectRayOrigin();
    float3 raw_dir = optixGetObjectRayDirection();
    float dir_len  = f3_len(raw_dir);
    if (dir_len <= 1e-8f) return;
    float inv_dir_len = 1.0f / dir_len;
    float3 dir        = f3_mul(raw_dir, inv_dir_len);
    float t0 = optixGetRayTmin() * dir_len;
    float t1 = optixGetRayTmax() * dir_len;

    float bmin = -1.85f;
    float bmax = 1.85f;
    float* o = &orig.x;
    float* d = &dir.x;
    for (int i = 0; i < 3; ++i) {
        float invD = 1.0f / (fabsf(d[i]) > 1e-7f ? d[i] : (d[i] < 0.0f ? -1e-7f : 1e-7f));
        float ta = (bmin - o[i]) * invD;
        float tb = (bmax - o[i]) * invD;
        if (invD < 0.0f) { float tmp = ta; ta = tb; tb = tmp; }
        t0 = fmaxf(t0, ta);
        t1 = fminf(t1, tb);
        if (t0 > t1) return;
    }

    float fudge = fmaxf(0.2f, fminf(1.2f, params.fractal_r0[1]));
    float formula_safety = (params.fractal_kind == 0u) ? 0.78f : ((params.fractal_kind == 1u) ? 0.85f : 0.90f);
    float step_fudge = fudge * formula_safety;
    float norm_eps = fmaxf(0.00001f, params.fractal_r0[2]);
    int max_steps = (int)fmaxf(16.0f, fminf(512.0f, params.fractal_r0[3]));
    float base_cam_dist = f3_len(f3_sub(optixGetWorldRayOrigin(), make_f3(params.cam_pos)));
    float pixel_angle = (2.0f * fmaxf(params.cam_up[3], 0.05f)) / fmaxf((float)params.height, 64.0f);

    float t = t0;
    float t_prev = t0;
    float trap_prev = 0.0f;
    for (int step = 0; step < 512; ++step) {
        if (step >= max_steps || t > t1) return;
        float3 p = f3_add(orig, f3_mul(dir, t));
        float2 res = eval_fractal(p);
        float dist = res.x;
        float path_dist = base_cam_dist + t * inv_dir_len;
        float eps = fractal_hit_eps(path_dist) * dir_len;
        if (dist < eps) {
            float t_hit = t;
            float trap_hit = res.y;
            if (dist < 0.0f && step > 0) {
                float lo = t_prev;
                float hi = t;
                trap_hit = trap_prev;
                for (int b = 0; b < 4; ++b) {
                    float mid = 0.5f * (lo + hi);
                    float2 mres = eval_fractal(f3_add(orig, f3_mul(dir, mid)));
                    if (mres.x < 0.0f) {
                        hi = mid;
                    } else {
                        lo = mid;
                        trap_hit = mres.y;
                    }
                }
                t_hit = lo;
            }
            float3 p_hit = f3_add(orig, f3_mul(dir, t_hit));
            float hit_path_dist = base_cam_dist + t_hit * inv_dir_len;
            float hit_eps = fractal_hit_eps(hit_path_dist) * dir_len;
            float norm_cone = norm_eps * 250.0f * pixel_angle;
            float n_eps = fmaxf(hit_eps * 0.75f, hit_path_dist * norm_cone * dir_len);
            float3 obj_n = fractal_normal(p_hit, n_eps);
            float ao = fractal_ao(p_hit, obj_n, hit_eps);
            float3 col = f3_mul(trap_palette(trap_hit), ao);
            unsigned int packed =
                ((unsigned int)(fminf(1.0f, col.x) * 255.0f) & 0xFFu) |
                (((unsigned int)(fminf(1.0f, col.y) * 255.0f) & 0xFFu) << 8u) |
                (((unsigned int)(fminf(1.0f, col.z) * 255.0f) & 0xFFu) << 16u);
            optixReportIntersection(
                t_hit * inv_dir_len, 0u,
                __float_as_uint(obj_n.x),
                __float_as_uint(obj_n.y),
                __float_as_uint(obj_n.z),
                packed
            );
            return;
        }
        t_prev = t;
        trap_prev = res.y;
        t += fmaxf(dist * step_fudge, eps * 0.25f);
    }
}

extern "C" __global__ void __intersection__fractal_shadow() {
    float3 orig    = optixGetObjectRayOrigin();
    float3 raw_dir = optixGetObjectRayDirection();
    float dir_len  = f3_len(raw_dir);
    if (dir_len <= 1e-8f) return;
    float inv_dir_len = 1.0f / dir_len;
    float3 dir        = f3_mul(raw_dir, inv_dir_len);
    float t0 = optixGetRayTmin() * dir_len;
    float t1 = optixGetRayTmax() * dir_len;

    float bmin = -1.85f;
    float bmax = 1.85f;
    float* o = &orig.x;
    float* d = &dir.x;
    for (int i = 0; i < 3; ++i) {
        float invD = 1.0f / (fabsf(d[i]) > 1e-7f ? d[i] : (d[i] < 0.0f ? -1e-7f : 1e-7f));
        float ta = (bmin - o[i]) * invD;
        float tb = (bmax - o[i]) * invD;
        if (invD < 0.0f) { float tmp = ta; ta = tb; tb = tmp; }
        t0 = fmaxf(t0, ta);
        t1 = fminf(t1, tb);
        if (t0 > t1) return;
    }

    float fudge = fmaxf(0.2f, fminf(1.2f, params.fractal_r0[1]));
    float formula_safety = (params.fractal_kind == 0u) ? 0.78f : ((params.fractal_kind == 1u) ? 0.85f : 0.90f);
    float step_fudge = fudge * formula_safety;
    int max_steps = (int)fmaxf(16.0f, fminf(512.0f, params.fractal_r0[3]));
    float base_cam_dist = f3_len(f3_sub(optixGetWorldRayOrigin(), make_f3(params.cam_pos)));

    float t = t0;
    for (int step = 0; step < 512; ++step) {
        if (step >= max_steps || t > t1) return;
        float dist = eval_fractal(f3_add(orig, f3_mul(dir, t))).x;
        float path_dist = base_cam_dist + t * inv_dir_len;
        float eps = fractal_hit_eps(path_dist) * dir_len * 1.5f;
        if (dist < eps) {
            optixReportIntersection(t * inv_dir_len, 0u);
            return;
        }
        t += fmaxf(dist * step_fudge, eps * 0.25f);
    }
}

extern "C" __global__ void __closesthit__fractal() {
    float3 obj_n = make_float3(
        __uint_as_float(optixGetAttribute_0()),
        __uint_as_float(optixGetAttribute_1()),
        __uint_as_float(optixGetAttribute_2())
    );
    float3 world_n = f3_norm(optixTransformNormalFromObjectToWorldSpace(obj_n));
    unsigned int packed = optixGetAttribute_3();

    optixSetPayload_0(1u);
    optixSetPayload_1(__float_as_uint(optixGetRayTmax()));
    optixSetPayload_2(__float_as_uint(world_n.x));
    optixSetPayload_3(__float_as_uint(world_n.y));
    optixSetPayload_4(__float_as_uint(world_n.z));
    optixSetPayload_5(packed);
    optixSetPayload_6(optixGetInstanceId());
    optixSetPayload_7(0u);
}

extern "C" __global__ void __intersection__sphere() {
    float3 orig = optixGetObjectRayOrigin();
    float3 dir  = optixGetObjectRayDirection();
    float tmin  = optixGetRayTmin();
    float tmax  = optixGetRayTmax();

    float a = f3_dot(dir, dir);
    if (a <= 1e-12f) return;
    float b = f3_dot(orig, dir);
    float c = f3_dot(orig, orig) - 1.0f;
    float disc = b * b - a * c;
    if (disc < 0.0f) return;

    float sq = sqrtf(disc);
    float inv_a = 1.0f / a;
    float t = (-b - sq) * inv_a;
    if (t < tmin || t > tmax) {
        t = (-b + sq) * inv_a;
        if (t < tmin || t > tmax) return;
    }

    float3 hit_obj = f3_add(orig, f3_mul(dir, t));
    float3 obj_n = f3_norm(hit_obj);
    optixReportIntersection(
        t, 0u,
        __float_as_uint(obj_n.x),
        __float_as_uint(obj_n.y),
        __float_as_uint(obj_n.z),
        0xFFE0E0E0u
    );
}

extern "C" __global__ void __intersection__sphere_shadow() {
    float3 orig = optixGetObjectRayOrigin();
    float3 dir  = optixGetObjectRayDirection();
    float tmin  = optixGetRayTmin();
    float tmax  = optixGetRayTmax();

    float a = f3_dot(dir, dir);
    if (a <= 1e-12f) return;
    float b = f3_dot(orig, dir);
    float c = f3_dot(orig, orig) - 1.0f;
    float disc = b * b - a * c;
    if (disc < 0.0f) return;

    float sq = sqrtf(disc);
    float inv_a = 1.0f / a;
    float t = (-b - sq) * inv_a;
    if (t < tmin || t > tmax) {
        t = (-b + sq) * inv_a;
        if (t < tmin || t > tmax) return;
    }
    optixReportIntersection(t, 0u);
}
