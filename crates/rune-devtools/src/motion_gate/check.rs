//! Frame-by-frame motion checks over a run's element tree.
//!
//! [`Recording::sample`] takes every element's presented rect, visible part and opacity each
//! frame of a run on the virtual clock; [`check`] reads them back and lists what a person would
//! see go wrong: things that appear or vanish with no transition, jump in one frame, lurch,
//! turn back, overshoot, flicker or never settle. Elements are tracked by their tree path, so a
//! keyed row keeps its identity however the rows around it change.
//!
//! Nothing here knows about the app: thresholds live in [`RULES`], one row per finding kind.
//! [`super::Run`] drives a runtime and records it; [`super::gate`] runs and reports the cells.

use std::cell::OnceCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fmt::{self, Write as _};

#[doc(hidden)] pub mod anchors;
pub mod codec;
#[doc(hidden)] pub mod commits;
#[doc(hidden)] pub mod contracts;
#[doc(hidden)] pub mod evidence;
#[doc(hidden)] pub mod excursion;
#[doc(hidden)] pub mod exits;
#[doc(hidden)] pub mod folds;
#[doc(hidden)] pub mod handovers;
#[doc(hidden)] pub mod jitter;
#[doc(hidden)] pub mod kicks;
#[doc(hidden)] pub mod lifecycle;
#[doc(hidden)] pub mod loops;
#[doc(hidden)] pub mod overlap;
#[doc(hidden)] pub mod ownership;
pub mod paint;
#[doc(hidden)] pub mod painted;
pub mod raster;
#[doc(hidden)] pub mod recording;
#[doc(hidden)] pub mod regions;
#[doc(hidden)] pub mod rules;
#[doc(hidden)] pub mod scroll;
#[doc(hidden)] pub mod seams;
#[doc(hidden)] pub mod series;
#[doc(hidden)] pub mod viewport;
pub mod witness;

pub use codec::{RECORDING_VERSION, check_json};
pub use evidence::dump;
#[cfg(feature = "png")]
pub use evidence::{SheetImage, sheet};
pub use handovers::Handover;
#[allow(unused_imports)]
#[doc(hidden)] pub use recording::NodeMotionProbe;
pub use recording::{FrameMeta, LumaFrame, PoseSample, Recording, Snap, Track, semantic_id_of};
pub use rules::{RULES, Rule, rule};
pub use scroll::ScrollSample;
pub use witness::{
    ActionContract, AlphaWitness, AnchorExemption, AnchorWitness, EdgePortSpec, ExclusiveInkSpec,
    ExpectedEffect, FoldWitness, RasterSeamSpec, RevealGateSpec, RevealPredicate, ViewportWitness,
    WitnessSet,
};
use paint::Paint;

/// Isolate controls draw no words: appending inside an isolate still grows the same text.
#[doc(hidden)] pub fn starts_with_words(text: &str, prefix: &str) -> bool {
    let visible = |c: &char| !matches!(c, '\u{2066}'..='\u{2069}');
    let mut text = text.chars().filter(visible);
    prefix.chars().filter(visible).all(|c| text.next() == Some(c))
}

/// Whether `old` → `new` is a number changing in otherwise the same words.
#[doc(hidden)] pub fn ticks(old: &str, new: &str) -> bool {
    let shape = |t: &str| {
        let mut out = String::new();
        for ch in t.chars() {
            if !ch.is_ascii_digit() {
                out.push(ch);
            } else if !out.ends_with('#') {
                out.push('#');
            }
        }
        out
    };
    shape(old) == shape(new)
}

#[doc(hidden)] pub const EXITING: u8 = 1;
#[doc(hidden)] pub const SCROLLING: u8 = 2;
#[doc(hidden)] pub const GROWING: u8 = 4;
#[doc(hidden)] pub const LIVE: u8 = 8;
#[doc(hidden)] pub const VIRTUAL: u8 = 16;
#[doc(hidden)] pub const TEXT: u8 = 32;
#[doc(hidden)] pub const BUTTON: u8 = 64;
/// It or something inside it paints (a fill, words, or a leaf such as an icon) at an opacity
/// that shows. Without it an opacity change draws nothing.
#[doc(hidden)] pub const INK: u8 = 128;

#[inline]
#[doc(hidden)] pub fn safe_hz(hz: f64) -> f64 {
    if hz.is_finite() && hz > 0.0 {
        hz.clamp(1.0, 10_000.0)
    } else {
        60.0
    }
}

#[derive(Default)]
#[doc(hidden)] pub struct FindingSpan {
    #[doc(hidden)] pub start: Option<(usize, String, String)>,
    #[doc(hidden)] pub last: usize,
}

impl FindingSpan {
    #[doc(hidden)] pub fn note(&mut self, frame: usize, make: impl FnOnce() -> (String, String)) {
        if self.start.is_none() {
            let (element, detail) = make();
            self.start = Some((frame, element, detail));
        }
        self.last = frame;
    }

    #[doc(hidden)] pub fn flush(&mut self, kind: &'static str, out: &mut Vec<Finding>) {
        if let Some((fk, element, base)) = self.start.take() {
            let detail = if self.last > fk {
                format!("{base} (frames {fk}–{})", self.last)
            } else {
                base
            };
            out.push(Finding { kind, element, frame: fk, detail });
        }
    }
}

