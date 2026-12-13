//! `El::on_visible` and `El::on_intersection`: telling an element when it comes on screen, leaves,
//! or crosses configured area-ratio thresholds, as a web page's `IntersectionObserver` does. Both
//! read where each frame drew the element, after scroll viewports, ancestor clips, effective
//! opacity, and a web page's own scroll (`App::web_document`).
use super::*;

/// Last reported visibility state for an element across frames.
#[derive(Clone, Copy, Default)]
pub(in crate::runtime) struct VisibleState {
    pub visible: bool,
    pub intersection_bucket: u32,
}

/// Whether `rect` (`[x, y, w, h]`) counts as on screen in a window `view` points big: half of
/// what the window could show of it shows (all of it if it fits, or a window's height or width
/// of it if it is taller or wider than the window).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn on_screen(rect: [f32; 4], view: (f32, f32)) -> bool {
    on_screen_clipped(rect, NO_CLIP, view)
}

/// Whether `rect` (`[x, y, w, h]`) counts as on screen in a window `view` points big after
/// intersecting composed ancestor scroll/clip bounds `clip` (`[x0, y0, x1, y1]` in window points).
///
/// Each axis of the 50% threshold caps `rect` at `min(view, clip_extent)` so an element taller or
/// wider than its scroll or clip container still counts as visible when covering at least half of
/// that container, while a container peeking slightly into the window edge keeps its threshold.
pub(crate) fn on_screen_clipped(rect: [f32; 4], clip: [f32; 4], view: (f32, f32)) -> bool {
    let clip_w = clip[2] - clip[0];
    let clip_h = clip[3] - clip[1];
    if !(rect[2] > 0.0 && rect[3] > 0.0 && clip_w > 0.0 && clip_h > 0.0 && view.0 > 0.0 && view.1 > 0.0) {
        return false;
    }
    let bx0 = clip[0].max(0.0);
    let by0 = clip[1].max(0.0);
    let bx1 = clip[2].min(view.0);
    let by1 = clip[3].min(view.1);
    let w = (rect[0] + rect[2]).min(bx1) - rect[0].max(bx0);
    let h = (rect[1] + rect[3]).min(by1) - rect[1].max(by0);
    if !(w > 0.0 && h > 0.0) { return false; }
    let need = 0.5 * rect[2].min(view.0).min(clip_w) * rect[3].min(view.1).min(clip_h);
    w * h >= need
}

/// Computes an [`crate::IntersectionEntry`] for `target` (`[x, y, w, h]`) against `root`
/// (`[x, y, w, h]`, `None` when a custom root selector matched no ancestor), expanded by
/// `root_margin` (`[top, right, bottom, left]`, positive expands outward, negative shrinks
/// inward), clipped by optional ancestor bounds `clip` (`[x0, y0, x1, y1]`), and gated by
/// `opaque` (effective opacity > 0).
///
/// Finite non-negative zero-area targets (`w == 0.0 || h == 0.0`) follow W3C IntersectionObserver
/// §2.2.3: when their line or point lies within the non-empty clipped root rect (strict overlap on
/// any positive-extent axis, inclusive bounds on any zero-extent axis), they report
/// `is_intersecting = true` and `intersection_ratio = 1.0`.
pub(crate) fn compute_intersection(
    target: [f32; 4],
    root: Option<[f32; 4]>,
    root_margin: [f32; 4],
    clip: Option<[f32; 4]>,
    opaque: bool,
) -> crate::IntersectionEntry {
    let target_rect = [
        target[0],
        target[1],
        if target[2] > 0.0 { target[2] } else { 0.0 },
        if target[3] > 0.0 { target[3] } else { 0.0 },
    ];
    let empty = |root_rect: [f32; 4]| crate::IntersectionEntry {
        is_intersecting: false,
        intersection_ratio: 0.0,
        intersection_rect: [0.0; 4],
        target_rect,
        root_rect,
    };
    let Some(root) = root else { return empty([0.0; 4]); };
    if !(root[2] > 0.0 && root[3] > 0.0) {
        return empty([0.0; 4]);
    }
    let [mt, mr, mb, ml] = root_margin;
    let rx0 = root[0] - ml;
    let ry0 = root[1] - mt;
    let rx1 = root[0] + root[2] + mr;
    let ry1 = root[1] + root[3] + mb;
    let rw = rx1 - rx0;
    let rh = ry1 - ry0;
    if !(rw > 0.0 && rh > 0.0) {
        return empty([0.0; 4]);
    }
    let root_rect = [rx0, ry0, rw, rh];
    let valid_target =
        target.iter().all(|v| v.is_finite()) && target[2] >= 0.0 && target[3] >= 0.0;
    if !opaque || !valid_target {
        return empty(root_rect);
    }
    let (tw, th) = (target_rect[2], target_rect[3]);
    let [bx0, by0, bx1, by1] = match clip {
        Some([cx0, cy0, cx1, cy1]) => {
            if cx0.is_nan() || cy0.is_nan() || cx1.is_nan() || cy1.is_nan() {
                return empty(root_rect);
            }
            [rx0.max(cx0), ry0.max(cy0), rx1.min(cx1), ry1.min(cy1)]
        }
        None => [rx0, ry0, rx1, ry1],
    };
    if !(bx1 > bx0 && by1 > by0) {
        return empty(root_rect);
    }
    let ix0 = target_rect[0].max(bx0);
    let iy0 = target_rect[1].max(by0);
    let ix1 = (target_rect[0] + tw).min(bx1);
    let iy1 = (target_rect[1] + th).min(by1);
    let iw = ix1 - ix0;
    let ih = iy1 - iy0;
    let x_ok = if tw > 0.0 { iw > 0.0 } else { iw >= 0.0 };
    let y_ok = if th > 0.0 { ih > 0.0 } else { ih >= 0.0 };
    if !(x_ok && y_ok) {
        return empty(root_rect);
    }
    let ratio = if tw == 0.0 || th == 0.0 || (iw >= tw && ih >= th) {
        1.0
    } else {
        ((f64::from(iw) * f64::from(ih)) / (f64::from(tw) * f64::from(th))).clamp(0.0, 1.0) as f32
    };
    crate::IntersectionEntry {
        is_intersecting: true,
        intersection_ratio: ratio,
        intersection_rect: [ix0, iy0, iw, ih],
        target_rect,
        root_rect,
    }
}

