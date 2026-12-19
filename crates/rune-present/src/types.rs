//! Core contract types for Phase 1 independent presentation (`CommittedScene`, `ScenePatch`,
//! `PresentedFrame`, `RetainedLayerId`, `LayerSample`, and `PopulatedRange`).

use std::sync::{Arc, OnceLock};

use rune_motion::{Decay, Vec2};

use super::geom::{PopulatedRange, PresentRect};

/// Default history ring length for recent presented frames used in exact hit-testing.
pub const DEFAULT_HISTORY_CAPACITY: usize = 16;

/// Hard upper bound on the presented-frame history ring length.
pub const MAX_HISTORY_CAPACITY: usize = 64;

/// Default maximum extrapolation horizon (seconds) for an already-captured continuous gesture.
pub const DEFAULT_MAX_EXTRAPOLATION_S: f64 = 0.016;

/// Hard upper bound (seconds) on captured-gesture extrapolation.
pub const HARD_MAX_EXTRAPOLATION_S: f64 = 0.032;

/// Default bounded inbox capacity for incremental patches on the native presenter thread.
pub const DEFAULT_CHANNEL_CAPACITY: usize = 64;

/// Default maximum catch-up ticks processed in a single `advance_to` call.
pub const DEFAULT_MAX_CATCHUP_TICKS: usize = 32;

/// Default maximum lag (seconds) before a newer submitted frame past its predicted scanout
/// time supersedes an older confirmed frame when no discard signal arrived.
pub const DEFAULT_MAX_CONFIRM_LAG_S: f64 = 0.050;

/// Default maximum unconfirmed GPU frames whose resource fences stay pinned simultaneously.
pub const DEFAULT_MAX_IN_FLIGHT_GPU_FRAMES: usize = 3;

/// Unique identifier for an opt-in retained 2D presentation layer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RetainedLayerId(pub u64);

/// Stable identifier for an interactive hit-test target inside a retained layer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TargetId(pub u64);

/// Generation counter guarding [`RetainedLayerId`] and [`TargetId`] reuse against stale input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TargetGeneration(pub u32);

/// Monotonic identifier assigned to each frame sampled by a presenter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FrameId(pub u64);

/// Monotonic revision of committed scene content authored by the app thread.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SceneGeneration(pub u64);

/// Generation of the native or web presentation surface (bumped on recreate/reconfigure).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SurfaceGeneration(pub u64);

/// Generation of the graphics device (bumped on device loss / adapter recovery).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceGeneration(pub u64);

/// Implements a documented, wrapping `next()` on each sequential newtype.
macro_rules! impl_next {
    ($($Id:ident => $doc:literal),+ $(,)?) => {$(
        impl $Id {
            #[doc = $doc]
            #[inline]
            pub const fn next(self) -> Self {
                Self(self.0.wrapping_add(1))
            }
        }
    )+};
}

impl_next! {
    TargetGeneration => "Returns the next non-wrapping generation, skipping 0 only on wraparound.",
    FrameId => "Returns the next sequential frame identifier.",
    SceneGeneration => "Returns the next sequential scene generation.",
    SurfaceGeneration => "Returns the next sequential surface generation.",
    DeviceGeneration => "Returns the next sequential device generation.",
}

/// Generates `#[inline] pub const fn` field setters; `=> Some` entries wrap the value in `Some`.
macro_rules! const_setters {
    (@value $field:ident) => { $field };
    (@value $field:ident Some) => { Some($field) };
    ($($name:ident($field:ident: $T:ty) $(=> $wrap:ident)?),+ $(,)?) => {$(
        #[inline]
        pub const fn $name(mut self, $field: $T) -> Self {
            self.$field = const_setters!(@value $field $($wrap)?);
            self
        }
    )+};
}

/// Opaque lifetime token representing GPU/atlas/image resources held by a retained layer.
///
/// The presenter keeps each referenced fence pinned until both the committed scene and every
/// retained [`PresentedFrame`] referencing it have been superseded or retired.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResourceFence(pub u64);

/// Clamps `value` to `[lo, hi]` without panicking when inputs are non-finite or inverted.
#[inline]
pub(crate) fn clamp_finite(value: f32, lo: f32, hi: f32) -> f32 {
    let min = if lo.is_finite() { lo } else { 0.0 };
    let max = if hi.is_finite() { hi.max(min) } else { min };
    if !value.is_finite() {
        return min;
    }
    value.clamp(min, max)
}

