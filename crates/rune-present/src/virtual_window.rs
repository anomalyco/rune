//! Certified admission descriptor and `O(1)` per-sample scroll-offset predicate for a single
//! settled vertical indexed `virtual_rows` list owned by a retained scroll viewport.

use std::sync::Arc;

use rune_motion::{NodeId, Vec2};

use super::geom::{PopulatedRange, PresentRect};
use super::pose::{ArmedPoseLayer, POSE_MAX_STATIONARY_SPANS, PoseFrameInput, PoseRejectReason};
use super::types::sanitize_scale;

/// Logical scroll-offset / spacer threshold (points, `2^17`) at and above which vertical virtual
/// lists rebase Taffy spacers or switch paint pose to wide `f64` error compensation.
pub const POSE_VIRTUAL_REBASE_LIMIT_PT: f64 = 131_072.0;

/// Maximum consecutive full/refill commits for which a same-gesture re-arm request stays armed
/// while budgeted virtual overscan fill settles (`> FILL_FRAMES = 12`).
pub const POSE_MAX_REARM_COMMITS: u8 = 16;

/// Smallest tolerance (logical points) around `0.0` / `ScrollState::max` absorbing `1/64`-px snap
/// rounding at the exact start/end stop without admitting real overscroll.
const SCROLL_STOP_EPS_PT: f64 = 1e-3;

/// Tolerance in logical points when checking painted coverage boundaries.
const COVERAGE_EPS_PT: f32 = 1e-3;

/// Guard margin (`1e-7` pt) keeping `O(1)` `on_visible_rows` boundary predicates fail-closed
/// against B-tree sum reassociation without rejecting the current resting offset.
const VISIBLE_BOUND_GUARD_PT: f64 = 1e-7;

/// Exact logical `f64` vertical scroll-offset interval certified at capture/arm time for a
/// retained scroll viewport's detached `stick_bottom` and declarative threshold observers
/// (`on_near_top`, `on_far_from_bottom`, `on_at_bottom`) across both virtual and non-virtual
/// viewports.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollThresholdBounds {
    /// Maximum vertical scroll offset (`ScrollState::max`, pt), or `f64::INFINITY` when
    /// unconstrained (non-scrolling layer).
    pub scroll_max_y_pt: f64,
    /// Lower bound on clamped `scroll_y` (pt), or `f64::NEG_INFINITY` when unconstrained.
    pub min_pt: f64,
    /// Upper bound on clamped `scroll_y` (pt), or `f64::INFINITY` when unconstrained.
    pub max_pt: f64,
    /// Whether `scroll_y == min_pt` is admitted (`>=` vs `>`).
    pub min_inclusive: bool,
    /// Whether `scroll_y == max_pt` is admitted (`<=` vs `<`).
    pub max_inclusive: bool,
}

impl Default for ScrollThresholdBounds {
    #[inline]
    fn default() -> Self {
        Self::UNCONSTRAINED
    }
}

impl ScrollThresholdBounds {
    /// Unconstrained interval admitting any finite vertical scroll offset.
    pub const UNCONSTRAINED: Self = Self {
        scroll_max_y_pt: f64::INFINITY,
        min_pt: f64::NEG_INFINITY,
        max_pt: f64::INFINITY,
        min_inclusive: true,
        max_inclusive: true,
    };

    /// Returns `true` when this descriptor carries an active viewport scroll bound.
    #[inline]
    pub fn is_constrained(&self) -> bool {
        self.scroll_max_y_pt.is_finite()
            || self.min_pt > f64::NEG_INFINITY
            || self.max_pt < f64::INFINITY
    }

