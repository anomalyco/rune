//! `El::on_visible` and `El::on_intersection`: telling an element when it comes on screen, leaves,
//! or crosses configured area-ratio thresholds, as a web page's `IntersectionObserver` does. Both
//! read where each frame drew the element, after scroll viewports, ancestor clips, effective
//! opacity, and a web page's own scroll (`App::web_document`).
use super::*;
use crate::runtime::layout_read::reports::coalesce::{ObserverBatch, ObserverScope};

/// Last reported visibility state for an element across frames.
#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct VisibleState {
    pub visible: bool,
    pub intersection_bucket: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub struct VisibleInput {
    drawn: [u32; 4],
    clip: [u32; 4],
    root_drawn: [u32; 4],
    inter_clip: [u32; 4],
    flags: u8,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<VisibleInput>() <= 68);

impl VisibleInput {
    const FLAG_OPAQUE: u8 = 1 << 0;
    const FLAG_HAS_DRAWN: u8 = 1 << 1;
    const FLAG_HAS_ROOT_DRAWN: u8 = 1 << 2;
    const FLAG_HAS_INTER_CLIP: u8 = 1 << 3;

    #[inline]
    #[doc(hidden)] pub const fn new(
        drawn: Option<[u32; 4]>,
        clip: [u32; 4],
        opaque: bool,
        root_drawn: Option<[u32; 4]>,
        inter_clip: Option<[u32; 4]>,
    ) -> Self {
        let mut flags = if opaque { Self::FLAG_OPAQUE } else { 0 };
        let drawn = match drawn {
            Some(v) => { flags |= Self::FLAG_HAS_DRAWN; v }
            None => [0; 4],
        };
        let root_drawn = match root_drawn {
            Some(v) => { flags |= Self::FLAG_HAS_ROOT_DRAWN; v }
            None => [0; 4],
        };
        let inter_clip = match inter_clip {
            Some(v) => { flags |= Self::FLAG_HAS_INTER_CLIP; v }
            None => [0; 4],
        };
        Self { drawn, clip, root_drawn, inter_clip, flags }
    }

    #[inline]
    #[doc(hidden)] pub const fn drawn(&self) -> Option<[u32; 4]> {
        if self.flags & Self::FLAG_HAS_DRAWN != 0 { Some(self.drawn) } else { None }
    }

    #[inline]
    #[doc(hidden)] pub const fn clip(&self) -> [u32; 4] { self.clip }

    #[inline]
    #[doc(hidden)] pub const fn opaque(&self) -> bool { self.flags & Self::FLAG_OPAQUE != 0 }

    #[inline]
    #[doc(hidden)] pub const fn root_drawn(&self) -> Option<[u32; 4]> {
        if self.flags & Self::FLAG_HAS_ROOT_DRAWN != 0 { Some(self.root_drawn) } else { None }
    }

    #[inline]
    #[doc(hidden)] pub const fn inter_clip(&self) -> Option<[u32; 4]> {
        if self.flags & Self::FLAG_HAS_INTER_CLIP != 0 { Some(self.inter_clip) } else { None }
    }
}

/// Commit-invariant metadata per `on_visible` / `on_intersection` observer, cached per `nodes_gen`
/// so `exact_tree` frames skip ancestor walks for static `layer_opacity`, root selectors, and
/// intermediate static clip detection.
#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct VisibleMeta {
    #[doc(hidden)] pub static_layer_opaque: bool,
    #[doc(hidden)] pub resolved_root_idx: u32,
    #[doc(hidden)] pub has_intermediate_clips: bool,
}

