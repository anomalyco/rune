//! Opt-in retained-layer descriptor attached to [`El`](crate::El) and captured GPU instance
//! slices keyed by [`LayerContentKey`].

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use rune_motion::{NodeId, Spring, Vec2};
use rune_paint::Instance;

use super::geom::PresentRect;
use super::types::{
    LayerTraits, ResourceFence, RetainedLayerId, ScrollConfig, TargetGeneration, TargetId,
    sanitize_opacity, sanitize_scale, sanitize_vec2,
};

/// Upper bound on higher-z normal UI / overlay occluder rectangles stored per retained layer.
pub(crate) const MAX_OVERLAY_OCCLUDERS: usize = 512;

/// Content-addressed revision key pairing a committed [`RetainedLayerId`] with its captured
/// `Arc<[Instance]>` slice and painter z-order slot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LayerContentKey(pub u64);

impl LayerContentKey {
    /// Returns the next monotonic non-zero content key.
    #[inline]
    pub const fn next(self) -> Self {
        let next = self.0.wrapping_add(1);
        Self(if next == 0 { 1 } else { next })
    }
}

/// Opt-in Phase 1 independent presentation configuration attached to an [`El`](crate::El) via
/// [`El::retained_layer`](crate::El::retained_layer).
///
/// Stored behind `Option<Box<RetainedLayerSpec>>` inside `ElCold` and `NodeRare` so `El` stays
/// strictly 192 bytes and `Node` stays strictly 192 bytes, and windows without retained layers pay
/// zero heap allocation, background threads, or frame wakeups.
#[derive(Clone, Debug, PartialEq)]
pub struct RetainedLayerSpec {
    /// Stable retained layer identity owned by the view.
    pub id: RetainedLayerId,
    /// Target translation in logical points relative to the element's fixed layout box.
    pub translation: Vec2,
    /// Optional spring animating translation updates inside the presenter.
    pub translation_spring: Option<Spring>,
    /// Target group opacity in `[0.0, 1.0]` (sub-unit opacity always uses `IsolatedGroup`).
    pub opacity: f32,
    /// Optional spring animating opacity updates inside the presenter.
    pub opacity_spring: Option<Spring>,
    /// Force isolated offscreen group compositing even at `opacity == 1.0`.
    pub force_isolated: bool,
    /// Optional scroll configuration clamped strictly to its contiguous `PopulatedRange`.
    pub scroll: Option<ScrollConfig>,
    /// Optional nonce-tagged scroll velocity impulse (`(seq, velocity_pt_per_s)`).
    /// Changing `seq` submits one `PropertyUpdate::ScrollImpulse` without re-triggering on
    /// subsequent unrelated rebuilds.
    pub scroll_impulse: Option<(u64, Vec2)>,
    /// Additional explicit Phase 1 exclusion traits merged with automatic paint-time detection.
    pub traits: LayerTraits,
    /// Explicit resource lifetime fences kept pinned until no scene or in-flight GPU frame uses them.
    pub resource_fences: Vec<ResourceFence>,
    /// Freeze translation and scroll sampling while a platform anchor cannot update.
    pub pinned_for_composition: bool,
    /// On native targets, prefer the dedicated background `ThreadedPresenter` executor; on
    /// `wasm32` (and when `false`), runs synchronously through `InlinePresenter`.
    pub prefer_threaded: bool,
}

impl RetainedLayerSpec {
    /// Creates an eligible, opaque, non-scrolling retained layer at zero translation using the
    /// synchronous inline executor by default.
    pub fn new(id: RetainedLayerId) -> Self {
        Self {
            id,
            translation: Vec2::ZERO,
            translation_spring: None,
            opacity: 1.0,
            opacity_spring: None,
            force_isolated: false,
            scroll: None,
            scroll_impulse: None,
            traits: LayerTraits::SUPPORTED_2D,
            resource_fences: Vec::new(),
            pinned_for_composition: false,
            prefer_threaded: false,
        }
    }

    /// Sets an instant target translation in logical points.
    pub fn with_translation(mut self, translation: Vec2) -> Self {
        self.translation = sanitize_vec2(translation);
        self.translation_spring = None;
        self
    }

    /// Sets a spring-driven target translation in logical points.
    pub fn with_translation_spring(mut self, translation: Vec2, spring: Spring) -> Self {
        self.translation = sanitize_vec2(translation);
        self.translation_spring = Some(spring);
        self
    }

