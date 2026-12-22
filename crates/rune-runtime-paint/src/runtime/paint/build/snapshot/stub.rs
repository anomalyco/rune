//! Zero-overhead no-op stubs for `runtime::paint::build::snapshot` when compiled without
//! `headless`, `devtools`, or `tooling`.
//!
//! Preserves the public snapshot data types (via `super::types`) and internal call sites across
//! `runtime::paint`, `runtime::frame`, `runtime::input`, and `runtime::api` while letting the
//! optimizer fold every `PaintState::is_snapshot()` check to `false` and skipping compilation of
//! the full snapshot recorder and `step_headless` modules.

#![forbid(unsafe_code)]
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use super::super::*;
use super::types::{FrameSnapshot, SnapshotFrame, UnsupportedPaint};
use crate::runtime::paint::build::layers::{LayerScope, NodeLayers};

#[derive(Clone, Copy)]
#[allow(dead_code)]
#[doc(hidden)] pub struct MaskedNodePose {
    #[doc(hidden)] pub exact: rune_motion::Rect,
    #[doc(hidden)] pub snapped: rune_motion::Rect,
    #[doc(hidden)] pub anchor: rune_motion::Vec2,
}

/// Uninhabited placeholder for `PaintFastState::snapshot` when `headless` is disabled.
#[doc(hidden)] pub struct SnapshotRecorder(std::convert::Infallible);

impl SnapshotRecorder {
    #[inline(always)]
    #[doc(hidden)] pub fn masked_pose(&self, _i: usize) -> Option<MaskedNodePose> {
        match self.0 {}
    }
}

impl PaintStateBuildSnapshotStubExt for paint_state::PaintState {
    #[inline(always)]
    fn is_snapshot(&self) -> bool {
        false
    }

    #[inline(always)]
    fn is_masked_snapshot_pass(&self) -> bool {
        false
    }

    #[inline(always)]
    fn snapshot_reset_pass(&mut self, _n_nodes: usize) {}