#[derive(Clone, Debug)]
pub struct Finding {
    pub kind: &'static str,
    pub element: String,
    pub frame: usize,
    pub detail: String,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{:<16} {:<44} @{:<4} {}", self.kind, self.element, self.frame, self.detail)
    }
}

/// A readable name: its keyed segments from the row down (`row-3/bubble`).
pub fn short(path: &str) -> String {
    let (mut found, mut start, mut end) = (0usize, 0usize, path.len());
    for (idx, _) in path.rmatch_indices('/') {
        let seg_start = idx + 1;
        if !path[seg_start..end].starts_with('#') {
            start = seg_start;
            found += 1;
            if found == 2 { return path[start..].to_owned(); }
        }
        end = idx;
    }
    if !path[..end].starts_with('#') { start = 0; }
    path[start..].to_owned()
}

#[doc(hidden)] pub fn area(r: &[f32; 4]) -> f32 {
    r[2].max(0.0) * r[3].max(0.0)
}

#[doc(hidden)] pub fn on_window(r: &[f32; 4], (w, h): (f32, f32)) -> [f32; 4] {
    let (x0, y0) = (r[0].max(0.0), r[1].max(0.0));
    let (x1, y1) = ((r[0] + r[2]).min(w), (r[1] + r[3]).min(h));
    [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)]
}

#[doc(hidden)] pub fn seen(s: &Snap, size: (f32, f32)) -> bool {
    s.op > 0.02 && area(&on_window(&s.vis, size)) >= 1.0
}

/// True when a user input (not an `event…` data arrival) landed in `a..=b`.
#[doc(hidden)] pub fn user_input_between(rec: &Recording, a: usize, b: usize) -> bool {
    rec.inputs.iter().any(|(k, what)| *k >= a && *k <= b && !what.starts_with("event"))
}

#[doc(hidden)] pub fn edge(s: &Snap, axis: usize) -> f32 {
    s.rect[axis]
}

/// An edge of what shows: the visible part, in the window, where one wholly past the window's
/// edge would come in. An edge its clips hide on both frames moves nobody can see.
#[doc(hidden)] pub fn shown_edge(s: &Snap, axis: usize, size: (f32, f32)) -> f32 {
    let r = on_window(&s.vis, size);
    [r[0].min(size.0), r[1].min(size.1), r[2], r[3]][axis]
}

/// An edge against the content it scrolls with: a node gliding inside a list that follows its
/// end makes one motion there, however the scroll adds to it on screen.
#[doc(hidden)] pub fn own_edge(s: &Snap, axis: usize) -> f32 {
    s.rect[axis] + s.scrolled.get(axis).copied().unwrap_or(0.0)
}

#[doc(hidden)] pub const AXES: [&str; 4] = ["x", "y", "w", "h"];

