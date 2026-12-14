//! Per-frame native view draw list entries, resting-frame stamps, deduplication, and point-space
//! layout helpers shared across platform hosts.

use std::fmt;
use std::rc::Weak;
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_arch = "wasm32",
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    test,
))]
use std::rc::Rc;

use rune_motion::NodeId;

use crate::Occluder;

use super::cutout::{ClipCutout, clip_cutouts_from_draw};
use super::{NativeViewId, NativeViewInner, NativeViewPlacement};

/// One visible [`El::native_view`](crate::El::native_view) element as built this frame, in paint
/// order and in the window's physical pixels (divide by the window scale for points via
/// [`Self::points`]).
///
/// Elements that are unmounted, zero-sized, dimmed out (`opacity <= 0.001`), wholly clipped by a
/// scroll view, clipping ancestor, or window edge, or covered by an active
/// [`El::modal`](crate::El::modal) are omitted so the platform host hides their container.
/// Elements inside an [`El::inert`](crate::El::inert) subtree without a modal remain listed with
/// [`Self::inert`] set to `true` so the container stays visible while ignoring hit tests.
#[derive(Clone)]
#[non_exhaustive]
pub struct NativeViewDraw {
    /// The element's identity, stable across frames while it stays mounted.
    pub id: NodeId,
    /// The hosted [`NativeView`](super::NativeView) slot's unique identity.
    pub view_id: NativeViewId,
    /// Full unclipped element frame `[x, y, width, height]` from the window's top left, in
    /// physical pixels.
    pub rect: [f32; 4],
    /// Visible rectangular clip `[x, y, width, height]` from the window's top left, in physical
    /// pixels, when enclosing clips or the window bounds cut into [`Self::rect`], or `None` when
    /// wholly visible.
    pub clip: Option<[f32; 4]>,
    /// Corner radius in physical pixels (largest corner), clamped to half the shorter side of
    /// [`Self::rect`].
    pub radius: f32,
    /// Continuous corners (`El::continuous_corners`).
    pub continuous: bool,
    /// Effective opacity in `0.0..=1.0`, ancestors included.
    pub opacity: f32,
    /// Whether this hosted container composites above or beneath Rune's canvas.
    pub placement: NativeViewPlacement,
    /// Inside an [`El::inert`](crate::El::inert) subtree or behind a modal when hosted under the
    /// canvas: container stays visible, hit-testing is disabled, and Tab skips it.
    pub inert: bool,
    /// Whether this hosted native view is exempted from system Smart Invert
    /// (`UIView.accessibilityIgnoresInvertColors` on iOS; `true` by default unless opted out via
    /// `El::ignores_invert_colors(false)`).
    pub ignores_invert_colors: bool,
    /// Visible Rune surfaces painted strictly above this hosted view that intersect its visible
    /// bounds (anchored popovers, popup menu fallbacks, `El::help` tooltips, toasts, drag
    /// previews, and higher `paint_order` overlays), in back-to-front paint order and physical
    /// pixels (matching [`Self::rect`] and [`Self::clip`]).
    ///
    /// Empty when nothing is drawn above this view. Platform hosts automatically cut these
    /// regions out of the hosted container's visible and hit-test area, and apps with custom
    /// child-view integration can read them directly via [`Self::occluders_points`].
    pub occluders: Vec<Occluder>,
    /// Weak handle to the slot so the frame draw list never extends a dropped
    /// [`NativeView`](super::NativeView)'s lifetime.
    #[cfg_attr(
        not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "windows",
            target_arch = "wasm32",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
        )),
        allow(dead_code)
    )]
    pub(crate) weak: Weak<NativeViewInner>,
    /// Start index in `RuntimeCore::instances` of the 3-instance `BlendMode::DstOut` hole punch
    /// emitted for a root-pass [`NativeViewPlacement::Under`] draw, used to neutralize earlier
    /// duplicate punches when the same slot mounts again later in the same frame.
    pub(crate) punch_at: Option<usize>,
}

impl NativeViewDraw {
    /// The element's full frame, optional visible clip rect, and corner radius in window points,
    /// given the window backing scale (`Runtime::window_scale`).
    pub fn points(&self, scale: f32) -> ([f64; 4], Option<[f64; 4]>, f64) {
        let s = f64::from(scale.max(1e-3));
        (
            self.rect.map(|v| f64::from(v) / s),
            self.clip.map(|c| c.map(|v| f64::from(v) / s)),
            f64::from(self.radius) / s,
        )
    }

