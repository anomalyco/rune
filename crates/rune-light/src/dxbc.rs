//! Crate-local precompiled DXBC SM 5.1 shader archive (`light_dx12.dxbc`) for `rune-light`.
//!
//! Registered lazily on `LightRenderer` / `GlassRenderer` initialization so binaries that never
//! link or construct `rune-light` dead-strip its `.dxbc` bytes completely under Thin LTO.
//!
//! On Windows D3D12 WARP (`rune_gpu::present_policy::is_dx12_warp`), `GlassRenderer` swaps only
//! the `glass` fragment stage to [`warp_glass_fs_module`]: a single-call-site HLSL SM 5.1
//! translation of `shaders/glass.wgsl` with explicit `[loop]` attributes so FXC does not unroll
//! the shader into a ~427 KiB / ~15k-instruction DXBC blob that triggers WARP JIT crashes.

#![forbid(unsafe_code)]

#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test))]
#[path = "dxbc_table.rs"]
pub(crate) mod table;

#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test))]
pub(crate) static LIBRARY: &[u8] = include_bytes!("shaders/light_dx12.dxbc");

/// Registers `rune-light`'s precompiled DXBC SM 5.1 shader archive with `rune-gpu`.
///
/// Idempotent and zero-cost after the first call; no-op on non-Windows targets.
#[inline]
pub(crate) fn register_builtin_library() {
    #[cfg(all(target_os = "windows", feature = "dx12-backend"))]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            rune_gpu::register_builtin_dxbc_library(LIBRARY, table::ENTRIES);
        });
    }
}

/// Returns a compact, `[loop]`-preserving DXBC SM 5.1 fragment shader module for
/// `GlassRenderer` on Windows D3D12 WARP adapters, compiling and caching the bytecode once via
/// System32 `d3dcompiler_47.dll`.
///
/// Returns `None` on hardware DX12 GPUs (so `d3dcompiler_47.dll` is never loaded and hardware
/// adapters remain on `light_dx12.dxbc`) or if FXC compilation fails, letting the caller fall
/// back cleanly to `shaders/glass.wgsl` / `light_dx12.dxbc`.
#[cfg(all(target_os = "windows", feature = "dx12-backend"))]
pub(crate) fn warp_glass_fs_module(device: &rune_gpu::Device) -> Option<rune_gpu::ShaderModule> {
    if !rune_gpu::present_policy::is_dx12_warp(&device.adapter_info()) {
        return None;
    }
    static DXBC: std::sync::OnceLock<Result<Vec<u8>, String>> = std::sync::OnceLock::new();
    let bytes = DXBC.get_or_init(|| {
        rune_gpu::dx12::shader::compile_hlsl_fxc(WARP_GLASS_FS_HLSL, "fs", "ps_5_1")
            .map_err(|err| err.to_string())
    });
    bytes
        .as_deref()
        .ok()
        .map(|b| device.create_shader_dxbc(Some("glass warp fs"), b))
}

/// WARP-safe HLSL SM 5.1 (`ps_5_1`) equivalent of `shaders/glass.wgsl`'s `fs` entry point.
///
/// Matches `Dx12PipelineLayout` and the precompiled `light_dx12.dxbc` `glass` vertex shader:
/// - `b0, space0`: `GlassU` (`size`, `misc`, `shadow` — 48 bytes at offsets 0, 16, 32)
/// - `t0, space0`: raw `ByteAddressBuffer` `glass` (`GlassSlab` — 96 bytes per slab)
/// - `t1, space0`: raw `ByteAddressBuffer` `glights` (`GlassLight` — 32 bytes per light)
/// - `t2..t4, space0`: `backdrop`, `pyramid`, `fluence` (`Texture2D<float4>`)
/// - `t5, space0`: `StructuredBuffer<uint>` `nagaGroup0SamplerIndexArray` (stride 4)
/// - `s0, space0`: `SamplerState nagaSamplerHeap[2048]`
/// - Input: `SV_Position` (`xy`); output: `SV_Target0` (`xyzw`).
///
/// Keep in sync with `crates/rune-light/src/shaders/glass.wgsl` and `crates/rune-light/src/glass.rs`.
#[cfg(all(target_os = "windows", feature = "dx12-backend"))]
const WARP_GLASS_FS_HLSL: &str = r#"
struct GlassU { float4 size; float4 misc; float4 shadow; };
struct GlassSlab { float4 a; float4 b; float4 r; float4 p0; float4 p1; float4 tint; };
struct GlassLight { float4 pos; float4 color; };
struct RayPath { float2 q; float3 dir; float len; float t_out; bool hit_floor; };