    /// Sets an instant isolated group opacity in `[0.0, 1.0]`.
    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = sanitize_opacity(opacity);
        self.opacity_spring = None;
        self
    }

    /// Sets a spring-driven isolated group opacity in `[0.0, 1.0]`.
    pub fn with_opacity_spring(mut self, opacity: f32, spring: Spring) -> Self {
        self.opacity = sanitize_opacity(opacity);
        self.opacity_spring = Some(spring);
        self
    }

    /// Forces isolated offscreen group compositing even when `opacity == 1.0`.
    pub const fn with_force_isolated(mut self, isolated: bool) -> Self {
        self.force_isolated = isolated;
        self
    }

    /// Enables presenter-owned scroll momentum clamped strictly to `scroll.populated`.
    pub const fn with_scroll(mut self, scroll: ScrollConfig) -> Self {
        self.scroll = Some(scroll);
        self
    }

    /// Dispatches a one-shot scroll velocity impulse whenever `seq` advances.
    pub fn with_scroll_impulse(mut self, seq: u64, velocity: Vec2) -> Self {
        self.scroll_impulse = Some((seq, sanitize_vec2(velocity)));
        self
    }

    /// Attaches explicit Phase 1 eligibility flags (merged with automatic paint-time detection).
    pub const fn with_traits(mut self, traits: LayerTraits) -> Self {
        self.traits = traits;
        self
    }

    /// Pins a GPU/atlas resource lifetime token for this retained layer.
    pub fn with_resource_fence(mut self, fence: ResourceFence) -> Self {
        self.resource_fences.push(fence);
        self
    }

    /// Pins a slice of GPU/atlas resource lifetime tokens for this retained layer.
    pub fn with_resource_fences(mut self, fences: Vec<ResourceFence>) -> Self {
        self.resource_fences = fences;
        self
    }

    /// Freezes translation and scroll sampling in place while pinned.
    pub const fn with_pinned_for_composition(mut self, pinned: bool) -> Self {
        self.pinned_for_composition = pinned;
        self
    }

    /// Opts into the native dedicated-thread `ThreadedPresenter` executor when available.
    pub const fn with_threaded(mut self, threaded: bool) -> Self {
        self.prefer_threaded = threaded;
        self
    }

    /// Bit-exact comparison used by `same_el_cold` and `same_node_cold` so `-0.0` / `NaN` cannot
    /// cause spurious memo misses or missed updates.
    pub(crate) fn same_bits(&self, other: &Self) -> bool {
        let same_vec =
            |a: Vec2, b: Vec2| a.x.to_bits() == b.x.to_bits() && a.y.to_bits() == b.y.to_bits();
        let same_spring = |a: Option<Spring>, b: Option<Spring>| match (a, b) {
            (Some(x), Some(y)) => {
                x.duration.to_bits() == y.duration.to_bits()
                    && x.bounce.to_bits() == y.bounce.to_bits()
            }
            (None, None) => true,
            _ => false,
        };
        let same_scroll = |a: Option<ScrollConfig>, b: Option<ScrollConfig>| match (a, b) {
            (Some(x), Some(y)) => {
                x.populated.min_x.to_bits() == y.populated.min_x.to_bits()
                    && x.populated.max_x.to_bits() == y.populated.max_x.to_bits()
                    && x.populated.min_y.to_bits() == y.populated.min_y.to_bits()
                    && x.populated.max_y.to_bits() == y.populated.max_y.to_bits()
                    && same_vec(x.initial_offset, y.initial_offset)
                    && x.decay.rate.to_bits() == y.decay.rate.to_bits()
                    && x.reset_on_snapshot == y.reset_on_snapshot
            }
            (None, None) => true,
            _ => false,
        };
        let same_impulse = |a: Option<(u64, Vec2)>, b: Option<(u64, Vec2)>| match (a, b) {
            (Some((sa, va)), Some((sb, vb))) => sa == sb && same_vec(va, vb),
            (None, None) => true,
            _ => false,
        };
        self.id == other.id
            && same_vec(self.translation, other.translation)
            && same_spring(self.translation_spring, other.translation_spring)
            && self.opacity.to_bits() == other.opacity.to_bits()
            && same_spring(self.opacity_spring, other.opacity_spring)
            && self.force_isolated == other.force_isolated
            && same_scroll(self.scroll, other.scroll)
            && same_impulse(self.scroll_impulse, other.scroll_impulse)
            && self.traits == other.traits
            && self.resource_fences == other.resource_fences
            && self.pinned_for_composition == other.pinned_for_composition
            && self.prefer_threaded == other.prefer_threaded
    }
}

