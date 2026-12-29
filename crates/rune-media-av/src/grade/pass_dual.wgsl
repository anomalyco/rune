struct PassUniforms {
    v0: vec4<f32>,
    v1: vec4<f32>,
    v2: vec4<f32>,
    v3: vec4<f32>,
    u0: vec4<u32>,
};

@group(0) @binding(0) var<uniform> u: PassUniforms;
@group(0) @binding(1) var t_a: texture_2d<f32>;
@group(0) @binding(2) var t_b: texture_2d<f32>;
@group(0) @binding(3) var s_lin: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex fn vs_main(@builtin(vertex_index) vi: u32) -> VsOut {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    var out: VsOut;
    out.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

const PQ_M1: f32 = 0.1593017578125;
const PQ_M2: f32 = 78.84375;
const PQ_C1: f32 = 0.8359375;
const PQ_C2: f32 = 18.8515625;
const PQ_C3: f32 = 18.6875;
const PQ_PEAK_OVER_SDR: f32 = 10000.0 / 203.0;
const HLG_A: f32 = 0.17883277;
const HLG_B: f32 = 0.28466892;
const HLG_C: f32 = 0.55991073;
const HLG_PEAK_SCALE: f32 = 4.922419;

fn safe_pow(x: f32, e: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    return pow(x, e);
}

fn srgb_decode(x: vec3<f32>) -> vec3<f32> {
    return select(
        pow((x + 0.055) / 1.055, vec3<f32>(2.4)),
        x / 12.92,
        x <= vec3<f32>(0.04045),
    );
}

// BT.709 SDR video displays with CoreMedia709's 502/256 gamma (matches AVFoundation/QuickTime).
fn bt709_decode(x: vec3<f32>) -> vec3<f32> {
    return pow(clamp(x, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.9609375));
}

fn pq_eotf_edr(v: vec3<f32>) -> vec3<f32> {
    let e = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let p = pow(max(e, vec3<f32>(1e-30)), vec3<f32>(1.0 / PQ_M2));
    let num = max(p - PQ_C1, vec3<f32>(0.0));
    let den = max(PQ_C2 - PQ_C3 * p, vec3<f32>(1e-30));
    let y = select(
        pow(max(num / den, vec3<f32>(1e-30)), vec3<f32>(1.0 / PQ_M1)),
        vec3<f32>(0.0),
        num <= vec3<f32>(0.0),
    );
    return select(
        select(y, vec3<f32>(1.0), e >= vec3<f32>(1.0)),
        vec3<f32>(0.0),
        e <= vec3<f32>(0.0),
    ) * PQ_PEAK_OVER_SDR;
}

fn hlg_eotf_edr(v: vec3<f32>, color_flags: u32) -> vec3<f32> {
    let x = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let lo = (x * x) * (1.0 / 3.0);
    let hi = (exp((x - HLG_C) / HLG_A) + HLG_B) * (1.0 / 12.0);
    let scene = select(hi, lo, x <= vec3<f32>(0.5));
    var w = vec3<f32>(0.2126, 0.7152, 0.0722);
    if (color_flags & 8u) != 0u {
        w = vec3<f32>(0.2627, 0.6780, 0.0593);
    } else if (color_flags & 2u) != 0u {
        w = vec3<f32>(0.22897456, 0.69173852, 0.07928691);
    }
    let ys = dot(w, scene);
    if ys <= 0.0 {
        return vec3<f32>(0.0);
    }
    return scene * (safe_pow(ys, 0.2) * HLG_PEAK_SCALE);
}

fn apply_gamut(c: vec3<f32>, color_flags: u32) -> vec3<f32> {
    if (color_flags & 8u) != 0u {
        return vec3<f32>(
            1.660491 * c.r - 0.5876411 * c.g - 0.07284986 * c.b,
            -0.12455048 * c.r + 1.1328999 * c.g - 0.008349422 * c.b,
            -0.018150764 * c.r - 0.1005789 * c.g + 1.1187297 * c.b,
        );
    }
    if (color_flags & 2u) != 0u {
        return vec3<f32>(
            1.2249402 * c.r - 0.22494018 * c.g,
            -0.042056955 * c.r + 1.042057 * c.g,
            -0.019637555 * c.r - 0.07863605 * c.g + 1.0982736 * c.b,
        );
    }
    return c;
}

@fragment fn fs_ingest(in: VsOut) -> @location(0) vec4<f32> {
    var u_uv = in.uv;
    if u.v2.x > 0.5 {
        u_uv.x = 1.0 - u_uv.x;
    }
    let centered = u_uv - vec2<f32>(0.5, 0.5);
    let buf_centered = vec2<f32>(
        u.v0.x * centered.x + u.v0.y * centered.y,
        u.v0.z * centered.x + u.v0.w * centered.y,
    );
    let buf_uv = clamp(buf_centered + vec2<f32>(0.5, 0.5), vec2<f32>(0.0), vec2<f32>(1.0));
    let sample_uv = u.v1.xy + buf_uv * u.v1.zw;

    let fmt = u.u0.x;
    let color_flags = u.u0.y;
    let transfer_mode = u.u0.z;
    let source_encoded = u.u0.w != 0u;

    let a = textureSampleLevel(t_a, s_lin, sample_uv, 0.0);
    var rgb: vec3<f32>;
    var alpha: f32 = 1.0;

    if fmt == 0u {
        rgb = a.rgb;
        alpha = a.a;
    } else {
        let uv_c = textureSampleLevel(t_b, s_lin, sample_uv, 0.0).rg;
        var y = a.r;
        var cbcr = uv_c;
        if fmt == 5u || fmt == 6u {
            y = a.b;
            cbcr = a.gr;
        } else if fmt >= 7u {
            y = a.g;
            cbcr = a.rb;
        }
        var c: vec2<f32>;
        if fmt == 1u || fmt == 5u {
            y = (y - 16.0 / 255.0) * (255.0 / 219.0);
            c = (cbcr - vec2<f32>(128.0 / 255.0)) * (255.0 / 224.0);
        } else if fmt == 2u || fmt == 6u {
            c = cbcr - vec2<f32>(128.0 / 255.0);
        } else if fmt == 3u {
            y = (y - 4096.0 / 65535.0) * (65535.0 / 56064.0);
            c = (cbcr - vec2<f32>(32768.0 / 65535.0)) * (65535.0 / 57344.0);
        } else if fmt == 4u {
            y = y * (65535.0 / 65472.0);
            c = (cbcr - vec2<f32>(32768.0 / 65535.0)) * (65535.0 / 65472.0);
        } else if fmt == 7u {
            y = (y - 64.0 / 1023.0) * (1023.0 / 876.0);
            c = (cbcr - vec2<f32>(512.0 / 1023.0)) * (1023.0 / 896.0);
        } else {
            c = cbcr - vec2<f32>(512.0 / 1023.0);
        }
        var kr = 0.299;
        var kb = 0.114;
        if (color_flags & 4u) != 0u {
            kr = 0.2627;
            kb = 0.0593;
        } else if (color_flags & 1u) != 0u {
            kr = 0.2126;
            kb = 0.0722;
        }
        let r = y + 2.0 * (1.0 - kr) * c.y;
        let b = y + 2.0 * (1.0 - kb) * c.x;
        let g = (y - kr * r - kb * b) / (1.0 - kr - kb);
        rgb = vec3<f32>(r, g, b);
    }

    if source_encoded {
        return vec4<f32>(rgb, alpha);
    }

    var lin: vec3<f32>;
    if transfer_mode == 2u {
        lin = rgb;
    } else {
        let clamped = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
        if transfer_mode == 0u {
            lin = srgb_decode(clamped);
        } else if transfer_mode == 1u {
            lin = bt709_decode(clamped);
        } else if transfer_mode == 3u {
            lin = pq_eotf_edr(clamped);
        } else {
            lin = hlg_eotf_edr(clamped, color_flags);
        }
    }
    return vec4<f32>(apply_gamut(lin, color_flags), alpha);
}

@fragment fn fs_wipe(in: VsOut) -> @location(0) vec4<f32> {
    let raw_a = textureSampleLevel(t_a, s_lin, in.uv, 0.0);
    let raw_b = textureSampleLevel(t_b, s_lin, in.uv, 0.0);
    let swap_ab = u.u0.y != 0u;
    let a = select(raw_a, raw_b, swap_ab);
    let b = select(raw_b, raw_a, swap_ab);

    let position = u.v0.x;
    let feather = u.v0.y;
    let divider_width = u.v0.z;
    let diff_gain = u.v0.w;
    let mode = u.u0.x;

    if mode == 3u {
        return mix(a, b, clamp(position, 0.0, 1.0));
    }
    if mode == 4u {
        return vec4<f32>(abs(a.rgb - b.rgb) * diff_gain, max(a.a, b.a));
    }

    var signed_dist = in.uv.x - position;
    if mode == 1u {
        signed_dist = in.uv.y - position;
    } else if mode == 2u {
        let normal = u.v1.xy;
        signed_dist = dot(in.uv - vec2<f32>(position, 0.5), normal);
    }

    var t: f32;
    if feather <= 1e-6 {
        t = select(0.0, 1.0, signed_dist >= 0.0);
    } else {
        let half_f = feather * 0.5;
        t = smoothstep(-half_f, half_f, signed_dist);
    }
    var out = mix(a, b, t);
    if divider_width > 1e-6 && abs(signed_dist) <= divider_width * 0.5 {
        let dcol = u.v2;
        out = mix(out, vec4<f32>(dcol.rgb, 1.0), dcol.a);
    }
    return out;
}