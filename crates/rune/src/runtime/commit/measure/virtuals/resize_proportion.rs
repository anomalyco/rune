//! Opt-in proportional scroll preservation across viewport resizes (`El::scroll_resize_proportion`)
//! for non-sticky, non-anchored vertical viewports backed by `El::virtual_rows` and
//! `El::virtual_row_heights`.
//!
//! Snapshots each eligible viewport's pre-resize size, offset, max overflow and `offset / max`
//! proportion once at the start of `RuntimeCore::commit`, so `Relayout` -> `settle_layout_reads`
//! -> `Retry` passes within the same commit always rescale against the original pre-resize
//! proportion. Yields cleanly to `ScrollSpec::stick_bottom`, `El::scroll_anchor`, active
//! `Keep`/`Reveal` requests, same-frame programmatic scroll requests targeting that viewport or
//! its rows, active glides, and active or coasting touch scrolls.

use super::*;
use crate::el::virtual_list::VirtualList;

const SIZE_EPS: f32 = 1e-3;
const DELTA_EPS: f64 = 1e-6;
/// Minimum mounted span ceiling (points) matching `VirtualList`'s default pinned-row floor.
const PINNED_FLOOR_MIN_PX: f64 = 1200.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Captured before `measure_commit`; no pass has observed a viewport size change yet.
    Captured,
    /// Pass 1 predicted a viewport resize from window/style bounds and speculatively adjusted
    /// `st.offset` before layout solved; awaiting confirmation from `measure_virtuals`.
    Predicted,
    /// At least one solved pass in this commit observed `new_size != old_size`.
    Resized,
    /// A speculative prediction was disproved (`new_size == old_size` after layout).
    Disproved,
    /// A same-frame programmatic scroll request or active touch scroll owns this viewport.
    Yielded,
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    id: NodeId,
    old_size: (f32, f32),
    old_offset: f64,
    old_max: f64,
    proportion: f64,
    predicted_anchor_delta: f64,
    anchor_shifted: f64,
    last_measured_max: Option<f64>,
    phase: Phase,
}

/// Per-commit pre-resize scroll proportions for viewports opted into `El::scroll_resize_proportion`.
#[derive(Clone, Default)]
pub(in crate::runtime) struct ResizeProportions {
    entries: Vec<Entry>,
}