impl crate::El {
    /// Marks this element's subtree as an opt-in Phase 1 independently presented retained 2D layer.
    ///
    /// Eligible subtrees capture their base GPU [`Instance`] slice (`Arc<[Instance]>`) at zero
    /// presenter translation and full authored child opacity (`1.0`), commit versioned
    /// [`crate::present::SceneSnapshot`] / [`crate::present::ScenePatch`] updates to the window's
    /// lazy presenter (`InlinePresenter` or native `ThreadedPresenter`), composite sampled
    /// translations, rectangular clips, and isolated group opacity back into the window's painter
    /// stream at this element's exact z-order slot, and hit-test pointer events against the exact
    /// [`crate::present::PresentedFrame`] shown to the user while yielding to higher-z normal UI,
    /// portals, popovers, and modals.
    ///
    /// Subtrees with unsupported Phase 1 features (backdrop blur, active IME composition, external
    /// surfaces, turned/projective transforms, sticky/raised overlap, or non-rectangular clips)
    /// fall back automatically to the standard paint path without double-drawing.
    pub fn retained_layer(mut self, spec: RetainedLayerSpec) -> Self {
        self.cold_mut().retained_layer = Some(Box::new(spec));
        self
    }
}

/// Interactive target mapping recorded when capturing a retained subtree's base hits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetainedTargetBinding {
    pub target: TargetId,
    pub generation: TargetGeneration,
    pub node_id: NodeId,
    pub local_rect: PresentRect,
}

/// Captured base-frame GPU instance slice and z-order metadata for one eligible retained layer.
#[derive(Clone, Debug)]
pub struct RetainedLayerContent {
    pub key: LayerContentKey,
    pub layer_id: RetainedLayerId,
    pub root_node: NodeId,
    /// Fixed layout box in logical points at capture time (before presenter translation).
    pub base_bounds: PresentRect,
    /// Axis-aligned ancestor rectangular clip in logical points at capture time.
    pub base_clip: PresentRect,
    /// Initial scroll offset baked into `instances` when captured (`Vec2::ZERO` for non-scrolling
    /// layers), subtracted from `LayerSample::snapped_scroll_offset` on composite.
    pub base_scroll_offset: Vec2,
    /// Device scale factor at which `instances` were authored.
    pub dpi_scale: f32,
    /// Retained device-pixel GPU instances (`rune_paint::Instance`) with outer ancestor clip edges
    /// normalized to `NO_CLIP` so composition intersects with the live rectangular clip cleanly.
    pub instances: Arc<[Instance]>,
    /// Optional mark words aligned 1:1 with `instances` when `RuntimeCore::track_marks` is active.
    pub marks: Option<Arc<[u32]>>,
    /// Insertion index into the base (non-retained) instance stream matching painter z-order.
    pub z_slot: usize,
    /// Number of `SurfaceDraw` entries emitted strictly before this retained layer opened so
    /// videos with `before_instance == z_slot` remain behind this layer instead of inverting above it.
    pub surface_slot: usize,
    /// Insertion index into the base (non-retained) `HitState::hits` list matching hit z-order.
    pub hit_slot: usize,
    /// Insertion index into the base (non-retained) `HitState::wheel_hits` list.
    pub wheel_slot: usize,
    /// Insertion index into the base (non-retained) `HitState::help_hits` list.
    pub help_slot: usize,
    /// Index into base `HitState::overlay_hits` where this layer's `.hit()` rects belong.
    pub overlay_slot: usize,
    /// Screen-space occluder rectangles (logical points, topmost-first) belonging to higher-z
    /// normal UI controls, `.hit()` covers, popovers, portals, or overlays above this layer.
    pub overlay_occluders: Vec<PresentRect>,
    /// Set when distinct higher-z occluders exceeded `MAX_OVERLAY_OCCLUDERS` (`512`); fails closed
    /// (`is_occluded_at(_) == true`) so topmost popovers can never suffer click-through.
    pub occluders_overflowed: bool,
    /// Interactive target bindings owned by this retained layer in back-to-front painter order.
    pub targets: Vec<RetainedTargetBinding>,
    /// Content-local wheel hit rects drained from `HitState::wheel_hits` during capture.
    pub wheel_targets: Vec<(NodeId, PresentRect)>,
    /// Content-local help/tooltip hit rects and intra-layer `local_seq` (relative to `hit_slot`)
    /// drained from `HitState::help_hits` during capture.
    pub help_targets: Vec<(NodeId, PresentRect, usize, Option<usize>)>,
    /// Content-local `.hit()` overlay rects drained from `HitState::overlay_hits` during capture
    /// and re-spliced at their live presented coordinates so `hit_regions()` stays exact.
    pub overlay_local_rects: Vec<PresentRect>,
    /// Bitmask of glyph atlas pages `[0..32)` sampled by `KIND_GLYPH` records in `instances`.
    pub glyph_pages_mask: u32,
    /// Content hash over scale, base bounds, base clip, and raw instance bytes.
    pub content_hash: u64,
}