cbuffer u_cb : register(b0, space0) { GlassU u; };
ByteAddressBuffer glass : register(t0, space0);
ByteAddressBuffer glights : register(t1, space0);
Texture2D<float4> backdrop : register(t2, space0);
Texture2D<float4> pyramid : register(t3, space0);
Texture2D<float4> fluence : register(t4, space0);
StructuredBuffer<uint> nagaGroup0SamplerIndexArray : register(t5, space0);
SamplerState nagaSamplerHeap[2048] : register(s0, space0);

static const float PI = 3.14159265;
static const float CONTINUOUS_K = 1.52866483;

static const float3 SPECTRUM[8] = {
    float3(0.20, 0.00, 0.62), float3(0.12, 0.02, 1.00),
    float3(0.00, 0.22, 0.86), float3(0.00, 0.62, 0.30),
    float3(0.18, 0.92, 0.00), float3(0.70, 0.62, 0.00),
    float3(1.00, 0.20, 0.00), float3(0.62, 0.00, 0.00),
};

static const float2 BEVEL_OFFSETS[4] = {
    float2(-0.125, -0.375), float2(0.375, -0.125),
    float2(0.125, 0.375), float2(-0.375, 0.125),
};

static const float4 NORMAL_TAPS[4] = {
    float4(0.5, 0.0, 1.0, 0.0), float4(-0.5, 0.0, -1.0, 0.0),
    float4(0.0, 0.5, 0.0, 1.0), float4(0.0, -0.5, 0.0, -1.0),
};

GlassSlab load_glass(uint idx) {
    uint base = idx * 96u;
    GlassSlab g;
    g.a = asfloat(glass.Load4(base + 0u));
    g.b = asfloat(glass.Load4(base + 16u));
    g.r = asfloat(glass.Load4(base + 32u));
    g.p0 = asfloat(glass.Load4(base + 48u));
    g.p1 = asfloat(glass.Load4(base + 64u));
    g.tint = asfloat(glass.Load4(base + 80u));
    return g;
}

GlassLight load_glight(uint idx) {
    uint base = idx * 32u;
    GlassLight l;
    l.pos = asfloat(glights.Load4(base + 0u));
    l.color = asfloat(glights.Load4(base + 16u));
    return l;
}

float sd_capsule(float2 p, float2 half_ext, float r) {
    float2 q = abs(p) - half_ext + float2(r, r);
    return min(max(q.x, q.y), 0.0) + length(max(q, float2(0.0, 0.0))) - r;
}

float sd_rrect(float2 p, float2 half_ext, float r0) {
    float min_h = min(half_ext.x, half_ext.y);
    float res;
    [branch]
    if (r0 < 0.0) {
        float e = CONTINUOUS_K * min(-r0, min_h);
        float2 q = half_ext - abs(p);
        float2 v = float2(e, e) - q;
        [branch]
        if (v.x <= 0.0 || v.y <= 0.0) {
            res = max(-q.x, -q.y);
        } else {
            float t = atan2(v.y, v.x) * (4.0 / PI) - 1.0;
            float t2 = t * t;
            res = length(v) - e * (1.14602295 + t2 * (-0.37573161 + t2 * (0.30796609 - 0.07724354 * t2)));
        }
    } else {
        res = sd_capsule(p, half_ext, min(r0, min_h));
    }
    return res;
}