impl ResizeProportions {
    pub(in crate::runtime) fn rest(&mut self) {
        crate::runtime::rest::shrink_vec(&mut self.entries, 8);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AfterLayout {
    Inactive,
    Applied,
    Retry,
}

/// Completes scroll anchoring or proportional resize confirmation for a laid-out virtual list
/// inside `Measurement::measure_virtuals`, returning whether another measurement pass is needed.
pub(super) fn finish_measured(
    proportions: &mut ResizeProportions,
    scrolls: &mut HashMap<NodeId, ScrollState>,
    touch_scroll: &mut Option<scroll_touch::TouchScroll>,
    pass: Pass,
    v: &mut VirtualList,
    input: ConfirmInput<'_>,
) -> bool {
    let forced = pass.forced();
    let allow_eager_overscan_retry = matches!(pass, Pass::First | Pass::Retry { n: ..=6 });
    let allow_window_retry = allow_eager_overscan_retry && input.windowed_pass && !input.hold_windows;
    let prev_geom = input.prev_geom;
    let nodes = input.nodes;
    let list_idx = input.list_idx;
    let scroll_idx = input.scroll_idx;
    let scroll_id = nodes[scroll_idx].id;
    let overscroll = nodes[scroll_idx].scroll_edges.overscroll(v.horizontal);
    let (held, anchor_owned) = (input.held, input.anchor_owned);
    let mode = crate::runtime::virtual_list::enclosing_growth::TreeGrowthMode::PreApply {
        tx: input.tx,
        first: input.first,
        reduced_motion: input.reduced_motion,
        viewport: input.viewport,
    };
    let motion = input.motion;
    let outcome = if proportions.is_empty() {
        AfterLayout::Inactive
    } else {
        proportions.confirm(input, v, scrolls)
    };
    match outcome {
        AfterLayout::Inactive => {
            if !held && !anchor_owned {
                let before = scrolls.get(&scroll_id).map_or(0.0, |st| st.offset);
                scroll_offset::shift_scroll_anchor(scrolls, touch_scroll, scroll_id, v.horizontal, v.anchor_delta(), overscroll);
                if !v.horizontal && let Some(st) = scrolls.get(&scroll_id) {
                    proportions.note_anchor_shift(scroll_id, st.offset - before);
                }
            }
            let off = scrolls.get(&scroll_id).map_or(0.0, |st| {
                if v.horizontal { st.x.offset } else { st.offset }
            });
            let (off, pinned) = crate::runtime::virtual_list::enclosing_growth::locate_in_tree(
                nodes, list_idx, scroll_idx, motion, v, off, held, mode,
            );
            v.viewport_uncovered(off, pinned)
                || (allow_eager_overscan_retry
                    && v.indexed
                    && v.fill_mode() == crate::el::VirtualFill::Eager
                    && v.unfilled(off, pinned) > 0)
                || needs_resized_window_retry(v, prev_geom, off, pinned, allow_window_retry)
        }
        AfterLayout::Applied => {
            let off = scrolls.get(&scroll_id).map_or(0.0, |st| st.offset);
            let (off, pinned) = crate::runtime::virtual_list::enclosing_growth::locate_in_tree(
                nodes, list_idx, scroll_idx, motion, v, off, false, mode,
            );
            v.viewport_uncovered(off, pinned)
                || (!forced && v.needs_window(off, pinned))
                || needs_resized_window_retry(v, prev_geom, off, pinned, allow_window_retry)
        }
        AfterLayout::Retry => true,
    }
}

/// Read-only inputs to [`ResizeProportions::predict`].
pub(super) struct PredictInput<'a> {
    pub committing: bool,
    pub hold_windows: bool,
    pub trusts_estimates: bool,
    pub viewport: (f32, f32),
    pub root_old_size: Option<(f32, f32)>,
    pub old_list_h: Option<f32>,
    pub scroll_id: NodeId,
    pub scroll_ctx: ScrollCtx<'a>,
    pub list_path: &'a str,
    pub heights_changed: bool,
    pub held: bool,
    pub owned: bool,
    pub tx: &'a Tx,
    pub touch_scroll: Option<scroll_touch::TouchScroll>,
    pub nodes: &'a [Node],
}

/// Scrollport geometry captured before `measure_one_virtual` writes the pass's laid-out values.
#[derive(Clone, Copy, Debug)]
pub(super) struct PreMeasureScrollGeom {
    pub viewport: f32,
    pub end_inset: f32,
    pub top: f64,
    pub tail: f64,
}

/// Whether a settled virtual list whose scrollport geometry changed during a windowed pass now
/// targets a different row range than the one mounted before layout.
fn needs_resized_window_retry(
    v: &VirtualList,
    prev: PreMeasureScrollGeom,
    off: f64,
    pinned: bool,
    allow_window_retry: bool,
) -> bool {
    if !allow_window_retry
        || v.row_count() == 0
        || !v.viewport.is_finite()
        || v.viewport <= 0.0
        || v.has_deferred_overscan_fill()
        || v.has_unhydrated_prefix()
        || v.fill_mode() == crate::el::VirtualFill::Lazy
    {
        return false;
    }
    let tail = if v.nested || !v.sole_scroll_child { v.tail } else { 0.0 };
    let eps = f64::from(SIZE_EPS);
    let geom_changed = (v.viewport - prev.viewport).abs() > SIZE_EPS
        || (v.viewport_end_inset - prev.end_inset).abs() > SIZE_EPS
        || (v.top - prev.top).abs() > eps
        || (tail - prev.tail).abs() > eps;
    geom_changed && target_settled_row_range(v, off, pinned) != v.mounted_row_range()
}

/// Mirrors `VirtualList::select_with` under `SelectBudget::None` to compute the settled row range
/// for `v`'s updated scrollport geometry without mutating `v`.
fn target_settled_row_range(v: &VirtualList, off: f64, pinned: bool) -> std::ops::Range<usize> {
    let rows = v.row_count();
    let max = v.camera_max_offset();
    let passed = v.passed() || (!v.sole_scroll_child && off >= v.extent());
    let offset = if pinned { max } else if passed { off } else { off.min(max) };
    let (mut start, end) = v.overscan(offset);
    let vp = f64::from(v.viewport);
    let overscan_vp = f64::from(v.overscan_vp());
    if pinned {
        let floor = v.pinned_rows();
        let min_start = end.saturating_sub(floor);
        if floor > 0 && start > min_start {
            let gap = f64::from(v.gap_val());
            let est = f64::from(v.estimate_val());
            let max_px = (vp * (1.0 + overscan_vp)).max(PINNED_FLOOR_MIN_PX);
            let mut mounted_px = if start < end {
                (v.row_end(end) - v.prefix(start)).max(0.0)
            } else {
                0.0
            };
            let extents = v.extent_index();
            while start > min_start {
                let r = start - 1;
                let step = extents.extent_of(r).unwrap_or(est) + if start < end { gap } else { 0.0 };
                if mounted_px + step > max_px {
                    break;
                }
                mounted_px += step;
                start = r;
            }
        }
    }
    let (mut lo, mut hi) = (start, end);
    if start < end {
        let overscan_px = vp * overscan_vp;
        for i in v.drawn.iter().filter_map(|k| v.index_of(k)) {
            if v.is_sticky_header(i) {
                continue;
            }
            let r = v.row_of_item(i);
            if r < start && v.prefix(start) - v.prefix(r) <= overscan_px {
                lo = lo.min(r);
            }
            if r >= end && v.row_end(r + 1) - v.row_end(end) <= overscan_px {
                hi = hi.max(r + 1);
            }
        }
    }
    let lo = lo.min(rows);
    let hi = hi.clamp(lo, rows);
    lo..hi
}

/// Read-only inputs to [`ResizeProportions::confirm`].
pub(super) struct ConfirmInput<'a> {
    pub committing: bool,
    pub nodes: &'a [Node],
    pub list_idx: usize,
    pub scroll_idx: usize,
    pub list_path: &'a str,
    pub held: bool,
    pub owned: bool,
    pub anchor_owned: bool,
    pub tx: Option<&'a Tx>,
    pub touch_scroll: Option<scroll_touch::TouchScroll>,
    pub motion: Option<&'a tracks::MotionState>,
    pub first: bool,
    pub reduced_motion: bool,
    pub viewport: (f32, f32),
    pub windowed_pass: bool,
    pub hold_windows: bool,
    pub prev_geom: PreMeasureScrollGeom,
}