/// Counts how many sorted ascending `thresholds` in `0.0..=1.0` are currently met.
///
/// Non-intersecting elements always sit in bucket `0`. A `0.0` threshold is reached as soon as
/// `is_intersecting` is `true` (even for tiny positive overlaps); positive thresholds require
/// `ratio >= t`. Callbacks fire strictly when this bucket changes between frames.
pub(crate) fn threshold_bucket(is_intersecting: bool, ratio: f32, thresholds: &[f32]) -> u32 {
    if !is_intersecting {
        return 0;
    }
    let mut count = 0u32;
    for &t in thresholds {
        if t <= 0.0 || ratio >= t {
            count += 1;
        } else {
            break;
        }
    }
    count
}

impl RuntimeCore {
    fn find_ancestor_named(&self, mut cursor: Option<usize>, selector: &str) -> Option<usize> {
        while let Some(a) = cursor {
            let node = &self.tree.nodes[a];
            if node.named(selector) {
                return Some(a);
            }
            cursor = node.parent();
        }
        None
    }

    fn window_clip_from_raw(raw: [f32; 4], scale: f32, page_top: f32) -> Option<[f32; 4]> {
        if raw == NO_CLIP {
            return None;
        }
        let edge = |v: f32, sentinel: f32, fallback: f32, offset: f32| {
            if v == sentinel { fallback } else { v / scale - offset }
        };
        Some([
            edge(raw[0], NO_CLIP[0], f32::NEG_INFINITY, 0.0),
            edge(raw[1], NO_CLIP[1], f32::NEG_INFINITY, page_top),
            edge(raw[2], NO_CLIP[2], f32::INFINITY, 0.0),
            edge(raw[3], NO_CLIP[3], f32::INFINITY, page_top),
        ])
    }