/// Normalizes a display scale factor so snapping never divides by zero or NaN.
#[inline]
pub(crate) fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

/// Normalizes an opacity scalar into `[0.0, 1.0]`, mapping non-finite inputs to `0.0`.
#[inline]
pub(crate) fn sanitize_opacity(opacity: f32) -> f32 {
    clamp_finite(opacity, 0.0, 1.0)
}

/// Replaces non-finite vector components with `0.0`.
#[inline]
pub(crate) fn sanitize_vec2(v: Vec2) -> Vec2 {
    let finite = |c: f32| if c.is_finite() { c } else { 0.0 };
    Vec2::new(finite(v.x), finite(v.y))
}

/// Explicit Phase 1 exclusions that must route back to the standard paint path instead of
/// entering an independently presented retained layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FallbackReason {
    /// Backdrop blur samples outside the visible rect and requires painter-order prefix snapshots.
    BackdropBlur,
    /// Active IME composition requires anchored candidate-window geometry on the platform thread.
    ComposingIme,
    /// External video/native surfaces require platform-synchronized surface composition.
    ExternalSurface,
    /// Projective or 3D transforms are out of scope for Phase 1 2D translation layers.
    Projective3D,
    /// Sticky positioning or overlapping cross-layer clip dependencies require layout commits.
    StickyOverlap,
    /// Four-edge live resize that triggers text rewrapping or flex reflow is a layout commit.
    LiveReflow,
    /// Rounded or arbitrary non-rectangular clip intersections are excluded from Phase 1.
    NonRectangularClip,
}

/// Generates `#[inline] pub const fn $name(self) -> Self` setters for `LayerTraits` bit indices.
macro_rules! trait_setters {
    ($($name:ident => $bit:literal),+ $(,)?) => {$(
        #[inline]
        pub const fn $name(self) -> Self {
            Self(self.0 | (1 << $bit))
        }
    )+};
}

/// Bitmask declaring subtree features used to gate Phase 1 retained-layer eligibility.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LayerTraits(u8);

impl LayerTraits {
    pub const SUPPORTED_2D: Self = Self(0);

    /// Fallback reason per `with_*` bit index (the only bits ever set), highest priority first.
    const REASONS: [FallbackReason; 7] = [
        FallbackReason::BackdropBlur,
        FallbackReason::ComposingIme,
        FallbackReason::ExternalSurface,
        FallbackReason::Projective3D,
        FallbackReason::StickyOverlap,
        FallbackReason::LiveReflow,
        FallbackReason::NonRectangularClip,
    ];

    trait_setters! {
        with_backdrop_blur => 0,
        with_composing_ime => 1,
        with_external_surface => 2,
        with_projective_3d => 3,
        with_sticky_overlap => 4,
        with_live_reflow => 5,
        with_non_rectangular_clip => 6,
    }

    /// Combines two trait bitmasks.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns the first unsupported Phase 1 trait, or `None` when eligible for independent present.
    #[inline]
    pub const fn first_unsupported(self) -> Option<FallbackReason> {
        if self.0 == 0 {
            return None;
        }
        Some(Self::REASONS[self.0.trailing_zeros() as usize])
    }

    #[inline]
    pub const fn is_eligible(self) -> bool {
        self.0 == 0
    }
}

/// Compositing rule for a retained 2D layer.
///
/// Sub-unit opacity ALWAYS uses [`CompositingMode::IsolatedGroup`]: child elements rasterize at
/// their full authored alpha into an offscreen target and the resulting group composites once over
/// the backdrop. Naive child-alpha multiplication is unrepresentable by construction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CompositingMode {
    /// Fully opaque group (`opacity == 1.0`) without forced isolation; draws straight into parent.
    Direct,
    /// Rasterize children at full authored alpha into an isolated target, then composite once
    /// scaled by `group_opacity` in `[0.0, 1.0]`.
    IsolatedGroup { group_opacity: f32 },
}

impl CompositingMode {
    /// Selects `Direct` only when `opacity` is effectively `1.0` and isolation is not forced.
    #[inline]
    pub fn for_opacity(opacity: f32, force_isolated: bool) -> Self {
        let a = sanitize_opacity(opacity);
        if force_isolated || a < 1.0 - 1e-4 {
            Self::IsolatedGroup { group_opacity: a }
        } else {
            Self::Direct
        }
    }
}