impl RetainedLayerContent {
    /// Returns `true` when any higher-z normal UI / overlay occluder rect covers `point`, or
    /// when higher-z occluders overflowed `MAX_OVERLAY_OCCLUDERS` (fail-closed against click-through).
    #[inline]
    pub fn is_occluded_at(&self, point: Vec2) -> bool {
        self.occluders_overflowed || self.overlay_occluders.iter().any(|r| r.contains(point))
    }

    /// Approximate heap bytes owned by this retained layer entry (including its `Arc<[Instance]>`).
    pub fn approx_heap_bytes(&self) -> usize {
        self.instances.len() * core::mem::size_of::<Instance>()
            + self
                .marks
                .as_ref()
                .map_or(0, |m| m.len() * core::mem::size_of::<u32>())
            + self.overlay_occluders.capacity() * core::mem::size_of::<PresentRect>()
            + self.targets.capacity() * core::mem::size_of::<RetainedTargetBinding>()
            + self.wheel_targets.capacity() * core::mem::size_of::<(NodeId, PresentRect)>()
            + self.help_targets.capacity()
                * core::mem::size_of::<(NodeId, PresentRect, usize, Option<usize>)>()
            + self.overlay_local_rects.capacity() * core::mem::size_of::<PresentRect>()
    }
}

/// Computes a fast deterministic hash for normalized retained instances and capture geometry so
/// unchanged commits reuse the existing `Arc<[Instance]>` without cloning or reallocating.
pub(crate) fn hash_retained_content(
    dpi_scale: f32,
    base_bounds: PresentRect,
    base_clip: PresentRect,
    base_scroll_offset: Vec2,
    instances: &[Instance],
) -> u64 {
    let mut h = rune_motion::Fx::default();
    sanitize_scale(dpi_scale).to_bits().hash(&mut h);
    for v in [
        base_bounds.x,
        base_bounds.y,
        base_bounds.w,
        base_bounds.h,
        base_clip.x,
        base_clip.y,
        base_clip.w,
        base_clip.h,
        base_scroll_offset.x,
        base_scroll_offset.y,
    ] {
        v.to_bits().hash(&mut h);
    }
    instances.len().hash(&mut h);
    bytemuck::cast_slice::<Instance, u8>(instances).hash(&mut h);
    h.finish()
}

/// Computes the 32-bit glyph atlas page mask sampled by `instances` so `TextSystem` pins them
/// against LRU eviction while the retained layer stays live.
pub(crate) fn glyph_pages_mask(instances: &[Instance]) -> u32 {
    let mut mask = 0u32;
    for inst in instances {
        if inst.params[1] == rune_paint::KIND_GLYPH {
            let page = (inst.params[2].max(0.0) as u32).min(31);
            mask |= 1u32 << page;
        }
    }
    mask
}

/// Returns `true` when two instance slices have identical raw 128-byte GPU ABI representations.
#[inline]
pub(crate) fn instances_bytes_eq(a: &[Instance], b: &[Instance]) -> bool {
    a.len() == b.len()
        && bytemuck::cast_slice::<Instance, u8>(a) == bytemuck::cast_slice::<Instance, u8>(b)
}