pub fn check(rec: &Recording) -> Vec<Finding> {
    let size = rec.size;
    let n = rec.frames;
    let start_frame = rec.start;
    let tr = &rec.tracks;
    let mut out = Vec::new();
    let mut input_frames: Vec<usize> = rec.inputs.iter().map(|i| i.0).collect();
    if input_frames.len() > 1 && !input_frames.is_sorted() {
        rune_core::sort::sort_usize(&mut input_frames);
    }
    input_frames.dedup();
    let input_between = |a: usize, b: usize| {
        let pos = input_frames.partition_point(|&k| k < a);
        input_frames.get(pos).is_some_and(|&k| k <= b)
    };
    let born = |t: &Track| t.frames.first().map(|f| f.0);
    // A label over its own glyphs (a rolling text) changes its words as they move.
    let parents: HashSet<usize> = tr.iter().filter_map(|t| t.parent).collect();
    let died = |t: &Track| t.frames.last().map(|f| f.0 + 1).filter(|&k| k < n);

    // An ancestor changing opacity or scale over frames a..=b carries whatever mounts or
    // unmounts inside it (one that grows but doesn't clip it doesn't: see `grows`).
    let transitioning = |t: usize, a: usize, b: usize| -> bool {
        let mut p = tr[t].parent;
        while let Some(i) = p {
            let mut prev: Option<&Snap> = None;
            for k in a.saturating_sub(1)..=b {
                let Some(s) = tr[i].at(k) else { continue };
                if s.flags & (GROWING | EXITING) != 0 {
                    return true;
                }
                if let Some(q) = prev
                    && ((q.op - s.op).abs() > 0.005 || (q.scale - s.scale).abs() > 0.001)
                {
                    return true;
                }
                prev = Some(s);
            }
            p = tr[i].parent;
        }
        false
    };

    // Loops (a spinner's dots, a busy ring, a blinking caret) change on most frames they're
    // mounted, as one element or as siblings taking turns; their wraps are their design.
    let loops = loops::loops(rec);
    let mut loop_mask = vec![0u64; if loops.is_empty() { 0 } else { tr.len().div_ceil(64) }];
    for &i in &loops {
        if let Some(word) = loop_mask.get_mut(i / 64) {
            *word |= 1u64 << (i % 64);
        }
    }
    let is_loop = |i: usize| loop_mask.get(i / 64).is_some_and(|&w| w & (1u64 << (i % 64)) != 0);

    // Pops: births and deaths after the settled start, reported at the outermost element.
    let mut births: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut deaths: HashMap<usize, Vec<usize>> = HashMap::new();
    for (i, t) in tr.iter().enumerate() {
        if let Some(k) = born(t)
            && k > start_frame
        {
            births.entry(k).or_default().push(i);
        }
        if let Some(k) = died(t)
            && k > start_frame
        {
            deaths.entry(k).or_default().push(i);
        }
        for w in t.frames.windows(2) {
            if w[1].0 != w[0].0 + 1 {
                if w[1].0 > start_frame {
                    births.entry(w[1].0).or_default().push(i);
                }
                let g0 = w[0].0 + 1;
                if g0 > start_frame {
                    deaths.entry(g0).or_default().push(i);
                }
            }
        }
    }
    let mut outer_set: HashSet<usize> = HashSet::new();
    let mut outer_ids: Vec<usize> = Vec::new();
    let fill_outermost = |ids: &[usize], set: &mut HashSet<usize>, out_ids: &mut Vec<usize>| {
        set.clear();
        set.extend(ids.iter().copied());
        out_ids.clear();
        out_ids.extend(ids.iter().copied().filter(|&i| {
            let mut p = tr[i].parent;
            while let Some(j) = p {
                if set.contains(&j) { return false; }
                p = tr[j].parent;
            }
            true
        }));
    };
    let paired = handovers::check(rec, &mut out);
    let mut left: HashMap<usize, Vec<(usize, Snap)>> = HashMap::new(); // frame → (track, last state) of pop-outs
    let mut ks: Vec<usize> = deaths.keys().copied().collect();
    rune_core::sort::sort_usize(&mut ks);
    for &k in &ks {
        fill_outermost(&deaths[&k], &mut outer_set, &mut outer_ids);
        for &i in &outer_ids {
            if paired.deaths.contains(&(k, i)) { continue; }
            let Some(last) = tr[i].at(k - 1).copied() else { continue };
            if !seen(&last, size) || area(&last.vis) < 16.0 || is_loop(i) || last.flags & VIRTUAL != 0 {
                continue;
            }
            // Back at the same place a few frames later: a blink, not a removal.
            if let Some(&(_, back)) = tr[i].frames.iter().find(|f| f.0 > k && f.0 <= k + 12)
                && (back.rect[1] - last.rect[1]).abs() < 4.0 && seen(&back, size)
            {
                out.push(Finding { kind: "flicker", element: short(&tr[i].path), frame: k,
                    detail: format!("vanished at opacity {:.2} and came back {} frames later at the same place", last.op, tr[i].frames.iter().find(|f| f.0 > k).unwrap().0 - k) });
                continue;
            }
            if last.op >= rule("pop-out") {
                left.entry(k).or_default().push((i, last));
                out.push(Finding { kind: "pop-out", element: short(&tr[i].path), frame: k,
                    detail: format!("unmounted at opacity {:.2}, {:.0}×{:.0} at ({:.0},{:.0}){}", last.op, last.rect[2], last.rect[3], last.rect[0], last.rect[1],
                        if transitioning(i, k - 1, k - 1) { " inside a moving container" } else { "" }) });
            } else if last.op > rule("cut-exit") {
                out.push(Finding { kind: "cut-exit", element: short(&tr[i].path), frame: k,
                    detail: format!("unmounted at opacity {:.2} before its fade reached 0", last.op) });
            }
        }
    }
    ks.clear();
    ks.extend(births.keys().copied());
    rune_core::sort::sort_usize(&mut ks);
    for &k in &ks {
        fill_outermost(&births[&k], &mut outer_set, &mut outer_ids);
        for &i in &outer_ids {
            if paired.births.contains(&(k, i)) { continue; }
            let t = &tr[i];
            let Some(first) = t.at(k).copied() else { continue };
            if first.op < rule("pop-in") || !seen(&first, size) || area(&on_window(&first.vis, size)) < 16.0 || first.flags & (GROWING | VIRTUAL) != 0 || is_loop(i) {
                continue;
            }
            let next = [t.at(k + 1).copied(), t.at(k + 2).copied()];
            let grows = next.iter().flatten().any(|s| (s.op - first.op).abs() > 0.01 || (s.scale - first.scale).abs() > 0.002
                || (s.rect[2] - first.rect[2]).abs() > 0.5 || (s.rect[3] - first.rect[3]).abs() > 0.5
                || (s.vis[2] - first.vis[2]).abs() > 0.5 || (s.vis[3] - first.vis[3]).abs() > 0.5)
                // A row mounting under a point tall that grows open, however gently it starts.
                || first.rect[3] < 1.0 && (k + 1..=k.saturating_add((0.25 * safe_hz(rec.hz)) as usize).min(rec.frames)).filter_map(|j| t.at(j)).any(|s| s.rect[3] >= 1.0);
            if grows || transitioning(i, k, k + 2) {
                continue;
            }
            let moved = next[0].or(next[1]).map_or(0.0, |s| (s.rect[0] - first.rect[0]).abs().max((s.rect[1] - first.rect[1]).abs()));
            let handoff = left.get(&k).and_then(|l| l.iter().find(|(j, _)| tr[*j].text.is_some() && tr[*j].text == t.text || last_seg(&tr[*j].path) == last_seg(&t.path)));
            let mut detail = format!("mounted at opacity {:.2}, {:.0}×{:.0} at ({:.0},{:.0}) with no transition", first.op, first.rect[2], first.rect[3], first.rect[0], first.rect[1]);
            if let Some((j, s)) = handoff {
                write!(detail, "; replaces {} which vanished from ({:.0},{:.0}) this frame (identity lost)", short(&tr[*j].path), s.rect[0], s.rect[1]).ok();
            }
            if moved >= rule("appear-then-jump") {
                out.push(Finding { kind: "appear-then-jump", element: short(&t.path), frame: k, detail: format!("{detail}, then moved {moved:.0} pt") });
            } else {
                out.push(Finding { kind: "pop-in", element: short(&t.path), frame: k, detail });
            }
        }
    }

    // Geometry, per track and axis.
    let riding = |i: usize, k: usize, axis: usize, d: f32| -> bool {
        if axis >= 2 { return false; }
        let Some(p) = tr[i].parent else { return false };
        match (tr[p].at(k), tr[p].at(k - 1)) {
            (Some(a), Some(b)) => (edge(a, axis) - edge(b, axis) - d).abs() < 0.25,
            _ => false,
        }
    };
    // An instant toggle (a disclosure opening on a tap) reflows what's beside it in that frame.
    // An element pushed by exactly the height another changed by, the edge between them moving
    // with it, on an input's frame, is that toggle's; it's reported where the height changed.
    let inside = |a: &str, b: &str| a.len() > b.len() && a.starts_with(b) && a.as_bytes()[b.len()] == b'/';
    let jump_tol = rule("jump");
    // `pushed` is only called when `|step| >= jump_tol`; any finite `|dh| <= min_push_dh` fails
    // `||dh| - |step|| <= 0.25` with slack against `f32` rounding (non-finite/NaN stays indexed).
    let min_push_dh = if jump_tol.is_finite() {
        (jump_tol - 0.5).min(jump_tol * 0.75).max(0.0)
    } else {
        0.0
    };
    let height_changed_cell: OnceCell<HashMap<usize, Vec<(usize, [f32; 4])>>> = OnceCell::new();
    let pushed = |i: usize, k: usize, axis: usize, d: f32| -> bool {
        if axis != 1 || !input_between(k - 1, k) { return false; }
        let Some(a) = tr[i].at(k - 1) else { return false };
        let by_frame = height_changed_cell.get_or_init(|| {
            build_height_changed(tr, &input_frames, start_frame, min_push_dh)
        });
        let Some(entries) = by_frame.get(&k) else { return false };
        let path_i = tr[i].path.as_str();
        entries.iter().any(|&(j, [oa_y, oa_h, ob_y, ob_h])| {
            if j == i || ((ob_h - oa_h).abs() - d.abs()).abs() > 0.25 { return false; }
            let (top, bottom) = (ob_y - oa_y, ob_y + ob_h - oa_y - oa_h);
            let above = oa_y + oa_h <= a.rect[1] + 0.5 && (bottom - d).abs() < 0.25;
            let below = oa_y >= a.rect[1] + a.rect[3] - 0.5 && (top - d).abs() < 0.25;
            if !above && !below { return false; }
            let path_j = tr[j].path.as_str();
            !inside(path_i, path_j) && !inside(path_j, path_i)
        })
    };
    // How many of what `i` holds show on frames k - 1 and k and move there by `d` with it, as a
    // scroll's rows do when its content jumps though the content's visible part stays put.
    // With `entering`, also those it brings into view from just off it with no input on the
    // way: content that teleports pops in a row that didn't show the frame before.
    let by_path_cell: OnceCell<Vec<usize>> = OnceCell::new();
    let carried = |i: usize, k: usize, axis: usize, d: f32, entering: bool| -> usize {
        if axis >= 2 { return 0; }
        let entering = entering && !input_between(k - 1, k);
        let by_path = by_path_cell.get_or_init(|| {
            let mut idx: Vec<usize> = (0..tr.len()).collect();
            rune_core::sort::small_sort_unstable_by(&mut idx, |&a, &b| {
                (tr[a].path.as_bytes(), a) < (tr[b].path.as_bytes(), b)
            });
            idx
        });
        let parent = tr[i].path.as_str();
        let start = by_path.partition_point(|&idx| lt_slash_prefix(tr[idx].path.as_bytes(), parent.as_bytes()));
        let rel_end = by_path[start..].partition_point(|&idx| inside(&tr[idx].path, parent));
        by_path[start..start + rel_end].iter().filter(|&&idx| {
            let c = &tr[idx];
            let (Some(a), Some(b)) = (c.at(k - 1), c.at(k)) else { return false };
            if !seen(b, size) || (edge(b, axis) - edge(a, axis) - d).abs() >= 0.25 { return false; }
            if seen(a, size) { return (shown_edge(b, axis, size) - shown_edge(a, axis, size) - d).abs() < 0.25; }
            entering && b.op >= rule("faint") && b.flags & INK != 0 && b.flags & (GROWING | EXITING) == 0
        }).count()
    };
    // Witnessed anchor checks run before generic geometry heuristics and survive loads/intents/dedup.
    let mut witnessed: Vec<Finding> = Vec::new();
    anchors::check(rec, &mut witnessed);
    let mut geo: Vec<(usize, Finding)> = painted::painted(rec, &loops);
    let mut d: Vec<Option<f32>> = Vec::new();
    let mut vals: Vec<f32> = Vec::new();
    let mut signs: Vec<f32> = Vec::new();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for (i, t) in tr.iter().enumerate() {
        if is_loop(i) || t.frames.len() < 3 { continue; }
        #[allow(clippy::needless_range_loop, reason = "axis is an edge index into AXES, not a per-item walk")]
        for axis in 0..4 {
            // Deltas between consecutive frames, None across a gap.
            let fs = &t.frames;
            d.clear();
            d.extend((1..fs.len()).map(|j| (fs[j].0 == fs[j - 1].0 + 1).then(|| edge(&fs[j].1, axis) - edge(&fs[j - 1].1, axis))));
            // A jump or jerk is judged on what shows: the visible part moves with it, or what it
            // holds that shows does. A fold dropping its rows above the window steps its top and
            // height with the scroll offset, and nothing that shows moves.
            let vd = |j: usize| if fs[j].0 == fs[j - 1].0 + 1 { shown_edge(&fs[j].1, axis, size) - shown_edge(&fs[j - 1].1, axis, size) } else { 0.0 };
            let clipped = |j: usize| area(&on_window(&fs[j].1.vis, size)) + 1.0 < area(&fs[j].1.rect);
            let hidden = |j: usize| fs[j].1.flags & VIRTUAL != 0 || !seen(&fs[j].1, size) || fs[j].1.op < rule("faint");
            // The box of words still arriving (a streaming link's) takes each new word at once.
            let grew = |k: usize| t.words.iter().position(|w| w.0 == k).is_some_and(|p| p > 0 && starts_with_words(&t.words[p].1, &t.words[p - 1].1));
            for j in 1..fs.len() {
                let Some(step) = d[j - 1] else { continue };
                let k = fs[j].0;
                if k <= rec.start || hidden(j) || hidden(j - 1) || fs[j].1.flags & GROWING != 0 && axis == 3 { continue; }
                let live = (fs[j].1.flags | fs[j - 1].1.flags) & LIVE != 0;
                // A scroll under a hand, or one gliding over frames, moves as it should. One that
                // lands in a single frame with nothing asking for it is a teleport.
                let scrolling = (fs[j].1.flags | fs[j - 1].1.flags) & SCROLLING != 0;
                let prev_step = if j >= 2 { d[j - 2] } else { None };
                let before = prev_step.unwrap_or(0.0);
                let after = d.get(j).copied().flatten().unwrap_or(0.0);
                let riders = |entering| if clipped(j) || clipped(j - 1) { carried(i, k, axis, step, entering) } else { 0 };
                if !live && step.abs() >= jump_tol && before.abs() < 0.5 && after.abs() < 0.5 {
                    // An input's scroll cut moves a row with the content it scrolls in. A virtual
                    // list's stack can move by less, as rows above it unmount into its space.
                    let cut = axis < 2 && input_between(k - 1, k) && (own_edge(&fs[j].1, axis) - own_edge(&fs[j - 1].1, axis)).abs() < 0.25;
                    if scrolling && input_between(k - 1, k) || cut || riding(i, k, axis, step) || pushed(i, k, axis, step) || grew(k) { continue; }
                    let riders = riders(true);
                    if vd(j).abs() < jump_tol && riders == 0 { continue; }
                    let appeared = born(t) == Some(fs[j - 1].0) && fs[j - 1].0 > rec.start;
                    let scroll_content = axis == 1 && fs[j].1.rect[3] > fs[j].1.vis[3] + 1.0 && riders >= 3;
                    let kind = if appeared { "appear-then-jump" } else if scroll_content { "offset-jump" } else { "jump" };
                    geo.push((i, Finding { kind, element: short(&t.path), frame: k,
                        detail: format!("{} {:.1} → {:.1} ({:+.1} pt) in one frame{}", AXES[axis], edge(&fs[j - 1].1, axis), edge(&fs[j].1, axis), step,
                            if scroll_content { format!(", carrying {riders} elements") } else { String::new() }) }));
                } else if step.abs() >= rule("step-snap")
                    && prev_step.is_some_and(|b| b.abs() < 0.5)
                    && after.abs() >= 0.5
                    && (after * step <= 0.0 || after.abs() <= step.abs() * 0.75)
                    && !user_input_between(rec, k - 1, k)
                    && rec.instant.get(k) != Some(&true)
                    && !t.paint_at(k).is_some_and(|p| p.instant)
                {
                    if riding(i, k, axis, step) || grew(k) { continue; }
                    if vd(j).abs() < rule("step-snap") && riders(true) == 0 { continue; }
                    geo.push((i, Finding { kind: "step-snap", element: short(&t.path), frame: k,
                        detail: format!("{} {:.1} → {:.1} ({:+.1} pt) from rest, then {:+.1} pt", AXES[axis], edge(&fs[j - 1].1, axis), edge(&fs[j].1, axis), step, after) }));
                } else if !live && !scrolling && (step - before).abs() > rule("jerk") && before.abs() >= 0.5 && step.abs() >= 0.5 {
                    if riding(i, k, axis, step) { continue; }
                    if j >= 2 && (vd(j) - vd(j - 1)).abs() <= rule("jerk") && riders(false) == 0 { continue; }
                    geo.push((i, Finding { kind: "jerk", element: short(&t.path), frame: k,
                        detail: format!("{} step {:+.1} → {:+.1} pt/frame ({:.0} → {:.0} pt/s)", AXES[axis], before, step, before as f64 * rec.hz, step as f64 * rec.hz) }));
                }
            }
            // Motion segments: frames that move this edge against its scroll, through the odd
            // still frame at a turn (a spring's peak), until it rests three frames. A one-frame
            // offscreen scroll rebase (a capped fold landing its lifted remainder into the
            // pinned scroll offset while the element's screen edge stays continuous) starts a
            // new coordinate origin rather than reversing the glide.
            let scroll_step = |idx: usize| -> f32 {
                if axis >= 2 || idx == 0 || fs[idx].0 != fs[idx - 1].0 + 1 { return 0.0; }
                fs[idx].1.scrolled.get(axis).copied().unwrap_or(0.0) - fs[idx - 1].1.scrolled.get(axis).copied().unwrap_or(0.0)
            };
            d.clear();
            d.extend((1..fs.len()).map(|j| {
                if fs[j].0 != fs[j - 1].0 + 1 { return None; }
                if axis < 2 {
                    let (ds, prev_ds) = (scroll_step(j), scroll_step(j - 1));
                    let next_ds = if j + 1 < fs.len() { scroll_step(j + 1) } else { 0.0 };
                    let de = edge(&fs[j].1, axis) - edge(&fs[j - 1].1, axis);
                    let prev_de = if j >= 2 && fs[j - 1].0 == fs[j - 2].0 + 1 {
                        edge(&fs[j - 1].1, axis) - edge(&fs[j - 2].1, axis)
                    } else {
                        0.0
                    };
                    if (ds - prev_ds).abs() >= rule("offset-jump")
                        && (ds - next_ds).abs() >= rule("offset-jump")
                        && (de - prev_de).abs() < jump_tol
                    {
                        return None;
                    }
                }
                Some(own_edge(&fs[j].1, axis) - own_edge(&fs[j - 1].1, axis))
            }));
            let moving = |j: usize| d[j - 1].is_some_and(|x| x.abs() > 0.01);
            let mut j = 1;
            while j < fs.len() {
                if !moving(j) { j += 1; continue; }
                let a = j;
                let mut b = j;
                while j < fs.len() && d[j - 1].is_some() && j - b <= 3 {
                    if moving(j) { b = j; }
                    j += 1;
                }
                j = b + 1; // fs[a-1..=b] is the segment
                if b - a + 1 < 3 { continue; }
                let seg = &fs[a - 1..=b];
                let (k0, k1) = (seg[0].0, seg[seg.len() - 1].0);
                if k1 <= rec.start || seg.iter().all(|f| !seen(&f.1, size) || f.1.op < rule("faint")) || seg.iter().any(|f| f.1.flags & (LIVE | VIRTUAL) != 0) { continue; }
                if input_between(k0 + 1, k1) { continue; } // retargeted mid-flight
                vals.clear();
                vals.extend(seg.iter().map(|f| own_edge(&f.1, axis)));
                let (start, rest) = (vals[0], vals[vals.len() - 1]);
                let travel = rest - start;
                signs.clear();
                let mut last = start;
                for &v in &vals[1..] {
                    if (v - last).abs() > 0.05 {
                        let s = (v - last).signum();
                        if signs.last() != Some(&s) { signs.push(s); }
                        last = v;
                    }
                }
                let reversals = signs.len().saturating_sub(1);
                if reversals == 0 || excursion::centered_rotation_aabb(seg) { continue; }
                let dir = if travel.abs() > 0.5 { travel.signum() } else { signs[0] };
                let past = vals.iter().map(|v| (v - rest) * dir).fold(0.0f32, f32::max);
                let back = vals.iter().map(|v| (start - v) * dir).fold(0.0f32, f32::max);
                let amp = vals.iter().cloned().fold(f32::MIN, f32::max) - vals.iter().cloned().fold(f32::MAX, f32::min);
                let (kind, detail) = if past >= rule("overshoot") && travel.abs() > 0.5 {
                    ("overshoot", format!("{} {start:.1} → {rest:.1} passes its rest by {past:.1} pt ({:.0}%)", AXES[axis], 100.0 * past / travel.abs()))
                } else if reversals >= 2 && amp >= rule("jiggle") {
                    ("jiggle", format!("{} reverses {reversals}× over {amp:.1} pt ({start:.1} → {rest:.1})", AXES[axis]))
                } else if back >= rule("reversal") {
                    ("reversal", format!("{} {start:.1} → {rest:.1} heads {back:.1} pt the wrong way first", AXES[axis]))
                } else if travel.abs() <= 0.5 && amp >= rule("reversal") {
                    ("reversal", format!("{} goes {amp:.1} pt out from {start:.1} and back", AXES[axis]))
                } else { continue };
                geo.push((i, Finding { kind, element: short(&t.path), frame: k0 + 1, detail: format!("{detail} over frames {}–{k1}", k0 + 1) }));
            }
        }
        // Opacity dips that come back.
        let fs = &t.frames;
        spans.clear();
        let mut j = 0;
        while j < fs.len() {
            let s = fs[j].1;
            if fs[j].0 <= rec.start || s.op < 0.6 || s.flags & EXITING != 0 || s.flags & INK == 0 || !seen(&s, size) { j += 1; continue; }
            let horizon = fs[j].0.saturating_add((0.3 * safe_hz(rec.hz)) as usize);
            let mut low = s.op;
            let mut low_at = j;
            let mut back = None;
            let mut m = j + 1;
            while m < fs.len() && fs[m].0 <= horizon && fs[m].0 == fs[m - 1].0 + 1 {
                if fs[m].1.op < low { low = fs[m].1.op; low_at = m; }
                if low <= s.op - rule("flicker") && fs[m].1.op >= s.op - 0.1 { back = Some(m); break; }
                m += 1;
            }
            // One input taking it away and another bringing it back (a toggle pressed twice
            // quickly) is them answered, not a flicker.
            let answered = |m: usize| rec.inputs.iter().filter(|x| x.0 > fs[j].0 && x.0 <= fs[m].0).count() >= 2;
            if let Some(m) = back.filter(|&m| answered(m)) {
                j = m + 1;
            } else if let Some(m) = back {
                geo.push((i, Finding { kind: "flicker", element: short(&t.path), frame: fs[low_at].0,
                    detail: format!("opacity {:.2} → {:.2} → {:.2} over frames {}–{}", s.op, low, fs[m].1.op, fs[j].0, fs[m].0) }));
                spans.push((fs[j].0, fs[m].0));
                j = m + 1;
            } else {
                j += 1;
            }
        }
        // Words that change in place instead of rolling or crossfading. Words that grow or
        // shrink from the same start (streaming, a reveal) aren't a swap, nor is a count or a
        // clock ticking ("1s" → "2s", "54.4K" → "64.6K") unless the app rolls its numbers.
        for w in t.words.windows(2) {
            let ((_, old), (k, new)) = (&w[0], &w[1]);
            let (Some(a), Some(b)) = (t.at(k.wrapping_sub(1)), t.at(*k)) else { continue };
            if *k <= rec.start || parents.contains(&i) || starts_with_words(new, old) || starts_with_words(old, new) || !rec.counts_roll && ticks(old, new) { continue; }
            if (a.flags | b.flags) & (LIVE | EXITING | VIRTUAL) != 0 || a.op.min(b.op) < rule("text-swap") || !seen(b, size) { continue; }
            geo.push((i, Finding { kind: "text-swap", element: short(&t.path), frame: *k, detail: format!("\"{old}\" → \"{new}\" in one frame") }));
        }
        // Opacity that steps instead of fading.
        for w in fs.windows(2) {
            let (a, b) = (&w[0].1, &w[1].1);
            if w[1].0 != w[0].0 + 1 || w[1].0 <= rec.start || (a.op - b.op).abs() < rule("fade-snap") { continue; }
            let shown = if b.op > a.op { b } else { a };
            if spans.iter().any(|&(a, b)| w[1].0 >= a && w[1].0 <= b) { continue; }
            if !seen(shown, size) || shown.flags & INK == 0 || area(&on_window(&shown.vis, size)) < 16.0 || (a.flags | b.flags) & (EXITING | VIRTUAL) != 0 { continue; }
            geo.push((i, Finding { kind: "fade-snap", element: short(&t.path), frame: w[1].0,
                detail: format!("opacity {:.2} → {:.2} in one frame", a.op, b.op) }));
        }
    }
    excursion::check(rec, &loops, &mut geo);
    scroll::pinned_tail_jitter(rec, &loops, &mut geo);
    // A child that rides its parent's motion is reported at the parent.
    let reported: HashSet<(usize, &str, usize)> = geo.iter().map(|(i, f)| (*i, f.kind, f.frame)).collect();
    for (i, f) in geo.iter() {
        let mut p = tr[*i].parent;
        let mut dup = false;
        while let Some(j) = p {
            if ["reversal", "overshoot", "jiggle", "excursion", "pinned-tail-jitter", "step-snap", "flicker", "jerk", "fade-snap", "snap", "flash", "changes-twice"].contains(&f.kind) && (0..=2).any(|o| reported.contains(&(j, f.kind, f.frame.saturating_sub(o))) || reported.contains(&(j, f.kind, f.frame + o))) {
                dup = true;
                break;
            }
            p = tr[j].parent;
        }
        if !dup { out.push(f.clone()); }
    }

    lifecycle::check(rec, &loops, &mut out);
    loops::jumps(rec, &mut out);
    commits::scroll_commits(rec, &mut out);
    scroll::check(rec, &mut out);
    scroll::unpinned(rec, &mut out);
    scroll::fold_header_overlap(rec, &mut out);
    overlap::check(rec, &mut out);
    series::transient_dwell(rec, &loops, &parents, &mut out);
    kicks::kicks(rec, &loops, &mut out);
    jitter::check(rec, &loops, &mut out);
    // A load swaps the page in on its frame: what mounts, unmounts or moves then is the swap.
    out.retain(|f| !(["pop-in", "pop-out", "jump", "step-snap", "offset-jump", "appear-then-jump", "fade-snap"].contains(&f.kind)
        && rec.loads.iter().any(|&l| f.frame >= l && f.frame <= l + 2)));
    painted::intended(rec, &mut out);
    folds::check(rec, &loops, &mut witnessed);
    viewport::check(rec, &mut witnessed);
    exits::check(rec, &mut witnessed);
    ownership::check(rec, &mut witnessed);
    seams::check(rec, &mut witnessed);
    contracts::check(rec, &mut witnessed);
    out.extend(witnessed);
    let pixels = regions::regions(rec, &loops, &out);
    out.extend(pixels);
    for (frame, element, detail, more) in &rec.invariants {
        let detail = if *more > 0 {
            format!("{detail} (and {more} later frames)")
        } else {
            detail.clone()
        };
        out.push(Finding { kind: "invariant", element: short(element), frame: *frame, detail });
    }
    if out.len() > 1 && !out.is_sorted_by_key(|f| (f.frame, f.kind)) {
        // Pair with the original index so `(frame, kind)` (> 64 bits) stays stable without
        // pulling in `driftsort`.
        let mut indexed: Vec<(usize, Finding)> = out.into_iter().enumerate().collect();
        rune_core::sort::small_sort_unstable_by(&mut indexed, |a, b| {
            (a.1.frame, a.1.kind, a.0) < (b.1.frame, b.1.kind, b.0)
        });
        out = indexed.into_iter().map(|(_, f)| f).collect();
    }
    out
}

