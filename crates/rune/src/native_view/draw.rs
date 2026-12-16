//! Per-frame native view draw list entries, deduplication, and point-space
//! layout helpers shared across platform hosts.

use std::rc::Rc;

use crate::Occluder;

use super::cutout::{ClipCutout, clip_cutouts_from_draw};
use super::{NativeViewId, NativeViewInner, NativeViewPlacement};

/// One visible [`El::native_view`](crate::El::native_view) element as built this frame, in paint
/// order and in the window's physical pixels (divide by the window scale for points via
/// [`NativeViewDraw::points`]).
pub type NativeViewDraw = rune_el::runtime_pods::native_view::NativeViewDraw<Occluder>;

impl rune_el::runtime_pods::native_view::OccluderScale for Occluder {
    #[inline]
    fn div_scale(self, scale: f32) -> Self {
        Self {
            rect: self.rect.map(|v| v / scale),
            radii: self.radii.map(|v| v / scale),
            alpha: self.alpha,
            color: self.color,
        }
    }
}

/// Upgrades the slot if at least one strong [`NativeView`](super::NativeView) clone is still
/// alive.
#[allow(dead_code)]
#[inline]
pub(crate) fn upgrade_inner(draw: &NativeViewDraw) -> Option<Rc<NativeViewInner>> {
    draw.weak.upgrade().and_then(|rc| rc.downcast::<NativeViewInner>().ok())
}

/// The native view draws and window backing scale to hand to the platform host.
///
/// `NativeViewDraw` rects, clips, and radii are in physical device pixels while `NSView`/`UIView`
/// frames live in window points, so this uses `window_scale()` rather than `env.scale`
/// (`window_scale * zoom`).
#[allow(dead_code)]
#[inline]
pub(crate) fn present_draws(rt: &crate::runtime::RuntimeCore) -> (&[NativeViewDraw], f32) {
    (rt.native_views(), rt.window_scale())
}

/// Splits a draw's window-point full `rect` and optional visible `clip` into:
/// - `clip_frame`: outer clipping container frame in the host view's top-left point coordinates;
/// - `inner_frame`: inner container frame relative to `clip_frame`, preserving the full unclipped
///   width/height so scrolled subviews are clipped rather than resized.
#[allow(dead_code)]
#[inline]
pub(crate) fn clip_and_inner_frames(rect: [f64; 4], clip: Option<[f64; 4]>) -> ([f64; 4], [f64; 4]) {
    match clip {
        Some(c) => (
            [c[0], c[1], c[2].max(0.0), c[3].max(0.0)],
            [rect[0] - c[0], rect[1] - c[1], rect[2].max(0.0), rect[3].max(0.0)],
        ),
        None => (
            [rect[0], rect[1], rect[2].max(0.0), rect[3].max(0.0)],
            [0.0, 0.0, rect[2].max(0.0), rect[3].max(0.0)],
        ),
    }
}

/// Last-applied point-space properties for one visible hosted native view slot.
#[cfg_attr(not(any(target_os = "macos", target_os = "ios", test)), allow(dead_code))]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AppliedState {
    pub(crate) view_id: NativeViewId,
    pub(crate) clip_frame: [f64; 4],
    pub(crate) inner_frame: [f64; 4],
    pub(crate) radius: f64,
    pub(crate) continuous: bool,
    pub(crate) alpha: f64,
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub(crate) placement: NativeViewPlacement,
    pub(crate) hit_enabled: bool,
    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) ignores_invert_colors: bool,
    pub(crate) cutouts: Vec<ClipCutout>,
}

impl AppliedState {
    #[cfg_attr(not(any(target_os = "macos", target_os = "ios", test)), allow(dead_code))]
    #[inline]
    pub(crate) fn from_draw(draw: &NativeViewDraw, scale: f32) -> Self {
        let (rect, clip, radius) = draw.points(scale);
        let (clip_frame, inner_frame) = clip_and_inner_frames(rect, clip);
        let cutouts = clip_cutouts_from_draw(clip_frame, &draw.occluders, scale);
        Self {
            view_id: draw.view_id,
            clip_frame,
            inner_frame,
            radius,
            continuous: draw.continuous,
            alpha: f64::from(draw.opacity.clamp(0.0, 1.0)),
            placement: draw.placement,
            hit_enabled: !draw.inert,
            ignores_invert_colors: draw.ignores_invert_colors,
            cutouts,
        }
    }
}

/// Deduplicates `draws` by [`NativeViewId`] in painter's order (last draw wins if the same slot
/// appears twice in one frame), preserving relative z-order of each winner.
#[allow(dead_code)]
pub(crate) fn dedup_last_indices(draws: &[NativeViewDraw]) -> Vec<usize> {
    let mut out = Vec::with_capacity(draws.len());
    for (idx, draw) in draws.iter().enumerate() {
        if !draws[idx + 1..].iter().any(|later| later.view_id == draw.view_id) {
            out.push(idx);
        }
    }
    out
}

/// Whether `shown` (currently visible slots in front-to-back paint order) exactly matches `draws`
/// at `scale`, including order, geometry, clip, corner radius/curve, alpha, and hit-test state.
#[cfg_attr(not(any(target_os = "macos", target_os = "ios", test)), allow(dead_code))]
pub(crate) fn shown_matches_draws(
    shown: &[AppliedState],
    draws: &[NativeViewDraw],
    scale: f32,
) -> bool {
    let winners = dedup_last_indices(draws);
    if shown.len() != winners.len() {
        return false;
    }
    shown
        .iter()
        .zip(winners)
        .all(|(cur, idx)| *cur == AppliedState::from_draw(&draws[idx], scale))
}
