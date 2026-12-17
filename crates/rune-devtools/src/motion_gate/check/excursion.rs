//! `excursion`: screen-space vertical bounce over a sliding 2 s window.
//!
//! Total variation minus net displacement (`TV(cy) - |cy_end - cy_start|`) over each element's
//! vertical midpoint (`rect[1] + rect[3] * 0.5`) catches any out-and-back motion even across
//! arbitrary rest gaps and `"event"` inputs (such as a row expanding 30 pt, holding 0.5 s, and
//! collapsing 30 pt), while a monotonic glide and centered rotation (whose axis-aligned bounding
//! box expands and contracts symmetrically about its center) score 0. Only user inputs (not named
//! `event…`) reset the window.

use std::collections::HashSet;

use super::{Finding, LIVE, Recording, Snap, Track, VIRTUAL, rule, seen, short, user_input_between};

/// Window length in seconds over which total variation minus net displacement is measured.
const WINDOW_S: f64 = 2.0;

/// Vertical midpoint of `s.rect`, invariant under centered rotation and centered scaling
/// (whose axis-aligned bounding box expands and contracts symmetrically about its center).
#[inline]
fn center_y(s: &Snap) -> f32 {
    s.rect[1] + s.rect[3] * 0.5
}

/// True when `seg`'s bounding-box reversal is the symmetric AABB expansion/contraction of
/// centered rotation: constant scale, monotonic center `(cx, cy)` against scroll, and both
/// `w` and `h` bowing outward within the rotated diagonal without dipping below their ends.
#[doc(hidden)] pub fn centered_rotation_aabb(seg: &[(usize, Snap)]) -> bool {
    let (Some((_, first)), Some((_, last))) = (seg.first(), seg.last()) else {
        return false;
    };
    let (w0, h0) = (first.rect[2], first.rect[3]);
    let (w1, h1) = (last.rect[2], last.rect[3]);
    if w0 <= 0.0 || h0 <= 0.0 || w1 <= 0.0 || h1 <= 0.0 {
        return false;
    }
    let diag = w0.hypot(h0).min(w1.hypot(h1));
    let (mut s_min, mut s_max) = (first.scale, first.scale);
    let (mut w_min, mut w_max) = (w0, w0);
    let (mut h_min, mut h_max) = (h0, h0);
    let cx = |s: &Snap| s.rect[0] + s.scrolled[0] + s.rect[2] * 0.5;
    let cy = |s: &Snap| center_y(s) + s.scrolled[1];
    let (mut prev_cx, mut prev_cy) = (cx(first), cy(first));
    let (mut tv_cx, mut tv_cy) = (0.0f32, 0.0f32);
    for (_, s) in &seg[1..] {
        s_min = s_min.min(s.scale);
        s_max = s_max.max(s.scale);
        w_min = w_min.min(s.rect[2]);
        w_max = w_max.max(s.rect[2]);
        h_min = h_min.min(s.rect[3]);
        h_max = h_max.max(s.rect[3]);
        let (nx, ny) = (cx(s), cy(s));
        tv_cx += (nx - prev_cx).abs();
        tv_cy += (ny - prev_cy).abs();
        (prev_cx, prev_cy) = (nx, ny);
    }
    if s_max - s_min > 0.01 {
        return false;
    }
    let exc_cx = (tv_cx - (cx(last) - cx(first)).abs()).max(0.0);
    let exc_cy = (tv_cy - (cy(last) - cy(first)).abs()).max(0.0);
    if exc_cx > 0.5 || exc_cy > 0.5 {
        return false;
    }
    w_min >= w0.min(w1) - 0.25
        && h_min >= h0.min(h1) - 0.25
        && w_max > w0.max(w1) + 0.5
        && h_max > h0.max(h1) + 0.5
        && w_max <= diag + 0.5
        && h_max <= diag + 0.5
}

