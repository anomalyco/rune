// Scene distance field at field resolution, straight from the analytic primitives (exact, no jump flood):
//   x: union signed distance to occluders (device px), y/z: bottom/top z of the nearest occluder,
//   w: distance to emitters (and GI hints), for radiance-cascade sphere tracing alongside x.
// Distances are clamped to CLAMP (no tracer steps further), so each 16×16 tile streams primitives in
// batches of MAX_LOCAL (one candidate per invocation), culling bounds within CLAMP into workgroup memory
// and folding each batch into the running per-texel minima. Because each batch inspects at most MAX_LOCAL
// primitives, `local_ids` can never overflow and no primitive is dropped.

const CLAMP: f32 = 256.0;
const MAX_LOCAL: u32 = 256u;

@group(0) @binding(0) var<uniform> F: Frame;
@group(0) @binding(1) var<storage, read> prims: array<Prim>;
@group(0) @binding(2) var out_field: texture_storage_2d<rgba16float, write>;
@group(0) @binding(3) var<storage, read> poly_edges: array<vec4<f32>>;

fn sd_poly(pr: Prim, p: vec2<f32>) -> f32 {
    let rng = poly_range(pr, F.ext.w);
    if (rng.y == 0u) {
        return 1e4;
    }
    var acc = vec4<f32>(1e20, 1.0, 0.0, 0.0);
    for (var k = 0u; k < rng.y; k = k + 1u) {
        acc = poly_edge_step(p, poly_edges[rng.x + k], acc);
    }
    return acc.y * sqrt(acc.x);
}

var<workgroup> local_ids: array<u32, MAX_LOCAL>;
var<workgroup> local_n: atomic<u32>;

@compute @workgroup_size(16, 16)
fn main(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(local_invocation_index) li: u32, @builtin(workgroup_id) wid: vec3<u32>) {
    // Tile bounds in device px.
    let lo = vec2<f32>(wid.xy * 16u) / F.gs.z;
    let hi = vec2<f32>(wid.xy * 16u + 16u) / F.gs.z;
    let tc = (lo + hi) * 0.5;
    let th = (hi - lo) * 0.5;
    let fs = vec2<u32>(F.sf.zw);
    let in_bounds = gid.x < fs.x && gid.y < fs.y;
    let p = (vec2<f32>(gid.xy) + 0.5) / F.gs.z;

    var best = CLAMP;
    var best_i = 0xffffffffu;
    var bot = 0.0;
    var top = 0.0;
    var gi = CLAMP;

    let n = F.counts.x;
    var base = 0u;
    loop {
        if (base >= n) {
            break;
        }
        if (li == 0u) {
            atomicStore(&local_n, 0u);
        }
        workgroupBarrier();
        let i = base + li;
        if (i < n) {
            let pr = prims[i];
            if ((flags_of(pr) & (F_OCC | F_EMIT | F_HINT)) != 0u) {
                let half = pr.rect.zw * 0.5;
                let c = pr.rect.xy + half;
                let gap = max(abs(c - tc) - half - th, vec2<f32>(0.0));
                if (length(gap) < CLAMP) {
                    let k = atomicAdd(&local_n, 1u);
                    if (k < MAX_LOCAL) {
                        local_ids[k] = i;
                    }
                }
            }
        }
        workgroupBarrier();
        // Keep painter's order deterministic regardless of which thread appended first: the min is
        // order-free, and ties pick the lowest global primitive index across all batches.
        let count = min(atomicLoad(&local_n), MAX_LOCAL);
        if (in_bounds) {
            for (var k = 0u; k < count; k = k + 1u) {
                let id = local_ids[k];
                let pr = prims[id];
                let half = pr.rect.zw * 0.5;
                let c = pr.rect.xy + half;
                let q0 = abs(p - c) - half;
                let bd = min(max(q0.x, q0.y), 0.0) + length(max(q0, vec2<f32>(0.0)));
                if (bd > best && bd > gi) {
                    continue;
                }
                let fl = flags_of(pr);
                var d: f32;
                if ((fl & (F_POLY | F_RING)) == 0u) {
                    d = sd_rrect(p - c, half, pr.radii);
                } else if ((fl & F_POLY) != 0u) {
                    d = sd_poly(pr, p);
                } else {
                    d = sd_ring(p - c, pr.radii.x, pr.radii.y);
                }
                if ((fl & (F_EMIT | F_HINT)) != 0u) {
                    gi = min(gi, d);
                }
                if ((fl & F_OCC) != 0u && (d < best || (d == best && id < best_i))) {
                    best = d;
                    best_i = id;
                    bot = pr.z.x;
                    top = pr.z.y;
                }
            }
        }
        workgroupBarrier();
        if (n - base <= MAX_LOCAL) {
            break;
        }
        base = base + MAX_LOCAL;
    }

    if (in_bounds) {
        textureStore(out_field, gid.xy, vec4<f32>(best, bot, top, gi));
    }
}