    /// `O(1)` check that `scroll_y` (clamped to `[0.0, scroll_max_y_pt]` when finite) stays on the
    /// armed non-crossing side of every detached `stick_bottom` and threshold observer.
    #[inline]
    pub fn admits(&self, scroll_y: f64) -> bool {
        if !scroll_y.is_finite()
            || self.scroll_max_y_pt.is_nan()
            || self.scroll_max_y_pt < 0.0
            || self.min_pt.is_nan()
            || self.max_pt.is_nan()
        {
            return false;
        }
        if !self.is_constrained() {
            return true;
        }
        let sy = if self.scroll_max_y_pt.is_finite() {
            scroll_y.clamp(0.0, self.scroll_max_y_pt)
        } else {
            scroll_y
        };
        let lo_ok = if self.min_inclusive {
            sy >= self.min_pt
        } else {
            sy > self.min_pt
        };
        let hi_ok = if self.max_inclusive {
            sy <= self.max_pt
        } else {
            sy < self.max_pt
        };
        lo_ok && hi_ok
    }
}

/// Exact admission certificate captured at paint/arm time for one settled vertical indexed
/// `virtual_rows` list owned by its enclosing scroll viewport.
#[derive(Clone, Debug, PartialEq)]
pub struct VirtualWindowCertificate {
    /// Scroll viewport node owning the retained layer (`RetainedLayerContent::root_node`).
    pub owner_node: NodeId,
    /// Single vertical indexed `virtual_rows` child node registered to `owner_node`.
    pub list_node: NodeId,
    /// Runtime commit generation at which layout and mounted rows were applied.
    pub commit_gen: u64,
    /// Tree node-buffer generation matching the committed scene.
    pub nodes_gen: u64,
    /// Monotonic `VirtualList` key-list generation.
    pub keys_gen: u64,
    /// Monotonic `VirtualList` layout/window/config generation.
    pub layout_gen: u64,
    /// Monotonic `RowExtentIndex` row-extent/gap/default-estimate generation.
    pub extents_gen: u64,
    /// Total item/row count (`VirtualList::row_count()`, `> 0`).
    pub total_rows: usize,
    /// Currently mounted contiguous row index range `[mounted_start, mounted_end)`.
    pub mounted_start: usize,
    pub mounted_end: usize,
    /// Drawn origin of the scroll viewport box in window logical points at capture time.
    pub content_origin: Vec2,
    /// Window viewport bounds and DPI scale at capture time.
    pub viewport: PresentRect,
    pub dpi_scale: f32,
    /// Offset of the virtual list's top edge from the scroll viewport's content top (`v.top`, pt).
    pub list_top_pt: f64,
    /// Leading point padding on the virtual list (`v.pad_top`, pt).
    pub list_pad_top_pt: f64,
    /// Scroll viewport's laid-out vertical extent (`v.viewport`, pt).
    pub list_viewport_pt: f64,
    /// Maximum vertical scroll offset of the owning scroll viewport (`ScrollState::max`, pt).
    pub scroll_max_y_pt: f64,
    /// Maximum list-local scroll offset (`VirtualList::max_offset()`, pt).
    pub max_list_offset_pt: f64,
    /// Refill edge distance (`list_viewport_pt * edge_vp`, pt) from `VirtualList::needs_window`.
    pub edge_pt: f64,
    /// `list_pad_top_pt + v.row_end(mounted_start)` (pt): boundary before `mounted_start`.
    pub mounted_start_end_pt: f64,
    /// `list_pad_top_pt + v.prefix(mounted_end)` (pt): boundary after `mounted_end - 1` + gap.
    pub mounted_end_start_pt: f64,
    /// Proven painted content-local interval (already stripped of virtual leading/trailing spacers).
    pub painted_interval: PopulatedRange,
    /// Whether `list_node` carries an `on_visible_rows` observer whose visible row range must stay
    /// invariant across admitted `PoseOnly` samples.
    pub has_visible_rows_observer: bool,
    /// Visible row range `[observed_visible_start, observed_visible_end)` reported at arm time.
    pub observed_visible_start: usize,
    pub observed_visible_end: usize,
    /// Inclusive lower bound on `clamped_list_offset` keeping `visible_range.start` unchanged.
    pub visible_offset_min_pt: f64,
    /// Exclusive upper bound (`<`) on `clamped_list_offset` keeping `visible_range.start` unchanged.
    pub visible_offset_max_excl_pt: f64,
    /// Exclusive lower bound (`>`) on `clamped_list_offset + list_viewport_pt` keeping `visible_range.end` unchanged.
    pub visible_bottom_min_excl_pt: f64,
    /// Inclusive upper bound (`<=`) on `clamped_list_offset + list_viewport_pt` keeping `visible_range.end` unchanged.
    pub visible_bottom_max_incl_pt: f64,
    /// Lower bound on viewport vertical scroll offset `scroll_y` (pt) preserving detached
    /// `stick_bottom` and root scroll-threshold observers (`on_near_top`, `on_far_from_bottom`,
    /// `on_at_bottom`). `f64::NEG_INFINITY` when unconstrained.
    pub offset_min_pt: f64,
    /// Upper bound on viewport vertical scroll offset `scroll_y` (pt) preserving detached
    /// `stick_bottom` and root scroll-threshold observers. `f64::INFINITY` when unconstrained.
    pub offset_max_pt: f64,
    /// Whether `scroll_y == offset_min_pt` is admitted (`>=` vs `>`).
    pub offset_min_inclusive: bool,
    /// Whether `scroll_y == offset_max_pt` is admitted (`<=` vs `<`).
    pub offset_max_inclusive: bool,
    /// Exact `f64` mounted-row `[top_pt, bottom_pt]` boundaries in list-local coordinates
    /// (including `list_pad_top_pt`) for `mounted_start..mounted_end`, enabling `O(log M)`
    /// pre-pose `on_visible_rows` range lookup and `O(1)` in-place bound sliding without `f32`
    /// drift or full rebuilds.
    pub mounted_row_bounds: Arc<[(f64, f64)]>,
    /// Number of active out-of-window pinned sticky headers (`0..=POSE_MAX_STATIONARY_SPANS`).
    pub pinned_headers_len: u8,
    /// Exact ascending row indices of `VirtualList::pinned_headers` at arm time (unused slots `0`).
    pub pinned_headers: [usize; POSE_MAX_STATIONARY_SPANS],
}

