//! `scroll-fight`: a pinned scroll viewport whose offset moves against its content extent
//! (`Δmax_y` and `Δoffset_y` have opposite signs) or reverses direction within 0.5 s without user
//! scroll input.

use std::collections::HashSet;

use rune_core::fx::FxHashMap;

use super::paint::Paint;
use super::painted::{self, meet};
use super::{
    EXITING, Finding, GROWING, LIVE, Recording, SCROLLING, Snap, TEXT, Track, VIRTUAL, on_window,
    rule, seen, short, user_input_between,
};

/// Per-frame vertical scroll snapshot recorded after all keep/clamp passes for each mounted
/// vertical scroll viewport.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScrollSample {
    pub path: String,
    /// Applied/drawn vertical scroll offset in points (post-keep, post-clamp).
    pub offset_y: f32,
    /// Maximum vertical scroll extent in points.
    pub max_y: f32,
    /// Whether the viewport is pinned to its bottom end.
    pub pinned: bool,
    /// Raw logical vertical scroll offset before slack/snap-phase holds.
    pub raw_offset_y: f32,
    /// Slack height held under a pinned growth stack.
    pub slack_y: f32,
    /// Viewport visible height in points.
    pub viewport_h: f32,
    /// Viewport screen-space `[x, y, w, h]` in window points.
    pub viewport_rect: [f32; 4],
    /// Per-frame user/wheel/glide input delta on this viewport (`0.0` when none).
    pub input_delta_y: f32,
    /// Net keep/anchor/prepend scroll adjustment committed on this frame (`0.0` when none).
    pub committed_keep_y: f32,
    /// True when direct user/hand scrolling was active on this frame.
    pub user_scrolling: bool,
    /// Final painted vertical scrollbar thumb `[x, y, w, h]` in window points, when shown.
    pub painted_thumb: Option<[f32; 4]>,
    /// Final painted vertical scrollbar rail/track `[x, y, w, h]` in window points, when shown.
    pub painted_track: Option<[f32; 4]>,
    /// Scrollbar `(min_thumb_pt, device_pixels, clear_border_pt)` convention when known.
    pub thumb_spec: Option<(f32, f32, f32)>,
}

impl ScrollSample {
    pub fn basic(path: impl Into<String>, offset_y: f32, max_y: f32, pinned: bool) -> Self {
        Self {
            path: path.into(),
            offset_y,
            max_y,
            pinned,
            raw_offset_y: offset_y,
            ..Self::default()
        }
    }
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
    let hz = super::safe_hz(rec.hz);
    let flip_win = (FLIP_WINDOW_S * hz).round().max(1.0) as usize;

    let mut by_path: FxHashMap<&str, Vec<(usize, &ScrollSample)>> = FxHashMap::default();
    for (k, frame_samples) in rec.scroll_tracks.iter().enumerate() {
        for s in frame_samples {
            by_path.entry(s.path.as_str()).or_default().push((k, s));
        }
    }
    let mut paths: Vec<&str> = by_path.keys().copied().collect();
    rune_core::sort::small_sort_unstable_by(&mut paths, |a, b| a < b);

