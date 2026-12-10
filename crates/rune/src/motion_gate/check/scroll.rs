//! `scroll-fight`: a pinned scroll viewport whose offset moves against its content extent
//! (`Δmax_y` and `Δoffset_y` have opposite signs) or reverses direction within 0.5 s without user
//! scroll input.

use rustc_hash::FxHashMap;

use super::{Finding, Recording, rule, short, user_input_between};

/// Per-frame vertical scroll snapshot recorded for each mounted vertical scroll viewport.
#[derive(Clone, Debug, PartialEq)]
pub struct ScrollSample {
    pub path: String,
    pub offset_y: f32,
    pub max_y: f32,
    pub pinned: bool,
}

/// Minimum `|Δoffset_y|` per frame to count as opposing `Δmax_y`.
const OPPOSE_MIN_OFFSET: f32 = 1.0;
/// Minimum `|Δmax_y|` per frame to count as opposing `Δoffset_y`.
const OPPOSE_MIN_MAX: f32 = 0.5;
/// Consecutive frames of opposing motion before flagging.
const OPPOSE_FRAMES: usize = 2;
/// Window in seconds within which an unprompted offset sign flip flags.
const FLIP_WINDOW_S: f64 = 0.5;

pub(super) fn check(rec: &Recording, out: &mut Vec<Finding>) {
    if rec.scroll_tracks.is_empty() {
        return;
    }
    let flip_pt = rule("scroll-fight");
    let hz = if rec.hz > 0.0 { rec.hz } else { 60.0 };
    let flip_win = (FLIP_WINDOW_S * hz).round().max(1.0) as usize;

    let mut by_path: FxHashMap<&str, Vec<(usize, &ScrollSample)>> = FxHashMap::default();
    for (k, frame_samples) in rec.scroll_tracks.iter().enumerate() {
        for s in frame_samples {
            by_path.entry(s.path.as_str()).or_default().push((k, s));
        }
    }
    let mut paths: Vec<&str> = by_path.keys().copied().collect();
    paths.sort_unstable();

    for path in paths {
        let samples = &by_path[path];
        let mut oppose_streak = 0usize;
        let mut prev_run: Option<(f32, f32, usize)> = None;
        let mut cur_dir = 0.0f32;
        let mut cur_travel = 0.0f32;

        for w in samples.windows(2) {
            let ((k0, prev), (k1, cur)) = (w[0], w[1]);
            if k1 != k0 + 1 || k1 <= rec.start || !prev.pinned || !cur.pinned || user_input_between(rec, k0, k1) {
                oppose_streak = 0;
                prev_run = None;
                cur_dir = 0.0;
                cur_travel = 0.0;
                continue;
            }
            let d_max = cur.max_y - prev.max_y;
            let d_off = cur.offset_y - prev.offset_y;

            if d_max.abs() >= OPPOSE_MIN_MAX && d_off.abs() >= OPPOSE_MIN_OFFSET && d_max.signum() != d_off.signum() {
                oppose_streak += 1;
                if oppose_streak == OPPOSE_FRAMES {
                    out.push(Finding {
                        kind: "scroll-fight",
                        element: short(path),
                        frame: k1,
                        detail: format!(
                            "pinned offset moved {d_off:+.1} pt against max {d_max:+.1} pt for {oppose_streak} frames"
                        ),
                    });
                }
            } else {
                oppose_streak = 0;
            }

            if d_off.abs() > 0.01 {
                let sgn = d_off.signum();
                if cur_dir == 0.0 || sgn == cur_dir {
                    cur_dir = sgn;
                    cur_travel += d_off.abs();
                } else {
                    if cur_travel >= flip_pt {
                        prev_run = Some((cur_dir, cur_travel, k0));
                    }
                    cur_dir = sgn;
                    cur_travel = d_off.abs();
                }
                if cur_travel >= flip_pt
                    && let Some((p_dir, p_travel, p_end)) = prev_run
                    && p_dir != cur_dir
                    && k1.saturating_sub(p_end) <= flip_win
                    && !user_input_between(rec, p_end, k1)
                {
                    out.push(Finding {
                        kind: "scroll-fight",
                        element: short(path),
                        frame: k1,
                        detail: format!(
                            "pinned offset reversed ({:+.1} pt then {:+.1} pt within {:.2} s)",
                            p_dir * p_travel,
                            cur_dir * cur_travel,
                            (k1 - p_end) as f64 / hz
                        ),
                    });
                    prev_run = None;
                }
            }
        }
    }
}

/// `unpinned`: a scroll pinned to its end lets go with no one touching it: its content's bottom
/// slides below the viewport's. Inputs named `event…` (data arriving) don't count as touching it.
pub(super) fn unpinned(rec: &Recording, out: &mut Vec<Finding>) {
    let tr = &rec.tracks;
    for t in tr {
        let Some(parent) = t.parent.map(|p| &tr[p]) else { continue };
        let mut pinned: Option<usize> = None;
        for (k, s) in &t.frames {
            // A scroll's content: taller than the viewport it fills.
            let viewport = parent.at(*k).is_some_and(|v| (0..4).all(|a| (v.rect[a] - s.vis[a]).abs() < 0.5));
            if !viewport || s.rect[3] <= s.vis[3] + 1.0 { pinned = None; continue; }
            let below = s.rect[1] + s.rect[3] - (s.vis[1] + s.vis[3]);
            if below.abs() < 0.5 { pinned = Some(*k); continue; }
            let Some(p) = pinned else { continue };
            if *k > rec.start && below >= rule("unpinned") && !user_input_between(rec, p, *k) {
                out.push(Finding { kind: "unpinned", element: short(&t.path), frame: *k, detail: format!("its end, pinned at frame {p}, is {below:.1} pt below the viewport") });
                pinned = None;
            }
        }
    }
}
