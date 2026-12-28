//! CPU references for the soft-shadow pass.
//!
//! - [`estimate`]: the shader's penumbra estimator over the *exact* analytic field (no half-res texture), so a GPU
//!   texel can be checked against the same maths without quantisation.
//! - [`ground_truth`]: brute force. Many rays from the receiver to points spread over the spherical source's disc,
//!   each sphere traced against the exact 3D distance to every slab; visibility is the unblocked share.

#![forbid(unsafe_code)]

use crate::{FLAG_OCCLUDER, FLAG_POLYGON, FLAG_RING, Light, PolygonBuffer, Prim};

static EMPTY_POLYGONS: PolygonBuffer = PolygonBuffer::new();

const CONTINUOUS_K: f32 = 1.528_664_8;

fn sd_continuous(p: [f32; 2], half: [f32; 2], r: f32) -> f32 {
    let e = CONTINUOUS_K * r;
    let q = [half[0] - p[0].abs(), half[1] - p[1].abs()];
    let v = [e - q[0], e - q[1]];
    if v[0] <= 0.0 || v[1] <= 0.0 {
        return (-q[0]).max(-q[1]);
    }
    let u = v[1].atan2(v[0]) * (4.0 / std::f32::consts::PI) - 1.0;
    let u2 = u * u;
    (v[0] * v[0] + v[1] * v[1]).sqrt() - e * (1.146_022_9 + u2 * (-0.375_731_61 + u2 * (0.307_966_09 - 0.077_243_54 * u2)))
}

fn sd_rrect(p: [f32; 2], half: [f32; 2], radii: [f32; 4]) -> f32 {
    let r = if p[0] > 0.0 {
        if p[1] > 0.0 { radii[2] } else { radii[1] }
    } else if p[1] > 0.0 {
        radii[3]
    } else {
        radii[0]
    };
    let m = half[0].min(half[1]);
    if r < 0.0 {
        return sd_continuous(p, half, (-r).min(m));
    }
    let r = r.min(m);
    let q = [p[0].abs() - half[0] + r, p[1].abs() - half[1] + r];
    q[0].max(q[1]).min(0.0) + (q[0].max(0.0).hypot(q[1].max(0.0))) - r
}

fn sd_ring(q: [f32; 2], outer_r: f32, inner_r: f32) -> f32 {
    if outer_r <= inner_r || outer_r <= 0.0 {
        return 1e4;
    }
    let r = q[0].hypot(q[1]);
    (r - outer_r).max(inner_r - r)
}

fn prim_sd(pr: &Prim, edges: &[[f32; 4]], p: [f32; 2]) -> f32 {
    let fl = pr.flags();
    if fl & FLAG_POLYGON != 0 {
        return crate::poly::sd_polygon_edges(edges, pr.radii[0], pr.radii[1], p);
    }
    let half = [pr.rect[2] * 0.5, pr.rect[3] * 0.5];
    let q = [p[0] - pr.rect[0] - half[0], p[1] - pr.rect[1] - half[1]];
    if fl & FLAG_RING != 0 {
        return sd_ring(q, pr.radii[0], pr.radii[1]);
    }
    sd_rrect(q, half, pr.radii)
}

/// The field texel the shader builds: union 2D distance and the nearest occluder's z range.
pub fn field(prims: &[Prim], p: [f32; 2]) -> [f32; 3] {
    field_with_polygons(prims, &EMPTY_POLYGONS, p)
}

/// Like [`field`], resolving [`FLAG_POLYGON`] primitives against `polygons`.
pub fn field_with_polygons(prims: &[Prim], polygons: &PolygonBuffer, p: [f32; 2]) -> [f32; 3] {
    let edges = polygons.edges();
    let mut best = [1e4, 0.0, 0.0];
    for pr in prims.iter().filter(|p| p.flags() & FLAG_OCCLUDER != 0) {
        let d = prim_sd(pr, edges, p);
        if d < best[0] {
            best = [d, pr.z[0], pr.z[1]];
        }
    }
    best
}

fn slab(f: [f32; 3], z: f32) -> f32 {
    let dz = (z - f[2]).max(f[1] - z);
    let a = [f[0], dz];
    a[0].max(0.0).hypot(a[1].max(0.0)) + a[0].max(a[1]).min(0.0)
}