#[derive(Default)]
#[doc(hidden)] pub struct VisibleGate {
    #[doc(hidden)] pub active: bool,
    #[doc(hidden)] pub commit_gen: u64,
    #[doc(hidden)] pub nodes_gen: u64,
    #[doc(hidden)] pub meta_nodes_gen: u64,
    #[doc(hidden)] pub meta_commit_gen: u64,
    #[doc(hidden)] pub retained_splices: u64,
    #[doc(hidden)] pub same_topo_rebuilds: u64,
    #[doc(hidden)] pub no_exiting: bool,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub meta_rebuilds: usize,
    #[doc(hidden)] pub observer_sig: u64,
    #[doc(hidden)] pub page_top_bits: u32,
    #[doc(hidden)] pub page_view_bits: u32,
    #[doc(hidden)] pub vp_w_bits: u32,
    #[doc(hidden)] pub scale_bits: u32,
    #[doc(hidden)] pub entries: Vec<VisibleInput>,
    #[doc(hidden)] pub meta: Vec<VisibleMeta>,
    #[doc(hidden)] pub changed: Vec<u32>,
}

/// Whether `rect` (`[x, y, w, h]`) counts as on screen in a window `view` points big: half of
/// what the window could show of it shows (all of it if it fits, or a window's height or width
/// of it if it is taller or wider than the window).
#[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
#[doc(hidden)] pub fn on_screen(rect: [f32; 4], view: (f32, f32)) -> bool {
    on_screen_clipped(rect, NO_CLIP, view)
}

/// Whether `rect` (`[x, y, w, h]`) counts as on screen in a window `view` points big after
/// intersecting composed ancestor scroll/clip bounds `clip` (`[x0, y0, x1, y1]` in window points).
///
/// Each axis of the 50% threshold caps `rect` at `min(view, clip_extent)` so an element taller or
/// wider than its scroll or clip container still counts as visible when covering at least half of
/// that container, while a container peeking slightly into the window edge keeps its threshold.
#[doc(hidden)] pub fn on_screen_clipped(rect: [f32; 4], clip: [f32; 4], view: (f32, f32)) -> bool {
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
#[doc(hidden)] pub fn compute_intersection(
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
    let empty = |root_rect: [f32; 4]| crate::IntersectionEntry::from_parts(false, 0.0, [0.0; 4], target_rect, root_rect);
    let Some(root) = root else { return empty([0.0; 4]); };
    if !(root.iter().all(|v| v.is_finite()) && root[2] > 0.0 && root[3] > 0.0) {
        return empty([0.0; 4]);
    }
    let [mt, mr, mb, ml] = root_margin.map(|v| if v.is_finite() { f64::from(v) } else { 0.0 });
    let rx0_64 = f64::from(root[0]) - ml;
    let ry0_64 = f64::from(root[1]) - mt;
    let rx1_64 = f64::from(root[0]) + f64::from(root[2]) + mr;
    let ry1_64 = f64::from(root[1]) + f64::from(root[3]) + mb;
    let rw64 = rx1_64 - rx0_64;
    let rh64 = ry1_64 - ry0_64;
    if !(rw64 > 0.0 && rh64 > 0.0) {
        return empty([0.0; 4]);
    }
    let (rx0, ry0, rx1, ry1) = (rx0_64 as f32, ry0_64 as f32, rx1_64 as f32, ry1_64 as f32);
    let (rw, rh) = (rw64 as f32, rh64 as f32);
    if !(rx0.is_finite()
        && ry0.is_finite()
        && rx1.is_finite()
        && ry1.is_finite()
        && rw.is_finite()
        && rh.is_finite()
        && rw > 0.0
        && rh > 0.0)
    {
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
    crate::IntersectionEntry::from_parts(true, ratio, [ix0, iy0, iw, ih], target_rect, root_rect)
}

