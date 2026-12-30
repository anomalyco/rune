// One instanced "uber-quad": rounded rects with per-corner radius and border (kind 0), analytic
// Gaussian rounded-rect shadows (kind 1), glyph-atlas text (kind 2), inset shadows (kind 3),
// vertical-gradient rounded rects or borders (kind 4), stroke segments (kind 5) and filled
// triangles (kind 6) for vector shapes, RGBA images (kind 7), and premultiplied layer composites
// (kind 8), dashed borders (kind 10), and radial, conic or angled linear gradients (kind 11).
// Scope-end records (kind 9) never reach this shader. Every ordinary instance carries a
// soft-edge clip. Output is premultiplied linear colour into an sRGB target (or sRGB into a
// non-sRGB target when `srgb_blend` is enabled).

struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var atlas: texture_2d<f32>;
@group(0) @binding(2) var images: texture_2d<f32>;
// Zero size selects the window viewport. Layer targets keep all geometry/clip coordinates
// absolute and change only the final projection, including GPU-spring translations.
@group(0) @binding(3) var<uniform> projection: vec4<f32>;
@group(0) @binding(4) var image_sampler: sampler;
struct SpatialNode {
    offset: vec2<f32>,
    opacity: f32,
    sp_meta: u32,
    clip: vec4<f32>,
    fade: vec4<u32>,
};

struct SpatialTable {
    nodes: array<SpatialNode, 256>,
};

// Plain `Rgba8Unorm` alias of the image atlas (sRGB-encoded bytes; active when `g.pad.x > 0.5`).
@group(0) @binding(6) var images_plain: texture_2d<f32>;
@group(0) @binding(7) var<uniform> spatial: SpatialTable;

struct In {
    @builtin(vertex_index) vi: u32,
    @location(0) rect: vec4<f32>,
    @location(1) radii: vec4<f32>,
    @location(2) fill: vec4<f32>,
    @location(3) border: vec4<f32>,
    @location(4) params: vec4<f32>,
    @location(5) uv: vec4<f32>,
    @location(6) clip: vec4<f32>,
    @location(7) fade: vec4<u32>,
};

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) p: vec2<f32>,
    @location(1) @interpolate(flat) rect: vec4<f32>,
    @location(2) @interpolate(flat) radii: vec4<f32>,
    @location(3) @interpolate(flat) fill: vec4<f32>,
    @location(4) @interpolate(flat) border: vec4<f32>,
    @location(5) @interpolate(flat) params: vec4<f32>,
    @location(6) @interpolate(flat) uv: vec4<f32>,
    @location(7) @interpolate(flat) clip: vec4<f32>,
    @location(8) @interpolate(flat) fade: vec4<u32>,
    @location(9) @interpolate(flat) spatial_id: u32,
};

// Layer composites use `vs` even with GPU springs: the layer's contents already sampled the
// retained instance tracks using their original absolute instance indices.
@vertex
fn vs(i: In) -> Out {
    return base_vs(i);
}

// A triangle's oriented box along its longest edge: `len` along `dir` from `origin`, `lo..hi` across.
struct TriangleBox {
    origin: vec2<f32>,
    dir: vec2<f32>,
    len: f32,
    lo: f32,
    hi: f32,
};

fn triangle_box(a: vec2<f32>, b: vec2<f32>, c: vec2<f32>) -> TriangleBox {
    let ab = length(b - a);
    let bc = length(c - b);
    let ca = length(a - c);
    var o = a;
    var e = b;
    var q = c;
    if (bc >= ab && bc >= ca) {
        o = b;
        e = c;
        q = a;
    } else if (ca >= ab) {
        o = c;
        e = a;
        q = b;
    }
    let len = max(max(ab, bc), ca);
    if (!(len > 1e-6)) {
        return TriangleBox(o, vec2<f32>(1.0, 0.0), 0.0, 0.0, 0.0);
    }
    let dir = (e - o) / len;
    let h = dot(q - o, vec2<f32>(-dir.y, dir.x));
    return TriangleBox(o, dir, len, min(h, 0.0), max(h, 0.0));
}

// The kind of shape a fragment draws: the instance's, or, in a pipeline built for one kind (render/variant.rs
// `pinned_wgsl`), that kind, fixed when the shader compiles, so the compiler drops every other kind's code
// and a fragment no longer pays for shapes it isn't. -1 is the shader every kind can draw with.
const PINNED_KIND: f32 = -1.0;

// Inset from a box's sides (`size`, circular or negative continuous corner radii `r`) so every
// pixel inside has `sd_rounded <= -m`. `1 - 1/sqrt(2)` is rounded up to `0.293`, which also
// conservatively bounds `sd_continuous` (whose diagonal inset is `~0.2899 * r`).
fn core_inset(size: vec2<f32>, r: vec4<f32>, m: f32) -> f32 {
    let a = abs(r);
    let rc = min(max(max(a.x, a.y), max(a.z, a.w)), min(size.x, size.y) * 0.5);
    return m + max(rc - m, 0.0) * 0.293;
}

// Intersects `core` (instance-local `x0, y0, x1, y1`) with `clip` (in coordinates shifted by
// `+off`), inset conservatively for hard AA, packed soft-edge fades (including stop-tagged and
// shifted-origin ramps), and circular or continuous rounded clip radii. Returns an empty box when
// any unpacked fade/radius is non-finite or a rounded clip lies outside `±1e5`.
// Vertex-only `abs(unpack_f16(h))`: kept separate from `clip.wgsl`'s fragment helpers so
// `native_vs.air` and `native_fs.air` share no duplicate helper symbols when linked into one
// `uber*_native.metallib`.
fn core_unpack_f16_abs(h: u32) -> f32 {
    let exp = (h >> 10u) & 0x1Fu;
    let mant = h & 0x03FFu;
    let sub = bitcast<u32>(f32(mant) * (1.0 / 16777216.0));
    let norm = ((exp + 112u) << 23u) | (mant << 13u);
    let inf_nan = 0x7F800000u | (mant << 13u) | select(0u, 0x00400000u, mant != 0u);
    return bitcast<f32>(select(select(norm, inf_nan, exp == 31u), sub, exp == 0u));
}

fn core_within_clip(core: vec4<f32>, clip: vec4<f32>, off: vec2<f32>, packed: vec4<u32>) -> vec4<f32> {
    var pad = vec4<f32>(1.0);
    if ((packed.x | packed.y) != 0u) {
        let f = vec4<f32>(
            core_unpack_f16_abs(packed.x & 0xFFFFu),
            core_unpack_f16_abs(packed.x >> 16u),
            core_unpack_f16_abs(packed.y & 0xFFFFu),
            core_unpack_f16_abs(packed.y >> 16u),
        );
        if (!all((bitcast<vec4<u32>>(f) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u))) {
            return vec4<f32>(0.0);
        }
        pad = f + vec4<f32>(1.0);
    }
    if (packed.w != 0u) {
        if (!all(abs(clip) < vec4<f32>(1.0e5))) {
            return vec4<f32>(0.0);
        }
        var cr: vec4<f32>;
        if ((packed.w & 0x60000000u) != 0x60000000u) {
            cr = vec4<f32>(bitcast<f32>(packed.w));
        } else {
            let step = select(0.5, 2.0, (packed.w & 0x10000000u) != 0u);
            cr = vec4<f32>(
                f32(packed.w & 0x7fu),
                f32((packed.w >> 7u) & 0x7fu),
                f32((packed.w >> 14u) & 0x7fu),
                f32((packed.w >> 21u) & 0x7fu),
            ) * step;
        }
        if (!all((bitcast<vec4<u32>>(cr) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u))) {
            return vec4<f32>(0.0);
        }
        let ce = core_inset(max(clip.zw - clip.xy, vec2<f32>(0.0)), cr, 1.0);
        pad = max(pad, vec4<f32>(ce));
    }
    let c = clamp(clip, vec4<f32>(-1.0e6), vec4<f32>(1.0e6)) - vec4<f32>(off, off);
    return vec4<f32>(max(core.xy, c.xy + pad.xy), min(core.zw, c.zw - pad.zw));
}