/// Reference premultiplied-alpha Porter-Duff `src-over` compositing for an isolated opacity group.
///
/// Composites `children_premul` in back-to-front painter order into a transparent scratch pixel,
/// scales the isolated group once by `group_opacity`, and blends the result over `backdrop`.
/// Overlapping opaque children inside a semi-transparent group never bleed through each other.
pub fn composite_isolated_premul(
    backdrop: [f32; 4],
    children_premul: &[[f32; 4]],
    group_opacity: f32,
) -> [f32; 4] {
    let g = sanitize_opacity(group_opacity);
    if g <= 0.0 {
        return backdrop;
    }
    let mut group = [0.0f32; 4];
    for child in children_premul {
        // Clamp alpha into [0, 1] while keeping premultiplied RGB unclamped for HDR linear inputs.
        let ca = clamp_finite(child[3], 0.0, 1.0);
        let inv_a = 1.0 - ca;
        group[0] = child[0] + group[0] * inv_a;
        group[1] = child[1] + group[1] * inv_a;
        group[2] = child[2] + group[2] * inv_a;
        group[3] = ca + group[3] * inv_a;
    }
    let scaled = [group[0] * g, group[1] * g, group[2] * g, group[3] * g];
    let ga = clamp_finite(scaled[3], 0.0, 1.0);
    let inv_ga = 1.0 - ga;
    let ba = clamp_finite(backdrop[3], 0.0, 1.0);
    [
        scaled[0] + backdrop[0] * inv_ga,
        scaled[1] + backdrop[1] * inv_ga,
        scaled[2] + backdrop[2] * inv_ga,
        ga + ba * inv_ga,
    ]
}

/// Device-scale translation snapping policy preserving sharp glyphs and fixed layout dimensions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SnapPolicy {
    /// Snap translation to whole device pixels once settled, and 1/64 device pixels while moving.
    #[default]
    WholeDevicePixelWhenSettled,
    /// Always snap translation to the 1/64 device-pixel grid.
    SubpixelSixtyFourth,
    /// Preserve raw logical floating-point translations.
    Unsnapped,
}

impl SnapPolicy {
    /// Snaps a 2D translation at `dpi_scale` without altering fixed layer width or height.
    #[inline]
    pub fn snap_translation(self, value: Vec2, dpi_scale: f32, moving: bool) -> Vec2 {
        let s = sanitize_scale(dpi_scale);
        let v = sanitize_vec2(value);
        match self {
            Self::WholeDevicePixelWhenSettled if !moving => {
                Vec2::new((v.x * s + 0.5).floor() / s, (v.y * s + 0.5).floor() / s)
            }
            Self::WholeDevicePixelWhenSettled | Self::SubpixelSixtyFourth => Vec2::new(
                rune_motion::snap::grid(v.x, s),
                rune_motion::snap::grid(v.y, s),
            ),
            Self::Unsnapped => v,
        }
    }

    /// Snaps a 2D scroll offset by snapping the applied scroll translation `-value` at
    /// `dpi_scale` and negating back so settled ties match `pixel_snap::round` (`+∞`).
    #[inline]
    pub fn snap_scroll_offset(self, value: Vec2, dpi_scale: f32, moving: bool) -> Vec2 {
        let neg = Vec2::new(-value.x, -value.y);
        let snapped = self.snap_translation(neg, dpi_scale, moving);
        let clean = |v: f32| if v == 0.0 { 0.0 } else { v };
        Vec2::new(clean(-snapped.x), clean(-snapped.y))
    }
}

/// Interactive hit-test region owned by a retained layer, in content-local points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HitRegion {
    pub target: TargetId,
    pub generation: TargetGeneration,
    pub local_rect: PresentRect,
    pub pointer_events: bool,
    pub hit_test_invisible: bool,
    pub stationary: bool,
}

impl HitRegion {
    /// Creates an interactive hit region skipped when its owning layer has zero opacity.
    #[inline]
    pub fn new(target: TargetId, generation: TargetGeneration, local_rect: PresentRect) -> Self {
        Self {
            target,
            generation,
            local_rect,
            pointer_events: true,
            hit_test_invisible: false,
            stationary: false,
        }
    }

    const_setters! { with_pointer_events(pointer_events: bool) }
    const_setters! { with_hit_test_invisible(hit_test_invisible: bool) }
    const_setters! { with_stationary(stationary: bool) }
}

