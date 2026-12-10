// Experimental banded 2-stop linear gradient triangle shader (research gate only).
// Prepended with `rune::render::CLIP_WGSL` at pipeline creation so `clip_alpha_stops`
// matches Rune's production uber shader verbatim.
//
// 128-byte `Instance` ABI (unchanged 8 x vec4 layout):
//   @location(0) rect:   device AABB `[x0, y0, w, h]`
//   @location(1) radii:  `[A.x, A.y, B.x, B.y]`
//   @location(2) fill:   premultiplied `c0` (or solid fill when mode bit 3 == 0)
//   @location(3) border: premultiplied `c1`
//   @location(4) params: `[encoded_flags_and_bands, 6.0, axis_delta.x, axis_delta.y]`
//   @location(5) uv:     `[C.x, C.y, axis_start.x, axis_start.y]`
//   @location(6) clip:   `[x0, y0, x1, y1]`
//   @location(7) fade:   packed soft-fade / rounded-clip words (4 x u32)
//
// `params.x` exact integer bit layout (<= 16,447, lossless in IEEE-754 f32):
//   bits 0..3  (0x07u): AA boundary-edge mask (`a->b`, `b->c`, `c->a`)
//   bit  3     (0x08u): 0 = legacy solid triangle (`fill`), 1 = experimental 2-stop gradient
//   bit  4     (0x10u): 1 = clamp `t < 0` to `c0` and `t > 1` to `c1` (ungated out-of-range probe)
//   bit  5     (0x20u): 1 = continuous control `u = clamp(t, 0, 1)` (interior counterexample)
//   bits 6..15 (>> 6u): band count `1..=256`

struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var<uniform> projection: vec4<f32>;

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
    @location(0) @interpolate(flat) radii: vec4<f32>,
    @location(1) @interpolate(flat) fill: vec4<f32>,
    @location(2) @interpolate(flat) border: vec4<f32>,
    @location(3) @interpolate(flat) params: vec4<f32>,
    @location(4) @interpolate(flat) uv: vec4<f32>,
    @location(5) @interpolate(flat) clip: vec4<f32>,
    @location(6) @interpolate(flat) fade: vec4<u32>,
};

@vertex
fn vs(i: In) -> Out {
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    // Matches `shader.wgsl::base_vs` for `KIND_TRIANGLE` (`kind == 6.0` -> `grow = 1.0`).
    var lo = i.rect.xy - vec2<f32>(1.0);
    let size = i.rect.zw + vec2<f32>(2.0);
    var hi = lo + size;
    let clip_finite = all((bitcast<vec4<u32>>(i.clip) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
    let quad_finite = all((bitcast<vec4<u32>>(vec4<f32>(lo, hi)) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
    if (clip_finite && quad_finite) {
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
    let screen = select(lo, hi, corner > vec2<f32>(0.5));
    var o: Out;
    let size_px = select(g.viewport, projection.zw, projection.z > 0.0);
    let local = screen - projection.xy;
    o.pos = vec4<f32>(local.x / size_px.x * 2.0 - 1.0, 1.0 - local.y / size_px.y * 2.0, 0.0, 1.0);
    o.radii = i.radii;
    o.fill = i.fill;
    o.border = i.border;
    o.params = i.params;
    o.uv = i.uv;
    o.clip = i.clip;
    o.fade = i.fade;
    return o;
}

// Signed distance from p to the edge a->b, positive on the side `c` lies on (`shader.wgsl`).
fn edge(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>, c: vec2<f32>) -> f32 {
    let e = b - a;
    let l = max(length(e), 1e-6);
    let n = vec2<f32>(-e.y, e.x) / l;
    let s = select(-1.0, 1.0, dot(c - a, n) >= 0.0);
    return dot(p - a, n) * s;
}

// Canonical shared-edge ownership matching `shader.wgsl::owns` verbatim.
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

// Antialiased boundary edge coverage matching `shader.wgsl::soft` verbatim.
fn soft(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>, c: vec2<f32>) -> f32 {
    let d = edge(p, a, b, c);
    let e = b - a;
    let t = dot(p - a, e) / max(dot(e, e), 1e-6);
    if (t < 0.0 || t > 1.0) {
        return select(0.0, 1.0, d >= 0.0);
    }
    return clamp(d + 0.5, 0.0, 1.0);
}

// Triangle coverage matching `shader.wgsl::triangle` verbatim.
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

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    // Exact rasterizer pixel centre (no interpolated `p` drift).
    let screen = i.pos.xy + projection.xy;
    let packed = u32(max(i.params.x, 0.0) + 0.5);
    let aa = packed & 7u;
    let cov = triangle(screen, i.radii.xy, i.radii.zw, i.uv.xy, aa);
    var fill_col = i.fill;
    if ((packed & 8u) != 0u) {
        let d = i.params.zw;
        let len_sq = d.x * d.x + d.y * d.y;
        let rel = screen - i.uv.zw;
        let t = (rel.x * d.x + rel.y * d.y) * (1.0 / len_sq);
        let c0 = i.fill;
        let c1 = i.border;
        var u: f32;
        if ((packed & 32u) != 0u) {
            // Continuous control mode (Section 3 interior counterexample).
            u = clamp(t, 0.0, 1.0);
        } else if ((packed & 16u) != 0u && t < 0.0) {
            u = 0.0;
        } else if ((packed & 16u) != 0u && t > 1.0) {
            u = 1.0;
        } else {
            let bands = max(packed >> 6u, 1u);
            let bands_f = f32(bands);
            let scaled = t * bands_f;
            // Match `owns()` lexicographic tie-breaking on exact cut lines.
            let higher_owns_tie = (d.y > 0.0) || (d.y == 0.0 && d.x < 0.0);
            let raw_idx = select(ceil(scaled) - 1.0, floor(scaled), higher_owns_tie);
            let idx = u32(clamp(raw_idx, 0.0, bands_f - 1.0));
            // Exact legacy CPU cut midpoint `(cuts[idx] + cuts[idx + 1]) * 0.5`.
            let lo = f32(idx) / bands_f;
            let hi = f32(idx + 1u) / bands_f;
            u = (lo + hi) * 0.5;
        }
        // Explicit premultiplied interpolation matching `gradient.rs::sample_premul`.
        fill_col = vec4<f32>(
            c0.x + (c1.x - c0.x) * u,
            c0.y + (c1.y - c0.y) * u,
            c0.z + (c1.z - c0.z) * u,
            c0.w + (c1.w - c0.w) * u,
        );
        if (fill_col.w <= 0.0005) {
            fill_col = vec4<f32>(0.0);
        }
    }
    let col = fill_col * cov;
    return col * clip_alpha_stops(screen, i.clip, i.fade, g.flags.zw);
}