impl ResizeProportions {
    #[inline]
    pub(in crate::runtime) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn find_mut(&mut self, id: NodeId) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.id == id)
    }

    /// Records a normal `anchor_delta` shift that already updated `snap_phase` on this viewport
    /// during an unpredicted pass, so `finish_resize_proportions` emits only the net remainder.
    #[inline]
    pub(super) fn note_anchor_shift(&mut self, id: NodeId, delta: f64) {
        if delta != 0.0
            && let Some(entry) = self.find_mut(id)
        {
            entry.anchor_shifted += delta;
        }
    }

    /// Before `VirtualList::select` inside `Measurement::window`: when the viewport is resizing
    /// (confirmed by an earlier pass or predicted from window/style bounds), updates `st.offset`
    /// to `proportion * predicted_max` and returns the new viewport scroll offset so `window` can
    /// mount the visible window and full overscan on pass 1.
    pub(super) fn predict(
        &mut self,
        input: PredictInput<'_>,
        v: &mut VirtualList,
        scrolls: &mut HashMap<NodeId, ScrollState>,
    ) -> Option<f64> {
        if self.entries.is_empty() || !input.committing || input.hold_windows {
            return None;
        }
        let sc = input.scroll_ctx;
        if v.horizontal
            || v.nested
            || !v.indexed
            || !v.has_known_heights()
            || sc.sticky
            || sc.anchor
            || !sc.resize_proportion
            || input.held
            || input.owned
        {
            return None;
        }
        let entry = self.find_mut(input.scroll_id)?;
        if matches!(entry.phase, Phase::Yielded | Phase::Disproved) {
            return None;
        }
        if scroll_touch::TouchScroll::hold_for(input.touch_scroll, input.scroll_id, false)
            != scroll_touch::TouchHold::None
        {
            entry.phase = Phase::Yielded;
            return None;
        }
        if tx_targets_list_or_descendant(input.tx, input.nodes, sc.path, input.list_path, v) {
            entry.phase = Phase::Yielded;
            return None;
        }
        let (old_w, old_h) = entry.old_size;
        let fixed_same = sc.exact_w.is_some_and(|w| (w - old_w).abs() <= SIZE_EPS)
            && sc.exact_h.is_some_and(|h| (h - old_h).abs() <= SIZE_EPS);
        let will_resize = if entry.phase == Phase::Resized {
            true
        } else if fixed_same {
            false
        } else {
            let root_resized = input.root_old_size.is_some_and(|(rw, rh)| {
                (input.viewport.0 - rw).abs() > SIZE_EPS
                    || (input.viewport.1 - rh).abs() > SIZE_EPS
            });
            let fills_root_w_changed = input
                .root_old_size
                .is_some_and(|(rw, _)| (old_w - rw).abs() <= SIZE_EPS)
                && sc.bound_w.is_finite()
                && (sc.bound_w - old_w).abs() > SIZE_EPS;
            let fills_root_h_changed = input
                .root_old_size
                .is_some_and(|(_, rh)| (old_h - rh).abs() <= SIZE_EPS)
                && sc.bound.is_finite()
                && (sc.bound - old_h).abs() > SIZE_EPS;
            let exact_size_changed = sc.exact_w.is_some_and(|w| (w - old_w).abs() > SIZE_EPS)
                || sc.exact_h.is_some_and(|h| (h - old_h).abs() > SIZE_EPS);
            fills_root_w_changed
                || fills_root_h_changed
                || exact_size_changed
                || (root_resized && input.heights_changed)
        };
        if !will_resize {
            return None;
        }
        if input.trusts_estimates {
            if let Some(h) = sc.exact_h {
                v.viewport = h;
            } else if input
                .root_old_size
                .is_some_and(|(_, rh)| (old_h - rh).abs() <= SIZE_EPS)
                && sc.bound.is_finite()
            {
                v.viewport = sc.bound;
            }
        }
        if entry.phase == Phase::Captured {
            entry.phase = Phase::Predicted;
            entry.predicted_anchor_delta = v.anchor_delta();
        }
        let predicted_max = if !input.trusts_estimates && !input.heights_changed
            && let Some(measured) = entry.last_measured_max
        {
            measured
        } else {
            let old_extra = if entry.old_max > 0.0 {
                let old_content_h = entry.old_max + f64::from(old_h);
                input.old_list_h.map_or(0.0, |lh| (old_content_h - (f64::from(lh) + v.layout_extent_correction())).max(0.0))
            } else {
                0.0
            };
            (v.extent() + old_extra - f64::from(v.viewport)).max(0.0)
        };
        let target = scaled_offset(entry.old_max, entry.proportion, predicted_max);
        let st = scrolls.get_mut(&input.scroll_id)?;
        st.offset = target;
        Some(target)
    }

    /// After layout solves a pass inside `Measurement::measure_virtuals`: verifies the viewport's
    /// actual measured size and total overflow, updating `st.offset` to the exact proportional
    /// offset (or restoring `old_offset` if a prediction was disproved or a same-frame scroll
    /// target matched a newly built node).
    fn confirm(
        &mut self,
        input: ConfirmInput<'_>,
        v: &VirtualList,
        scrolls: &mut HashMap<NodeId, ScrollState>,
    ) -> AfterLayout {
        if self.entries.is_empty() || !input.committing {
            return AfterLayout::Inactive;
        }
        let scroll = &input.nodes[input.scroll_idx];
        let Some(scroll_spec) = scroll.scroll else {
            return AfterLayout::Inactive;
        };
        let Some(entry) = self.find_mut(scroll.id) else {
            return AfterLayout::Inactive;
        };
        if entry.phase == Phase::Yielded {
            return AfterLayout::Inactive;
        }
        let eligible = !v.horizontal
            && !v.nested
            && v.indexed
            && v.has_known_heights()
            && !scroll_spec.stick_bottom
            && scroll.scroll_axes.y()
            && scroll.scroll_edges.resize_proportion
            && !scroll.scroll_edges.viewport_anchor();
        if !eligible {
            if entry.phase == Phase::Predicted {
                if let Some(st) = scrolls.get_mut(&scroll.id) {
                    st.offset = entry.old_offset;
                }
                entry.phase = Phase::Disproved;
                return AfterLayout::Retry;
            }
            return AfterLayout::Inactive;
        }
        let yielded = input.held
            || input.owned
            || scroll_touch::TouchScroll::hold_for(input.touch_scroll, scroll.id, false)
                != scroll_touch::TouchHold::None
            || input.tx.is_some_and(|tx| {
                tx_targets_list_or_descendant(tx, input.nodes, &scroll.path, input.list_path, v)
            });
        if yielded {
            if matches!(entry.phase, Phase::Predicted | Phase::Resized)
                && let Some(st) = scrolls.get_mut(&scroll.id)
            {
                st.offset = entry.old_offset;
            }
            entry.phase = Phase::Yielded;
            return AfterLayout::Inactive;
        }
        let resized = (scroll.local.w - entry.old_size.0).abs() > SIZE_EPS
            || (scroll.local.h - entry.old_size.1).abs() > SIZE_EPS;
        if !resized {
            if entry.phase == Phase::Predicted {
                if let Some(st) = scrolls.get_mut(&scroll.id) {
                    st.offset = (entry.old_offset + entry.predicted_anchor_delta).max(0.0);
                }
                entry.phase = Phase::Disproved;
                return AfterLayout::Retry;
            }
            return AfterLayout::Inactive;
        }
        entry.phase = Phase::Resized;
        let actual_max = measured_scroll_max(input.nodes, input.scroll_idx, input.list_path, v.layout_extent_correction());
        entry.last_measured_max = Some(actual_max);
        let target = scaled_offset(entry.old_max, entry.proportion, actual_max);
        if let Some(st) = scrolls.get_mut(&scroll.id) {
            st.offset = target;
        }
        AfterLayout::Applied
    }
}