float sdf(GlassSlab g, float2 p) {
    int count = (g.b.z > 0.0) ? 2 : 1;
    float da = 0.0;
    float db = 0.0;
    [loop]
    for (int i = 0; i < count; ++i) {
        float4 rect = (i == 0) ? g.a : g.b;
        float rad = (i == 0) ? g.r.x : g.r.y;
        float2 half_ext = rect.zw * 0.5;
        float d = sd_rrect(p - (rect.xy + half_ext), half_ext, rad);
        if (i == 0) { da = d; } else { db = d; }
    }
    float res = da;
    if (g.b.z > 0.0) {
        float k = g.r.z;
        float sm = min(da, db);
        if (k > 0.0) {
            float h = max(k - abs(da - db), 0.0) / k;
            sm -= h * h * k * 0.25;
        }
        res = lerp(sm, db, g.r.w);
    }
    return res;
}

float height_d(GlassSlab g, float2 p, float d) {
    float thick = g.p0.x * g.p1.w;
    float bevel = max(g.p0.y, 1.0);
    float omx = 1.0 - saturate(-d / bevel);
    float prof = sqrt(max(1.0 - omx * omx, 0.0));
    float2 half_ext = g.a.zw * 0.5;
    float ri = min(half_ext.x, half_ext.y);
    float dc = sd_capsule(p - (g.a.xy + half_ext), half_ext, ri);
    float dx = saturate(-dc / ri);
    float dm = g.p0.w * g.p1.w * dx * dx * (3.0 - 2.0 * dx) * (1.0 - g.r.w);
    return g.p0.z + thick * (0.04 + 0.96 * prof) + dm;
}

float3 normal_at(GlassSlab g, float2 p) {
    float2 grad = float2(0.0, 0.0);
    [loop]
    for (int i = 0; i < 4; ++i) {
        float4 tap = NORMAL_TAPS[i];
        float2 q = p + tap.xy;
        grad += tap.zw * height_d(g, q, sdf(g, q));
    }
    return normalize(float3(-grad.x, -grad.y, 1.0));
}

float fresnel(float cos_i, float n1, float n2) {
    float ci = saturate(cos_i);
    float eta = n1 / n2;
    float s2 = eta * eta * (1.0 - ci * ci);
    float res = 1.0;
    if (s2 < 1.0) {
        float ct = sqrt(1.0 - s2);
        float rs = (n1 * ci - n2 * ct) / (n1 * ci + n2 * ct);
        float rp = (n1 * ct - n2 * ci) / (n1 * ct + n2 * ci);
        res = 0.5 * (rs * rs + rp * rp);
    }
    return res;
}

float3 env_color(float3 d) {
    float3 c = lerp(float3(0.006, 0.007, 0.011), float3(0.030, 0.034, 0.046), saturate(d.z));
    float3 box_dir = normalize(float3(-0.42, -0.58, 0.70));
    float3 strip = normalize(float3(0.80, 0.10, 0.59));
    c += float3(0.85, 0.88, 0.95) * smoothstep(0.80, 0.97, dot(d, box_dir)) * 4.0;
    c += float3(0.55, 0.62, 0.80) * smoothstep(0.93, 0.99, dot(d, strip)) * 2.0;
    return c * u.misc.y;
}

