//! Opt-in retained-layer descriptor attached to `El` and captured GPU instance
//! slices keyed by [`LayerContentKey`].

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use rune_motion::{NodeId, Spring, Vec2};
use rune_paint::Instance;

use super::geom::PresentRect;
use super::pose::{
    ArmedScrollChrome, POSE_MAX_FADE_QUADS, POSE_MAX_STATIONARY_SPANS, PaintedCoverage,
    RetainedScrollFadeSpec, StationaryTargetSpans,
};
use super::types::{
    LayerTraits, ResourceFence, RetainedLayerId, ScrollConfig, TargetGeneration, TargetId,
    sanitize_opacity, sanitize_scale, sanitize_vec2,
};
use super::virtual_window::VirtualWindowCertificate;

/// Upper bound on higher-z normal UI / overlay occluder rectangles stored per retained layer.
pub const MAX_OVERLAY_OCCLUDERS: usize = 512;

/// Content-addressed revision key pairing a committed [`RetainedLayerId`] with its captured
/// `Arc<Vec<Instance>>` buffer and painter z-order slot.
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

/// Opt-in Phase 1 independent presentation configuration attached to an `El` via
/// `El::retained_layer`.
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
    /// Opt into single-direct-layer off-UI-thread `PoseOnly` presentation leasing on supported
    /// native hosts (macOS direct Metal) while the app thread is busy. Defaults to `false`.
    pub independent_present: bool,
}

/// Generates by-value builder setters that assign the listed fields in order and return `self`.
macro_rules! setters {
    ($($(#[$doc:meta])* [$($qual:tt)*] $name:ident($($arg:ident: $ty:ty),+) => {
        $($field:ident = $value:expr),+
    })+) => {$(
        $(#[$doc])*
        pub $($qual)* fn $name(mut self, $($arg: $ty),+) -> Self {
            $(self.$field = $value;)+
            self
        }
    )+};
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
            independent_present: false,
        }
    }

    setters! {
        /// Sets an instant target translation in logical points.
        [] with_translation(translation: Vec2) => {
            translation = sanitize_vec2(translation), translation_spring = None
        }
        /// Sets a spring-driven target translation in logical points.
        [] with_translation_spring(translation: Vec2, spring: Spring) => {
            translation = sanitize_vec2(translation), translation_spring = Some(spring)
        }
        /// Sets an instant isolated group opacity in `[0.0, 1.0]`.
        [] with_opacity(opacity: f32) => { opacity = sanitize_opacity(opacity), opacity_spring = None }
        /// Sets a spring-driven isolated group opacity in `[0.0, 1.0]`.
        [] with_opacity_spring(opacity: f32, spring: Spring) => {
            opacity = sanitize_opacity(opacity), opacity_spring = Some(spring)
        }
        /// Forces isolated offscreen group compositing even when `opacity == 1.0`.
        [const] with_force_isolated(isolated: bool) => { force_isolated = isolated }
        /// Enables presenter-owned scroll momentum clamped strictly to `scroll.populated`.
        [const] with_scroll(scroll: ScrollConfig) => { scroll = Some(scroll) }
        /// Dispatches a one-shot scroll velocity impulse whenever `seq` advances.
        [] with_scroll_impulse(seq: u64, velocity: Vec2) => {
            scroll_impulse = Some((seq, sanitize_vec2(velocity)))
        }
        /// Attaches explicit Phase 1 eligibility flags (merged with automatic paint-time detection).
        [const] with_traits(traits: LayerTraits) => { traits = traits }
        /// Pins a slice of GPU/atlas resource lifetime tokens for this retained layer.
        [] with_resource_fences(fences: Vec<ResourceFence>) => { resource_fences = fences }
        /// Freezes translation and scroll sampling in place while pinned.
        [const] with_pinned_for_composition(pinned: bool) => { pinned_for_composition = pinned }
        /// Opts into the native dedicated-thread `ThreadedPresenter` executor when available.
        [const] with_threaded(threaded: bool) => { prefer_threaded = threaded }
        /// Opts into single-direct-layer off-UI-thread `PoseOnly` presentation leasing while the
        /// app thread is busy (effective only when paired with `with_threaded(true)` on eligible
        /// direct-Metal windows).
        [const] with_independent_present(independent: bool) => { independent_present = independent }
    }

    /// Pins a GPU/atlas resource lifetime token for this retained layer.
    pub fn with_resource_fence(mut self, fence: ResourceFence) -> Self {
        self.resource_fences.push(fence);
        self
    }

    /// Bit-exact comparison used by `same_el_cold` and `same_node_cold` so `-0.0` / `NaN` cannot
    /// cause spurious memo misses or missed updates.
    pub fn same_bits(&self, other: &Self) -> bool {
        let vec = |v: Vec2| [v.x, v.y].map(f32::to_bits);
        let spring = |s: Option<Spring>| s.map(|s| [s.duration, s.bounce].map(f32::to_bits));
        let scroll = |s: Option<ScrollConfig>| {
            s.map(|s| {
                let (p, o) = (s.populated, s.initial_offset);
                let bits = [p.min_x, p.max_x, p.min_y, p.max_y, o.x, o.y, s.decay.rate];
                (bits.map(f32::to_bits), s.reset_on_snapshot)
            })
        };
        let impulse = |i: Option<(u64, Vec2)>| i.map(|(seq, v)| (seq, vec(v)));
        self.id == other.id
            && vec(self.translation) == vec(other.translation)
            && spring(self.translation_spring) == spring(other.translation_spring)
            && self.opacity.to_bits() == other.opacity.to_bits()
            && spring(self.opacity_spring) == spring(other.opacity_spring)
            && self.force_isolated == other.force_isolated
            && scroll(self.scroll) == scroll(other.scroll)
            && impulse(self.scroll_impulse) == impulse(other.scroll_impulse)
            && self.traits == other.traits
            && self.resource_fences == other.resource_fences
            && self.pinned_for_composition == other.pinned_for_composition
            && self.prefer_threaded == other.prefer_threaded
            && self.independent_present == other.independent_present
    }
}