impl VirtualWindowCertificate {
    /// Active pinned sticky header row indices captured at arm time (`&[]` when none).
    #[inline]
    pub fn pinned_headers(&self) -> &[usize] {
        &self.pinned_headers[..(self.pinned_headers_len as usize).min(POSE_MAX_STATIONARY_SPANS)]
    }

    /// Converts a candidate absolute viewport vertical scroll offset `scroll_y` into list-local
    /// coordinates using `VirtualList::at(scroll_y, false)` semantics for a settled vertical list.
    #[inline]
    pub fn list_offset_at(&self, scroll_y: f64) -> f64 {
        (scroll_y - self.list_top_pt).max(0.0)
    }

    /// `O(1)` mirror of `VirtualList::needs_window(list_offset, false)`.
    #[inline]
    pub fn needs_window_at(&self, list_offset: f64) -> bool {
        if self.total_rows == 0 {
            return false;
        }
        (self.mounted_start > 0 && list_offset < self.mounted_start_end_pt + self.edge_pt)
            || (self.mounted_end < self.total_rows
                && list_offset + self.list_viewport_pt > self.mounted_end_start_pt - self.edge_pt)
    }

    /// `O(1)` mirror of `VirtualList::viewport_uncovered(list_offset, false)`.
    #[inline]
    pub fn viewport_uncovered_at(&self, list_offset: f64) -> bool {
        if self.total_rows == 0 {
            return false;
        }
        let clamped = list_offset.min(self.max_list_offset_pt);
        (self.mounted_start > 0 && clamped < self.mounted_start_end_pt)
            || (self.mounted_end < self.total_rows
                && clamped + self.list_viewport_pt > self.mounted_end_start_pt)
    }

    #[inline]
    fn has_valid_offsets(&self) -> bool {
        self.scroll_max_y_pt.is_finite()
            && self.scroll_max_y_pt >= 0.0
            && self.max_list_offset_pt.is_finite()
            && self.max_list_offset_pt >= 0.0
            && self.list_viewport_pt.is_finite()
            && self.list_viewport_pt > 0.0
    }