    /// Visible Rune surfaces drawn above this view converted to window points using the window
    /// backing scale (`Runtime::window_scale`).
    pub fn occluders_points(&self, scale: f32) -> Vec<Occluder> {
        let s = scale.max(1e-3);
        self.occluders
            .iter()
            .map(|occ| Occluder {
                rect: occ.rect.map(|v| v / s),
                radii: occ.radii.map(|v| v / s),
                alpha: occ.alpha,
                color: occ.color,
            })
            .collect()
    }

    /// Compact fingerprint for idle-frame comparison (`window::surface::Presented`) without
    /// retaining any reference to the [`NativeView`](super::NativeView) allocation.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn stamp(&self) -> NativeViewStamp {
        NativeViewStamp {
            id: self.id,
            view_id: self.view_id,
            rect: self.rect,
            clip: self.clip,
            radius: self.radius,
            continuous: self.continuous,
            opacity: self.opacity,
            placement: self.placement,
            inert: self.inert,
            ignores_invert_colors: self.ignores_invert_colors,
            occluders: self.occluders.clone(),
        }
    }

    /// Upgrades the slot if at least one strong [`NativeView`](super::NativeView) clone is still
    /// alive.
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_arch = "wasm32",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
        test,
    ))]
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn upgrade_inner(&self) -> Option<Rc<NativeViewInner>> {
        self.weak.upgrade()
    }
}

impl PartialEq for NativeViewDraw {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.view_id == other.view_id
            && self.rect == other.rect
            && self.clip == other.clip
            && self.radius == other.radius
            && self.continuous == other.continuous
            && self.opacity == other.opacity
            && self.placement == other.placement
            && self.inert == other.inert
            && self.ignores_invert_colors == other.ignores_invert_colors
            && self.occluders == other.occluders
    }
}

impl fmt::Debug for NativeViewDraw {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeViewDraw")
            .field("id", &self.id)
            .field("view_id", &self.view_id)
            .field("rect", &self.rect)
            .field("clip", &self.clip)
            .field("radius", &self.radius)
            .field("continuous", &self.continuous)
            .field("opacity", &self.opacity)
            .field("placement", &self.placement)
            .field("inert", &self.inert)
            .field("ignores_invert_colors", &self.ignores_invert_colors)
            .field("occluders", &self.occluders)
            .finish()
    }
}

/// Snapshot of a [`NativeViewDraw`] stored by `window::surface::Presented` so resting frames
/// never pin `NativeView` allocations and still detect every geometry, occlusion, or state change.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NativeViewStamp {
    pub(crate) id: NodeId,
    pub(crate) view_id: NativeViewId,
    pub(crate) rect: [f32; 4],
    pub(crate) clip: Option<[f32; 4]>,
    pub(crate) radius: f32,
    pub(crate) continuous: bool,
    pub(crate) opacity: f32,
    pub(crate) placement: NativeViewPlacement,
    pub(crate) inert: bool,
    pub(crate) ignores_invert_colors: bool,
    pub(crate) occluders: Vec<Occluder>,
}

/// The native view draws and window backing scale to hand to the platform host.
///
/// `NativeViewDraw` rects, clips, and radii are in physical device pixels while `NSView`/`UIView`
/// frames live in window points, so this uses `window_scale()` rather than `env.scale`
/// (`window_scale * zoom`).
#[cfg_attr(
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_arch = "wasm32",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    )),
    allow(dead_code)
)]
#[inline]
pub(crate) fn present_draws(rt: &crate::runtime::RuntimeCore) -> (&[NativeViewDraw], f32) {
    (rt.native_views(), rt.window_scale())
}

/// Splits a draw's window-point full `rect` and optional visible `clip` into:
/// - `clip_frame`: outer clipping container frame in the host view's top-left point coordinates;
/// - `inner_frame`: inner container frame relative to `clip_frame`, preserving the full unclipped
///   width/height so scrolled subviews are clipped rather than resized.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "ios", target_arch = "wasm32", test)),
    allow(dead_code)
)]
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
#[cfg_attr(
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_arch = "wasm32",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
        test,
    )),
    allow(dead_code)
)]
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