float3 ui_at(float2 p, float radius, SamplerState smp) {
    float2 uv = p / u.size.xy;
    float3 res = backdrop.SampleLevel(smp, uv, 0.0).rgb;
    [branch]
    if (radius > 1.0) {
        float max_lod = u.misc.x - 1.0;
        float lod = clamp(log2(radius) - 1.0, 0.0, max_lod);
        float l0 = floor(lod);
        float3 b0 = float3(0.0, 0.0, 0.0);
        float3 b1 = float3(0.0, 0.0, 0.0);
        [loop]
        for (int li = 0; li < 2; ++li) {
            float ml = (li == 0) ? l0 : min(l0 + 1.0, max_lod);
            uint pw = 1u, ph = 1u, plevels = 1u;
            pyramid.GetDimensions(uint(ml), pw, ph, plevels);
            float2 dim = float2(pw, ph);
            float2 st = uv * dim - 0.5;
            float2 iv = floor(st);
            float2 fv = st - iv;
            float2 omf = 1.0 - fv;
            float2 f2 = fv * fv;
            float2 f3 = f2 * fv;
            float2 w0 = (omf * omf * omf) / 6.0;
            float2 w1 = (4.0 - 6.0 * f2 + 3.0 * f3) / 6.0;
            float2 w2 = (1.0 + 3.0 * fv + 3.0 * f2 - 3.0 * f3) / 6.0;
            float2 w3 = f3 / 6.0;
            float2 g0 = w0 + w1;
            float2 g1 = w2 + w3;
            float2 h0 = (iv - 1.0 + w1 / g0 + 0.5) / dim;
            float2 h1 = (iv + 1.0 + w3 / g1 + 0.5) / dim;
            float3 ca = pyramid.SampleLevel(smp, float2(h0.x, h0.y), ml).rgb;
            float3 cb = pyramid.SampleLevel(smp, float2(h1.x, h0.y), ml).rgb;
            float3 cc = pyramid.SampleLevel(smp, float2(h0.x, h1.y), ml).rgb;
            float3 cd = pyramid.SampleLevel(smp, float2(h1.x, h1.y), ml).rgb;
            float3 sc = g0.y * (g0.x * ca + g1.x * cb) + g1.y * (g0.x * cc + g1.x * cd);
            if (li == 0) { b0 = sc; } else { b1 = sc; }
        }
        res = lerp(res, lerp(b0, b1, lod - l0), smoothstep(1.0, 3.0, radius));
    }
    return res;
}

float glass_shadow(GlassSlab g, float2 p, float d) {
    float blur = u.shadow.z;
    float s = 1.0 - smoothstep(-blur, blur * 1.6, sdf(g, p - u.shadow.xy * g.p1.w));
    float contact = 1.0 - smoothstep(0.0, 10.0, d);
    return clamp((s * 0.7 + contact * 0.3) * u.misc.z * g.p1.w, 0.0, 0.9);
}

RayPath trace_ray(GlassSlab g, float2 p, float3 n, float zt, float ior) {
    RayPath o = (RayPath)0;
    float3 r1 = refract(float3(0.0, 0.0, -1.0), n, 1.0 / ior);
    float s = (zt - g.p0.z) / max(-r1.z, 1e-3);
    float2 pb = p + r1.xy * s;
    float3 up = float3(0.0, 0.0, 1.0);
    float ci = -r1.z;
    float3 r2 = refract(r1, up, ior);
    [branch]
    if (dot(r2, r2) > 0.0) {
        o.hit_floor = true;
        o.q = pb + r2.xy * (g.p0.z / max(-r2.z, 0.05));
        o.len = s;
        o.t_out = 1.0 - fresnel(ci, ior, 1.0);
    } else {
        float3 r1b = reflect(r1, up);
        float denom_z = max(r1b.z, 1e-3);
        float t = (zt - g.p0.z) / denom_z;
        [loop]
        for (int rk = 0; rk < 4; ++rk) {
            float2 pt = pb + r1b.xy * t;
            t = (height_d(g, pt, sdf(g, pt)) - g.p0.z) / denom_z;
        }
        float3 ne = normal_at(g, pb + r1b.xy * t);
        float3 r3 = refract(r1b, -ne, ior);
        o.hit_floor = false;
        o.len = s + t;
        if (dot(r3, r3) > 0.0) {
            o.dir = r3;
            o.t_out = 1.0 - fresnel(dot(r1b, ne), ior, 1.0);
        } else {
            o.dir = reflect(r1b, ne);
            o.t_out = 0.25;
        }
    }
    return o;
}