/// Interactive target mapping recorded when capturing a retained subtree's base hits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetainedTargetBinding {
    pub target: TargetId,
    pub generation: TargetGeneration,
    pub node_id: NodeId,
    pub local_rect: PresentRect,
    pub stationary: bool,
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
    pub instances: Arc<Vec<Instance>>,
    /// Optional mark words aligned 1:1 with `instances` when `RuntimeCore::track_marks` is active.
    pub marks: Option<Arc<Vec<u32>>>,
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
    /// Insertion index into the base (non-retained) `HitState::drop_hits` list.
    pub drop_slot: usize,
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
    /// Painted coverage and outer-clip provenance recorded at capture time.
    pub painted_coverage: PaintedCoverage,
    /// Optional certified virtual-list window bounds when `root_node` owns a single settled
    /// vertical indexed `virtual_rows` list.
    pub virtual_window: Option<VirtualWindowCertificate>,
    /// Optional certified declarative vertical native scrollbar bound to this viewport.
    pub scroll_chrome: Option<ArmedScrollChrome>,
    /// Optional certified root 1D vertical `.scroll_fade(...)` scrim specification.
    pub scroll_fade: Option<RetainedScrollFadeSpec>,
    /// Number of active stationary sub-spans in [`Self::stationary_spans`].
    pub stationary_span_count: u8,
    /// Relative instance sub-spans `[start, end)` inside `instances` drawn without scroll pose.
    pub stationary_spans: [[u32; 2]; POSE_MAX_STATIONARY_SPANS],
    /// Relative stationary target spans (wheel/help/overlay) and sticky root node IDs.
    pub stationary_targets: StationaryTargetSpans,
    /// `true` when at least one entry in `targets` carries `stationary == true` (bypasses `LayerTargetGrid`).
    pub has_stationary_targets: bool,
    /// Content hash over scale, base bounds, base clip, stationary spans, and raw instance bytes.
    pub content_hash: u64,
}

impl RetainedLayerContent {
    /// Fixed GPU fade-scrim slot count appended after `instances` (`0` or `2`).
    #[inline]
    pub const fn fade_count(&self) -> u8 {
        if self.scroll_fade.is_some() { POSE_MAX_FADE_QUADS as u8 } else { 0 }
    }

    /// Active stationary sub-spans relative to `instances` (`&[]` when none).
    #[inline]
    pub fn stationary_spans(&self) -> &[[u32; 2]] {
        &self.stationary_spans[..(self.stationary_span_count as usize).min(POSE_MAX_STATIONARY_SPANS)]
    }

    /// Returns `true` when any higher-z normal UI / overlay occluder rect covers `point`, or
    /// when higher-z occluders overflowed `MAX_OVERLAY_OCCLUDERS` (fail-closed against click-through).
    #[inline]
    pub fn is_occluded_at(&self, point: Vec2) -> bool {
        self.occluders_overflowed || self.overlay_occluders.iter().any(|r| r.contains(point))
    }

    /// Approximate heap bytes owned by this retained layer entry (including its `Arc<Vec<Instance>>`).
    pub fn approx_heap_bytes(&self) -> usize {
        self.instances.capacity() * size_of::<Instance>()
            + self.marks.as_deref().map_or(0, Vec::capacity) * size_of::<u32>()
            + self.overlay_occluders.capacity() * size_of::<PresentRect>()
            + self.targets.capacity() * size_of::<RetainedTargetBinding>()
            + self.wheel_targets.capacity() * size_of::<(NodeId, PresentRect)>()
            + self.help_targets.capacity()
                * size_of::<(NodeId, PresentRect, usize, Option<usize>)>()
            + self.overlay_local_rects.capacity() * size_of::<PresentRect>()
    }
}