    /// `O(1)` check that `VirtualList::visible_range(list_offset, false)` stays identical to the
    /// range last reported to `El::on_visible_rows` when `has_visible_rows_observer` is true.
    #[inline]
    pub fn preserves_visible_range_at(&self, list_offset: f64) -> bool {
        if !self.has_visible_rows_observer {
            return true;
        }
        if !list_offset.is_finite() || !self.has_valid_offsets() {
            return false;
        }
        let clamped = list_offset.clamp(0.0, self.max_list_offset_pt);
        let bottom = clamped + self.list_viewport_pt;
        clamped >= self.visible_offset_min_pt
            && clamped < self.visible_offset_max_excl_pt
            && bottom > self.visible_bottom_min_excl_pt
            && bottom <= self.visible_bottom_max_incl_pt
    }

    /// `O(1)` check that logical viewport vertical scroll offset `scroll_y` stays on the active
    /// non-crossing side of every detached `stick_bottom` and declarative threshold observer
    /// (`on_near_top`, `on_far_from_bottom`, `on_at_bottom`).
    #[inline]
    pub fn preserves_offset_bounds_at(&self, scroll_y: f64) -> bool {
        if !scroll_y.is_finite() || self.offset_min_pt.is_nan() || self.offset_max_pt.is_nan() {
            return false;
        }
        let lo_ok = if self.offset_min_inclusive {
            scroll_y >= self.offset_min_pt
        } else {
            scroll_y > self.offset_min_pt
        };
        let hi_ok = if self.offset_max_inclusive {
            scroll_y <= self.offset_max_pt
        } else {
            scroll_y < self.offset_max_pt
        };
        lo_ok && hi_ok
    }

    /// Validates static structural, identity, viewport, and DPI invariants of this certificate.
    #[inline]
    pub fn validate_static(
        &self,
        root_node: NodeId,
        viewport: PresentRect,
        dpi_scale: f32,
    ) -> bool {
        let scale = sanitize_scale(dpi_scale);
        let cert_scale = sanitize_scale(self.dpi_scale);
        self.owner_node == root_node
            && self.owner_node != self.list_node
            && self.viewport == viewport
            && scale.to_bits() == cert_scale.to_bits()
            && self.content_origin.x.is_finite()
            && self.content_origin.y.is_finite()
            && self.total_rows > 0
            && self.mounted_start < self.mounted_end
            && self.mounted_end <= self.total_rows
            && self.list_viewport_pt.is_finite()
            && self.list_viewport_pt > 0.0
            && self.list_top_pt.is_finite()
            && self.list_top_pt >= 0.0
            && self.list_pad_top_pt.is_finite()
            && self.list_pad_top_pt >= 0.0
            && self.scroll_max_y_pt.is_finite()
            && self.scroll_max_y_pt >= 0.0
            && self.max_list_offset_pt.is_finite()
            && self.max_list_offset_pt >= 0.0
            && self.edge_pt.is_finite()
            && self.edge_pt >= 0.0
            && self.mounted_start_end_pt.is_finite()
            && self.mounted_end_start_pt.is_finite()
            && !self.offset_min_pt.is_nan()
            && !self.offset_max_pt.is_nan()
            && (self.offset_min_pt < self.offset_max_pt
                || (self.offset_min_pt == self.offset_max_pt
                    && self.offset_min_inclusive
                    && self.offset_max_inclusive))
            && (self.mounted_row_bounds.is_empty()
                || self.mounted_row_bounds.len() == self.mounted_end - self.mounted_start)
            && (!self.has_visible_rows_observer
                || (self.observed_visible_start <= self.observed_visible_end
                    && self.observed_visible_end <= self.total_rows))
            && self.pinned_headers_len as usize <= POSE_MAX_STATIONARY_SPANS
            && self.pinned_headers().iter().all(|&h| h < self.total_rows)
    }

