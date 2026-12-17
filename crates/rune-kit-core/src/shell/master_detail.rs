//! Responsive two-pane [`MasterDetail`] container that switches between a side-by-side `row()`
//! and a full-width stacked `col()` at a layout-measured breakpoint while preserving child slot
//! keys so focus, selection, and scroll state survive crossing the breakpoint.

use rune::{El, col, memo, row};

use crate::{Kit, nonblank};

const DEFAULT_KEY: &str = "master-detail";
const DEFAULT_MASTER_WIDTH: f32 = 240.0;
const DEFAULT_DETAIL_MIN_WIDTH: f32 = 340.0;
const DEFAULT_GAP: f32 = 16.0;

/// Computes the stacking breakpoint in `f64` so finite extreme pane widths saturate to
/// `f32::MAX` instead of overflowing to `+inf` (which `should_stack` rejects as non-finite).
fn stack_threshold(master_width: f32, gap: f32, detail_min_width: f32) -> f32 {
    let finite_non_neg = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
    (f64::from(finite_non_neg(master_width))
        + f64::from(finite_non_neg(gap))
        + f64::from(finite_non_neg(detail_min_width)))
    .min(f64::from(f32::MAX)) as f32
}

/// Returns whether a measured container `width` falls strictly below `threshold`
/// (`master_width + gap + detail_min_width`), triggering the stacked layout.
pub(crate) fn should_stack(width: f32, threshold: f32) -> bool {
    threshold.is_finite() && threshold > 0.0 && width.is_finite() && width > 0.0 && width < threshold
}

/// A responsive master/detail container (for example a settings list beside a detail form).
///
/// When the container's measured width is at least `master_width + gap + detail_min_width`,
/// `master` sits beside `detail` in a `row()` (`master` at `master_width`, `detail` growing to
/// fill the rest). Below that breakpoint, both panes stack vertically in a `col()` at full
/// container width with an optional [`Self::stacked_master_max_height`] cap on the master list.
///
/// Both orientations keep identical container and slot keys (`{key}-master` and `{key}-detail`),
/// so focus, list selection, text edits, and scroll offsets survive crossing the breakpoint.
/// Give each `MasterDetail` on the same screen its own [`Self::key`] so layout measurement scopes
/// to that container.
///
/// ```
/// # use rune::col;
/// # use rune_kit_core::{Kit, MasterDetail};
/// # let kit = Kit::neutral(true);
/// let _screen = MasterDetail::new(col().key("servers-list"), col().key("server-form"))
///     .key("servers-settings")
///     .master_width(240.0)
///     .detail_min_width(340.0)
///     .gap(16.0)
///     .stacked_master_max_height(220.0)
///     .build(&kit);
/// ```
pub struct MasterDetail {
    master: El,
    detail: El,
    key: Option<String>,
    master_width: f32,
    detail_min_width: f32,
    gap: f32,
    stacked_master_max_height: Option<f32>,
}

impl MasterDetail {
    /// Creates a responsive master/detail container with `master` (default `240.0` pt wide when
    /// side by side), `detail` (default `340.0` pt minimum width before stacking), and `16.0` pt
    /// gap between them.
    pub fn new(master: El, detail: El) -> MasterDetail {
        MasterDetail {
            master,
            detail,
            key: None,
            master_width: DEFAULT_MASTER_WIDTH,
            detail_min_width: DEFAULT_DETAIL_MIN_WIDTH,
            gap: DEFAULT_GAP,
            stacked_master_max_height: None,
        }
    }

    /// Sets the container's key (default `"master-detail"`) and derives the preserved slot keys
    /// `"{key}-master"` and `"{key}-detail"`. Blank strings keep the default.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = nonblank(key);
        self
    }

    /// Width in points for the master pane when laid out side by side (default `240.0`).
    /// Non-finite values keep the default; negative values clamp to `0.0`.
    pub fn master_width(mut self, points: f32) -> Self {
        self.master_width = if points.is_finite() { points.max(0.0) } else { DEFAULT_MASTER_WIDTH };
        self
    }

    /// Minimum width in points required for the detail pane before stacking vertically (default
    /// `340.0`). Non-finite values keep the default; negative values clamp to `0.0`.
    pub fn detail_min_width(mut self, points: f32) -> Self {
        self.detail_min_width = if points.is_finite() { points.max(0.0) } else { DEFAULT_DETAIL_MIN_WIDTH };
        self
    }

    /// Gap in points between the master and detail panes in both horizontal and stacked layouts
    /// (default `16.0`). Non-finite values keep the default; negative values clamp to `0.0`.
    pub fn gap(mut self, points: f32) -> Self {
        self.gap = if points.is_finite() { points.max(0.0) } else { DEFAULT_GAP };
        self
    }

    /// Optional maximum height in points for the master pane while stacked vertically.
    /// Ignored in side-by-side layout. Non-finite or non-positive values clear the cap.
    pub fn stacked_master_max_height(mut self, points: f32) -> Self {
        self.stacked_master_max_height = (points.is_finite() && points > 0.0).then_some(points);
        self
    }

    /// Builds the responsive master/detail element.
    pub fn build(self, _k: &Kit) -> El {
        let container_key = self.key.unwrap_or_else(|| DEFAULT_KEY.to_owned());
        let master_key = [container_key.as_str(), "-master"].concat();
        let detail_key = [container_key.as_str(), "-detail"].concat();
        let threshold = stack_threshold(self.master_width, self.gap, self.detail_min_width);
        let stacked = memo::layout_with(&container_key, move |r| should_stack(r[2], threshold))
            .unwrap_or(false);

        let mut master_inner = self.master.w_full().min_w(0.0).min_h(0.0).shrink();
        let detail_inner = self.detail.w_full().min_w(0.0).min_h(0.0).shrink();

        if stacked {
            let mut master_slot = col().key(master_key).w_full().min_w(0.0).min_h(0.0);
            if let Some(max_h) = self.stacked_master_max_height {
                master_inner = master_inner.max_h(max_h);
                master_slot = master_slot.max_h(max_h).clip_soft(0.0);
            }
            master_slot = master_slot.child(master_inner);
            let detail_slot = col()
                .key(detail_key)
                .w_full()
                .shrink()
                .min_w(0.0)
                .min_h(0.0)
                .child(detail_inner);
            col()
                .key(container_key)
                .w_full()
                .min_w(0.0)
                .min_h(0.0)
                .gap(self.gap)
                .child(master_slot)
                .child(detail_slot)
        } else {
            let master_slot = col()
                .key(master_key)
                .w(self.master_width)
                .min_w(0.0)
                .min_h(0.0)
                .child(master_inner);
            let detail_slot = col()
                .key(detail_key)
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .child(detail_inner);
            row()
                .key(container_key)
                .w_full()
                .min_w(0.0)
                .min_h(0.0)
                .gap(self.gap)
                .child(master_slot)
                .child(detail_slot)
        }
    }
}

#[cfg(test)]
#[path = "master_detail_tests.rs"]
mod tests;