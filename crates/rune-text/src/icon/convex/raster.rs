//! Triangles covered as a D3D11 GPU rasterizes them: corners snapped to 1/256 of a pixel, a
//! pixel drawn where its centre is inside (on an edge, only a top or left one), its attributes
//! interpolated there, and each triangle blended over what's below.

use super::fill::EdgeMesh;
use super::tess::Mesh;

/// Covers `out` (`px` × `px`, row-major) with `mesh` over its tight covered pixel AABB
/// `[x0, y0, x1, y1]`, leaving pixels outside the returned rectangle untouched.
pub(super) fn fill_triangles_with_scratch(
    mesh: &Mesh,
    origin: [f32; 2],
    px: u32,
    out: &mut [u8],
    acc: &mut Vec<f32>,
    snapped: &mut Vec<Option<[i64; 2]>>,
) -> Option<[u32; 4]> {
    rasterize(
        mesh.pts.len(),
        |i| {
            let p = mesh.pts[i];
            [p.x, p.y]
        },
        &mesh.indices,
        origin,
        px,
        out,
        acc,
        snapped,
        |_, _| (),
        |tri, w, _| (0..3).map(|k| w[k] * mesh.coverage[tri[k]] as f64).sum::<f64>() as f32,
    )
}

#[cfg(test)]
pub(in super::super) fn fill_triangles(mesh: &Mesh, origin: [f32; 2], px: u32, out: &mut [u8]) -> Option<[u32; 4]> {
    let mut acc = Vec::new();
    let mut snapped = Vec::new();
    fill_triangles_with_scratch(mesh, origin, px, out, &mut acc, &mut snapped)
}

/// Covers `out` (`px` × `px`, row-major) with `mesh` over its tight covered pixel AABB
/// `[x0, y0, x1, y1]` as Ganesh's `QuadEdgeEffect` shades it: per triangle, the varyings'
/// screen derivatives are hoisted once before the scanline loop; per pixel, the edge's
/// implicit quadratic `u² - v` over its gradient, or, between a curve's tangent lines, their
/// distance. Leaves pixels outside the returned rectangle untouched.
pub(super) fn fill_quad_edges_with_scratch(
    mesh: &EdgeMesh,
    origin: [f32; 2],
    px: u32,
    out: &mut [u8],
    acc: &mut Vec<f32>,
    snapped: &mut Vec<Option<[i64; 2]>>,
) -> Option<[u32; 4]> {
    rasterize(
        mesh.verts.len(),
        |i| mesh.verts[i].pos,
        &mesh.indices,
        origin,
        px,
        out,
        acc,
        snapped,
        |tri, pts| {
            (
                gradient(tri, pts, |i| mesh.verts[i].edge[0]),
                gradient(tri, pts, |i| mesh.verts[i].edge[1]),
            )
        },
        |tri, w, &(du, dv)| {
            let at = |k: usize| (0..3).map(|i| w[i] * mesh.verts[tri[i]].edge[k] as f64).sum::<f64>() as f32;
            let e = [at(0), at(1), at(2), at(3)];
            if e[2] > 0.0 && e[3] > 0.0 {
                return (e[2].min(e[3]) + 0.5).min(1.0);
            }
            let g = [2.0 * e[0] * du[0] - dv[0], 2.0 * e[0] * du[1] - dv[1]];
            let f = e[0] * e[0] - e[1];
            (0.5 - f / g[0].hypot(g[1]).max(1e-6)).clamp(0.0, 1.0)
        },
    )
}

#[cfg(test)]
pub(in super::super) fn fill_quad_edges(mesh: &EdgeMesh, origin: [f32; 2], px: u32, out: &mut [u8]) -> Option<[u32; 4]> {
    let mut acc = Vec::new();
    let mut snapped = Vec::new();
    fill_quad_edges_with_scratch(mesh, origin, px, out, &mut acc, &mut snapped)
}