// 14-vertex triangle strip covering `lo..hi` as an 8-triangle rim (`vi` 0..9), 2 degenerate bridge
// triangles (`(8,9,10)` and `(9,10,11)`), and a 2-triangle core (`vi` 10..13) sharing exact inner
// corner vertices so rim and core are watertight regardless of provoking-vertex convention.
// When `has_core` is false, `vi` 0..3 emit the plain quad and `vi` 4..13 collapse to `hi`.
fn core_vertex(vi: u32, lo: vec2<f32>, hi: vec2<f32>, core: vec4<f32>, has_core: bool) -> vec2<f32> {
    if (!has_core) {
        let k = min(vi, 3u);
        return vec2<f32>(select(lo.x, hi.x, (k & 1u) != 0u), select(lo.y, hi.y, k > 1u));
    }
    if (vi >= 10u) {
        let k = vi - 10u;
        return vec2<f32>(select(core.x, core.z, (k & 1u) != 0u), select(core.y, core.w, k > 1u));
    }
    let k = (vi >> 1u) & 3u;
    let right = k == 1u || k == 2u;
    let low = k >= 2u;
    if ((vi & 1u) != 0u) {
        return vec2<f32>(select(core.x, core.z, right), select(core.y, core.w, low));
    }
    return vec2<f32>(select(lo.x, hi.x, right), select(lo.y, hi.y, low));
}