    for path in paths {
        let samples = &by_path[path];
        let mut oppose_streak = 0usize;
        let mut range = None;
        let mut rising = None;
        let mut extreme = 0;
        let mut y = 0.0f64;

        for w in samples.windows(2) {
            let ((k0, prev), (k1, cur)) = (w[0], w[1]);
            if k1 != k0 + 1 || k1 <= rec.start || !prev.pinned || !cur.pinned
                || prev.user_scrolling || cur.user_scrolling || rec.loads.contains(&k1)
                || user_input_between(rec, k0, k1)
            {
                oppose_streak = 0;
                range = None;
                rising = None;
                y = 0.0;
                continue;
            }
            // A prepend or offscreen resize can shift both values while holding the ink still.
            let d_max = cur.max_y - prev.max_y - cur.committed_keep_y;
            let d_off = cur.offset_y - prev.offset_y - cur.committed_keep_y;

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

            // A first subpixel step after a long pause starts a new range. This
            // also drops an old, not-yet-confirmed leg before that step extends it.
            if k1 - extreme > flip_win {
                range = None;
                rising = None;
            }
            let (low, high) = range.get_or_insert((y, y));
            y += f64::from(cur.offset_y) - f64::from(prev.offset_y) - f64::from(cur.committed_keep_y);
            // PixelHold records 1/64 device-pixel steps. Compare to the nearest
            // step on real frames; synthetic point-only recordings have no grid.
            let threshold = f64::from(flip_pt) + if rec.frame_meta.get(k1).is_some() {
                0.5 / (64.0 * f64::from(rec.scale_at(k1)))
            } else { 0.0 };
            if let Some(up) = rising {
                let (start, peak) = if up { (*low, *high) } else { (*high, *low) };
                let retreat = if up { peak - y } else { y - peak };
                if retreat > threshold {
                    out.push(Finding {
                        kind: "scroll-fight",
                        element: short(path),
                        frame: k1,
                        detail: format!(
                            "pinned offset reversed ({:+.3} pt then {:+.3} pt within {:.2} s)",
                            peak - start,
                            y - peak,
                            (k1 - extreme) as f64 / hz
                        ),
                    });
                    // The return is also the start of a possible next turn.
                    *low = peak;
                    *high = peak;
                }
            }
            if y < *low || y > *high {
                extreme = k1;
                let up = y > *high;
                *low = low.min(y);
                *high = high.max(y);
                if *high - *low > threshold {
                    rising = Some(up);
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

/// Whether `anc` is a strict ancestor of `node` in `tracks`.
fn is_ancestor(tracks: &[Track], anc: usize, mut node: usize) -> bool {
    while let Some(p) = tracks[node].parent {
        if p == anc {
            return true;
        }
        node = p;
    }
    false
}

/// True when any ancestor of `t` in `rec.tracks` is a pinned vertical scroll viewport on frame `k`.
fn under_pinned_viewport(rec: &Recording, pinned_paths: &[HashSet<&str>], track_idx: usize, k: usize) -> bool {
    let Some(set) = pinned_paths.get(k) else { return false };
    if set.is_empty() {
        return false;
    }
    let mut cur = rec.tracks[track_idx].parent;
    while let Some(p) = cur {
        if set.contains(rec.tracks[p].path.as_str()) {
            return true;
        }
        cur = rec.tracks[p].parent;
    }
    false
}

/// Vertical position of track `t` at frame-list index `idx` in device pixels (falling back to
/// logical `rect[1]` when paint snapshots were not recorded).
#[inline]
fn track_y_px(t: &Track, idx: usize) -> f32 {
    t.paint
        .get(idx)
        .and_then(|p| p.as_ref())
        .and_then(|p| p.exact_px)
        .map_or(t.frames[idx].1.rect[1], |e| e[1])
}

/// True when `t` and all its ancestors kept constant scale between frames `k0` and `k1`.
fn scale_stable(rec: &Recording, t: &Track, k0: usize, s0: &Snap, k1: usize, s1: &Snap) -> bool {
    if (s0.scale - s1.scale).abs() > 1e-5 {
        return false;
    }
    let mut parent = t.parent;
    while let Some(pi) = parent {
        let p = &rec.tracks[pi];
        if let (Some(a0), Some(a1)) = (p.at(k0), p.at(k1))
            && (a0.scale - a1.scale).abs() > 1e-5
        {
            return false;
        }
        parent = p.parent;
    }
    true
}

#[inline]
fn frame_eligible(rec: &Recording, t: &Track, idx: usize) -> bool {
    let (k, s) = (t.frames[idx].0, &t.frames[idx].1);
    if (s.flags & (EXITING | LIVE | VIRTUAL)) != 0 {
        return false;
    }
    if rec.instant.get(k) == Some(&true) || rec.loads.iter().any(|&l| k >= l && k <= l + 2) {
        return false;
    }
    if t.paint.get(idx).and_then(|p| p.as_ref()).is_some_and(|p| p.instant) {
        return false;
    }
    !painted::marked(t, k, "pinned-tail-jitter") && !painted::marked(t, k, "pixel-jitter")
}

/// `pinned-tail-jitter`: flags `>= 0.75 px` out-and-back vertical drift or lurch on constant-height
/// visible elements under a pinned scroll viewport or on anchored sticky headers even while
/// `SCROLLING` is set (catching nested spring fights, pinned footer jumps, and sticky header
/// ejections that `pixel-jitter` skips during scroll).
pub(super) fn pinned_tail_jitter(rec: &Recording, loops: &HashSet<usize>, out: &mut Vec<(usize, Finding)>) {
    let thresh = rule("pinned-tail-jitter");
    let faint = rule("faint");
    let hz = super::safe_hz(rec.hz);
    let win = (2.0 * hz).round().max(2.0) as usize;

    let pinned_paths: Vec<HashSet<&str>> = rec
        .scroll_tracks
        .iter()
        .map(|samples| samples.iter().filter(|s| s.pinned).map(|s| s.path.as_str()).collect())
        .collect();

    for (i, t) in rec.tracks.iter().enumerate() {
        if loops.contains(&i) || t.role == "textbox" || t.frames.len() < 3 {
            continue;
        }
        let fs = &t.frames;
        let mut best: Option<(f32, usize, usize)> = None;
        let mut run_start = 0usize;
        while run_start < fs.len() {
            if fs[run_start].0 < rec.start {
                run_start += 1;
                continue;
            }
            let mut run_end = run_start;
            while run_end + 1 < fs.len() {
                let (ka, kb) = (fs[run_end].0, fs[run_end + 1].0);
                if kb != ka + 1 || user_input_between(rec, kb, kb) {
                    break;
                }
                run_end += 1;
            }

            let input_at_start = user_input_between(rec, fs[run_start].0, fs[run_start].0);
            let mut eff_start = run_start;
            if input_at_start {
                let stationary_before = run_start >= 2
                    && fs[run_start - 1].0 + 1 == fs[run_start].0
                    && fs[run_start - 2].0 + 1 == fs[run_start - 1].0
                    && frame_eligible(rec, t, run_start - 1)
                    && seen(&fs[run_start - 1].1, rec.size)
                    && fs[run_start - 1].1.op >= faint
                    && (track_y_px(t, run_start - 1) - track_y_px(t, run_start - 2)).abs() < 0.1;
                if stationary_before {
                    eff_start = run_start - 1;
                } else if run_start >= 2
                    && fs[run_start - 1].0 + 1 == fs[run_start].0
                    && fs[run_start - 2].0 + 1 == fs[run_start - 1].0
                {
                    // Already moving before a mid-flight retarget input: skip past the single
                    // deceleration turnaround in the pre-input direction so smooth retargets pass.
                    let prev_dir = track_y_px(t, run_start - 1) - track_y_px(t, run_start - 2);
                    if prev_dir.abs() >= 0.1 {
                        while eff_start < run_end {
                            let step = track_y_px(t, eff_start + 1) - track_y_px(t, eff_start);
                            if step * prev_dir <= 0.0 {
                                break;
                            }
                            eff_start += 1;
                        }
                    }
                }
            }

            // Split `eff_start..=run_end` into constant-height, constant-scale eligible subsegments.
            let mut sub = eff_start;
            while sub <= run_end {
                if !frame_eligible(rec, t, sub) {
                    sub += 1;
                    continue;
                }
                let base_h = fs[sub].1.rect[3];
                let mut sub_end = sub;
                while sub_end < run_end {
                    let (k0, s0) = (fs[sub_end].0, &fs[sub_end].1);
                    let (k1, s1) = (fs[sub_end + 1].0, &fs[sub_end + 1].1);
                    if !frame_eligible(rec, t, sub_end + 1)
                        || (s1.rect[3] - base_h).abs() > 0.5
                        || !scale_stable(rec, t, k0, s0, k1, s1)
                    {
                        break;
                    }
                    sub_end += 1;
                }
                let len = sub_end - sub + 1;
                if len >= 3 {
                    let mut ys: Vec<f32> = Vec::with_capacity(len);
                    let mut tv: Vec<f32> = Vec::with_capacity(len);
                    let mut vis_ok: Vec<bool> = Vec::with_capacity(len);
                    let mut scroll_count: Vec<usize> = Vec::with_capacity(len);
                    let mut acc_tv = 0.0f32;
                    let mut acc_sc = 0usize;
                    for u in 0..len {
                        let idx = sub + u;
                        let (k, s) = (fs[idx].0, &fs[idx].1);
                        let y = track_y_px(t, idx);
                        if u > 0 {
                            acc_tv += (y - ys[u - 1]).abs();
                        }
                        let active = (s.flags & SCROLLING) != 0
                            && (under_pinned_viewport(rec, &pinned_paths, i, k) || s.stuck.abs() > 0.5);
                        if active {
                            acc_sc += 1;
                        }
                        ys.push(y);
                        tv.push(acc_tv);
                        vis_ok.push(seen(s, rec.size) && s.op >= faint);
                        scroll_count.push(acc_sc);
                    }
                    if acc_sc > 0 {
                        let mut a = 0usize;
                        for b in 1..len {
                            if !vis_ok[b] {
                                continue;
                            }
                            let kb = fs[sub + b].0;
                            while a < b && (kb - fs[sub + a].0 > win || !vis_ok[a]) {
                                a += 1;
                            }
                            if a < b && kb > rec.start && vis_ok[a] && scroll_count[b] > scroll_count[a] {
                                let round_trip = 0.5 * ((tv[b] - tv[a]) - (ys[b] - ys[a]).abs()).max(0.0);
                                if round_trip >= thresh && best.is_none_or(|cur| round_trip > cur.0) {
                                    best = Some((round_trip, fs[sub + a].0, kb));
                                }
                            }
                        }
                    }
                }
                sub = sub_end + 1;
            }
            run_start = run_end + 1;
        }
        if let Some((rt_px, k0, k1)) = best {
            out.push((
                i,
                Finding {
                    kind: "pinned-tail-jitter",
                    element: short(&t.path),
                    frame: k0,
                    detail: format!("drifted/lurched {rt_px:.2} px out-and-back while scrolling over frames {k0}–{k1}"),
                },
            ));
        }
    }
}

/// `fold-header-overlap`: catches lifted body content inside a collapsing fold peeking above its
/// held sticky header (even as a 1–2 px clipped sliver) or colliding with a non-opaque sticky
/// header.
pub(super) fn fold_header_overlap(rec: &Recording, out: &mut Vec<Finding>) {
    let thresh = rule("fold-header-overlap");
    let tracks = &rec.tracks;
    if tracks.len() < 3 || rec.frames <= rec.start.saturating_add(1) {
        return;
    }
    let mut hits: FxHashMap<(usize, usize), (usize, String, usize)> = FxHashMap::default();
    let mut collapsing = Vec::new();
    for k in rec.start.saturating_add(1)..rec.frames {
        if rec.instant.get(k) == Some(&true) || rec.loads.iter().any(|&l| k >= l && k <= l + 2) {
            continue;
        }
        collapsing.clear();
        for (r, tr) in tracks.iter().enumerate() {
            let (Some(s0), Some(s1)) = (tr.at(k - 1), tr.at(k)) else { continue };
            if (s1.flags & GROWING) != 0
                && (s1.flags & (EXITING | VIRTUAL)) == 0
                && s1.rect[3] < s0.rect[3] - 0.1
            {
                collapsing.push(r);
            }
        }
        if collapsing.is_empty() {
            continue;
        }
        for &r in &collapsing {
            for (h, ht) in tracks.iter().enumerate() {
                if h == r || !is_ancestor(tracks, r, h) {
                    continue;
                }
                let Some(hs) = ht.at(k) else { continue };
                if hs.stuck <= 0.5 || (hs.flags & EXITING) != 0 || hs.op < 0.15 || !seen(hs, rec.size) {
                    continue;
                }
                let h_rect = on_window(&hs.vis, rec.size);
                if h_rect[2] <= 1.0 || h_rect[3] <= 1.0 {
                    continue;
                }
                let h_paint = ht.paint_at(k);
                let h_opaque = h_paint.is_some_and(Paint::opaque);
                let dpi_scale = h_paint
                    .and_then(|p| p.exact_px)
                    .filter(|_| hs.rect[2] > 1.0)
                    .map_or(1.0f32, |ex| ((ex[2] - ex[0]) / hs.rect[2]).max(1.0));
                let pt_thresh = thresh / dpi_scale;
                for (b, bt) in tracks.iter().enumerate() {
                    if b == h || b == r || !is_ancestor(tracks, r, b) || is_ancestor(tracks, h, b) || is_ancestor(tracks, b, h) {
                        continue;
                    }
                    let Some(bs) = bt.at(k) else { continue };
                    if (bs.flags & (EXITING | VIRTUAL)) != 0 || bs.op < 0.15 || !seen(bs, rec.size) {
                        continue;
                    }
                    if bs.text_rect.is_none() && (bs.flags & TEXT) == 0 {
                        continue;
                    }
                    let b_rect = on_window(&bs.text_rect.unwrap_or(bs.vis), rec.size);
                    let horiz = (b_rect[0] + b_rect[2]).min(h_rect[0] + h_rect[2]) - b_rect[0].max(h_rect[0]);
                    if horiz <= 1.0 {
                        continue;
                    }
                    let detail = if b > h && b_rect[3] >= pt_thresh && b_rect[1] <= h_rect[1] - pt_thresh {
                        Some(format!(
                            "lifted body peeked {:.2} px above sticky header {}",
                            (h_rect[1] - b_rect[1]) * dpi_scale,
                            short(&ht.path),
                        ))
                    } else if !h_opaque && (h_paint.is_some() || (hs.flags & TEXT) != 0) {
                        let inter = meet(&h_rect, &b_rect);
                        (inter[2] > 1.0 && inter[3] >= pt_thresh).then(|| {
                            format!(
                                "lifted body overlapped sticky header {} by {:.1}x{:.1} pt",
                                short(&ht.path),
                                inter[2],
                                inter[3],
                            )
                        })
                    } else {
                        None
                    };
                    if let Some(detail) = detail {
                        hits.entry((h, b))
                            .and_modify(|e| e.2 += 1)
                            .or_insert((k, detail, 0));
                    }
                }
            }
        }
    }
    let mut ordered: Vec<_> = hits.into_iter().collect();
    rune_core::sort::small_sort_unstable_by(&mut ordered, |a, b| (a.1.0, a.0) < (b.1.0, b.0));
    for ((_, b), (frame, detail, extra)) in ordered {
        let detail = if extra > 0 {
            format!("{detail} (and {extra} later frames)")
        } else {
            detail
        };
        out.push(Finding {
            kind: "fold-header-overlap",
            element: short(&tracks[b].path),
            frame,
            detail,
        });
    }
}