/// How the attribute `a` of triangle `tri` (with snapped 24.8 pixel corners `pts` in matching
/// post-flip order) changes per device pixel in x and in y.
pub(super) fn gradient(tri: [usize; 3], pts: [[i64; 2]; 3], a: impl Fn(usize) -> f32) -> [f32; 2] {
    let p = pts.map(|q| [q[0] as f64 / 256.0, q[1] as f64 / 256.0]);
    let v = tri.map(|i| a(i) as f64);
    let det = (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (p[1][1] - p[0][1]);
    if det == 0.0 {
        return [0.0, 0.0];
    }
    let dx = ((v[1] - v[0]) * (p[2][1] - p[0][1]) - (v[2] - v[0]) * (p[1][1] - p[0][1])) / det;
    let dy = ((v[2] - v[0]) * (p[1][0] - p[0][0]) - (v[1] - v[0]) * (p[2][0] - p[0][0])) / det;
    [dx as f32, dy as f32]
}

/// Each triangle of `indices` over `pts_len` vertices (device pixels, `origin` off the canvas),
/// prepared once per visible non-degenerate triangle after orientation normalization and shaded by
/// `shade(triangle, barycentric weights, &tri_data)` and blended over.
///
/// `acc` must contain all zeros on entry (its length is grown with `0.0` as needed); only the
/// covered pixel AABB `[min_x, min_y, max_x, max_y]` is quantized into `out` and zeroed on exit.
pub(super) fn rasterize<T>(
    pts_len: usize,
    pt_at: impl Fn(usize) -> [f32; 2],
    indices: &[usize],
    origin: [f32; 2],
    px: u32,
    out: &mut [u8],
    acc: &mut Vec<f32>,
    snapped: &mut Vec<Option<[i64; 2]>>,
    prepare_tri: impl Fn([usize; 3], [[i64; 2]; 3]) -> T,
    shade: impl Fn([usize; 3], [f64; 3], &T) -> f32,
) -> Option<[u32; 4]> {
    let n = px as usize;
    if n == 0 || indices.len() < 3 {
        return None;
    }
    let needed = n.checked_mul(n)?;
    if out.len() < needed {
        return None;
    }
    if acc.len() < needed {
        acc.resize(needed, 0.0);
    }
    // Fixed point, 8 bits of subpixel; guard extreme coordinates before integer conversion so
    // snapped coordinates stay in `±(32_768 * 256)` (`±2^23`) and `i64` edge products stay
    // bounded by `2^50` with 13 bits of headroom (no `i128` overflow possible).
    const MAX_DEV_COORD: f32 = 32_768.0;
    snapped.clear();
    snapped.reserve(pts_len);
    for i in 0..pts_len {
        let p = pt_at(i);
        let x = p[0] - origin[0];
        let y = p[1] - origin[1];
        let s = if !(x.is_finite() && y.is_finite()) || x.abs() > MAX_DEV_COORD || y.abs() > MAX_DEV_COORD {
            None
        } else {
            Some([(x * 256.0).round() as i64, (y * 256.0).round() as i64])
        };
        snapped.push(s);
    }
    let (mut min_x, mut min_y) = (n, n);
    let (mut max_x, mut max_y) = (0usize, 0usize);
    for t in indices.as_chunks::<3>().0 {
        let mut tri = [t[0], t[1], t[2]];
        let (Some(mut a), Some(mut b), Some(c)) = (snapped[tri[0]], snapped[tri[1]], snapped[tri[2]]) else { continue };
        let mut area = edge(a, b, c);
        if area == 0 {
            continue;
        }
        // Clockwise on screen (y down), so the inside is where every edge function is positive.
        if area < 0 {
            std::mem::swap(&mut a, &mut b);
            tri.swap(0, 1);
            area = -area;
        }
        let x0 = (a[0].min(b[0]).min(c[0]) >> 8).max(0);
        let x1 = ((a[0].max(b[0]).max(c[0]) >> 8) + 1).min(n as i64 - 1);
        let y0 = (a[1].min(b[1]).min(c[1]) >> 8).max(0);
        let y1 = ((a[1].max(b[1]).max(c[1]) >> 8) + 1).min(n as i64 - 1);
        if x0 > x1 || y0 > y1 {
            continue;
        }
        let tri_data = prepare_tri(tri, [a, b, c]);
        let inv_area = 1.0 / (area as f64);
        let (dxa, dya, min_a) = edge_setup(b, c);
        let (dxb, dyb, min_b) = edge_setup(c, a);
        let (dxc, dyc, min_c) = edge_setup(a, b);
        let p0 = [x0 * 256 + 128, y0 * 256 + 128];
        let mut wa_row = edge(b, c, p0);
        let mut wb_row = edge(c, a, p0);
        let mut wc_row = edge(a, b, p0);
        for y in y0..=y1 {
            let mut wa = wa_row;
            let mut wb = wb_row;
            let mut wc = wc_row;
            let uy = y as usize;
            let row = uy * n;
            for x in x0..=x1 {
                if wa >= min_a && wb >= min_b && wc >= min_c {
                    let ux = x as usize;
                    min_x = min_x.min(ux);
                    min_y = min_y.min(uy);
                    max_x = max_x.max(ux + 1);
                    max_y = max_y.max(uy + 1);
                    let w = [wa as f64 * inv_area, wb as f64 * inv_area, wc as f64 * inv_area];
                    let cov = shade(tri, w, &tri_data).clamp(0.0, 1.0);
                    let d = &mut acc[row + ux];
                    *d = cov + *d * (1.0 - cov);
                }
                wa += dxa;
                wb += dxb;
                wc += dxc;
            }
            wa_row += dya;
            wb_row += dyb;
            wc_row += dyc;
        }
    }
    if min_x >= max_x || min_y >= max_y {
        return None;
    }
    for y in min_y..max_y {
        let row = y * n;
        for x in min_x..max_x {
            let idx = row + x;
            let a = acc[idx];
            acc[idx] = 0.0;
            out[idx] = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    Some([min_x as u32, min_y as u32, max_x as u32, max_y as u32])
}

/// Twice the signed area of `a b p`: positive with `p` right of `a → b` on a y-down screen.
#[inline]
fn edge(a: [i64; 2], b: [i64; 2], p: [i64; 2]) -> i64 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

/// Per-pixel `(step_x, step_y)` deltas and inclusive D3D11 top-left minimum edge value for `a → b`
/// (`0` on a flat rightward top edge or upward left edge, `1` otherwise).
#[inline]
fn edge_setup(a: [i64; 2], b: [i64; 2]) -> (i64, i64, i64) {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let is_top_left = (dy == 0 && dx > 0) || dy < 0;
    (-dy * 256, dx * 256, i64::from(!is_top_left))
}