    /// Composed drawn clip bounds of clipping ancestors strictly between `cursor` and `root_idx`
    /// (in window points, with `page_top` subtracted from Y). Excludes `root_idx` itself so a
    /// positive `root_margin` can expand past `root_idx`'s own scroll/clip bounds for prefetch.
    pub(super) fn intermediate_clip_between(&self, mut cursor: Option<usize>, root_idx: usize, page_top: f32) -> Option<[f32; 4]> {
        let mut bounds: Option<[f32; 4]> = None;
        while let Some(a) = cursor {
            if a == root_idx {
                break;
            }
            let an = &self.tree.nodes[a];
            if let Some(&ad) = self.paint.drawn.get(a) {
                let clips_both = an.scroll.is_some()
                    || an.collapsing()
                    || an.vis.cold.get().is_some_and(|vc| vc.clip_radius.is_some() || vc.clip_corners.is_some());
                let rect_axes = if clips_both {
                    Some(crate::el::ClipAxes::Both)
                } else {
                    an.vis.cold.get().and_then(|vc| vc.clip.map(|_| vc.clip_axes))
                };
                if let Some(axes) = rect_axes {
                    let raw = [ad[0], ad[1] - page_top, ad[0] + ad[2], ad[1] - page_top + ad[3]];
                    let b = axes.intersect([f32::NEG_INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::INFINITY], raw);
                    bounds = Some(bounds.map_or(b, |cur| intersect(cur, b)));
                }
                if rect_axes.is_none_or(|ax| !ax.y())
                    && self.paint.row_mask.get(a).copied().is_some_and(|m| m >= 0.0)
                {
                    let bottom = ad[1] - page_top + ad[3];
                    bounds = Some(bounds.map_or(
                        [f32::NEG_INFINITY, f32::NEG_INFINITY, f32::INFINITY, bottom],
                        |cur| [cur[0], cur[1], cur[2], cur[3].min(bottom)],
                    ));
                }
            }
            cursor = an.parent();
        }
        bounds
    }

    #[inline]
    fn visible_input_for(&self, i: usize, top: f32) -> layout_read::reports::VisibleInput {
        let n = &self.tree.nodes[i];
        let drawn = self.paint.drawn.get(i).map(|r| r.map(f32::to_bits));
        let presented = self.scene.presented(n.id).is_some();
        let opaque = presented
            && self.paint.inh_scratch.get(i).is_some_and(|h| !h.anchor_hidden() && h.opacity > 0.0)
            && self.tree.effective_layer_opacity(i) > 0.0;
        let clip = self.screen_clip_of_parent(n.parent()).map(f32::to_bits);
        let (root_drawn, inter_clip) = match n.handlers.get()
            .and_then(|h| h.on_intersection.as_deref())
            .and_then(|obs| obs.root.as_deref())
        {
            Some(selector) => match self.find_ancestor_named(n.parent(), selector) {
                Some(root_idx) => (
                    self.paint.drawn.get(root_idx).map(|r| r.map(f32::to_bits)),
                    self.intermediate_clip_between(n.parent(), root_idx, top).map(|r| r.map(f32::to_bits)),
                ),
                None => (None, None),
            },
            None => (None, None),
        };
        layout_read::reports::VisibleInput::new(drawn, clip, opaque, root_drawn, inter_clip)
    }