    /// `O(log M)` lookup over [`Self::mounted_row_bounds`] returning the visible row range
    /// `(first_vis, end_vis)` at candidate viewport vertical scroll offset `offset_pt`.
    ///
    /// Fail-closed: returns `None` whenever `offset_pt` is non-finite, outside scroll or rebase
    /// bounds, outside [`Self::painted_interval`], triggers [`Self::needs_window_at`] or
    /// [`Self::viewport_uncovered_at`], or when `mounted_row_bounds` does not match
    /// `mounted_start..mounted_end`.
    #[inline]
    pub fn visible_range_at(&self, offset_pt: f64) -> Option<(usize, usize)> {
        let mounted_len = self.mounted_end.saturating_sub(self.mounted_start);
        if !offset_pt.is_finite()
            || self.total_rows == 0
            || self.mounted_start >= self.mounted_end
            || self.mounted_end > self.total_rows
            || self.mounted_row_bounds.len() != mounted_len
            || !self.has_valid_offsets()
            || !self.list_top_pt.is_finite()
            || self.list_top_pt < 0.0
            || offset_pt < -SCROLL_STOP_EPS_PT
            || offset_pt > self.scroll_max_y_pt + SCROLL_STOP_EPS_PT
            || offset_pt >= POSE_VIRTUAL_REBASE_LIMIT_PT
        {
            return None;
        }
        let sy = offset_pt.clamp(0.0, self.scroll_max_y_pt);
        let vh = self.list_viewport_pt as f32;
        let sy32 = sy as f32;
        if !(self.painted_interval.max_y > self.painted_interval.min_y
            && sy32 >= self.painted_interval.min_y - COVERAGE_EPS_PT
            && sy32 + vh <= self.painted_interval.max_y + COVERAGE_EPS_PT)
        {
            return None;
        }
        let list_offset = self.list_offset_at(sy);
        if self.needs_window_at(list_offset) || self.viewport_uncovered_at(list_offset) {
            return None;
        }
        let clamped = list_offset.clamp(0.0, self.max_list_offset_pt);
        let bottom = clamped + self.list_viewport_pt;
        let rel_start = self
            .mounted_row_bounds
            .partition_point(|&(_, bot)| bot <= clamped);
        let rel_end = self
            .mounted_row_bounds
            .partition_point(|&(top, _)| top < bottom)
            .max(rel_start);
        Some((self.mounted_start + rel_start, self.mounted_start + rel_end))
    }

    /// Returns `true` when `offset_pt` stays inside painted coverage, remount edges, and
    /// scroll-threshold bounds so `on_visible_rows` can be certified and slid in-place without
    /// rebuilding the retained layer.
    #[inline]
    pub fn can_slide_visible_range_at(&self, offset_pt: f64) -> bool {
        if !self.has_visible_rows_observer
            || !offset_pt.is_finite()
            || !self.has_valid_offsets()
        {
            return false;
        }
        let sy = offset_pt.clamp(0.0, self.scroll_max_y_pt);
        self.preserves_offset_bounds_at(sy) && self.visible_range_at(offset_pt).is_some()
    }

    /// Slides `observed_visible_*` and the `O(1)` `visible_*_pt` bounds to `[first_vis, end_vis)`
    /// in `O(1)` using exact `f64` [`Self::mounted_row_bounds`] and [`VISIBLE_BOUND_GUARD_PT`].
    /// Never widens beyond `[mounted_start, mounted_end)` or `painted_interval`.
    #[inline]
    pub fn slide_observed_visible(&mut self, first_vis: usize, end_vis: usize) -> bool {
        self.slide_observed_visible_inner(first_vis, end_vis, None)
    }

    /// Like [`Self::slide_observed_visible`], validating and anchoring inclusive guards against
    /// `list_offset_pair` `(raw_list_offset, snapped_list_offset)` just as capture-time
    /// certificate construction does so exact resting row boundaries remain admitted while
    /// preserving `VISIBLE_BOUND_GUARD_PT` fail-closed margins.
    #[inline]
    pub fn slide_observed_visible_at(
        &mut self,
        first_vis: usize,
        end_vis: usize,
        raw_list_offset: f64,
        snapped_list_offset: f64,
    ) -> bool {
        if !raw_list_offset.is_finite() || !snapped_list_offset.is_finite() {
            return false;
        }
        self.slide_observed_visible_inner(
            first_vis,
            end_vis,
            Some((raw_list_offset, snapped_list_offset)),
        )
    }