fn lt_slash_prefix(s: &[u8], prefix: &[u8]) -> bool {
    let common = s.len().min(prefix.len());
    match s[..common].cmp(&prefix[..common]) {
        Ordering::Less => true,
        Ordering::Greater => false,
        Ordering::Equal => s.len() <= prefix.len() || s[prefix.len()] < b'/',
    }
}

fn strict_frames(fs: &[(usize, Snap)]) -> bool { fs.windows(2).all(|w| w[0].0 < w[1].0) }

/// Indexes `(track_idx, [oa_y, oa_h, ob_y, ob_h])` per post-start frame `k` adjacent to an input
/// where `|ob_h - oa_h| > min_dh` (or `NaN`, which survives `pushed`'s `> 0.25` rejection).
/// Expects `input_frames` strictly ascending; non-strict `Track::frames` (offline JSON replays
/// with duplicate or unsorted frame keys) fall back to `Track::at` verbatim.
fn build_height_changed(
    tr: &[Track],
    input_frames: &[usize],
    start_frame: usize,
    min_dh: f32,
) -> HashMap<usize, Vec<(usize, [f32; 4])>> {
    let mut by_frame: HashMap<usize, Vec<(usize, [f32; 4])>> = HashMap::new();
    let mut active_k: Vec<usize> = Vec::with_capacity(input_frames.len().saturating_mul(2));
    for &kf in input_frames {
        if kf > start_frame { active_k.push(kf); }
        if let Some(next) = kf.checked_add(1) && next > start_frame { active_k.push(next); }
    }
    active_k.dedup();
    if active_k.is_empty() { return by_frame; }
    let mut dup_ks: Vec<usize> = Vec::new();
    for (j, o) in tr.iter().enumerate() {
        let fs = &o.frames;
        if fs.len() < 2 { continue; }
        let mut record = |k: usize, oa: &Snap, ob: &Snap| {
            let dh = ob.rect[3] - oa.rect[3];
            if dh.abs() > min_dh || dh.is_nan() {
                by_frame.entry(k).or_default().push((j, [oa.rect[1], oa.rect[3], ob.rect[1], ob.rect[3]]));
            }
        };
        if !strict_frames(fs) {
            if active_k.len() <= fs.len() {
                for &k in &active_k {
                    if let (Some(oa), Some(ob)) = (o.at(k - 1), o.at(k)) { record(k, oa, ob); }
                }
            } else {
                dup_ks.clear();
                dup_ks.extend(fs.iter().map(|f| f.0).filter(|&k| k > start_frame));
                rune_core::sort::sort_usize(&mut dup_ks);
                dup_ks.dedup();
                for &k in &dup_ks {
                    if active_k.binary_search(&k).is_ok()
                        && let (Some(oa), Some(ob)) = (o.at(k - 1), o.at(k))
                    {
                        record(k, oa, ob);
                    }
                }
            }
            continue;
        }
        let lo = active_k.partition_point(|&k| k <= fs[0].0);
        let hi = lo + active_k[lo..].partition_point(|&k| k <= fs[fs.len() - 1].0);
        if lo == hi { continue; }
        let candidates = &active_k[lo..hi];
        if candidates.len() <= fs.len() / 8 {
            for &k in candidates {
                if let Ok(pos) = fs.binary_search_by_key(&k, |f| f.0)
                    && pos > 0
                    && fs[pos - 1].0 == k - 1
                {
                    record(k, &fs[pos - 1].1, &fs[pos].1);
                }
            }
        } else {
            let mut ci = 0;
            for w in fs.windows(2) {
                let k = w[1].0;
                if w[0].0.checked_add(1) != Some(k) { continue; }
                while ci < candidates.len() && candidates[ci] < k { ci += 1; }
                if ci == candidates.len() { break; }
                if candidates[ci] == k {
                    record(k, &w[0].1, &w[1].1);
                    ci += 1;
                }
            }
        }
    }
    by_frame
}

#[doc(hidden)] pub fn last_seg(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}