/// Maximum screen-space vertical excursion `(excursion_pt, start_frame, end_frame)` of track `t`
/// over any sliding `2.0 s` window with visible endpoints (`op >= faint`) and no user input.
#[doc(hidden)] pub fn max_track_excursion(rec: &Recording, t: &Track) -> Option<(f32, usize, usize)> {
    let fs = &t.frames;
    if fs.len() < 3 {
        return None;
    }
    let hz = super::safe_hz(rec.hz);
    let win = (WINDOW_S * hz).round().max(2.0) as usize;
    let faint = rule("faint");
    let visible = |j: usize| {
        let s = &fs[j].1;
        seen(s, rec.size) && s.op >= faint && s.flags & (LIVE | VIRTUAL) == 0
    };
    let mut best: Option<(f32, usize, usize)> = None;
    let mut seg_start = 0usize;
    while seg_start < fs.len() {
        if fs[seg_start].0 < rec.start || fs[seg_start].1.flags & (LIVE | VIRTUAL) != 0 {
            seg_start += 1;
            continue;
        }
        // Contiguous mounted segment without user input or LIVE/VIRTUAL flags.
        let mut seg_end = seg_start;
        while seg_end + 1 < fs.len() {
            let (ka, kb) = (fs[seg_end].0, fs[seg_end + 1].0);
            if kb != ka + 1
                || fs[seg_end + 1].1.flags & (LIVE | VIRTUAL) != 0
                || user_input_between(rec, ka + 1, kb)
            {
                break;
            }
            seg_end += 1;
        }
        let len = seg_end - seg_start + 1;
        if len >= 3 {
            // Prefix sums of |dy| for screen-y, own-y (rect + scrolled), and scroll-y:
            // a genuine bounce has non-zero excursion in screen-y AND in either own-y or scroll-y
            // (a strictly monotonic glide inside a strictly monotonic scroll is not a bounce).
            let mut tv_scr = vec![0.0f32; len];
            let mut tv_own = vec![0.0f32; len];
            let mut tv_sc = vec![0.0f32; len];
            for idx in 1..len {
                let s0 = &fs[seg_start + idx - 1].1;
                let s1 = &fs[seg_start + idx].1;
                let (y0, y1) = (center_y(s0), center_y(s1));
                tv_scr[idx] = tv_scr[idx - 1] + (y1 - y0).abs();
                let o0 = y0 + s0.scrolled[1];
                let o1 = y1 + s1.scrolled[1];
                tv_own[idx] = tv_own[idx - 1] + (o1 - o0).abs();
                tv_sc[idx] = tv_sc[idx - 1] + (s1.scrolled[1] - s0.scrolled[1]).abs();
            }
            let mut a = 0usize;
            for b in 0..len {
                if !visible(seg_start + b) {
                    continue;
                }
                let kb = fs[seg_start + b].0;
                while a < b && (kb - fs[seg_start + a].0 > win || !visible(seg_start + a)) {
                    a += 1;
                }
                if a < b && kb > rec.start && visible(seg_start + a) {
                    let sa = &fs[seg_start + a].1;
                    let sb = &fs[seg_start + b].1;
                    let (ya, yb) = (center_y(sa), center_y(sb));
                    let exc_scr = ((tv_scr[b] - tv_scr[a]) - (yb - ya).abs()).max(0.0);
                    let exc_own = ((tv_own[b] - tv_own[a]) - ((yb + sb.scrolled[1]) - (ya + sa.scrolled[1])).abs()).max(0.0);
                    let exc_sc = ((tv_sc[b] - tv_sc[a]) - (sb.scrolled[1] - sa.scrolled[1]).abs()).max(0.0);
                    let exc = if exc_own > 0.05 || exc_sc > 0.05 { exc_scr } else { 0.0 };
                    if best.is_none_or(|cur| exc > cur.0) {
                        best = Some((exc, fs[seg_start + a].0, kb));
                    }
                }
            }
        }
        seg_start = seg_end + 1;
    }
    best
}

#[doc(hidden)] pub fn check(rec: &Recording, loops: &HashSet<usize>, out: &mut Vec<(usize, Finding)>) {
    let thresh = rule("excursion");
    for (i, t) in rec.tracks.iter().enumerate() {
        if loops.contains(&i) {
            continue;
        }
        let Some((exc, k0, k1)) = max_track_excursion(rec, t) else { continue };
        if exc >= thresh {
            out.push((
                i,
                Finding {
                    kind: "excursion",
                    element: short(&t.path),
                    frame: k0,
                    detail: format!("y excursion {exc:.1} pt over frames {k0}–{k1}"),
                },
            ));
        }
    }
}