    #[inline(always)]
    #[allow(dead_code)]
    fn snapshot_warn(&mut self, _feature: &'static str, _key: Option<&str>) {}

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn snapshot_push_child_clip(
        &mut self,
        _i: usize,
        _key: Option<&str>,
        _prev_clip: [f32; 4],
        _next_clip: [f32; 4],
        _child_round: Option<([f32; 4], [f32; 4])>,
        _own_fade: [f32; 4],
        _skip_paint: bool,
        _effective_opacity: f32,
        _s: f32,
    ) {
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateBuildSnapshotStubExt {
    fn is_snapshot(&self) -> bool;
    fn is_masked_snapshot_pass(&self) -> bool;
    fn snapshot_reset_pass(&mut self, _n_nodes: usize);
    fn snapshot_warn(&mut self, _feature: &'static str, _key: Option<&str>);
    fn snapshot_push_child_clip(&mut self, _i: usize, _key: Option<&str>, _prev_clip: [f32; 4], _next_clip: [f32; 4], _child_round: Option<([f32; 4], [f32; 4])>, _own_fade: [f32; 4], _skip_paint: bool, _effective_opacity: f32, _s: f32);
}

#[inline(always)]
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub fn open_turned_or_snapshot(
    _paint: &mut paint_state::PaintState,
    instances: &mut Vec<Instance>,
    layers: &mut Vec<(usize, usize, usize)>,
    (i, _key, surfaces): (usize, Option<&str>, usize),
    rect: [f32; 4],
    turn: crate::render::LayerTransform,
    clips: (&mut [f32; 4], &mut [f32; 4], &mut [f32; 4], &mut Option<([f32; 4], [f32; 4])>),
    _s: f32,
) -> Option<usize> {
    Some(open_turned_layer(instances, layers, (i, surfaces), rect, turn, clips))
}

impl PaintBuildSnapshotStubCoreExt for RuntimeCore {
    fn frame_snapshot(&mut self, app: &mut dyn AppDriver, dt: f64) -> SnapshotFrame {
        let animating = self.frame(app, dt);
        SnapshotFrame::from_fields(rune_runtime::runtime::paint::build::snapshot::types::SnapshotFrameFields {
            animating,
            snapshot: FrameSnapshot::from_fields(rune_runtime::runtime::paint::build::snapshot::types::FrameSnapshotFields {
                viewport: [self.viewport.0, self.viewport.1],
                device_scale: self.env.scale,
                clear_color: Color::TRANSPARENT,
                srgb_blend: self.paint.srgb_blend,
                commands: Vec::new(),
                diagnostics: vec![UnsupportedPaint::from_fields(rune_runtime::runtime::paint::build::snapshot::types::UnsupportedPaintFields {
                    feature: "headless",
                    element_key: None,
                })],
            }),
        })
    }

    #[inline]
    fn step_headless(&mut self, app: &mut dyn AppDriver, dt: f64) -> bool {
        let was_built = self.tree.built && self.tree.built_matches();
        let build_gen0 = self.tree.build_gen;
        let commits0 = self.commit.commits;
        let splices0 = self.commit.retained.stats.splices;
        let pre_stamp = self.paint.fast.get().and_then(|fast| fast.idle_stamp);
        if let Some(fast) = self.paint.fast.get_mut() {
            fast.last_idle_quiet_skip = false;
        }
        let animating = self.frame(app, dt);
        let (last_idle_quiet_skip, cur_stamp) = self
            .paint
            .fast
            .get()
            .map_or((false, None), |fast| (fast.last_idle_quiet_skip, fast.idle_stamp));
        let quiet_skip = last_idle_quiet_skip
            && !animating
            && !self.stale()
            && !self.has_immediate_wake_pending()
            && !self.wake_deadline().is_some_and(|due| due <= self.clock)
            && was_built
            && self.tree.build_gen == build_gen0
            && self.commit.commits == commits0
            && self.commit.retained.stats.splices == splices0
            && pre_stamp.is_some()
            && cur_stamp == pre_stamp;
        !quiet_skip
    }

    #[inline(always)]
    fn headless_shown_pixels_current(&self) -> bool {
        true
    }

    #[inline(always)]
    fn has_dirty_headless_shape(&self, _active_only: bool) -> bool {
        false
    }

    #[inline(always)]
    fn paint_or_snapshot_node_box(
        &mut self,
        node: primitives::NodePaint<'_>,
    ) -> (Option<usize>, Option<usize>, [f32; 4]) {
        self.paint_node_box(node)
    }

    #[inline(always)]
    fn snapshot_drag_preview(&mut self) {}

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn snapshot_tooltip(
        &mut self,
        _r_px: [f32; 4],
        bounds_pt: [f32; 4],
        _radius_pt: f32,
        _fill: Color,
        _ring: Option<(f32, Color)>,
        _alpha: f32,
        _s: f32,
        _has_shadow: bool,
        _has_arrow: bool,
        _has_content: bool,
    ) -> [f32; 4] {
        bounds_pt
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn snapshot_tooltip_rows(
        &mut self,
        _rows: &[crate::runtime::input::help::draw::TipRow],
        _full: [f32; 4],
        _pivot: [f32; 2],
        _wrap: f32,
        _k: f32,
        _alpha: f32,
        _s: f32,
        _look: &crate::HelpLook,
    ) {
    }

    #[inline(always)]
    fn snapshot_reopen_raised_layers(
        &mut self,
        _node_parent: Option<usize>,
        _stop_at: Option<usize>,
        _pinh: &mut Inh,
        _pinh_clips: &mut ([f32; 4], [f32; 4]),
        _pcold: &mut InhCold,
    ) {
    }

    #[inline(always)]
    fn snapshot_close_layers(
        &mut self,
        _to_parent: Option<Option<usize>>,
    ) {
    }

    #[inline(always)]
    fn snapshot_open_node_layers(
        &mut self,
        _node: NodeLayers<'_>,
    ) -> LayerScope {
        unreachable!("snapshot_open_node_layers called while `headless` feature is disabled")
    }

    #[inline(always)]
    fn snapshot_apply_brightness(
        &mut self,
        _i: usize,
        _brightness: f32,
    ) {
    }

    #[inline(always)]
    fn snapshot_apply_color_matrix(
        &mut self,
        _i: usize,
        _matrix: crate::color_matrix::ColorMatrix,
    ) {
    }
}

#[inline(always)]
pub(crate) fn paint_or_snapshot_node_box_with(
    core: &mut RuntimeCore,
    node: primitives::NodePaint<'_>,
    sel_ranges: crate::runtime::paint::content::SelRanges<'_>,
) -> (Option<usize>, Option<usize>, [f32; 4]) {
    primitives::paint_node_box_with(core, node, sel_ranges)
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildSnapshotStubCoreExt {
    fn frame_snapshot(&mut self, app: &mut dyn AppDriver, dt: f64) -> SnapshotFrame;
    fn step_headless(&mut self, app: &mut dyn AppDriver, dt: f64) -> bool;
    fn headless_shown_pixels_current(&self) -> bool;
    fn has_dirty_headless_shape(&self, _active_only: bool) -> bool;
    fn paint_or_snapshot_node_box(&mut self, node: primitives::NodePaint<'_>) -> (Option<usize>, Option<usize>, [f32; 4]);
    fn snapshot_drag_preview(&mut self);
    fn snapshot_tooltip(&mut self, _r_px: [f32; 4], bounds_pt: [f32; 4], _radius_pt: f32, _fill: Color, _ring: Option<(f32, Color)>, _alpha: f32, _s: f32, _has_shadow: bool, _has_arrow: bool, _has_content: bool) -> [f32; 4];
    fn snapshot_tooltip_rows(&mut self, _rows: &[crate::runtime::input::help::draw::TipRow], _full: [f32; 4], _pivot: [f32; 2], _wrap: f32, _k: f32, _alpha: f32, _s: f32, _look: &crate::HelpLook);
    fn snapshot_reopen_raised_layers(&mut self, _node_parent: Option<usize>, _stop_at: Option<usize>, _pinh: &mut Inh, _pinh_clips: &mut ([f32; 4], [f32; 4]), _pcold: &mut InhCold);
    fn snapshot_close_layers(&mut self, _to_parent: Option<Option<usize>>);
    fn snapshot_open_node_layers(&mut self, _node: NodeLayers<'_>) -> LayerScope;
    fn snapshot_apply_brightness(&mut self, _i: usize, _brightness: f32);
    fn snapshot_apply_color_matrix(&mut self, _i: usize, _matrix: crate::color_matrix::ColorMatrix);
}