float4 shade(GlassSlab g, float2 p, float spec_var, float fp, SamplerState smp) {
    float d = sdf(g, p);
    float cov = saturate(0.5 - d);
    float4 out_col = float4(0.0, 0.0, 0.0, 0.0);
    [branch]
    if (cov > 0.0) {
        float zt = height_d(g, p, d);
        float3 n = normal_at(g, p);
        float ior = g.p1.x;
        float disp = g.p1.y;
        float frost = g.p1.z;
        bool has_disp = (abs(disp) >= 1e-5);
        float B = disp / (1.0 / (0.4 * 0.4) - 1.0 / (0.7 * 0.7));
        float A = ior - B / (0.55 * 0.55);
        float n_lo = has_disp ? (A + B / (0.7 * 0.7)) : ior;
        float n_hi = has_disp ? (A + B / (0.4 * 0.4)) : ior;
        RayPath pa = (RayPath)0;
        RayPath pb = (RayPath)0;
        int rcount = has_disp ? 2 : 1;
        [loop]
        for (int ri = 0; ri < rcount; ++ri) {
            RayPath tr = trace_ray(g, p, n, zt, (ri == 0) ? n_lo : n_hi);
            if (ri == 0) { pa = tr; pb = tr; } else { pb = tr; }
        }
        int wcount = has_disp ? 8 : 1;
        float3 trans = float3(0.0, 0.0, 0.0);
        float3 wsum = float3(0.0, 0.0, 0.0);
        float bevel = max(g.p0.y, 1.0);
        [loop]
        for (int wi = 0; wi < wcount; ++wi) {
            float k = float(wi) / 7.0;
            float3 w = has_disp ? SPECTRUM[wi] : float3(1.0, 1.0, 1.0);
            bool is_floor;
            float2 q = float2(0.0, 0.0);
            float3 dir = float3(0.0, 0.0, 1.0);
            float plen, tout;
            if (pa.hit_floor && pb.hit_floor) {
                is_floor = true;
                q = lerp(pb.q, pa.q, k);
                plen = lerp(pb.len, pa.len, k);
                tout = lerp(pb.t_out, pa.t_out, k);
            } else if (!pa.hit_floor && !pb.hit_floor) {
                is_floor = false;
                dir = normalize(lerp(pb.dir, pa.dir, k));
                plen = lerp(pb.len, pa.len, k);
                tout = lerp(pb.t_out, pa.t_out, k);
            } else {
                RayPath picked = pb;
                if (k > 0.5) { picked = pa; }
                is_floor = picked.hit_floor;
                q = picked.q;
                dir = picked.dir;
                plen = picked.len;
                tout = picked.t_out;
            }
            float3 c;
            [branch]
            if (is_floor) {
                float3 uc = ui_at(q, max(frost * (6.0 + plen * 0.35), fp), smp);
                float dq = sdf(g, q);
                float sh = glass_shadow(g, q, dq);
                float3 flu_q = fluence.SampleLevel(smp, q / u.size.xy, 0.0).rgb;
                float rt = (-dq - bevel * 0.45) / (bevel * 0.22);
                float ring = exp(-(rt * rt)) * (dq < 0.0 ? 1.0 : 0.0);
                c = uc * (1.0 - sh) + (flu_q * 0.55 + float3(0.01, 0.01, 0.01)) * ring * u.misc.w * g.p1.w;
            } else {
                c = env_color(dir);
            }
            trans += w * c * exp(-g.tint.rgb * plen) * tout;
            wsum += w;
        }
        trans /= wsum;

        float3 v_up = float3(0.0, 0.0, 1.0);
        float F = fresnel(n.z, 1.0, ior);
        float3 rr = reflect(float3(0.0, 0.0, -1.0), n);
        float reach = min(zt * length(rr.xy) / max(-rr.z, 1e-3), zt * 4.0);
        float3 below = ui_at(p + normalize(rr.xy + float2(1e-5, 1e-5)) * reach, 4.0 + reach * 0.08, smp);
        float3 refl = lerp(env_color(rr), below, 1.0 - smoothstep(-0.15, 0.05, rr.z));
        float3 flu = fluence.SampleLevel(smp, p / u.size.xy, 0.0).rgb;
        float3 col = trans * (1.0 - F) + refl * F + flu * frost * 0.10;

        float3 P = float3(p, zt);
        float rough = lerp(0.035, 0.32, frost);
        float a0 = sqrt(rough * rough + spec_var);
        float3 spec = float3(0.0, 0.0, 0.0);
        int nl = int(u.size.w);
        [loop]
        for (int li = 0; li < nl; ++li) {
            GlassLight L = load_glight(uint(li));
            float3 D = L.pos.xyz - P;
            float dist = length(D);
            float3 l = D / max(dist, 1e-3);
            float ndl = max(dot(n, l), 0.0);
            if (ndl <= 0.0) { continue; }
            float3 h = normalize(l + v_up);
            float al = clamp(a0 + L.pos.w / (2.0 * dist), 0.02, 1.0);
            float energy = (a0 * a0) / (al * al);
            float fh = fresnel(max(dot(l, h), 0.0), 1.0, ior);
            float fall = 1.0 / (1.0 + dist * dist / (L.pos.w * L.pos.w + 1.0));
            float nh = max(dot(n, h), 0.0);
            float a2 = al * al;
            float denom = nh * nh * (a2 - 1.0) + 1.0;
            spec += L.color.rgb * (a2 / (PI * denom * denom)) * energy * fh * ndl * fall;
        }
        float rim_t = 1.0 - saturate(-d / bevel);
        out_col = float4(col + spec + flu * (rim_t * rim_t) * g.tint.w, cov);
    }
    return out_col;
}