    fn slide_observed_visible_inner(
        &mut self,
        first_vis: usize,
        end_vis: usize,
        anchor: Option<(f64, f64)>,
    ) -> bool {
        let mounted_len = self.mounted_end.saturating_sub(self.mounted_start);
        if !self.has_visible_rows_observer
            || !self.has_valid_offsets()
            || self.mounted_row_bounds.len() != mounted_len
            || first_vis < self.mounted_start
            || end_vis < first_vis
            || end_vis > self.mounted_end
            || self.mounted_end > self.total_rows
        {
            return false;
        }
        let clamped_anchor = anchor.map(|(a, b)| {
            let ca = a.clamp(0.0, self.max_list_offset_pt);
            let cb = b.clamp(0.0, self.max_list_offset_pt);
            (ca.min(cb), ca.max(cb))
        });
        let raw_off_min = if first_vis == 0 {
            f64::NEG_INFINITY
        } else if first_vis == self.mounted_start {
            self.mounted_start_end_pt + VISIBLE_BOUND_GUARD_PT
        } else {
            self.mounted_row_bounds[first_vis - 1 - self.mounted_start].1 + VISIBLE_BOUND_GUARD_PT
        };
        let off_min = match clamped_anchor {
            Some((min_cl, _)) if first_vis > 0 => raw_off_min.min(min_cl),
            _ => raw_off_min,
        };
        let off_max_excl = if first_vis == self.total_rows {
            f64::INFINITY
        } else if first_vis < self.mounted_end {
            let lim = self.mounted_row_bounds[first_vis - self.mounted_start].1
                - VISIBLE_BOUND_GUARD_PT;
            if clamped_anchor.is_some_and(|(_, max_cl)| max_cl >= lim) {
                return false;
            }
            lim
        } else {
            return false;
        };
        let bot_min_excl = if end_vis > first_vis {
            let lim = self.mounted_row_bounds[end_vis - 1 - self.mounted_start].0
                + VISIBLE_BOUND_GUARD_PT;
            if clamped_anchor.is_some_and(|(min_cl, _)| min_cl + self.list_viewport_pt <= lim) {
                return false;
            }
            lim
        } else {
            f64::NEG_INFINITY
        };
        let raw_bot_max = if end_vis == self.total_rows {
            f64::INFINITY
        } else if end_vis == self.mounted_end {
            self.mounted_end_start_pt - VISIBLE_BOUND_GUARD_PT
        } else {
            self.mounted_row_bounds[end_vis - self.mounted_start].0 - VISIBLE_BOUND_GUARD_PT
        };
        let bot_max_incl = match clamped_anchor {
            Some((_, max_cl)) if end_vis < self.total_rows => {
                raw_bot_max.max(max_cl + self.list_viewport_pt)
            }
            _ => raw_bot_max,
        };
        if off_min >= off_max_excl || bot_min_excl >= bot_max_incl {
            return false;
        }
        self.observed_visible_start = first_vis;
        self.observed_visible_end = end_vis;
        self.visible_offset_min_pt = off_min;
        self.visible_offset_max_excl_pt = off_max_excl;
        self.visible_bottom_min_excl_pt = bot_min_excl;
        self.visible_bottom_max_incl_pt = bot_max_incl;
        true
    }

    /// `O(1)` visual/geometric admission check (finite in-bounds 1D vertical offset, non-rebased
    /// coordinate range, full candidate viewport containment inside [`Self::painted_interval`],
    /// `!needs_window`, `!viewport_uncovered`, and `visible_range` preservation).
    #[inline]
    pub fn admits_visual_scroll_offset(
        &self,
        scroll_x: f64,
        scroll_y: f64,
        viewport_size: Vec2,
    ) -> bool {
        self.admits_visual_scroll_offset_with_slide(scroll_x, scroll_y, viewport_size, false)
    }