    /// Queues `on_visible` and `on_intersection` for elements whose visibility state or crossed
    /// threshold bucket changed since the last frame. True when it queued any.
    pub(super) fn report_visible(&mut self) -> bool {
        if !self.tree.has_drawn_layout() && self.commit.visible_fired_empty() { return false; }
        let observers = self.node_lists();
        if observers.on_visible.is_empty() && self.commit.visible_fired_empty() { return false; }
        // A page draws a band that starts above the window and ends below it; what's on screen is
        // the window inside the band, not the band.
        let (top, view) = self.page_window();
        let s = self.env.scale;
        let commit_gen = self.commit.commit_gen();
        let nodes_gen = self.tree.nodes_gen();
        let retained_splices = self.commit.retained.stats.splices;
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        let no_exiting = self.scene.exiting().is_empty() && self.tree.nodes.len() == present_len;
        let (top_bits, view_bits, vp_w_bits, scale_bits) =
            (top.to_bits(), view.to_bits(), self.viewport.0.to_bits(), s.to_bits());
        let mut entries = std::mem::take(&mut self.tree.report_gates.visible.entries);
        let mut cached_sig: Option<u64> = None;
        let (header_same, retained_hit) = {
            let gate = &self.tree.report_gates.visible;
            let base_ok = gate.active
                && gate.page_top_bits == top_bits
                && gate.page_view_bits == view_bits
                && gate.vp_w_bits == vp_w_bits
                && gate.scale_bits == scale_bits
                && entries.len() == observers.on_visible.len();
            let exact_tree = gate.commit_gen == commit_gen && gate.nodes_gen == nodes_gen;
            let retained = base_ok
                && !exact_tree
                && no_exiting
                && gate.no_exiting
                && commit_gen != gate.commit_gen
                && commit_gen.wrapping_sub(gate.commit_gen)
                    == retained_splices.wrapping_sub(gate.retained_splices)
                && *cached_sig.get_or_insert_with(|| {
                    layout_read::reports::observer_nodes_sig(
                        &observers.on_visible,
                        &self.tree.nodes,
                        false,
                    )
                }) == gate.observer_sig;
            (base_ok && (exact_tree || retained), retained)
        };
        let mut same = header_same;
        if header_same {
            for (k, &i) in observers.on_visible.iter().enumerate() {
                let input = self.visible_input_for(i, top);
                if entries[k] != input {
                    entries[k] = input;
                    same = false;
                    for (slot, &j) in entries[k + 1..].iter_mut().zip(&observers.on_visible[k + 1..]) {
                        *slot = self.visible_input_for(j, top);
                    }
                    break;
                }
            }
        } else {
            entries.clear();
            entries.extend(observers.on_visible.iter().map(|&i| self.visible_input_for(i, top)));
        }
        if same {
            let gate = &mut self.tree.report_gates.visible;
            if retained_hit {
                gate.commit_gen = commit_gen;
                gate.nodes_gen = nodes_gen;
                gate.retained_splices = retained_splices;
            }
            gate.entries = entries;
            return false;
        }
        #[cfg(test)]
        { self.tree.report_gates.visible_passes += 1; }
        let (last, mut seen) = self.commit.take_visible_fired();
        let mut queued = false;
        for (&i, &inp) in observers.on_visible.iter().zip(&entries) {
            let n = &self.tree.nodes[i];
            if self.subtree_exiting(i) { continue; }
            let Some(drawn) = inp.drawn().map(|r| r.map(f32::from_bits)) else { continue };
            let Some(h) = n.handlers.get() else { continue };
            let has_vis = h.on_visible.is_some();
            let has_int = h.on_intersection.is_some();
            if !has_vis && !has_int { continue; }
            let opaque = inp.opaque();
            let raw_clip = inp.clip().map(f32::from_bits);
            let target = [drawn[0], drawn[1] - top, drawn[2], drawn[3]];
            let prev = last.get(&n.id).copied().unwrap_or_default();
            let mut next = VisibleState::default();
            let mut queue_vis = None;
            if has_vis {
                let on = opaque && {
                    let clip = [raw_clip[0] / s, raw_clip[1] / s - top, raw_clip[2] / s, raw_clip[3] / s - top];
                    on_screen_clipped(target, clip, (self.viewport.0, view))
                };
                next.visible = on;
                if prev.visible != on {
                    queue_vis = Some(on);
                }
            }
            let mut queue_int = None;
            if let Some(obs) = h.on_intersection.as_deref() {
                let (root, clip) = match obs.root.as_deref() {
                    Some(_) => (
                        inp.root_drawn().map(|r| {
                            let r = r.map(f32::from_bits);
                            [r[0], r[1] - top, r[2], r[3]]
                        }),
                        inp.inter_clip().map(|r| r.map(f32::from_bits)),
                    ),
                    None => (
                        Some([0.0, 0.0, self.viewport.0, view]),
                        Self::window_clip_from_raw(raw_clip, s, top),
                    ),
                };
                let entry = compute_intersection(target, root, obs.root_margin, clip, opaque);
                let bucket = threshold_bucket(entry.is_intersecting, entry.intersection_ratio, &obs.thresholds);
                next.intersection_bucket = bucket;
                if prev.intersection_bucket != bucket {
                    queue_int = Some(entry);
                }
            }
            seen.insert(n.id, next);
            if let Some(on) = queue_vis {
                let path = n.path.clone();
                self.frame.queue.retain(|a| !matches!(a, Action::Visible(p, _) if *p == path));
                self.frame.queue.push(Action::Visible(path.to_string(), on));
                queued = true;
            }
            if let Some(entry) = queue_int {
                let path = n.path.clone();
                self.frame.queue.retain(|a| !matches!(a, Action::Intersection(p, _) if *p == path));
                self.frame.queue.push(Action::Intersection(path.to_string(), entry));
                queued = true;
            }
        }
        self.commit.set_visible_fired(seen, last);
        let observer_sig = cached_sig.unwrap_or_else(|| {
            layout_read::reports::observer_nodes_sig(&observers.on_visible, &self.tree.nodes, false)
        });
        let gate = &mut self.tree.report_gates.visible;
        gate.active = true;
        gate.commit_gen = commit_gen;
        gate.nodes_gen = nodes_gen;
        gate.retained_splices = retained_splices;
        gate.no_exiting = no_exiting;
        gate.observer_sig = observer_sig;
        gate.page_top_bits = top_bits;
        gate.page_view_bits = view_bits;
        gate.vp_w_bits = vp_w_bits;
        gate.scale_bits = scale_bits;
        gate.entries = entries;
        queued
    }
}

#[cfg(test)]
#[path = "visible_tests.rs"]
mod tests;