/// Initial scroll configuration attached to an opt-in scrollable retained layer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollConfig {
    pub populated: PopulatedRange,
    pub initial_offset: Vec2,
    pub decay: Decay,
    /// When `true`, snapshot recovery discards prior momentum and starts a fresh scroll epoch
    /// even if `(layer_id, generation)` matches.
    pub reset_on_snapshot: bool,
}

impl ScrollConfig {
    /// Vertical scroll track using iOS-normal exponential deceleration.
    #[inline]
    pub fn vertical(populated: PopulatedRange, initial_y: f32) -> Self {
        Self {
            populated,
            initial_offset: Vec2::new(populated.min_x, initial_y),
            decay: Decay::IOS_NORMAL,
            reset_on_snapshot: false,
        }
    }

    const_setters! { with_decay(decay: Decay), with_reset_on_snapshot(reset_on_snapshot: bool) }
}

/// Shared empty slice avoiding heap allocation for layers without hit regions.
#[inline]
pub(crate) fn empty_hit_regions() -> Arc<[HitRegion]> {
    static EMPTY: OnceLock<Arc<[HitRegion]>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from([])))
}

/// Shared empty slice avoiding heap allocation for layers without resource fences.
#[inline]
pub(crate) fn empty_resource_fences() -> Arc<[ResourceFence]> {
    static EMPTY: OnceLock<Arc<[ResourceFence]>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from([])))
}

/// Committed description of a Phase 1 opt-in retained 2D subtree.
#[derive(Clone, Debug, PartialEq)]
pub struct RetainedLayerDesc {
    pub id: RetainedLayerId,
    /// Optional opaque host content identifier preserved on [`crate::LayerSample`].
    pub content_id: Option<u64>,
    pub generation: TargetGeneration,
    /// Fixed layout box in window points before translation.
    pub local_bounds: PresentRect,
    /// Axis-aligned rectangular clip in window points.
    pub clip_rect: PresentRect,
    pub translation: Vec2,
    pub opacity: f32,
    /// Keep isolated group compositing even at `opacity == 1.0`.
    pub force_isolated: bool,
    /// Freeze translation and scroll sampling in place while a platform anchor cannot update.
    pub pinned_for_composition: bool,
    pub scroll: Option<ScrollConfig>,
    /// Interactive regions inside this layer in back-to-front painter order.
    pub hit_regions: Arc<[HitRegion]>,
    /// Resource lifetime tokens kept alive until no scene or retained frame uses this layer.
    pub resource_fences: Arc<[ResourceFence]>,
    /// Feature flags verified against Phase 1 eligibility rules.
    pub traits: LayerTraits,
}

impl RetainedLayerDesc {
    /// Creates an eligible opaque non-scrolling retained layer at zero translation.
    pub fn new(
        id: RetainedLayerId,
        generation: TargetGeneration,
        local_bounds: PresentRect,
        clip_rect: PresentRect,
    ) -> Self {
        Self {
            id,
            content_id: None,
            generation,
            local_bounds,
            clip_rect,
            translation: Vec2::ZERO,
            opacity: 1.0,
            force_isolated: false,
            pinned_for_composition: false,
            scroll: None,
            hit_regions: empty_hit_regions(),
            resource_fences: empty_resource_fences(),
            traits: LayerTraits::SUPPORTED_2D,
        }
    }

    const_setters! {
        with_content_id(content_id: u64) => Some,
        with_force_isolated(force_isolated: bool),
        with_pinned_for_composition(pinned_for_composition: bool),
        with_scroll(scroll: ScrollConfig) => Some,
        with_traits(traits: LayerTraits),
    }

    pub fn with_translation(mut self, translation: Vec2) -> Self {
        self.translation = sanitize_vec2(translation);
        self
    }

    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = sanitize_opacity(opacity);
        self
    }

    pub fn with_hit_region(mut self, region: HitRegion) -> Self {
        let mut regions = self.hit_regions.to_vec();
        regions.push(region);
        self.hit_regions = Arc::from(regions);
        self
    }

    pub fn with_hit_regions(mut self, regions: impl Into<Arc<[HitRegion]>>) -> Self {
        self.hit_regions = regions.into();
        self
    }

    pub fn with_resource_fence(mut self, fence: ResourceFence) -> Self {
        let mut fences = self.resource_fences.to_vec();
        fences.push(fence);
        self.resource_fences = Arc::from(fences);
        self
    }

    pub fn with_resource_fences(mut self, fences: impl Into<Arc<[ResourceFence]>>) -> Self {
        self.resource_fences = fences.into();
        self
    }
}