    /// Like [`Self::admits_visual_scroll_offset`], optionally admitting a certified
    /// `on_visible_rows` slide within [`Self::mounted_row_bounds`] when `allow_visible_slide`
    /// is `true`.
    #[inline]
    pub fn admits_visual_scroll_offset_with_slide(
        &self,
        scroll_x: f64,
        scroll_y: f64,
        viewport_size: Vec2,
        allow_visible_slide: bool,
    ) -> bool {
        if !scroll_x.is_finite()
            || !scroll_y.is_finite()
            || !viewport_size.x.is_finite()
            || !viewport_size.y.is_finite()
            || viewport_size.y <= 0.0
            || self.total_rows == 0
            || self.mounted_start >= self.mounted_end
            || self.mounted_end > self.total_rows
            || !self.has_valid_offsets()
            || !self.list_top_pt.is_finite()
            || self.list_top_pt < 0.0
        {
            return false;
        }
        if scroll_x.abs() > SCROLL_STOP_EPS_PT
            || scroll_y < -SCROLL_STOP_EPS_PT
            || scroll_y > self.scroll_max_y_pt + SCROLL_STOP_EPS_PT
            || scroll_y >= POSE_VIRTUAL_REBASE_LIMIT_PT
            || (f64::from(viewport_size.y) - self.list_viewport_pt).abs() > 0.5
        {
            return false;
        }
        let sy = scroll_y.clamp(0.0, self.scroll_max_y_pt);
        let vh = viewport_size.y.max(0.0);
        let sy32 = sy as f32;
        if !(self.painted_interval.max_y > self.painted_interval.min_y
            && sy32 >= self.painted_interval.min_y - COVERAGE_EPS_PT
            && sy32 + vh <= self.painted_interval.max_y + COVERAGE_EPS_PT)
        {
            return false;
        }
        let list_offset = self.list_offset_at(sy);
        if self.needs_window_at(list_offset) || self.viewport_uncovered_at(list_offset) {
            return false;
        }
        self.preserves_visible_range_at(list_offset)
            || (allow_visible_slide && self.visible_range_at(sy).is_some())
    }

    /// `O(1)` per-sample admission predicate verifying visual coverage/remount/visible-rows bounds
    /// together with detached `stick_bottom` and declarative scroll-threshold observer bounds.
    #[inline]
    pub fn admits_scroll_offset(&self, scroll_x: f64, scroll_y: f64, viewport_size: Vec2) -> bool {
        self.admits_scroll_offset_with_slide(scroll_x, scroll_y, viewport_size, false)
    }

    /// Like [`Self::admits_scroll_offset`], optionally admitting a certified `on_visible_rows`
    /// slide within [`Self::mounted_row_bounds`] when `allow_visible_slide` is `true`.
    #[inline]
    pub fn admits_scroll_offset_with_slide(
        &self,
        scroll_x: f64,
        scroll_y: f64,
        viewport_size: Vec2,
        allow_visible_slide: bool,
    ) -> bool {
        self.admits_visual_scroll_offset_with_slide(
            scroll_x,
            scroll_y,
            viewport_size,
            allow_visible_slide,
        ) && self.preserves_offset_bounds_at(scroll_y.clamp(0.0, self.scroll_max_y_pt))
    }
}

impl ArmedPoseLayer {
    /// Validates `input`'s unsnapped and snapped scroll samples against any attached
    /// [`VirtualWindowCertificate`] in `O(1)`.
    #[inline]
    pub(crate) fn validate_virtual_sample(
        &self,
        input: &PoseFrameInput,
    ) -> Result<(), PoseRejectReason> {
        let Some(cert) = &self.virtual_window else {
            return Ok(());
        };
        if !cert.validate_static(self.root_node, input.viewport, input.dpi_scale) {
            return Err(PoseRejectReason::GenerationMismatch);
        }
        let vp_size = input.sample.local_bounds.size();
        let raw = input.sample.scroll_offset;
        let snapped = input.sample.snapped_scroll_offset;
        if !cert.admits_scroll_offset(f64::from(raw.x), f64::from(raw.y), vp_size)
            || !cert.admits_visual_scroll_offset(
                f64::from(snapped.x),
                f64::from(snapped.y),
                vp_size,
            )
        {
            return Err(PoseRejectReason::OutsidePaintedCoverage);
        }
        Ok(())
    }
}