/// Exact 3D distance to the union of slabs.
pub fn scene_sd(prims: &[Prim], q: [f32; 3]) -> f32 {
    scene_sd_with_polygons(prims, &EMPTY_POLYGONS, q)
}

/// Like [`scene_sd`], resolving [`FLAG_POLYGON`] primitives against `polygons`.
pub fn scene_sd_with_polygons(prims: &[Prim], polygons: &PolygonBuffer, q: [f32; 3]) -> f32 {
    let edges = polygons.edges();
    prims
        .iter()
        .filter(|p| p.flags() & FLAG_OCCLUDER != 0)
        .map(|pr| slab([prim_sd(pr, edges, [q[0], q[1]]), pr.z[0], pr.z[1]], q[2]))
        .fold(1e4, f32::min)
}

fn smooth(res: f32) -> f32 {
    let k = (0.5 + 0.5 * res).clamp(0.0, 1.0);
    k * k * (3.0 - 2.0 * k)
}

const MAX_BLOCKED_STEPS: usize = 65_536;
const BLOCKED_MIN_STEP: f64 = 0.02;
const BLOCKED_REL_STEP: f64 = 1e-4;
// Distance where `t * BLOCKED_REL_STEP` meets `scene_sd`'s 1e4 fallback cap.
const BLOCKED_FAR_START: f64 = 1e8;
const BLOCKED_FAR_REL_STEP: f64 = 1e-2;

/// Unit direction and Euclidean distance from `from` to `to`, computed in `f64` so large or
/// subnormal `f32` deltas never overflow or underflow; returns `None` if zero or non-finite.
fn ray_to(from: [f32; 3], to: [f32; 3]) -> Option<([f32; 3], f64)> {
    let dx = f64::from(to[0]) - f64::from(from[0]);
    let dy = f64::from(to[1]) - f64::from(from[1]);
    let dz = f64::from(to[2]) - f64::from(from[2]);
    let dist = (dx * dx + dy * dy + dz * dz).sqrt();
    if !dist.is_finite() || dist == 0.0 {
        return None;
    }
    Some(([(dx / dist) as f32, (dy / dist) as f32, (dz / dist) as f32], dist))
}

/// The shader's estimator (shadow.wgsl `trace`) with the field evaluated exactly.
pub fn estimate(prims: &[Prim], light: &Light, p: [f32; 3]) -> f32 {
    estimate_with_polygons(prims, &EMPTY_POLYGONS, light, p)
}

/// Like [`estimate`], resolving [`FLAG_POLYGON`] primitives against `polygons`.
pub fn estimate_with_polygons(prims: &[Prim], polygons: &PolygonBuffer, light: &Light, p: [f32; 3]) -> f32 {
    let l = [light.pos[0], light.pos[1], light.pos[2]];
    let radius = f64::from(light.pos[3]) * f64::from(light.extra[3]);
    let Some((rd, dist)) = ray_to(p, l) else {
        return 1.0;
    };
    if !radius.is_finite() {
        return 1.0;
    }
    let theta = ((radius / dist) as f32).max(1e-3);
    let zmax = prims.iter().filter(|p| p.flags() & FLAG_OCCLUDER != 0).fold(0.0f32, |m, p| m.max(p.z[1])) + 0.5;
    let (mut t, mut res, mut ph) = (0.75f32, 1.0f32, 1e10f32);
    for _ in 0..64 {
        if !t.is_finite() || f64::from(t) >= dist - radius {
            break;
        }
        let q = [p[0] + rd[0] * t, p[1] + rd[1] * t, p[2] + rd[2] * t];
        if rd[2] >= 0.0 && q[2] > zmax {
            break;
        }
        let h = slab(field_with_polygons(prims, polygons, [q[0], q[1]]), q[2]);
        if !h.is_finite() {
            if h < 0.0 {
                res = -1.0;
            }
            break;
        }
        if h <= 0.0 {
            res = res.min(h / (t * theta));
        } else {
            let y = h * h / (2.0 * ph);
            let dd = (h * h - y * y).max(0.0).sqrt();
            res = res.min(dd / ((t - y).max(1e-3) * theta));
        }
        ph = h.max(1e-3);
        if res <= -1.0 {
            break;
        }
        let next_t = t + h.abs().clamp(0.6 + t * 0.012, 96.0);
        if !next_t.is_finite() || next_t <= t {
            break;
        }
        t = next_t;
    }
    smooth(res)
}