/// Whether `nodes[idx]` or any ancestor within `nodes` is marked `hidden`.
///
/// Bounded by `nodes.len()` so non-preorder parent indices (`p > idx`) are still visited while
/// preventing infinite loops on cyclic parent links.
#[inline]
fn is_hidden_in_tree(nodes: &[Node], mut idx: usize) -> bool {
    for _ in 0..nodes.len() {
        let Some(n) = nodes.get(idx) else {
            return false;
        };
        if n.hidden() {
            return true;
        }
        let Some(p) = n.parent() else {
            return false;
        };
        if p == idx {
            return false;
        }
        idx = p;
    }
    false
}

impl RuntimeCore {
    /// Snapshots each eligible `El::scroll_resize_proportion(true)` viewport's pre-commit size,
    /// offset, max overflow, and `offset / max` proportion before `measure_commit` runs.
    ///
    /// Looks up live scrollports through `node_index` in `O(|scrolls|)` when indexed (falling back
    /// to scanning `0..present_len` otherwise), and excludes hidden and exiting subtrees so
    /// revealing a hidden tab does not treat `0x0 -> restored` as a resize and exiting scrollports
    /// do not populate stale entries.
    pub(in crate::runtime) fn capture_resize_proportions(&mut self, tx: &Tx) {
        self.commit.resize_proportions.entries.clear();
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        if !self.tree.built || present_len == 0 || self.scroll.scrolls.is_empty() {
            return;
        }
        let present = &self.tree.nodes[..present_len];
        let node_index = &self.tree.node_index;
        let scrolls = &self.scroll.scrolls;
        let requests = &self.scroll.requests;
        let touch = self.pointer.touch_scroll();
        let indexed = node_index.len() >= present_len;
        let mut staged: Vec<(usize, Entry)> = Vec::new();
        {
            let mut consider = |idx: usize, st: &ScrollState| {
                let n = &present[idx];
                let Some(sp) = n.scroll else { return };
                if sp.stick_bottom
                    || !n.scroll_axes.y()
                    || !n.scroll_edges.resize_proportion
                    || n.scroll_edges.viewport_anchor()
                {
                    return;
                }
                if is_hidden_in_tree(present, idx) || self.subtree_exiting(idx) {
                    return;
                }
                if requests.owns(&n.path) {
                    return;
                }
                if scroll_touch::TouchScroll::hold_for(touch, n.id, false)
                    != scroll_touch::TouchHold::None
                {
                    return;
                }
                if st.pinned() || st.glide().is_some() {
                    return;
                }
                if !st.offset.is_finite() || !st.max.is_finite() || st.max < 0.0 {
                    return;
                }
                if tx_targets_viewport_direct(tx, &n.path) {
                    return;
                }
                let proportion = if st.max > 0.0 {
                    (st.offset / st.max).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                staged.push((
                    idx,
                    Entry {
                        id: n.id,
                        old_size: (n.local.w, n.local.h),
                        old_offset: st.offset,
                        old_max: st.max,
                        proportion,
                        predicted_anchor_delta: 0.0,
                        anchor_shifted: 0.0,
                        last_measured_max: None,
                        phase: Phase::Captured,
                    },
                ));
            };
            if indexed {
                for (&id, st) in scrolls {
                    let Some(&idx) = node_index.get(&id) else { continue };
                    if idx < present_len && present[idx].id == id {
                        consider(idx, st);
                    }
                }
            } else {
                for (idx, n) in present.iter().enumerate() {
                    let Some(st) = scrolls.get(&n.id) else { continue };
                    consider(idx, st);
                }
            }
        }
        if staged.is_empty() {
            return;
        }
        if indexed && staged.len() > 1 {
            staged.sort_unstable_by_key(|(idx, _)| *idx);
        }
        self.commit
            .resize_proportions
            .entries
            .extend(staged.into_iter().map(|(_, entry)| entry));
    }

    /// Commits the net snap-phase and `ScrollSource::Programmatic` notification once per viewport
    /// after all measure/settle/retry passes finish, and restores any unconfirmed prediction.
    pub(in crate::runtime) fn finish_resize_proportions(&mut self) {
        for entry in self.commit.resize_proportions.entries.drain(..) {
            let Some(st) = self.scroll.scrolls.get_mut(&entry.id) else { continue };
            match entry.phase {
                Phase::Resized | Phase::Disproved => {
                    let net = (st.offset - entry.old_offset) - entry.anchor_shifted;
                    if net.abs() > DELTA_EPS {
                        st.note_anchor_shift(net);
                        st.note_source(crate::ScrollSource::Programmatic);
                    }
                }
                Phase::Predicted => {
                    st.offset = entry.old_offset;
                }
                Phase::Captured | Phase::Yielded => {}
            }
        }
    }
}

/// Exact explicit pixel size `(width, height)` on a scroll viewport's style, clamped by any
/// explicit pixel `min_size` / `max_size`. `None` for `auto` or percentage dimensions.
#[inline]
pub(super) fn exact_size(style: &CompactStyle) -> (Option<f32>, Option<f32>) {
    let resolve = |s: Dimension,
                   lo: LengthPercentageAuto,
                   hi: LengthPercentageAuto| {
        let mut v = s.maybe_resolve(None).filter(|x| x.is_finite())?;
        if let Some(m) = hi.maybe_resolve(None).filter(|x| x.is_finite()) {
            v = v.min(m);
        }
        if let Some(m) = lo.maybe_resolve(None).filter(|x| x.is_finite()) {
            v = v.max(m);
        }
        Some(v.max(0.0))
    };
    let sz = style.size();
    let min = style.min_size();
    let max = style.max_size();
    (resolve(sz.width, min.width, max.width), resolve(sz.height, min.height, max.height))
}

#[inline]
fn scaled_offset(old_max: f64, proportion: f64, new_max: f64) -> f64 {
    if old_max > 0.0 && new_max > 0.0 && proportion.is_finite() {
        (proportion * new_max).clamp(0.0, new_max)
    } else {
        0.0
    }
}

fn measured_scroll_max(nodes: &[Node], si: usize, list_path: &str, omitted: f64) -> f64 {
    let view = nodes[si].target;
    let content_h = children(nodes, si)
        .map(|c| {
            let n = &nodes[c];
            let extra = if omitted != 0.0
                && (list_path == n.path
                    || (list_path.len() > n.path.len()
                        && list_path.starts_with(n.path.as_str())
                        && list_path.as_bytes()[n.path.len()] == b'/'))
            {
                omitted
            } else {
                0.0
            };
            f64::from(n.target[1] - view[1]) + f64::from(n.target[3] - n.target[1]) + extra
        })
        .fold(0.0f64, f64::max);
    (content_h - f64::from(view[3] - view[1])).max(0.0)
}

#[inline]
fn path_matches_selector(path: &str, selector: &str) -> bool {
    !selector.is_empty()
        && (path == selector
            || path.strip_suffix(selector).is_some_and(|head| head.ends_with('/'))
            || element_path::keyed_suffix_matches(path, selector))
}

/// Whether `tx` carries a direct viewport-level vertical scroll request targeting `scroll_path`.
fn tx_targets_viewport_direct(tx: &Tx, scroll_path: &str) -> bool {
    let Some(cold) = tx.cold().filter(|c| c.scrolls()) else {
        return false;
    };
    cold.scroll_bottom.iter().any(|(k, _)| path_matches_selector(scroll_path, k))
        || cold.scroll_pages.iter().any(|(k, _, _)| path_matches_selector(scroll_path, k))
        || cold.scroll_offsets.iter().any(|r| {
            r.y.is_some()
                && r.anchor == ScrollKeyAnchor::None
                && path_matches_selector(scroll_path, &r.key)
        })
        || cold.scroll_flings.iter().any(|(k, [_, vy], _)| {
            vy.is_finite() && *vy != 0.0 && path_matches_selector(scroll_path, k)
        })
}

/// Whether `tx` carries a row- or descendant-level vertical reveal / keyed anchor targeting `v`
/// or any node inside `scroll_path`.
fn tx_targets_list_or_descendant(
    tx: &Tx,
    nodes: &[Node],
    scroll_path: &str,
    list_path: &str,
    v: &VirtualList,
) -> bool {
    let Some(cold) = tx.cold().filter(|c| c.scrolls()) else {
        return false;
    };
    cold.scroll_to.iter().any(|r| {
        target_in_viewport(nodes, scroll_path, list_path, v, r.scope.as_deref(), &r.key)
    }) || cold.scroll_offsets.iter().any(|r| {
        r.y.is_some()
            && r.anchor != ScrollKeyAnchor::None
            && target_in_viewport(nodes, scroll_path, list_path, v, None, &r.key)
    })
}

fn row_matches(v: &VirtualList, candidate: &str) -> bool {
    v.index_of(candidate).is_some()
        || (candidate.starts_with("#!")
            && element_path::decode_key_segment(candidate)
                .is_some_and(|decoded| v.index_of(&decoded).is_some()))
}

fn key_matches_virtual_list(list_path: &str, v: &VirtualList, key: &str) -> bool {
    if key.is_empty() {
        return false;
    }
    if row_matches(v, key) {
        return true;
    }
    key.rmatch_indices('/').any(|(at, _)| {
        let (prefix, after) = (&key[..at], &key[at + 1..]);
        if path_matches_selector(list_path, prefix) {
            return row_matches(v, after)
                || after.rmatch_indices('/').any(|(end, _)| row_matches(v, &after[..end]));
        }
        row_matches(v, prefix)
    })
}

fn target_in_viewport(
    nodes: &[Node],
    scroll_path: &str,
    list_path: &str,
    v: &VirtualList,
    scope: Option<&str>,
    key: &str,
) -> bool {
    if key.is_empty() || !element_path::in_scope(list_path, scope) {
        return false;
    }
    if key_matches_virtual_list(list_path, v, key) {
        return true;
    }
    nodes.iter().any(|n| {
        let under = n.path == scroll_path
            || n.path
                .strip_prefix(scroll_path)
                .is_some_and(|rest| rest.starts_with('/'));
        under
            && element_path::in_scope(&n.path, scope)
            && (path_matches_selector(&n.path, key)
                || n.text()
                    .as_ref()
                    .is_some_and(|t| t.cold.highlights.iter().any(|h| h.key.as_deref() == Some(key))))
    })
}

#[cfg(test)]
#[path = "resize_proportion_tests.rs"]
mod tests;