float4 fs(float4 pos : SV_Position) : SV_Target0 {
    SamplerState smp = nagaSamplerHeap[nagaGroup0SamplerIndexArray[0u]];
    float2 p = pos.xy;
    float3 col = backdrop.Load(int3(int2(p), 0)).rgb;
    int ng = int(u.size.z);
    float reach = u.shadow.z * 2.5 + length(u.shadow.xy) + 12.0;
    [loop]
    for (int gk = 0; gk < ng; ++gk) {
        GlassSlab g = load_glass(uint(gk));
        float d = sdf(g, p);
        float3 nv = float3(0.0, 0.0, 1.0);
        float2 q0 = p;
        [branch]
        if (g.p1.w > 0.0 && d < 8.0) {
            nv = normal_at(g, p);
            RayPath tr = trace_ray(g, p, nv, height_d(g, p, d), g.p1.x);
            q0 = tr.hit_floor ? tr.q : (p + tr.dir.xy * 400.0);
        }
        float3 dn = ddx(nv);
        float3 dm = ddy(nv);
        float spec_var = min(2.0 * 0.25 * (dot(dn, dn) + dot(dm, dm)), 0.18);
        float fp = clamp(max(length(ddx(q0)), length(ddy(q0))) * 0.5 - 0.5, 0.0, 24.0);
        [branch]
        if (g.p1.w > 0.0 && d <= reach) {
            float3 outside = col * (1.0 - glass_shadow(g, p, d));
            float bevel = max(g.p0.y, 1.0);
            if (d > 1.0) {
                col = outside;
            } else {
                bool on_bevel = (-d < bevel + 1.0);
                int taps = on_bevel ? 4 : 1;
                float4 acc = float4(0.0, 0.0, 0.0, 0.0);
                [loop]
                for (int k = 0; k < taps; ++k) {
                    float2 sp = on_bevel ? (p + BEVEL_OFFSETS[k]) : p;
                    float4 s = shade(g, sp, spec_var, fp, smp);
                    acc += float4(s.rgb * s.a, s.a);
                }
                acc /= float(taps);
                col = outside * (1.0 - acc.a) + acc.rgb;
            }
        }
    }
    return float4(col, 1.0);
}
"#;
