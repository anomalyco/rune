use std::ops::Range;

pub(crate) fn dist(a: [f32; 2], b: [f32; 2]) -> f32 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    (dx * dx + dy * dy).sqrt()
}

pub(crate) fn lerp(a: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

/// Reusable double-buffered flat CSR storage for sequential [`outside_into`] cuts.
#[derive(Default)]
pub(crate) struct RunScratch {
    pts_a: Vec<[f32; 2]>,
    ranges_a: Vec<Range<usize>>,
    #[cfg_attr(
        all(target_arch = "wasm32", target_os = "unknown"),
        allow(dead_code, reason = "layout::connector is gated off in host wasm32; mermaid-wasm uses it")
    )]
    pts_b: Vec<[f32; 2]>,
    #[cfg_attr(
        all(target_arch = "wasm32", target_os = "unknown"),
        allow(dead_code, reason = "layout::connector is gated off in host wasm32; mermaid-wasm uses it")
    )]
    ranges_b: Vec<Range<usize>>,
}

impl RunScratch {
    /// Replaces the active buffer with the runs of `curve` outside `rect`.
    pub(crate) fn cut_single(&mut self, curve: &[[f32; 2]], rect: [f32; 4]) {
        self.pts_a.clear();
        self.ranges_a.clear();
        outside_into(curve, rect, &mut self.pts_a, &mut self.ranges_a);
    }

    /// Cuts every active run against `rect` into the back buffer, updates `split` to preserve
    /// the boundary index in the resulting run list, and swaps the two buffers.
    #[cfg_attr(
        all(target_arch = "wasm32", target_os = "unknown"),
        allow(dead_code, reason = "layout::connector is gated off in host wasm32; mermaid-wasm uses it")
    )]
    pub(crate) fn cut_all(&mut self, rect: [f32; 4], split: &mut Option<usize>) {
        self.pts_b.clear();
        self.ranges_b.clear();
        let mut before = 0;
        for (j, range) in self.ranges_a.iter().enumerate() {
            outside_into(&self.pts_a[range.clone()], rect, &mut self.pts_b, &mut self.ranges_b);
            if split.is_some_and(|n| j < n) {
                before = self.ranges_b.len();
            }
        }
        *split = split.map(|_| before);
        std::mem::swap(&mut self.pts_a, &mut self.pts_b);
        std::mem::swap(&mut self.ranges_a, &mut self.ranges_b);
    }

    pub(crate) fn pts(&self) -> &[[f32; 2]] {
        &self.pts_a
    }

    pub(crate) fn ranges(&self) -> &[Range<usize>] {
        &self.ranges_a
    }
}

/// Appends the runs of `curve` outside `rect` (`[x0, y0, x1, y1]`), cut where they cross its edge,
/// as flat points in `out_pts` indexed by `out_ranges`. Runs shorter than two points are dropped.
pub(crate) fn outside_into(
    curve: &[[f32; 2]],
    rect: [f32; 4],
    out_pts: &mut Vec<[f32; 2]>,
    out_ranges: &mut Vec<Range<usize>>,
) {
    let mut run_start = out_pts.len();
    for w in curve.windows(2) {
        let (a, b) = (w[0], w[1]);
        if out_pts.len() == run_start {
            out_pts.push(a);
        }
        match inside_span(a, b, rect) {
            None => out_pts.push(b),
            Some((t0, t1)) => {
                if t0 > 0.0 {
                    out_pts.push(lerp(a, b, t0));
                }
                if out_pts.len() - run_start >= 2 {
                    out_ranges.push(run_start..out_pts.len());
                } else {
                    out_pts.truncate(run_start);
                }
                run_start = out_pts.len();
                if t1 < 1.0 {
                    out_pts.push(lerp(a, b, t1));
                    out_pts.push(b);
                }
            }
        }
    }
    if out_pts.len() - run_start >= 2 {
        out_ranges.push(run_start..out_pts.len());
    } else {
        out_pts.truncate(run_start);
    }
}

/// The runs of `curve` outside `rect` (`[x0, y0, x1, y1]`), cut where they cross its edge.
#[cfg_attr(
    any(not(test), all(target_arch = "wasm32", target_os = "unknown")),
    allow(dead_code, reason = "tests call via connector::outside; layout is gated off in host wasm32")
)]
pub(crate) fn outside(curve: &[[f32; 2]], rect: [f32; 4]) -> Vec<Vec<[f32; 2]>> {
    let mut pts = Vec::new();
    let mut ranges = Vec::new();
    outside_into(curve, rect, &mut pts, &mut ranges);
    ranges.into_iter().map(|r| pts[r].to_vec()).collect()
}

/// The part of `a`→`b` inside `rect`, as a range of `t` (Liang–Barsky).
fn inside_span(a: [f32; 2], b: [f32; 2], rect: [f32; 4]) -> Option<(f32, f32)> {
    let d = [b[0] - a[0], b[1] - a[1]];
    let (mut t0, mut t1) = (0.0f32, 1.0f32);
    for (p, q) in [(-d[0], a[0] - rect[0]), (d[0], rect[2] - a[0]), (-d[1], a[1] - rect[1]), (d[1], rect[3] - a[1])] {
        if p.abs() < 1e-9 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 { t0 = t0.max(r) } else { t1 = t1.min(r) }
        }
    }
    (t0 < t1).then_some((t0, t1))
}
