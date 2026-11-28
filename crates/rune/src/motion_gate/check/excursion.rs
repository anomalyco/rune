//! `excursion`: screen-space vertical bounce over a sliding 2 s window.
//!
//! Total variation minus net displacement (`TV(y) - |y_end - y_start|`) catches any out-and-back
//! motion even across arbitrary rest gaps and `"event"` inputs (such as a row expanding 30 pt,
//! holding 0.5 s, and collapsing 30 pt), while a monotonic glide scores 0. Only user inputs
//! (not named `event…`) reset the window.

use std::collections::HashSet;

use super::{Finding, LIVE, Recording, Track, VIRTUAL, rule, seen, short, user_input_between};

/// Window length in seconds over which total variation minus net displacement is measured.
const WINDOW_S: f64 = 2.0;

/// Maximum screen-space vertical excursion `(excursion_pt, start_frame, end_frame)` of track `t`
/// over any sliding `2.0 s` window with visible endpoints (`op >= faint`) and no user input.
pub(crate) fn max_track_excursion(rec: &Recording, t: &Track) -> Option<(f32, usize, usize)> {
    let fs = &t.frames;
    if fs.len() < 3 {
        return None;
    }
    let hz = if rec.hz > 0.0 { rec.hz } else { 60.0 };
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
                tv_scr[idx] = tv_scr[idx - 1] + (s1.rect[1] - s0.rect[1]).abs();
                let o0 = s0.rect[1] + s0.scrolled[1];
                let o1 = s1.rect[1] + s1.scrolled[1];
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
                    let exc_scr = ((tv_scr[b] - tv_scr[a]) - (sb.rect[1] - sa.rect[1]).abs()).max(0.0);
                    let exc_own = ((tv_own[b] - tv_own[a]) - ((sb.rect[1] + sb.scrolled[1]) - (sa.rect[1] + sa.scrolled[1])).abs()).max(0.0);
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

pub(super) fn check(rec: &Recording, loops: &HashSet<usize>, out: &mut Vec<(usize, Finding)>) {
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