fn base_vs(i: In) -> Out {
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    let pb = bitcast<u32>(i.params.y);
    let has_sp = (pb & 0xFFF00000u) == 0x4B200000u && (pb & 0x000FFFF0u) != 0u;
    let raw_sid = (pb >> 4u) & 0xFFFFu;
    let sid = select(0u, raw_sid, has_sp && raw_sid < 256u);
    let kind = select(i.params.y, f32(pb & 0xFu), has_sp);
    var grow = 1.0 + i.params.z * 2.0;
    if (kind > 0.5 && kind < 1.5) {
        grow = i.params.z * 3.0 + 1.0;
    } else if (kind > 1.5 && kind < 2.5) {
        grow = 0.0;
    } else if (kind > 2.5 && kind < 3.5) {
        grow = 1.0;
    } else if (kind > 4.5 && kind < 9.5) {
        grow = 1.0;
    }
    var lo = i.rect.xy - vec2<f32>(grow);
    // Effect slots (kind 12) reserve their place in the stream and cover no pixels.
    let size = select(i.rect.zw + vec2<f32>(2.0 * grow), vec2<f32>(0.0), kind > 11.5);
    var hi = lo + size;
    // One band of a big shadow or border ring rasterizes only its window (runtime/bands.rs).
    // Neighbouring bands compute a shared edge the same way, so they meet without a seam.
    if (kind < 1.5 && i.uv.z < 0.0) {
        lo = max(lo, i.rect.xy + i.uv.xy);
        hi = max(min(hi, i.rect.xy + vec2<f32>(-i.uv.z, i.uv.w)), lo);
    }
    // Clip axis-aligned quads against `i.clip` with a ±1 px AA apron so clipped-out regions
    // never rasterize. Non-rotated fragment paths derive coordinates from `i.pos.xy`, not `i.p`,
    // and `clip_alpha_stops` is strictly 0 beyond ±0.5 px. Skip rotated glyphs and turned layers.
    let rotated_quad = (kind > 1.5 && kind < 2.5 && i.params.x != 0.0)
        || (kind > 7.5 && kind < 8.5 && i.border.y != 0.0);
    let clip_finite = all((bitcast<vec4<u32>>(i.clip) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
    let quad_finite = all((bitcast<vec4<u32>>(vec4<f32>(lo, hi)) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x7F800000u));
    if (!rotated_quad && clip_finite && quad_finite) {
        if (i.clip.z <= i.clip.x || i.clip.w <= i.clip.y) {
            hi = lo;
        } else {
            lo = max(lo, i.clip.xy - vec2<f32>(1.0));
            hi = min(hi, i.clip.zw + vec2<f32>(1.0));
            if (hi.x <= lo.x || hi.y <= lo.y) {
                hi = lo;
            }
        }
    }
    var sp_off = vec2<f32>(0.0);
    if (sid != 0u) {
        let sn = spatial.nodes[sid];
        sp_off = sn.offset;
        if (!(sn.opacity > 0.0)) {
            hi = lo;
        } else if (!rotated_quad && quad_finite) {
            let sn_clip_finite = all((bitcast<vec4<u32>>(sn.clip) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
            let sp_off_finite = all((bitcast<vec2<u32>>(sp_off) & vec2<u32>(0x7F800000u)) < vec2<u32>(0x71000000u));
            if (sn_clip_finite && sp_off_finite) {
                if (sn.clip.z <= sn.clip.x || sn.clip.w <= sn.clip.y) {
                    hi = lo;
                } else {
                    lo = max(lo, sn.clip.xy - sp_off - vec2<f32>(1.0));
                    hi = min(hi, sn.clip.zw - sp_off + vec2<f32>(1.0));
                    if (hi.x <= lo.x || hi.y <= lo.y) {
                        hi = lo;
                    }
                }
            }
        }
    }
    var p = select(lo, hi, corner > vec2<f32>(0.5));
    // A thin slanted triangle covers little of its upright box. Along its longest edge the box is
    // at most twice the triangle's area, and AA coverage ends 0.5 px past each edge, so a 1 px
    // margin contains every shaded fragment.
    if (kind > 5.5 && kind < 6.5 && hi.x > lo.x && hi.y > lo.y) {
        let t = triangle_box(i.radii.xy, i.radii.zw, i.uv.xy);
        if (t.len > 1e-6 && (t.len + 2.0) * (t.hi - t.lo + 2.0) < (hi.x - lo.x) * (hi.y - lo.y)) {
            p = t.origin + t.dir * mix(-1.0, t.len + 1.0, corner.x)
                + vec2<f32>(-t.dir.y, t.dir.x) * mix(t.lo - 1.0, t.hi + 1.0, corner.y);
        }
    }
    // Multi-stop linear gradient segments (`KIND_RADIAL` with `uv.z == 0` and at least one `+ 2.0`
    // open stop boundary) output zero outside `[t0, t1)`. Shrink the quad to the oriented strip
    // spanning that stop range (with a conservative rounding margin) whenever it covers less area
    // than the clipped bounding box, and collapse empty or clipped-out segments.
    if (kind > 10.5 && kind < 11.5 && i.uv.z == 0.0 && quad_finite && hi.x > lo.x && hi.y > lo.y
        && (i.params.x >= 1.5 || i.params.w >= 1.5)
        && all(abs(vec4<f32>(lo, hi)) < vec4<f32>(1.0e6))
        && all(abs(i.rect) < vec4<f32>(1.0e6)))
    {
        let grad_finite = all((bitcast<vec4<u32>>(vec4<f32>(i.uv.xy, i.params.x, i.params.w)) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
        if (grad_finite) {
            let lower_open = i.params.x >= 1.5;
            let upper_open = i.params.w >= 1.5;
            let t0 = i.params.x - 2.0;
            let t1 = i.params.w - 2.0;
            if (lower_open && upper_open && t1 <= t0) {
                p = lo;
            } else {
                let len_d = length(i.uv.xy);
                if (len_d > 1.0e-6 && len_d < 1.0e6) {
                    let u = i.uv.xy / len_d;
                    let v = vec2<f32>(-u.y, u.x);
                    let center = i.rect.xy + i.rect.zw * 0.5;
                    let bc = (lo + hi) * 0.5 - center;
                    let bh = (hi - lo) * 0.5;
                    let s_mid = dot(bc, u);
                    let s_rad = dot(bh, abs(u));
                    let n_mid = dot(bc, v);
                    let n_rad = dot(bh, abs(v));
                    let eps_pad = 1.0e-4 * (abs(s_mid) + s_rad + abs(n_mid) + n_rad);
                    let pad = 2.0 + eps_pad;
                    var s_min = s_mid - s_rad - (1.0 + eps_pad);
                    var s_max = s_mid + s_rad + (1.0 + eps_pad);
                    if (lower_open) {
                        s_min = max(s_min, (t0 - 0.5) / len_d - pad);
                    }
                    if (upper_open) {
                        s_max = min(s_max, (t1 - 0.5) / len_d + pad);
                    }
                    if (s_max <= s_min) {
                        p = lo;
                    } else {
                        let n_min = n_mid - n_rad - (1.0 + eps_pad);
                        let n_max = n_mid + n_rad + (1.0 + eps_pad);
                        if ((s_max - s_min) * (n_max - n_min) < (hi.x - lo.x) * (hi.y - lo.y)) {
                            p = center + u * mix(s_min, s_max, corner.x) + v * mix(n_min, n_max, corner.y);
                        }
                    }
                }
            }
        }
    }
    var out_fill = i.fill;
    var out_border = i.border;
    var out_sid = sid;
    // Pinned `Kind::Rect` (0) and `Kind::Gradient` (4) draw as a 14-vertex core-and-rim triangle
    // strip (`FAST_SHAPE_VERTICES`), keeping `Out`'s layout unchanged by tagging core vertices in
    // unused high bits of `spatial_id` (`0x100u` solid fill, `0x200u` two-colour gradient fill).
    if (PINNED_KIND == 0.0 || PINNED_KIND == 4.0) {
        let is_rect = PINNED_KIND == 0.0;
        var sp_a = 1.0;
        var sp_clip = vec4<f32>(-1.0e6, -1.0e6, 1.0e6, 1.0e6);
        var sp_fade = vec4<u32>(0u);
        var sp_core_ok = true;
        if (sid != 0u) {
            let sn = spatial.nodes[sid];
            sp_a = sn.opacity;
            sp_clip = sn.clip;
            sp_fade = sn.fade;
            let sn_clip_ok = all((bitcast<vec4<u32>>(sn.clip) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
            let sp_off_ok = all((bitcast<vec2<u32>>(sp_off) & vec2<u32>(0x7F800000u)) < vec2<u32>(0x71000000u))
                && all(abs(sp_off) < vec2<f32>(1.0e5));
            let sp_a_ok = sp_a > 0.0 && (bitcast<u32>(sp_a) & 0x7F800000u) < 0x71000000u;
            sp_core_ok = sn_clip_ok && sp_off_ok && sp_a_ok && ((sn.sp_meta >> 8u) & 0xFFu) == 0u;
        }
        let params_finite = all((bitcast<vec2<u32>>(vec2<f32>(i.params.x, i.params.z)) & vec2<u32>(0x7F800000u)) < vec2<u32>(0x71000000u));
        let radii_finite = all((bitcast<vec4<u32>>(i.radii) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
        let slanted = is_rect && i.uv.z == 0.0 && i.uv.w < 0.0;
        let rect_uv_ok = !is_rect || (i.uv.z >= 0.0 && !slanted);
        var core = vec4<f32>(0.0);
        var has_core = false;
        if (quad_finite && clip_finite && sp_core_ok && params_finite && radii_finite && rect_uv_ok
            && hi.x > lo.x && hi.y > lo.y
            && all(abs(vec4<f32>(lo, hi)) < vec4<f32>(1.0e5))
            && all(abs(i.rect.xy) < vec2<f32>(1.0e5))
            && all(i.rect.zw < vec2<f32>(1.0e5))
            && all(abs(projection.xy) < vec2<f32>(1.0e5)))
        {
            let soft_m = max(i.params.z, 0.5) + 0.5;
            let bw = max(i.params.x, 0.0);
            let sides = is_rect && i.params.x > 0.0 && any(i.uv != vec4<f32>(0.0));
            var shape_ok = true;
            if (sides) {
                let w = i.uv;
                let w_ok = all(w >= vec4<f32>(0.0))
                    && all((bitcast<vec4<u32>>(w) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
                if (w_ok) {
                    let oe = core_inset(i.rect.zw, i.radii, soft_m);
                    let outer_c = vec4<f32>(i.rect.xy + vec2<f32>(oe), i.rect.xy + i.rect.zw - vec2<f32>(oe));
                    let ib = vec4<f32>(i.rect.x + w.w, i.rect.y + w.x, i.rect.x + i.rect.z - w.y, i.rect.y + i.rect.w - w.z);
                    let isz = max(ib.zw - ib.xy, vec2<f32>(0.0));
                    let cut = vec4<f32>(max(w.x, w.w), max(w.x, w.y), max(w.z, w.y), max(w.z, w.w));
                    let ie = core_inset(isz, max(abs(i.radii) - cut, vec4<f32>(0.0)), soft_m);
                    core = vec4<f32>(max(outer_c.xy, ib.xy + vec2<f32>(ie)), min(outer_c.zw, ib.zw - vec2<f32>(ie)));
                } else {
                    shape_ok = false;
                }
            } else {
                let e = core_inset(i.rect.zw, i.radii, bw + soft_m);
                core = vec4<f32>(i.rect.xy + vec2<f32>(e), i.rect.xy + i.rect.zw - vec2<f32>(e));
            }
            if (shape_ok) {
                core = core_within_clip(core, i.clip, vec2<f32>(0.0), i.fade);
                if (sid != 0u) {
                    core = core_within_clip(core, sp_clip, sp_off, sp_fade);
                }
                core = vec4<f32>(max(core.xy, lo), min(core.zw, hi));
                has_core = (core.z - core.x) >= 4.0 && (core.w - core.y) >= 4.0;
            }
        }
        p = core_vertex(i.vi, lo, hi, core, has_core);
        if (has_core && i.vi >= 10u) {
            if (is_rect || i.params.x > 0.0) {
                var cf = i.fill * sp_a;
                if (is_rect && g.flags.y > 0.5 && projection.z == 0.0 && i.params.x == 0.0 && i.fill.a > 0.0 && i.fill.a < 1.0) {
                    cf = round(clamp(cf, vec4<f32>(0.0), vec4<f32>(1.0)) * 255.0) / 255.0;
                }
                out_fill = cf;
                out_sid = 0x100u;
                if (all(cf == vec4<f32>(0.0))) {
                    p = core.xy;
                }
            } else {
                out_border = vec4<f32>(sp_off, sp_a, 0.0);
                out_sid = 0x200u;
                if (all(i.fill == vec4<f32>(0.0)) && all(i.uv == vec4<f32>(0.0))) {
                    p = core.xy;
                }
            }
        }
    }
    var screen = p;
    // Icon loops rotate the quad, not its atlas allocation. Local p still samples the glyph.
    if (kind > 1.5 && kind < 2.5 && i.params.x != 0.0) {
        let center = i.rect.xy + i.rect.zw * 0.5;
        let q = p - center;
        let c = cos(i.params.x);
        let s = sin(i.params.x);
        screen = center + vec2<f32>(c * q.x - s * q.y, s * q.x + c * q.y);
    }
    // A turned layer composite (`Instance::turned`): border.y radians about border.zw.
    if (kind > 7.5 && kind < 8.5 && i.border.y != 0.0) {
        let q = p - i.border.zw;
        let c = cos(i.border.y);
        let s = sin(i.border.y);
        screen = i.border.zw + vec2<f32>(c * q.x - s * q.y, s * q.x + c * q.y);
    }
    if (sid != 0u) {
        screen = screen + sp_off;
    }
    var o: Out;
    let size_px = select(g.viewport, projection.zw, projection.z > 0.0);
    let local = screen - projection.xy;
    o.pos = vec4<f32>(local.x / size_px.x * 2.0 - 1.0, 1.0 - local.y / size_px.y * 2.0, 0.0, 1.0);
    o.p = p;
    o.rect = i.rect;
    o.radii = i.radii;
    o.fill = out_fill;
    o.border = out_border;
    o.params = vec4<f32>(i.params.x, kind, i.params.z, i.params.w);
    o.uv = i.uv;
    o.clip = i.clip;
    o.fade = i.fade;
    o.spatial_id = out_sid;
    return o;
}

// Evan Wallace's analytic rounded-box shadow (as in GPUI): exact along x, 4 samples along y.
fn gaussian(x: f32, sigma: f32) -> f32 {
    return exp(-(x * x) / (2.0 * sigma * sigma)) / (sqrt(2.0 * 3.14159265) * sigma);
}

fn erf2(x: vec2<f32>) -> vec2<f32> {
    let s = sign(x);
    let a = abs(x);
    var r = 1.0 + (0.278393 + (0.230389 + 0.078108 * (a * a)) * a) * a;
    r = r * r;
    return s - s / (r * r);
}

fn shadow_x(x: f32, y: f32, sigma: f32, radii: vec4<f32>, half: vec2<f32>) -> f32 {
    let corner = select(radii.xy, radii.wz, y > 0.0);
    let delta = min(vec2<f32>(half.y) - corner - vec2<f32>(abs(y)), vec2<f32>(0.0));
    let curved = vec2<f32>(half.x) - corner + sqrt(max(vec2<f32>(0.0), corner * corner - delta * delta));
    let integral = 0.5 + 0.5 * erf2((x + vec2<f32>(-curved.y, curved.x)) * (sqrt(0.5) / sigma));
    return integral.y - integral.x;
}

// What `shadow` sums to well inside the box, where every row it samples is fully covered: the
// four midpoint weights of the ±3σ window, 3·(g(0.75) + g(2.25)) for a unit Gaussian g.
const SHADOW_INSIDE: f32 = 0.99863125;

fn shadow(p: vec2<f32>, half: vec2<f32>, sigma: f32, radii: vec4<f32>) -> f32 {
    // A big panel's shadow is mostly interior, and its erf rows there cost a 5K frame
    // milliseconds. 6σ in, each row is within 1e-6 of fully covered.
    let corner = max(max(radii.x, radii.y), max(radii.z, radii.w));
    let q = abs(p) - half + vec2<f32>(corner);
    let d = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - corner;
    if (d <= -6.0 * sigma) {
        return SHADOW_INSIDE;
    }
    let lo = p.y - half.y;
    let hi = p.y + half.y;
    let start = clamp(-3.0 * sigma, lo, hi);
    let end = clamp(3.0 * sigma, lo, hi);
    let step = (end - start) / 4.0;
    var y = start + step * 0.5;
    var v = 0.0;
    for (var i = 0; i < 4; i = i + 1) {
        v = v + shadow_x(p.x, p.y - y, sigma, radii, half) * gaussian(y, sigma) * step;
        y = y + step;
    }
    return v;
}

// Coverage of a stroke segment from a to b, `hw` half width, round or butt caps. Strokes
// thinner than a pixel draw a pixel wide at proportionally lower coverage.
fn segment(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>, hw: f32, round: bool) -> f32 {
    let w = max(hw, 0.5);
    let weight = min(hw * 2.0, 1.0);
    let ab = b - a;
    let len = length(ab);
    let ap = p - a;
    var d: f32;
    if (len < 1e-4) {
        if (!round) {
            return 0.0;
        }
        d = length(ap) - w;
    } else {
        let dir = ab / len;
        let along = dot(ap, dir);
        if (round) {
            d = length(ap - dir * clamp(along, 0.0, len)) - w;
        } else {
            let across = abs(dir.x * ap.y - dir.y * ap.x);
            let q = vec2<f32>(abs(along - len * 0.5) - len * 0.5, across - w);
            d = min(max(q.x, q.y), 0.0) + length(max(q, vec2<f32>(0.0)));
        }
    }
    return clamp(0.5 - d, 0.0, 1.0) * weight;
}

// Signed distance from p to the edge a->b, positive on the side `c` lies on.
fn edge(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>, c: vec2<f32>) -> f32 {
    let e = b - a;
    let l = max(length(e), 1e-6);
    let n = vec2<f32>(-e.y, e.x) / l;
    let s = select(-1.0, 1.0, dot(c - a, n) >= 0.0);
    return dot(p - a, n) * s;
}

// Whether p is on c's side of the edge a-b, decided so that the two triangles sharing the edge
// compute the same value with opposite signs and exactly one of them owns every pixel: the
// endpoints are put in a fixed order and ties go to the positive side.
fn owns(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>, c: vec2<f32>) -> bool {
    let swap = a.x > b.x || (a.x == b.x && a.y > b.y);
    let lo = select(a, b, swap);
    let hi = select(b, a, swap);
    let e = hi - lo;
    let side = e.x * (c.y - lo.y) - e.y * (c.x - lo.x);
    let v = e.x * (p.y - lo.y) - e.y * (p.x - lo.x);
    if (side > 0.0) {
        return v >= 0.0;
    }
    return v < 0.0;
}

// Coverage across a polygon edge a->b. Only the edge itself is antialiased: past its ends
// (where a concave polygon's interior continues along the edge's line) the edge cuts hard, so
// the neighbouring triangle that owns those pixels is not shaded through.
fn soft(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>, c: vec2<f32>) -> f32 {
    let d = edge(p, a, b, c);
    let e = b - a;
    let t = dot(p - a, e) / max(dot(e, e), 1e-6);
    if (t < 0.0 || t > 1.0) {
        return select(0.0, 1.0, d >= 0.0);
    }
    return clamp(d + 0.5, 0.0, 1.0);
}

// Coverage of a filled triangle; `aa` marks the polygon-boundary edges, which are antialiased
// (bits 0, 1, 2 for a->b, b->c, c->a). Other edges are shared with a neighbouring triangle and
// cut hard, with exactly one of the two owning each pixel.
fn triangle(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>, c: vec2<f32>, aa: u32) -> f32 {
    var cov = 1.0;
    if ((aa & 1u) == 1u) {
        cov = cov * soft(p, a, b, c);
    } else if (!owns(p, a, b, c)) {
        return 0.0;
    }
    if ((aa & 2u) == 2u) {
        cov = cov * soft(p, b, c, a);
    } else if (!owns(p, b, c, a)) {
        return 0.0;
    }
    if ((aa & 4u) == 4u) {
        cov = cov * soft(p, c, a, b);
    } else if (!owns(p, c, a, b)) {
        return 0.0;
    }
    return cov;
}

/// One image texel in the frame's blend space (premultiplied; gamut 0=sRGB, 1=Display P3, 2=BT.2020).
fn image_texel(t: vec2<i32>, premultiplied: bool, gamut: u32, linear: bool) -> vec4<f32> {
    if (g.flags.x > 0.5) {
        if (gamut == 0u && !linear && g.pad.x > 0.5) {
            let e = textureLoad(images_plain, t, 0);
            if (!premultiplied) { return vec4<f32>(e.rgb * e.a, e.a); }
            if (e.a <= 0.0) { return vec4<f32>(0.0); }
            if (e.a >= 1.0) { return e; }
        }
        let c = textureLoad(images, t, 0);
        if (c.a <= 0.0) { return vec4<f32>(0.0); }
        let lin = select(c.rgb, c.rgb / c.a, premultiplied && c.a < 1.0);
        let srgb_lin = select(select(lin, p3_to_srgb_linear(lin), gamut == 1u), bt2020_to_srgb_linear(lin), gamut == 2u);
        return vec4<f32>(srgb_encode(srgb_lin) * c.a, c.a);
    }
    let c = textureLoad(images, t, 0);
    if premultiplied { return c; }
    return vec4<f32>(c.rgb * c.a, c.a);
}

/// Hardware single-tap bilinear clamped to `[lo + 0.5, hi + 0.5]` so neighbouring atlas slots
/// never bleed (`plain`: encoded sRGB via `images_plain`, else linear via `images`).
fn image_sample_clamped(uv_pos: vec2<f32>, lo: vec2<i32>, hi: vec2<i32>, plain: bool) -> vec4<f32> {
    let tex_dim = vec2<f32>(textureDimensions(images, 0));
    let lo_f = vec2<f32>(lo);
    let hi_f = vec2<f32>(hi);
    let sample_uv = clamp(lo_f + uv_pos, lo_f + vec2<f32>(0.5), hi_f + vec2<f32>(0.5)) / tex_dim;
    if (plain) { return textureSampleLevel(images_plain, image_sampler, sample_uv, 0.0); }
    return textureSampleLevel(images, image_sampler, sample_uv, 0.0);
}

// Arc length to the point nearest `p` (rect-local) on the centre line of a `bw`-wide ring inside
// the rounded rect, and the line's full length. It runs clockwise from where the top edge leaves
// the top-left corner; corners count along their arcs.
fn ring_arc(p: vec2<f32>, size: vec2<f32>, radii: vec4<f32>, bw: f32) -> vec2<f32> {
    let h = bw * 0.5;
    let half = size * 0.5;
    let rc = max(min(abs(radii), vec4<f32>(min(half.x, half.y))) - vec4<f32>(h), vec4<f32>(0.0));
    let e = rc + vec4<f32>(h);
    let arc = rc * 1.5707964;
    let s_tr = max(size.x - bw - rc.x - rc.y, 0.0);
    let s_right = s_tr + arc.y;
    let s_br = s_right + max(size.y - bw - rc.y - rc.z, 0.0);
    let s_bottom = s_br + arc.z;
    let s_bl = s_bottom + max(size.x - bw - rc.z - rc.w, 0.0);
    let s_left = s_bl + arc.w;
    let s_tl = s_left + max(size.y - bw - rc.w - rc.x, 0.0);
    let top = p.x - e.x;
    let right = s_right + p.y - e.y;
    let bottom = s_bottom + size.x - e.z - p.x;
    let left = s_left + size.y - e.w - p.y;
    var s: f32;
    if (p.x > half.x) {
        if (p.y > half.y) {
            let v = p - (size - vec2<f32>(e.z));
            if (v.x > 0.0 && v.y > 0.0) { s = s_br + atan2(v.y, v.x) * rc.z; }
            else { s = select(bottom, right, size.x - p.x < size.y - p.y); }
        } else {
            let v = p - vec2<f32>(size.x - e.y, e.y);
            if (v.x > 0.0 && v.y < 0.0) { s = s_tr + atan2(v.x, -v.y) * rc.y; }
            else { s = select(top, right, size.x - p.x < p.y); }
        }
    } else if (p.y > half.y) {
        let v = p - vec2<f32>(e.w, size.y - e.w);
        if (v.x < 0.0 && v.y > 0.0) { s = s_bl + atan2(-v.x, v.y) * rc.w; }
        else { s = select(bottom, left, p.x < size.y - p.y); }
    } else {
        let v = p - vec2<f32>(e.x);
        if (v.x < 0.0 && v.y < 0.0) { s = s_tl + atan2(-v.y, -v.x) * rc.x; }
        else { s = select(top, left, p.x < p.y); }
    }
    return vec2<f32>(s, s_tl + arc.x);
}

// Coverage of a dash pattern (dash, gap, phase) at arc length `s`. The period stretches or
// shrinks so a whole number of periods fills `total`, and the pattern meets itself at the seam.
fn dash_cov(s: f32, total: f32, d: vec3<f32>) -> f32 {
    let nominal = d.x + d.y;
    let k = max(total, 0.001) / (max(floor(total / nominal + 0.5), 1.0) * nominal);
    let period = nominal * k;
    let dash = d.x * k;
    let a = s + d.z * k - dash * 0.5;
    let m = a - period * floor(a / period + 0.5);
    return clamp(dash * 0.5 - abs(m) + 0.5, 0.0, 1.0);
}

// Analytic 1-quad coverage for styled text-decoration lines packed into `KIND_DASHED` (`uv.w > 0.5`).
// `uv` = [period, aux, phase, mode] in device px: mode 1 = dotted circles of diameter `thickness`,
// mode 2 = dashed bars (`aux` = dash length), mode 3 = sine wave (`aux` = peak amplitude).
// Strokes thinner than 1 px keep a 1 px AA footprint scaled by `thickness` (as `segment` does).
fn deco_line_cov(local: vec2<f32>, size: vec2<f32>, thickness: f32, uv: vec4<f32>) -> f32 {
    if (thickness <= 0.0 || size.x <= 0.0 || size.y <= 0.0) {
        return 0.0;
    }
    let hx = clamp(min(size.x, local.x + 0.5) - max(0.0, local.x - 0.5), 0.0, 1.0);
    if (hx <= 0.0) {
        return 0.0;
    }
    let period = max(uv.x, 1.0);
    let y_mid = local.y - size.y * 0.5;
    let hw = thickness * 0.5;
    let r = max(hw, 0.5);
    let weight = min(thickness, 1.0);
    if (uv.w < 1.5) {
        let u = local.x + uv.z;
        let dx = u - (floor(u / period) + 0.5) * period;
        let d = length(vec2<f32>(dx, y_mid)) - r;
        return clamp(0.5 - d, 0.0, 1.0) * weight * hx;
    }
    if (uv.w < 2.5) {
        let dash = clamp(uv.y, 0.0, period);
        let hy = clamp(min(hw, y_mid + 0.5) - max(-hw, y_mid - 0.5), 0.0, 1.0);
        if (dash >= period) {
            return hx * hy;
        }
        let a = local.x + uv.z - dash * 0.5;
        let m = a - period * floor(a / period + 0.5);
        let dh = dash * 0.5;
        let cx = clamp(min(dh, m + 0.5) - max(-dh, m - 0.5), 0.0, 1.0);
        return cx * hx * hy;
    }
    let amp = max(uv.y, 0.0);
    let half_p = period * 0.5;
    let quarter_p = period * 0.25;
    let k = 6.2831853 / period;
    let x = local.x + uv.z;
    var u = x - period * floor(x / period);
    var y = y_mid;
    if (u >= half_p) {
        u = u - half_p;
        y = -y;
    }
    if (u > quarter_p) {
        u = half_p - u;
    }
    let hm = quarter_p * 0.5;
    var t = 0.0;
    var best = u * u + y * y;
    let dy1 = amp * 0.70710678 - y;
    let d1 = (hm - u) * (hm - u) + dy1 * dy1;
    if (d1 < best) {
        best = d1;
        t = hm;
    }
    let dy2 = amp - y;
    let d2 = (quarter_p - u) * (quarter_p - u) + dy2 * dy2;
    if (d2 < best) {
        best = d2;
        t = quarter_p;
    }
    let dy3 = -amp * 0.70710678 - y;
    let d3 = (-hm - u) * (-hm - u) + dy3 * dy3;
    if (d3 < best) {
        t = -hm;
    }
    let s0 = sin(k * t);
    let c0 = cos(k * t);
    let f0 = amp * s0 - y;
    let fp0 = amp * k * c0;
    t = clamp(t - ((t - u) + f0 * fp0) / (1.0 + fp0 * fp0), -quarter_p, quarter_p);
    let s1 = sin(k * t);
    let c1 = cos(k * t);
    let f1 = amp * s1 - y;
    let fp1 = amp * k * c1;
    t = clamp(t - ((t - u) + f1 * fp1) / (1.0 + fp1 * fp1), -quarter_p, quarter_p);
    let dist = length(vec2<f32>(t - u, amp * sin(k * t) - y));
    return clamp(0.5 - (dist - r), 0.0, 1.0) * weight * hx;
}

// A border over its own background, as CSS paints one: the background runs under the border to
// the outer edge (`background-clip: border-box`) and the ring of `edge` draws over it. `d` and
// `inner_d` are the distances to the outer and inner edges. `opacity` is what the colours were
// already multiplied by, so `edge.a / opacity` is how much the border hides the fill. An opaque
// border all round a rounded box (`shrink`) pulls the fill in by half its width, as Chromium's
// bleed avoidance does, so no fill fringes the anti-aliased outer edge.
fn border_over(fill: vec4<f32>, edge: vec4<f32>, d: f32, inner_d: f32, soft: f32, bw: f32, opacity: f32, shrink: bool) -> vec4<f32> {
    let cov = clamp(0.5 - d / (soft * 2.0), 0.0, 1.0);
    let ring = max(cov - clamp(0.5 - inner_d / (soft * 2.0), 0.0, 1.0), 0.0);
    let hide = clamp(edge.a / clamp(opacity, 1e-6, 1.0), 0.0, 1.0);
    let under = clamp(0.5 - (d + select(0.0, bw * 0.5, shrink && hide > 0.999)) / (soft * 2.0), 0.0, 1.0);
    return edge * ring + fill * (under * (1.0 - hide * ring));
}

// How much of the pixel at `p` the box covers. Where the corner is square that's the exact
// area, as Chromium rasterises a rect; a rounded corner takes the distance estimate.
fn box_cov(p: vec2<f32>, half: vec2<f32>, radii: vec4<f32>) -> f32 {
    var r = radii.x;
    if (p.x > 0.0) {
        r = select(radii.y, radii.z, p.y > 0.0);
    } else {
        r = select(radii.x, radii.w, p.y > 0.0);
    }
    if (r == 0.0) {
        let e = clamp(min(half, p + vec2<f32>(0.5)) - max(-half, p - vec2<f32>(0.5)), vec2<f32>(0.0), vec2<f32>(1.0));
        return e.x * e.y;
    }
    return clamp(0.5 - sd_rounded(p, half, radii), 0.0, 1.0);
}

// A texel of a layer, clamped to [0, 1] when `clamp_unit` is set (`Blend::PlusLighter`), so
// bilinear filtering saturates each accumulated source texel before interpolation (as
// `layer_blur.wgsl` does before convolution).
fn layer_load(t: vec2<i32>, clamp_unit: bool) -> vec4<f32> {
    let c = textureLoad(images, t, 0);
    return select(c, clamp(c, vec4<f32>(0.0), vec4<f32>(1.0)), clamp_unit);
}

// A texel of a layer `size` pixels across; transparent outside it.
fn layer_texel(t: vec2<i32>, size: vec2<f32>, clamp_unit: bool) -> vec4<f32> {
    if (any(t < vec2<i32>(0)) || any(t >= vec2<i32>(size))) { return vec4<f32>(0.0); }
    return layer_load(t, clamp_unit);
}

// The kind of shape a fragment draws: the instance's, or, in a pipeline built for one kind (render/variant.rs
// `pinned_wgsl`), that kind, fixed when the shader compiles, so the compiler drops every other kind's code
// and a fragment no longer pays for shapes it isn't. -1 is the shader every kind can draw with.
fn eval_spatial(sid: u32, screen_win: vec2<f32>) -> vec3<f32> {
    var cur = min(sid, 255u);
    let sn0 = spatial.nodes[cur];
    let sp_off = sn0.offset;
    var spatial_a = sn0.opacity;
    if (!(spatial_a > 0.0)) {
        return vec3<f32>(sp_off, 0.0);
    }
    for (var depth = 0u; depth < 4u; depth = depth + 1u) {
        let sn = spatial.nodes[cur];
        if ((sn.sp_meta & 3u) != 0u || (sn.fade.x | sn.fade.y | sn.fade.z | sn.fade.w) != 0u) {
            spatial_a *= clip_alpha_stops(screen_win, sn.clip, sn.fade, g.flags.zw);
        } else if (sn.clip.z > sn.clip.x && sn.clip.w > sn.clip.y) {
            let hard = vec4<f32>(screen_win - sn.clip.xy, sn.clip.zw - screen_win);
            spatial_a *= clamp(hard.x + 0.5, 0.0, 1.0)
                * clamp(hard.y + 0.5, 0.0, 1.0)
                * clamp(hard.z + 0.5, 0.0, 1.0)
                * clamp(hard.w + 0.5, 0.0, 1.0);
        } else {
            return vec3<f32>(sp_off, 0.0);
        }
        if (!(spatial_a > 0.0)) {
            return vec3<f32>(sp_off, 0.0);
        }
        let parent = (sn.sp_meta >> 8u) & 0xFFu;
        if (parent == 0u) {
            break;
        }
        cur = parent;
    }
    return vec3<f32>(sp_off, spatial_a);
}

fn fragment_kind(i: Out) -> f32 {
    if (PINNED_KIND >= 0.0) { return PINNED_KIND; }
    return i.params.y;
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    if (PINNED_KIND == 0.0 || PINNED_KIND == 4.0) {
        if ((i.spatial_id & 0x100u) != 0u) {
            return i.fill;
        }
        if (PINNED_KIND == 4.0 && (i.spatial_id & 0x200u) != 0u) {
            let screen = (i.pos.xy + projection.xy) - i.border.xy;
            let t = clamp((screen.y - i.rect.y) / max(i.rect.w, 1.0), 0.0, 1.0);
            var raw = mix(i.fill, i.uv, t);
            if (dither_target_on(g.pad.y, projection.z)) {
                raw = dither_gradient(raw, i.fill, i.uv, screen - i.rect.xy, g.flags.x > 0.5);
            }
            return raw * i.border.z;
        }
    }
    if (fragment_kind(i) == 8.0) {
        // Filters consume unmasked source pixels. Decode the same packed clip as primitives
        // only here, on the completed layer, including the radius in word 3.
        let screen_win = i.pos.xy + projection.xy;
        var screen = screen_win;
        var spatial_a = 1.0;
        if (i.spatial_id != 0u) {
            let sp = eval_spatial(i.spatial_id, screen_win);
            spatial_a = sp.z;
            if (!(spatial_a > 0.0)) {
                return vec4<f32>(0.0);
            }
            screen = screen_win - sp.xy;
        }
        var p = screen - i.rect.xy;
        // Float intermediates accumulate One/One without saturation. Saturate each texel before
        // bilinear filtering and before applying this scope's opacity so resampling and nesting
        // preserve plus-lighter's bounded coverage.
        let layer_flags = u32(max(i.params.x, 0.0) + 0.5);
        let additive = (layer_flags & 1u) != 0u;
        var color: vec4<f32>;
        if (i.border.y != 0.0) {
            // Turned: sample the upright contents where this pixel turns back to, bilinearly,
            // with nothing outside the layer.
            let q = screen - i.border.zw;
            let c = cos(i.border.y);
            let s = sin(i.border.y);
            p = i.border.zw + vec2<f32>(c * q.x + s * q.y, c * q.y - s * q.x) - i.rect.xy;
            let local = p - vec2<f32>(0.5);
            let base = floor(local);
            let f = local - base;
            let t0 = vec2<i32>(base);
            color = mix(mix(layer_texel(t0, i.rect.zw, additive), layer_texel(t0 + vec2<i32>(1, 0), i.rect.zw, additive), f.x),
                        mix(layer_texel(t0 + vec2<i32>(0, 1), i.rect.zw, additive), layer_texel(t0 + vec2<i32>(1, 1), i.rect.zw, additive), f.x), f.y);
        } else if (any(p < vec2<f32>(0.0)) || any(p >= i.rect.zw)) {
            discard;
        } else if (i.uv.z > 0.0) {
            let local = p * i.uv.zw / i.rect.zw - vec2<f32>(0.5);
            let hi = max(vec2<i32>(i.uv.zw) - vec2<i32>(1), vec2<i32>(0));
            let base = floor(local);
            let f = local - base;
            let t0 = clamp(vec2<i32>(base), vec2<i32>(0), hi);
            let t1 = clamp(vec2<i32>(base) + vec2<i32>(1, 1), vec2<i32>(0), hi);
            color = mix(mix(layer_load(t0, additive), layer_load(vec2<i32>(t1.x, t0.y), additive), f.x),
                        mix(layer_load(vec2<i32>(t0.x, t1.y), additive), layer_load(t1, additive), f.x), f.y);
        } else {
            color = layer_load(vec2<i32>(floor(p)), additive);
        }
        let out_c = color * i.fill.a * clip_alpha_stops(screen, i.clip, i.fade, g.flags.zw) * hole_alpha(screen, i.radii) * spatial_a;
        if (dither_target_on(g.pad.y, projection.z)) {
            return dither_layer(out_c, layer_flags, screen - i.rect.xy, g.flags.x > 0.5);
        }
        return out_c;
    }
    let kind = fragment_kind(i);
    if (kind > 11.5) { discard; }
    // Fragment position is the rasterizer's exact pixel centre; interpolated `i.p` drifts by
    // subpixel ULPs on D3D12, turning exact 1.0 edge coverage into 1.0 - eps (which drops to
    // 1 - 1/2048 in Rgba16Float layer targets). Only rotated glyphs need interpolated `i.p`.
    let screen_win = i.pos.xy + projection.xy;
    var screen = screen_win;
    var spatial_a = 1.0;
    if (i.spatial_id != 0u) {
        let sp = eval_spatial(i.spatial_id, screen_win);
        spatial_a = sp.z;
        if (!(spatial_a > 0.0)) {
            return vec4<f32>(0.0);
        }
        screen = screen_win - sp.xy;
    }
    let half = i.rect.zw * 0.5;
    let center = i.rect.xy + half;
    let dither_on = dither_target_on(g.pad.y, projection.z);
    let dither_srgb = g.flags.x > 0.5;
    var col = vec4<f32>(0.0);
    if (kind < 0.5) {
        let slanted = i.uv.z == 0.0 && i.uv.w < 0.0;
        var d: f32;
        if (slanted) {
            d = sd_slanted(screen - center, half, i.radii, i.uv.x);
        } else {
            d = sd_rounded(screen - center, half, i.radii);
        }
        let soft = max(i.params.z, 0.5);
        let bw = i.params.x;
        if (bw > 0.0) {
            // Per-side widths (top, right, bottom, left) in `uv`, as CSS `border-bottom` and the
            // like; all zero is `bw` all round, a band window (runtime/bands.rs) has a negative
            // `uv.z`, and a slanted rect carries `[tan, 0, 0, -1]`.
            let w = i.uv;
            let sides = !slanted && w.z >= 0.0 && any(w != vec4<f32>(0.0));
            var inner_d = d + bw;
            if (sides) {
                let ih = max(half - vec2<f32>(w.y + w.w, w.x + w.z) * 0.5, vec2<f32>(0.0));
                let ic = center + vec2<f32>(w.w - w.y, w.x - w.z) * 0.5;
                let cut = vec4<f32>(max(w.x, w.w), max(w.x, w.y), max(w.z, w.y), max(w.z, w.w));
                inner_d = sd_rounded(screen - ic, ih, sign(i.radii) * max(abs(i.radii) - cut, vec4<f32>(0.0)));
            }
            col = border_over(i.fill, i.border, d, inner_d, soft, bw, i.params.w, !sides && (slanted || any(i.radii != vec4<f32>(0.0))));
        } else {
            col = i.fill * clamp(0.5 - d / (soft * 2.0), 0.0, 1.0);
        }
    } else if (kind < 1.5) {
        let sigma = max(i.params.z, 0.01);
        let radii = min(abs(select(i.radii, i.radii.xxxx, i.uv.z > 0.0)), vec4<f32>(min(half.x, half.y)));
        col = i.fill * shadow(screen - center, half, sigma, radii);
        // A shadow under a native system material leaves its interior clear: `uv` holds the
        // hole relative to this rect and `radii.w` its corner radius.
        if (i.uv.z > 0.0) {
            let hole = i.uv.zw * 0.5;
            col = col * clamp(0.5 + sd_rounded(screen - (i.rect.xy + i.uv.xy + hole), hole, vec4<f32>(i.radii.w)), 0.0, 1.0);
        }
        if (dither_on && i.params.z > 0.5) {
            col = dither_alpha(col, screen - i.rect.xy);
        }
    } else if (kind > 6.5) {
        let d = sd_rounded(screen - center, half, i.radii);
        if (kind > 10.5) {
            // Radial (`uv.z > 0`), conic (`uv.z < 0`) or angled linear (`uv.z == 0`, `uv.w` = slant
            // tangent) gradient stop segment from `fill` at t0 (`params.x`) to `border` at t1
            // (`params.w`); `+ 2.0` marks an open interior stop boundary so adjacent segments
            // partition the quad without overlap.
            var gd = d;
            if (i.uv.z == 0.0 && i.uv.w != 0.0) {
                gd = sd_slanted(screen - center, half, i.radii, i.uv.w);
            }
            let soft = max(i.params.z, 0.5);
            let cov = clamp(0.5 - gd / (soft * 2.0), 0.0, 1.0);
            let t0_raw = i.params.x;
            let t1_raw = i.params.w;
            let lower_open = t0_raw >= 1.5;
            let upper_open = t1_raw >= 1.5;
            let t0 = select(t0_raw, t0_raw - 2.0, lower_open);
            let t1 = select(t1_raw, t1_raw - 2.0, upper_open);
            var t: f32;
            if (i.uv.z > 0.0) {
                t = length((screen - i.rect.xy - i.uv.xy) / i.uv.zw);
            } else if (i.uv.z < 0.0) {
                let q = screen - i.rect.xy - i.uv.xy;
                // Handle q.y == 0 explicitly so fast-math Metal atan2(q.x, -0.0) never flips sign.
                let horiz = select(1.57079633, -1.57079633, q.x < 0.0);
                let raw_a = select(atan2(q.x, -q.y), select(horiz, 0.0, q.x == 0.0), q.y == 0.0);
                let a = raw_a - i.uv.w;
                let turn = a * 0.159154943;
                t = turn - floor(turn);
            } else {
                t = 0.5 + dot(screen - center, i.uv.xy);
            }
            if ((lower_open && t < t0) || (upper_open && t >= t1)) {
                col = vec4<f32>(0.0);
            } else {
                let u = select(clamp((t - t0) / (t1 - t0), 0.0, 1.0), select(0.0, 1.0, t >= t0), t1 <= t0 + 1e-6);
                var raw = mix(i.fill, i.border, u);
                if (dither_on) {
                    raw = dither_gradient(raw, i.fill, i.border, screen - i.rect.xy, dither_srgb);
                }
                col = raw * cov;
            }
        } else if (kind > 9.5) {
            if (i.uv.w > 0.5) {
                // Analytic 1-quad text decoration line (`uv` = [period, aux, phase, mode]).
                col = i.fill * deco_line_cov(screen - i.rect.xy, i.rect.zw, i.params.x, i.uv);
            } else {
                // Dashed border: kind 0's ring, colour running from `fill` (top) to `border`
                // (bottom), masked by the dash pattern in `uv.xyz` along the ring's centre line.
                let soft = max(i.params.z, 0.5);
                let bw = i.params.x;
                let ring = clamp(0.5 - d / (soft * 2.0), 0.0, 1.0) - clamp(0.5 - (d + bw) / (soft * 2.0), 0.0, 1.0);
                let t = clamp((screen.y - i.rect.y) / max(i.rect.w, 1.0), 0.0, 1.0);
                let arc = ring_arc(screen - i.rect.xy, i.rect.zw, i.radii, bw);
                var raw = mix(i.fill, i.border, t);
                if (dither_on) {
                    raw = dither_gradient(raw, i.fill, i.border, screen - i.rect.xy, dither_srgb);
                }
                col = raw * (ring * dash_cov(arc.x, arc.y, i.uv.xyz));
            }
        } else {
            // Image (kind 7): params.z bitmask: 1=premul, 2=tint, 4=nearest, 8=Display P3, 16=linear UNORM, 32=BT.2020, 64=invert, 128=opaque.
            let flags = u32(max(i.params.z, 0.0) + 0.5);
            let premultiplied = (flags & 1u) != 0u;
            let tinted = (flags & 2u) != 0u;
            let nearest = (flags & 4u) != 0u;
            let display_p3 = (flags & 8u) != 0u;
            let linear = (flags & 16u) != 0u;
            let bt2020 = (flags & 32u) != 0u;
            let invert = (flags & 64u) != 0u;
            let opaque = (flags & 128u) != 0u;
            let gamut = select(select(0u, 1u, display_p3), 2u, bt2020);
            let srgb_blend = g.flags.x > 0.5;
            let hw_bilinear = tinted || (premultiplied && !srgb_blend);
            let wrap = u32(max(i.params.w, 0.0) + 0.5);
            let lo = vec2<i32>(i.uv.xy);
            let hi = max(lo + vec2<i32>(i.uv.zw) - vec2<i32>(1), lo);
            var c: vec4<f32>;
            if (wrap <= 1u || (i.border.z > 0.0 && i.border.w > 0.0)) {
                let dim = hi - lo + vec2<i32>(1);
                var uv_pos: vec2<f32>;
                if (wrap <= 1u) {
                    uv_pos = (screen - i.rect.xy) * i.uv.zw / i.rect.zw;
                } else {
                    uv_pos = (screen - i.border.xy) * i.uv.zw / i.border.zw;
                    if (wrap == 2u) {
                        uv_pos = clamp(uv_pos, vec2<f32>(-1.0), vec2<f32>(dim) + vec2<f32>(1.0));
                    } else {
                        let period = vec2<f32>(dim) * select(1.0, 2.0, wrap == 4u);
                        if (abs(uv_pos.x) > 1048576.0) { uv_pos.x = uv_pos.x - period.x * floor(uv_pos.x / period.x); }
                        if (abs(uv_pos.y) > 1048576.0) { uv_pos.y = uv_pos.y - period.y * floor(uv_pos.y / period.y); }
                    }
                }
                if (nearest) {
                    let b = vec2<i32>(floor(uv_pos));
                    let t = lo + vec2<i32>(wrap_texel(b.x, dim.x, wrap), wrap_texel(b.y, dim.y, wrap));
                    if (tinted) {
                        c = vec4<f32>(0.0, 0.0, 0.0, textureLoad(images, t, 0).a);
                    } else {
                        c = image_texel(t, premultiplied, gamut, linear);
                    }
                } else if (wrap < 3u && hw_bilinear) {
                    c = image_sample_clamped(uv_pos, lo, hi, false);
                } else {
                    var tapped = false;
                    if (wrap < 3u && srgb_blend && gamut == 0u && !linear && g.pad.x > 0.5 && (opaque || !premultiplied)) {
                        c = image_sample_clamped(uv_pos, lo, hi, true);
                        tapped = opaque || c.a >= 1.0;
                    }
                    if (!tapped) {
                        // Bilinear in the frame's blend space, clamped/wrapped to the slot's own texels.
                        let local = uv_pos - vec2<f32>(0.5);
                        let base = floor(local);
                        let f = local - base;
                        let b = vec2<i32>(base);
                        let tx0 = lo.x + wrap_texel(b.x, dim.x, wrap);
                        let ty0 = lo.y + wrap_texel(b.y, dim.y, wrap);
                        let tx1 = lo.x + wrap_texel(b.x + 1, dim.x, wrap);
                        let ty1 = lo.y + wrap_texel(b.y + 1, dim.y, wrap);
                        if (hw_bilinear && tx1 == tx0 + 1 && ty1 == ty0 + 1) {
                            // Tile interior: one hardware bilinear tap stays strictly within [lo, hi].
                            let inner_uv = vec2<f32>(f32(tx0 - lo.x), f32(ty0 - lo.y)) + vec2<f32>(0.5) + f;
                            c = image_sample_clamped(inner_uv, lo, hi, false);
                        } else if (tinted) {
                            // Tinted images consume only alpha; skip RGB sRGB/gamut work on wrap seams.
                            let a0 = mix(textureLoad(images, vec2<i32>(tx0, ty0), 0).a, textureLoad(images, vec2<i32>(tx1, ty0), 0).a, f.x);
                            let a1 = mix(textureLoad(images, vec2<i32>(tx0, ty1), 0).a, textureLoad(images, vec2<i32>(tx1, ty1), 0).a, f.x);
                            c = vec4<f32>(0.0, 0.0, 0.0, mix(a0, a1, f.y));
                        } else {
                            c = mix(mix(image_texel(vec2<i32>(tx0, ty0), premultiplied, gamut, linear), image_texel(vec2<i32>(tx1, ty0), premultiplied, gamut, linear), f.x),
                                    mix(image_texel(vec2<i32>(tx0, ty1), premultiplied, gamut, linear), image_texel(vec2<i32>(tx1, ty1), premultiplied, gamut, linear), f.x), f.y);
                        }
                    }
                }
            } else {
                c = vec4<f32>(0.0);
            }
            if (gamut != 0u && !tinted && !srgb_blend) {
                c = vec4<f32>(select(p3_to_srgb_linear(c.rgb), bt2020_to_srgb_linear(c.rgb), gamut == 2u), c.a);
            }
            if (invert && !tinted) {
                if (srgb_blend) {
                    c = vec4<f32>(max(vec3<f32>(c.a) - c.rgb, vec3<f32>(0.0)), c.a);
                } else if (c.a > 0.0) {
                    let straight = clamp(c.rgb / c.a, vec3<f32>(0.0), vec3<f32>(1.0));
                    let inv_srgb = vec3<f32>(1.0) - srgb_encode(straight);
                    let inv_lin = select(
                        pow((inv_srgb + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4)),
                        inv_srgb / 12.92,
                        inv_srgb <= vec3<f32>(0.04045),
                    );
                    c = vec4<f32>(inv_lin * c.a, c.a);
                }
            }
            let cov = clamp(0.5 - d, 0.0, 1.0);
            if (tinted) {
                col = i.fill * (c.a * cov);
            } else {
                col = c * (i.fill.a * cov);
            }
        }
    } else if (kind > 4.5 && kind < 5.5) {
        col = i.fill * segment(screen, i.radii.xy, i.radii.zw, i.params.x, i.params.z > 0.5);
    } else if (kind > 5.5 && kind < 6.5) {
        col = i.fill * triangle(screen, i.radii.xy, i.radii.zw, i.uv.xy, u32(i.params.x + 0.5));
    } else if (kind > 2.5) {
        if (kind < 3.5) {
            // Inset shadow: the element's shape minus a blurred copy of it shrunk by the spread
            // and moved by the offset. Square corners take exact pixel areas, so a hairline
            // ring's corner pixel is as dark as Chromium draws it.
            let spread = i.params.x;
            let ih = max(half - vec2<f32>(spread), vec2<f32>(0.0));
            let q = screen - center - i.uv.xy;
            var lit: f32;
            if (i.params.z < 0.3) {
                lit = box_cov(q, ih, sign(i.radii) * max(abs(i.radii) - vec4<f32>(spread), vec4<f32>(0.0)));
            } else {
                let radii = max(min(abs(i.radii) - vec4<f32>(spread), vec4<f32>(min(ih.x, ih.y))), vec4<f32>(0.0));
                lit = shadow(q, ih, i.params.z, radii);
            }
            col = i.fill * box_cov(screen - center, half, i.radii) * (1.0 - clamp(lit, 0.0, 1.0));
            if (dither_on && i.params.z >= 0.3) {
                col = dither_alpha(col, screen - i.rect.xy);
            }
        } else {
            // With a border width, kind 0 whose ring runs from `border` (top) to `uv` (bottom).
            let d = sd_rounded(screen - center, half, i.radii);
            let t = clamp((screen.y - i.rect.y) / max(i.rect.w, 1.0), 0.0, 1.0);
            let soft = max(i.params.z, 0.5);
            let bw = i.params.x;
            if (bw > 0.0) {
                var edge_col = mix(i.border, i.uv, t);
                if (dither_on) {
                    edge_col = dither_gradient(edge_col, i.border, i.uv, screen - i.rect.xy, dither_srgb);
                }
                col = border_over(i.fill, edge_col, d, d + bw, soft, bw, i.params.w, any(i.radii != vec4<f32>(0.0)));
            } else {
                var raw = mix(i.fill, i.uv, t);
                if (dither_on) {
                    raw = dither_gradient(raw, i.fill, i.uv, screen - i.rect.xy, dither_srgb);
                }
                col = raw * clamp(0.5 - d / (soft * 2.0), 0.0, 1.0);
            }
        }
    } else {
        let rotated = i.params.x != 0.0;
        var cov: f32;
        if i.uv.z > 0.0 || rotated {
            // Flying text keeps the original atlas footprint while its quad scales uniformly.
            // A turned icon samples at its unturned point, filtered: no texel lines up with a pixel.
            let p = select(screen, i.p, rotated);
            let span = select(i.rect.zw, i.uv.zw, i.uv.z > 0.0);
            let local = (p - i.rect.xy) * span / i.rect.zw - vec2<f32>(0.5);
            let uv = vec2<i32>(i.uv.xy + floor(local));
            let f = fract(local);
            cov = mix(mix(textureLoad(atlas, uv, 0).r, textureLoad(atlas, uv + vec2<i32>(1, 0), 0).r, f.x),
                      mix(textureLoad(atlas, uv + vec2<i32>(0, 1), 0).r, textureLoad(atlas, uv + vec2<i32>(1, 1), 0).r, f.x), f.y);
        } else {
            let texel = vec2<i32>(i.uv.xy + floor(screen - i.rect.xy));
            cov = textureLoad(atlas, texel, 0).r;
        }
        if (i.params.w < 0.0) {
            // An atlas fill (render/fill.rs): the coverage rounded to the R8 target's levels here,
            // ties to even, so the target stores it exactly. A GPU's own float-to-unorm rounding
            // differs between vendors; this is the rounding the CPU's fill uses (fill_texel).
            col = vec4<f32>(round(cov * 255.0) / 255.0);
        } else {
            col = i.fill * pow(cov, i.params.w);
        }
    }
    let source = col * clip_alpha_stops(screen, i.clip, i.fade, g.flags.zw) * spatial_a;
    // On a direct byte surface cpu_boot::blend converts the source *after* mask gamma,
    // colour, shape coverage and clipping. The mask texel itself isn't the blend source.
    let flat_fill = kind == 0.0 && i.params.x == 0.0 && i.fill.a > 0.0 && i.fill.a < 1.0;
    let gray_mask = kind == 2.0 && i.radii.w == 0.0 && i.radii.x == 0.0 && i.params.x == 0.0 && i.uv.z == 0.0 && i.params.w >= 0.0;
    // Keep float layers, dual-source, outline/filtered glyphs and atlas population unchanged.
    if (g.flags.y > 0.5 && projection.z == 0.0 && (flat_fill || gray_mask)) {
        return round(clamp(source, vec4<f32>(0.0), vec4<f32>(1.0)) * 255.0) / 255.0;
    }
    return source;
}