/// Counts how many sorted ascending `thresholds` in `0.0..=1.0` are currently met.
///
/// Non-intersecting elements always sit in bucket `0`. A `0.0` threshold is reached as soon as
/// `is_intersecting` is `true` (even for tiny positive overlaps); positive thresholds require
/// `ratio >= t`. Callbacks fire strictly when this bucket changes between frames.
#[doc(hidden)] pub fn threshold_bucket(is_intersecting: bool, ratio: f32, thresholds: &[f32]) -> u32 {
    if !is_intersecting || !ratio.is_finite() {
        return 0;
    }
    let mut count = 0u32;
    for &t in thresholds {
        if !t.is_finite() {
            continue;
        }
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
            let node = self.tree.node(a);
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
    #[doc(hidden)] pub fn intermediate_clip_between(&self, mut cursor: Option<usize>, root_idx: usize, page_top: f32) -> Option<[f32; 4]> {
        let mut bounds: Option<[f32; 4]> = None;
        while let Some(a) = cursor {
            if a == root_idx {
                break;
            }
            let an = self.tree.node(a);
            if let Some(&ad) = self.paint.drawn.get(a) {
                let ad = self.spatial_offset_xywh(a, ad);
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

    fn compute_visible_meta(&self, i: usize) -> VisibleMeta {
        let n = self.tree.node(i);
        let static_layer_opaque = self.tree.effective_layer_opacity(i) > 0.0;
        let mut resolved_root_idx = u32::MAX;
        let mut has_intermediate_clips = false;
        if let Some(selector) = n
            .handlers
            .get()
            .and_then(|h| h.on_intersection.as_deref())
            .and_then(|obs| obs.root.as_deref())
            && let Some(root_idx) = self.find_ancestor_named(n.parent(), selector)
        {
            resolved_root_idx = root_idx as u32;
            let mut cursor = n.parent();
            while let Some(a) = cursor {
                if a == root_idx {
                    break;
                }
                let an = self.tree.node(a);
                let static_clip = an.scroll.is_some()
                    || an.collapsing()
                    || an.vis.cold.get().is_some_and(|vc| {
                        vc.clip_radius.is_some()
                            || vc.clip_corners.is_some()
                            || vc.clip.is_some()
                    });
                if static_clip {
                    has_intermediate_clips = true;
                    break;
                }
                cursor = an.parent();
            }
        }
        VisibleMeta {
            static_layer_opaque,
            resolved_root_idx,
            has_intermediate_clips,
        }
    }

    #[inline]
    fn visible_input_for_meta(
        &self,
        i: usize,
        top: f32,
        meta: VisibleMeta,
    ) -> VisibleInput {
        let n = self.tree.node(i);
        let drawn = self.paint.drawn.get(i).map(|&r| self.spatial_offset_xywh(i, r).map(f32::to_bits));
        let presented = self.scene_presented_at(i, n.id).is_some();
        // `meta.static_layer_opaque` caches only commit-invariant `vis.layer_opacity`; animated
        // ancestor `OPACITY` / `PRESENCE_OPACITY` / `live_opacity` still flows through
        // `paint.inh_scratch[i].opacity` every frame.
        let opaque = presented
            && meta.static_layer_opaque
            && self
                .paint
                .inh_scratch
                .get(i)
                .is_some_and(|h| !h.anchor_hidden() && h.opacity > 0.0);
        let clip = crate::runtime::elements::spatial_clip_px_from(&self.paint, i, self.screen_clip_of_parent(n.parent())).map(f32::to_bits);
        let (root_drawn, inter_clip) = if meta.resolved_root_idx != u32::MAX {
            let root_idx = meta.resolved_root_idx as usize;
            let inter = if meta.has_intermediate_clips || !self.paint.row_mask.is_empty() {
                self.intermediate_clip_between(n.parent(), root_idx, top)
                    .map(|r| r.map(f32::to_bits))
            } else {
                None
            };
            (
                self.paint.drawn.get(root_idx).map(|&r| self.spatial_offset_xywh(root_idx, r).map(f32::to_bits)),
                inter,
            )
        } else {
            (None, None)
        };
        VisibleInput::new(drawn, clip, opaque, root_drawn, inter_clip)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn eval_visible_observer(
        &mut self,
        i: usize,
        inp: VisibleInput,
        top: f32,
        view: f32,
        s: f32,
        prev: VisibleState,
        queued: &mut bool,
    ) -> Option<VisibleState> {
        if self.subtree_exiting(i) {
            return None;
        }
        let drawn = inp.drawn()?.map(f32::from_bits);
        let n = self.tree.node(i);
        let h = n.handlers.get()?;
        let has_vis = h.on_visible.is_some();
        let has_int = h.on_intersection.is_some();
        if !has_vis && !has_int {
            return None;
        }
        let opaque = inp.opaque();
        let raw_clip = inp.clip().map(f32::from_bits);
        let target = [drawn[0], drawn[1] - top, drawn[2], drawn[3]];
        let mut next = VisibleState::default();
        let mut queue_vis = None;
        if has_vis {
            let on = opaque && {
                let clip = [
                    raw_clip[0] / s,
                    raw_clip[1] / s - top,
                    raw_clip[2] / s,
                    raw_clip[3] / s - top,
                ];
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
            let bucket = threshold_bucket(
                entry.is_intersecting,
                entry.intersection_ratio,
                &obs.thresholds,
            );
            next.intersection_bucket = bucket;
            if prev.intersection_bucket != bucket {
                queue_int = Some(entry);
            }
        }
        if let Some(on) = queue_vis {
            self.frame.queue.push(Action::Visible(n.path.clone(), on));
            *queued = true;
        }
        if let Some(entry) = queue_int {
            self.frame
                .queue
                .push(Action::Intersection(self.tree.node(i).path.clone(), entry));
            *queued = true;
        }
        Some(next)
    }

    /// Queues `on_visible` and `on_intersection` for elements whose visibility state or crossed
    /// threshold bucket changed since the last frame. True when it queued any.
    #[inline]
    #[doc(hidden)] pub fn report_visible(&mut self) -> bool {
        if (!self.tree.has_drawn_layout() || self.node_lists().on_visible.is_empty()) && self.commit.visible_fired_empty() && self.commit.visible_on.is_empty() { return false; }
        self.report_visible_active()
    }

    #[inline(never)]
    fn report_visible_active(&mut self) -> bool {
        let observers = self.node_lists();
        // A page draws a band that starts above the window and ends below it; what's on screen is
        // the window inside the band, not the band.
        let (top, view) = self.page_window();
        let s = self.env.scale;
        let commit_gen = self.commit.commit_gen();
        let nodes_gen = self.tree.nodes_gen();
        let retained_splices = self.commit.retained.stats.splices;
        let no_exiting = self.scene.exiting().is_empty() && self.tree.exiting_slots().is_empty();
        let (top_bits, view_bits, vp_w_bits, scale_bits) =
            (top.to_bits(), view.to_bits(), self.viewport.0.to_bits(), s.to_bits());
        let same_topo_rebuilds = self.tree.report_gates.same_topo_rebuilds();
        let meta_nodes_gen = self.tree.report_gates.visible.meta_nodes_gen;
        let meta_commit_gen = self.tree.report_gates.visible.meta_commit_gen;
        let mut entries = std::mem::take(&mut self.tree.report_gates.visible.entries);
        let mut meta = std::mem::take(&mut self.tree.report_gates.visible.meta);
        let mut changed = std::mem::take(&mut self.tree.report_gates.visible.changed);
        changed.clear();
        let mut cached_sig: Option<u64> = None;
        let (header_same, exact_tree, retained_hit, same_topo_hit) = {
            let gates = &self.tree.report_gates;
            let gate = &gates.visible;
            let base_ok = gate.active
                && gate.page_top_bits == top_bits
                && gate.page_view_bits == view_bits
                && gate.vp_w_bits == vp_w_bits
                && gate.scale_bits == scale_bits
                && entries.len() == observers.on_visible.len();
            let exact = gate.commit_gen == commit_gen && gate.nodes_gen == nodes_gen;
            let delta = commit_gen.wrapping_sub(gate.commit_gen);
            let ret_delta = retained_splices.wrapping_sub(gate.retained_splices);
            let retained_only = delta != 0 && delta == ret_delta;
            let same_topo_only = !retained_only
                && gates.same_topo_only(delta, ret_delta, gate.same_topo_rebuilds, nodes_gen);
            let sig_ok = base_ok
                && !exact
                && no_exiting
                && gate.no_exiting
                && (retained_only || same_topo_only)
                && *cached_sig.get_or_insert_with(|| {
                    layout_read::reports::observer_nodes_sig(
                        &observers.on_visible,
                        &self.tree,
                        self.geom(),
                        false,
                    )
                }) == gate.observer_sig;
            let retained = sig_ok && retained_only;
            let same_topo = sig_ok && same_topo_only;
            (base_ok && (exact || retained || same_topo), exact, retained, same_topo)
        };
        if header_same {
            let reusable_prefix = if meta_nodes_gen == nodes_gen
                && meta.len() == observers.on_visible.len()
            {
                usize::MAX
            } else if (retained_hit || same_topo_hit)
                && meta.len() == observers.on_visible.len()
            {
                self.tree
                    .report_gates
                    .clean_prefix_for(meta_commit_gen, commit_gen, nodes_gen)
            } else {
                0
            };
            if meta.len() != observers.on_visible.len() {
                meta.clear();
                meta.resize(observers.on_visible.len(), VisibleMeta::default());
            }
            #[cfg(any(test, feature = "test-helpers"))]
            let mut meta_rebuilt = false;
            for (k, &i) in observers.on_visible.iter().enumerate() {
                let m = if i < reusable_prefix {
                    meta[k]
                } else {
                    let m = self.compute_visible_meta(i);
                    meta[k] = m;
                    #[cfg(any(test, feature = "test-helpers"))]
                    { meta_rebuilt = true; }
                    m
                };
                let input = self.visible_input_for_meta(i, top, m);
                if entries[k] != input {
                    entries[k] = input;
                    changed.push(k as u32);
                }
            }
            #[cfg(any(test, feature = "test-helpers"))]
            if meta_rebuilt {
                self.tree.report_gates.visible.meta_rebuilds += 1;
            }
            if changed.is_empty() {
                let mut gone_queued = false;
                if (retained_hit || same_topo_hit) && !self.commit.visible_on.is_empty() {
                    for &i in &observers.on_visible {
                        let n = self.tree.node(i);
                        if !self.commit.visible_on.contains_key(&n.id) {
                            continue;
                        }
                        if let Some(f) = n.handlers.get().and_then(|h| h.on_visible.clone()) {
                            self.commit.visible_on.insert(n.id, (n.path.clone(), f));
                        } else if let Some((path, f)) = self.commit.visible_on.remove(&n.id) {
                            self.frame.queue.push(Action::VisibleGone(path, f));
                            gone_queued = true;
                        }
                    }
                }
                let gate = &mut self.tree.report_gates.visible;
                if retained_hit || same_topo_hit {
                    gate.commit_gen = commit_gen;
                    gate.nodes_gen = nodes_gen;
                    gate.retained_splices = retained_splices;
                    gate.same_topo_rebuilds = same_topo_rebuilds;
                }
                gate.meta_nodes_gen = nodes_gen;
                gate.meta_commit_gen = commit_gen;
                gate.entries = entries;
                gate.meta = meta;
                gate.changed = changed;
                return gone_queued;
            }
            if exact_tree {
                #[cfg(any(test, feature = "test-helpers"))]
                { self.tree.report_gates.visible_passes += 1; }
                let batch = ObserverBatch::begin(
                    &self.frame.queue,
                    self.tree.node_index.is_synced_len(self.tree.live_len()),
                    ObserverScope::Visible,
                );
                let mut queued = false;
                for &k in &changed {
                    let k = k as usize;
                    let i = observers.on_visible[k];
                    let id = self.tree.node(i).id;
                    let prev = self.commit.visible_fired_get(id).unwrap_or_default();
                    match self.eval_visible_observer(
                        i,
                        entries[k],
                        top,
                        view,
                        s,
                        prev,
                        &mut queued,
                    ) {
                        Some(next) => {
                            self.commit.visible_fired_insert(id, next);
                            if next.visible {
                                let n = self.tree.node(i);
                                if let Some(f) = n.handlers.get().and_then(|h| h.on_visible.clone()) {
                                    self.commit.visible_on.insert(id, (n.path.clone(), f));
                                }
                            } else {
                                self.commit.visible_on.remove(&id);
                            }
                        }
                        None => {
                            self.commit.visible_fired_remove(id);
                            if let Some((path, f)) = self.commit.visible_on.remove(&id) {
                                self.frame.queue.push(Action::VisibleGone(path, f));
                                queued = true;
                            }
                        }
                    }
                }
                batch.finish(&mut self.frame.queue);
                changed.clear();
                let gate = &mut self.tree.report_gates.visible;
                gate.meta_nodes_gen = nodes_gen;
                gate.meta_commit_gen = commit_gen;
                gate.entries = entries;
                gate.meta = meta;
                gate.changed = changed;
                return queued;
            }
        } else {
            if meta_nodes_gen != nodes_gen || meta.len() != observers.on_visible.len() {
                meta.clear();
                meta.extend(observers.on_visible.iter().map(|&i| self.compute_visible_meta(i)));
                #[cfg(any(test, feature = "test-helpers"))]
                if !observers.on_visible.is_empty() {
                    self.tree.report_gates.visible.meta_rebuilds += 1;
                }
            }
            entries.clear();
            entries.extend(
                observers
                    .on_visible
                    .iter()
                    .zip(&meta)
                    .map(|(&i, &m)| self.visible_input_for_meta(i, top, m)),
            );
        }
        #[cfg(any(test, feature = "test-helpers"))]
        { self.tree.report_gates.visible_passes += 1; }
        let (last, mut seen) = self.commit.take_visible_fired();
        let mut queued = false;
        if !self.commit.visible_on.is_empty() {
            let mut prev_on = std::mem::take(&mut self.commit.visible_on);
            for (&i, &inp) in observers.on_visible.iter().zip(&entries) {
                if self.subtree_exiting(i) || inp.drawn().is_none() {
                    continue;
                }
                let n = self.tree.node(i);
                if n.handlers.get().is_some_and(|h| h.on_visible.is_some()) {
                    prev_on.remove(&n.id);
                }
            }
            if !prev_on.is_empty() {
                let mut gone: Vec<_> = prev_on.drain().map(|(_, v)| v).collect();
                gone.sort_unstable_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
                for (path, handler) in gone {
                    self.frame.queue.push(Action::VisibleGone(path, handler));
                }
                queued = true;
            }
            self.commit.visible_on = prev_on;
        }
        let batch = ObserverBatch::begin(
            &self.frame.queue,
            self.tree.node_index.is_synced_len(self.tree.live_len()),
            ObserverScope::Visible,
        );
        for (&i, &inp) in observers.on_visible.iter().zip(&entries) {
            let id = self.tree.node(i).id;
            let prev = last.get(&id).copied().unwrap_or_default();
            if let Some(next) =
                self.eval_visible_observer(i, inp, top, view, s, prev, &mut queued)
            {
                seen.insert(id, next);
                if next.visible {
                    let n = self.tree.node(i);
                    if let Some(f) = n.handlers.get().and_then(|h| h.on_visible.clone()) {
                        self.commit.visible_on.insert(id, (n.path.clone(), f));
                    }
                }
            }
        }
        batch.finish(&mut self.frame.queue);
        self.commit.set_visible_fired(seen, last);
        let observer_sig = cached_sig.unwrap_or_else(|| {
            layout_read::reports::observer_nodes_sig(&observers.on_visible, &self.tree, self.geom(), false)
        });
        changed.clear();
        let gate = &mut self.tree.report_gates.visible;
        gate.active = true;
        gate.commit_gen = commit_gen;
        gate.nodes_gen = nodes_gen;
        gate.meta_nodes_gen = nodes_gen;
        gate.meta_commit_gen = commit_gen;
        gate.retained_splices = retained_splices;
        gate.same_topo_rebuilds = same_topo_rebuilds;
        gate.no_exiting = no_exiting;
        gate.observer_sig = observer_sig;
        gate.page_top_bits = top_bits;
        gate.page_view_bits = view_bits;
        gate.vp_w_bits = vp_w_bits;
        gate.scale_bits = scale_bits;
        gate.entries = entries;
        gate.meta = meta;
        gate.changed = changed;
        queued
    }
}