#[inline]
fn hash_retained_header(
    dpi_scale: f32,
    base_bounds: PresentRect,
    base_clip: PresentRect,
    base_scroll_offset: Vec2,
    inst_len: usize,
    stationary_spans: &[[u32; 2]],
    scroll_fade: Option<&RetainedScrollFadeSpec>,
) -> rune_motion::Fx {
    let mut h = rune_motion::Fx::default();
    sanitize_scale(dpi_scale).to_bits().hash(&mut h);
    let (b, c, o) = (base_bounds, base_clip, base_scroll_offset);
    for v in [b.x, b.y, b.w, b.h, c.x, c.y, c.w, c.h, o.x, o.y] {
        v.to_bits().hash(&mut h);
    }
    inst_len.hash(&mut h);
    stationary_spans.len().hash(&mut h);
    for &[s, e] in stationary_spans {
        s.hash(&mut h);
        e.hash(&mut h);
    }
    RetainedScrollFadeSpec::opt_hash_into(scroll_fade, &mut h);
    h
}

#[inline]
fn mix_instance_words(h: &mut rune_motion::Fx, inst: &Instance) {
    let bytes = bytemuck::cast_slice::<Instance, u8>(core::slice::from_ref(inst));
    for chunk in bytes.chunks_exact(8) {
        h.write_u64(u64::from_ne_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]));
    }
}

/// Computes a fast deterministic hash for normalized retained instances, capture geometry, and
/// stationary sub-spans so unchanged commits reuse `Arc<Vec<Instance>>` without reallocating.
pub fn hash_retained_content(
    dpi_scale: f32,
    base_bounds: PresentRect,
    base_clip: PresentRect,
    base_scroll_offset: Vec2,
    instances: &[Instance],
    stationary_spans: &[[u32; 2]],
    scroll_fade: Option<&RetainedScrollFadeSpec>,
) -> u64 {
    let mut h = hash_retained_header(
        dpi_scale,
        base_bounds,
        base_clip,
        base_scroll_offset,
        instances.len(),
        stationary_spans,
        scroll_fade,
    );
    for inst in instances {
        mix_instance_words(&mut h, inst);
    }
    h.finish()
}

/// Computes both [`hash_retained_content`] and [`glyph_pages_mask`] in a single pass over
/// `instances`, eliminating a second scan across retained instance streams.
pub fn hash_and_scan_retained_content(
    dpi_scale: f32,
    base_bounds: PresentRect,
    base_clip: PresentRect,
    base_scroll_offset: Vec2,
    instances: &[Instance],
    stationary_spans: &[[u32; 2]],
    scroll_fade: Option<&RetainedScrollFadeSpec>,
) -> (u64, u32) {
    let mut h = hash_retained_header(
        dpi_scale,
        base_bounds,
        base_clip,
        base_scroll_offset,
        instances.len(),
        stationary_spans,
        scroll_fade,
    );
    let mut mask = 0u32;
    for inst in instances {
        mix_instance_words(&mut h, inst);
        if inst.kind() == Some(rune_paint::Kind::Glyph) {
            mask |= 1u32 << (inst.params[2].max(0.0) as u32).min(31);
        }
    }
    (h.finish(), mask)
}

/// Computes the 32-bit glyph atlas page mask sampled by `instances` so `TextSystem` pins them
/// against LRU eviction while the retained layer stays live.
pub fn glyph_pages_mask(instances: &[Instance]) -> u32 {
    let mut mask = 0u32;
    for inst in instances
        .iter()
        .filter(|i| i.kind() == Some(rune_paint::Kind::Glyph))
    {
        mask |= 1u32 << (inst.params[2].max(0.0) as u32).min(31);
    }
    mask
}

/// Returns `true` when two instance slices have identical raw 128-byte GPU ABI representations.
#[inline]
pub fn instances_bytes_eq(a: &[Instance], b: &[Instance]) -> bool {
    a.len() == b.len()
        && bytemuck::cast_slice::<Instance, u8>(a) == bytemuck::cast_slice::<Instance, u8>(b)
}

#[cfg(test)]
mod tests {
    use rune_paint::{Instance, KIND_GLYPH, KIND_RECT, NO_CLIP};

    use super::{PresentRect, Vec2, glyph_pages_mask, hash_and_scan_retained_content};

    #[test]
    fn glyph_pages_mask_decodes_spatial_tagged_glyphs() {
        let tagged = Instance {
            params: [0.0, KIND_GLYPH, 7.0, 1.0],
            clip: NO_CLIP,
            ..bytemuck::Zeroable::zeroed()
        }
        .with_spatial_id(3);
        let rect = Instance {
            params: [0.0, KIND_RECT, 2.0, 0.0],
            clip: NO_CLIP,
            ..bytemuck::Zeroable::zeroed()
        }
        .with_spatial_id(3);
        let instances = [tagged, rect];
        let r = PresentRect::new(0.0, 0.0, 100.0, 100.0);
        assert_eq!(glyph_pages_mask(&instances), 1 << 7);
        assert_eq!(
            hash_and_scan_retained_content(1.0, r, r, Vec2::ZERO, &instances, &[], None).1,
            1 << 7
        );
    }
}