#[cfg(test)]
fn blocked(prims: &[Prim], p: [f32; 3], target: [f32; 3]) -> bool {
    blocked_with_polygons(prims, &EMPTY_POLYGONS, p, target)
}

fn blocked_with_polygons(prims: &[Prim], polygons: &PolygonBuffer, p: [f32; 3], target: [f32; 3]) -> bool {
    if !prims.iter().any(|pr| pr.flags() & FLAG_OCCLUDER != 0) {
        return false;
    }
    let Some((rd, dist)) = ray_to(p, target) else {
        return false;
    };
    let mut t = 0.05f64;
    for _ in 0..MAX_BLOCKED_STEPS {
        if !t.is_finite() || t >= dist {
            break;
        }
        let q = [
            (f64::from(p[0]) + f64::from(rd[0]) * t) as f32,
            (f64::from(p[1]) + f64::from(rd[1]) * t) as f32,
            (f64::from(p[2]) + f64::from(rd[2]) * t) as f32,
        ];
        if !q.iter().all(|c| c.is_finite()) {
            break;
        }
        let h = scene_sd_with_polygons(prims, polygons, q);
        if h < 0.01 {
            return true;
        }
        if !h.is_finite() {
            break;
        }
        // Scale the minimum step with `t` (rather than `dist`) so near-field blockers are never
        // skipped toward distant lights, and ramp past `BLOCKED_FAR_START` so extreme rays finish
        // well before `MAX_BLOCKED_STEPS` even past `scene_sd`'s 1e4 cap.
        let min_step = BLOCKED_MIN_STEP
            .max(t * BLOCKED_REL_STEP)
            .max((t - BLOCKED_FAR_START).max(0.0) * BLOCKED_FAR_REL_STEP);
        let next_t = t + f64::from(h).max(min_step);
        if !next_t.is_finite() || next_t <= t {
            break;
        }
        t = next_t;
    }
    false
}

/// Unblocked share of the source's disc (as seen from p), `n`×`n` stratified samples.
pub fn ground_truth(prims: &[Prim], light: &Light, p: [f32; 3], n: u32) -> f32 {
    ground_truth_with_polygons(prims, &EMPTY_POLYGONS, light, p, n)
}

/// Like [`ground_truth`], resolving [`FLAG_POLYGON`] primitives against `polygons`.
pub fn ground_truth_with_polygons(prims: &[Prim], polygons: &PolygonBuffer, light: &Light, p: [f32; 3], n: u32) -> f32 {
    if n == 0 {
        return 0.0;
    }
    let c = [light.pos[0], light.pos[1], light.pos[2]];
    let r = light.pos[3] * light.extra[3];
    let Some((w, _)) = ray_to(p, c) else {
        return 1.0;
    };
    if !r.is_finite() {
        return 1.0;
    }
    let up = if w[2].abs() < 0.9 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] };
    let cross = |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let Some((u, _)) = ray_to([0.0; 3], cross(w, up)) else {
        return 1.0;
    };
    let v = cross(w, u);
    let (mut lit, mut total) = (0u32, 0u32);
    for i in 0..n {
        for j in 0..n {
            let a = [(i as f32 + 0.5) / n as f32 * 2.0 - 1.0, (j as f32 + 0.5) / n as f32 * 2.0 - 1.0];
            if a[0] * a[0] + a[1] * a[1] > 1.0 {
                continue;
            }
            total += 1;
            let tgt = [
                c[0] + (u[0] * a[0] + v[0] * a[1]) * r,
                c[1] + (u[1] * a[0] + v[1] * a[1]) * r,
                c[2] + (u[2] * a[0] + v[2] * a[1]) * r,
            ];
            if !blocked_with_polygons(prims, polygons, p, tgt) {
                lit += 1;
            }
        }
    }
    lit as f32 / total.max(1) as f32
}

#[cfg(test)]
#[path = "cpu_tests.rs"]
mod tests;
