//! Detection of distinct contours that share (or nearly share) an edge before dilation.
//!
//! Touching contours have disjoint interiors before macOS font-smoothing dilation, so a plain
//! winding scan reports no overlap. Dilation then pushes each edge into its neighbour and creates
//! a shared strip that signed per-pixel coverage would count twice unless united afterwards.

use super::{Cmd, MAX_PAIR_CHECKS, MAX_UNION_SEGMENTS, Point};

/// Maximum separation (device px) for two edges from distinct contours to count as touching.
const SHARED_EPS: f64 = 0.01;
/// Minimum shared edge length (device px) that triggers post-dilation overlap resolution.
pub(super) const SHARED_MIN: f64 = 0.25;

/// Longest shared edge length (device px) among adjacent active segments from distinct contours
/// across a slab of height `dy`. `row` entries are `(x_mid, x_y0, x_y1, dir, contour)` sorted by
/// `x_mid`.
#[inline]
pub(super) fn row_shared_len(row: &[(f64, f64, f64, i8, u32)], dy: f64) -> f64 {
    let mut best = 0.0f64;
    for pair in row.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if a.4 != b.4 && (a.1 - b.1).abs() <= SHARED_EPS && (a.2 - b.2).abs() <= SHARED_EPS {
            let dx = 0.5 * ((a.2 - a.1) + (b.2 - b.1));
            best = best.max(dx.hypot(dy));
        }
    }
    best
}

/// Returns `true` when two distinct contours in a flattened path share a horizontal (or nearly
/// horizontal) edge of at least [`SHARED_MIN`] device px, which horizontal slab sweeps skip.
///
/// Returns `true` conservatively if a complexity cap is exceeded.
pub(super) fn shares_level_edge(flat: &[Cmd]) -> bool {
    let mut level: Vec<(f64, f64, f64, u32)> = Vec::new();
    let (mut first, mut cur) = ([0.0; 2], [0.0; 2]);
    let mut open = false;
    let mut contour = 0u32;
    let push = |level: &mut Vec<(f64, f64, f64, u32)>, a: Point, b: Point, c: u32| {
        if (b[1] - a[1]).abs() <= SHARED_EPS && (b[0] - a[0]).abs() >= SHARED_MIN {
            level.push((0.5 * (a[1] + b[1]), a[0].min(b[0]), a[0].max(b[0]), c));
        }
    };
    for &cmd in flat {
        match cmd {
            Cmd::Move(p) => {
                if open {
                    push(&mut level, cur, first, contour);
                }
                contour = contour.saturating_add(1);
                (first, cur) = (p, p);
                open = true;
            }
            Cmd::Line(p) => {
                if open {
                    push(&mut level, cur, p, contour);
                }
                cur = p;
            }
            Cmd::Close => {
                if open {
                    push(&mut level, cur, first, contour);
                    open = false;
                }
                cur = first;
            }
            Cmd::Quad(_, p) | Cmd::Cubic(_, _, p) => cur = p,
        }
    }
    if open {
        push(&mut level, cur, first, contour);
    }
    if level.len() < 2 {
        return false;
    }
    if level.len() > MAX_UNION_SEGMENTS {
        return true;
    }
    level.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let mut checks = 0usize;
    for (i, a) in level.iter().enumerate() {
        for b in level[i + 1..].iter().take_while(|b| b.0 - a.0 <= SHARED_EPS) {
            checks += 1;
            if checks > MAX_PAIR_CHECKS {
                return true;
            }
            if a.3 != b.3 && a.2.min(b.2) - a.1.max(b.1) >= SHARED_MIN {
                return true;
            }
        }
    }
    false
}
