// Surface buffer: for every pixel, the topmost primitive's own signed distance, outward gradient, top z and id.
// Painter's order, no blending: the last primitive drawn over a pixel owns it.

@group(0) @binding(0) var<uniform> F: Frame;
@group(0) @binding(1) var<storage, read> prims: array<Prim>;
@group(0) @binding(2) var<storage, read> poly_edges: array<vec4<f32>>;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) idx: u32,
};

@vertex
fn vs(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> VOut {
    let pr = prims[ii];
    let corner = vec2<f32>(f32(vi & 1u), f32(vi >> 1u));
    let p = pr.rect.xy - vec2<f32>(1.0) + corner * (pr.rect.zw + vec2<f32>(2.0));
    var o: VOut;
    o.pos = vec4<f32>(p.x / F.sf.x * 2.0 - 1.0, 1.0 - p.y / F.sf.y * 2.0, 0.0, 1.0);
    o.idx = ii;
    return o;
}

struct GOut {
    @location(0) g: vec4<f32>,
    @location(1) id: u32,
};

// Returns `(signed_distance, sign, best_vx, best_vy)` for an `F_POLY` primitive.
fn sd_poly_eval(pr: Prim, p: vec2<f32>) -> vec4<f32> {
    let rng = poly_range(pr, F.ext.w);
    if (rng.y == 0u) {
        return vec4<f32>(1e4, 1.0, 0.0, 0.0);
    }
    var acc = vec4<f32>(1e20, 1.0, 0.0, 0.0);
    for (var k = 0u; k < rng.y; k = k + 1u) {
        acc = poly_edge_step(p, poly_edges[rng.x + k], acc);
    }
    return vec4<f32>(acc.y * sqrt(acc.x), acc.y, acc.z, acc.w);
}

@fragment
fn fs(i: VOut) -> GOut {
    let pr = prims[i.idx];
    let fl = flags_of(pr);
    if ((fl & F_HINT) != 0u) {
        discard;
    }
    let half = pr.rect.zw * 0.5;
    // Fragment position is the rasterizer's exact pixel centre; interpolated `p` drifts by
    // subpixel ULPs on D3D12, discarding outer-edge pixels that sit on the exact `d == 0.5` cut.
    let q = i.pos.xy - (pr.rect.xy + half);
    var d = 1e4;
    var g = vec2<f32>(0.0);
    if ((fl & (F_POLY | F_RING)) == 0u) {
        d = sd_rrect(q, half, pr.radii);
        if (d > 0.5) {
            discard;
        }
        let e = 0.5;
        let gx = sd_rrect(q + vec2<f32>(e, 0.0), half, pr.radii) - sd_rrect(q - vec2<f32>(e, 0.0), half, pr.radii);
        let gy = sd_rrect(q + vec2<f32>(0.0, e), half, pr.radii) - sd_rrect(q - vec2<f32>(0.0, e), half, pr.radii);
        g = vec2<f32>(gx, gy);
        let gl = length(g);
        g = select(vec2<f32>(0.0), g / gl, gl > 1e-5);
    } else if ((fl & F_POLY) != 0u) {
        let pg = sd_poly_eval(pr, i.pos.xy);
        d = pg.x;
        if (d > 0.5) {
            discard;
        }
        let dist = abs(d);
        if (dist > 1e-4) {
            g = pg.zw * (pg.y / dist);
        } else {
            let e = 0.5;
            let gx = sd_poly_eval(pr, i.pos.xy + vec2<f32>(e, 0.0)).x - sd_poly_eval(pr, i.pos.xy - vec2<f32>(e, 0.0)).x;
            let gy = sd_poly_eval(pr, i.pos.xy + vec2<f32>(0.0, e)).x - sd_poly_eval(pr, i.pos.xy - vec2<f32>(0.0, e)).x;
            let gv = vec2<f32>(gx, gy);
            let gl = length(gv);
            g = select(vec2<f32>(0.0), gv / max(gl, 1e-5), gl > 1e-5);
        }
    } else {
        d = sd_ring(q, pr.radii.x, pr.radii.y);
        if (d > 0.5) {
            discard;
        }
        let r = length(q);
        let mid = 0.5 * (pr.radii.x + pr.radii.y);
        let sg = select(-1.0, 1.0, r >= mid);
        g = select(vec2<f32>(0.0), q * (sg / max(r, 1e-5)), r > 1e-5);
    }
    var o: GOut;
    o.g = vec4<f32>(d, g, pr.z.y);
    o.id = i.idx + 1u;
    return o;
}
