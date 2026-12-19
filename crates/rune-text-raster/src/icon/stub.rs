#![forbid(unsafe_code)]
//! Inert, `rune-svg`-free drop-in replacement for `crates/rune-text-raster/src/icon.rs`, mounted
//! from `src/lib.rs` as `#[path = "icon/stub.rs"] pub mod icon;` when `not(any(feature = "icons",
//! test))`.
//!
//! Also kept compiled as `mod stub;` inside `icon.rs` when `icons` or `test` is enabled so default
//! and test CI builds continue typechecking every signature without altering live behavior.
//! Intentionally omits:
//! - Items consumed only inside `icon/` and `rune-text`'s `icon` integration tests (which run with
//!   `test-hooks` -> `icons`): `aaa`, `area`, `clip`, `convex`, `dash`, `view_box`, `attr`,
//!   `ctm_is_safe`, `paint_shape_clipped`, `union`, `union_rect`, `transform`, `then`,
//!   `anim::RestCoverage`, `anim::parse`, and `AnimatedIcons::{has_plan, insert_plan,
//!   render_rest_coverage}`.
//!
//! The six `impl RasterState` methods (`icon_kind*` returning `IconKind::Mono`, `color_icon*`
//! returning `None`) live under `#[cfg(not(any(feature = "icons", test)))]` in `mod color` so they
//! never collide with `icon/color.rs` while both modules compile together.

#[path = "stroke_scale.rs"]
pub mod stroke_scale;

pub use dynamic::{
    DynamicIconCache, DynamicIconError, DynamicIconId, DynamicIconLimits, IconCacheKey, IconSource,
    OwnedIcon,
};
pub use rune_text_types::icon::swapped;
pub use rune_text_types::icon::{
    Facing, Icon, SanitizedSvg, SvgDiagnostic, SvgDiagnosticKind, SvgLimits, admit_icon_svg,
    sanitize_svg, set_icon_swap, set_icon_swap_size, swap_id, swap_state, swapped_size,
};

use crate::atlas::{Atlas, Rasterized};

/// No-op idle scratch release when SVG icon rasterization is compiled out.
#[inline]
pub fn shrink_idle_scratch() {}

/// Inert counterpart of `icon::rasterize_icon`.
#[inline]
pub fn rasterize_icon(
    _icon: dynamic::IconData<'_>,
    _sized: (u32, f32),
    _facing: Facing,
    _stroke_scale: f32,
    _atlas: &mut Atlas,
) -> Rasterized {
    Rasterized::Empty
}

/// Returns empty coverage when SVG icon rasterization is compiled out.
#[inline]
pub fn icon_coverage(_icon: &Icon, _px: u32) -> Vec<u8> {
    Vec::new()
}

/// Returns empty coverage when SVG icon rasterization is compiled out.
#[inline]
pub fn icon_coverage_source(_icon: &IconSource, _px: u32) -> Vec<u8> {
    Vec::new()
}

/// Returns empty coverage when SVG icon rasterization is compiled out.
#[inline]
pub fn icon_coverage_owned(icon: &OwnedIcon, px: u32) -> Vec<u8> {
    icon_coverage_data(dynamic::IconData::from_owned(icon), px, 1.0)
}

/// Returns empty coverage when SVG icon rasterization is compiled out.
#[inline]
pub fn icon_coverage_owned_scaled(icon: &OwnedIcon, px: u32, stroke_scale: f32) -> Vec<u8> {
    let (_, scale) = stroke_scale::quantize(stroke_scale);
    icon_coverage_data(dynamic::IconData::from_owned(icon), px, scale)
}

/// Extension methods for rasterizing monochrome coverage directly from an [`OwnedIcon`].
pub trait OwnedIconCoverage {
    /// Monochrome coverage at `px` × `px` device pixels, matching [`icon_coverage`].
    fn coverage(&self, px: u32) -> Vec<u8>;
    /// Monochrome coverage at `px` × `px` device pixels with `stroke_scale`, matching
    /// [`icon_coverage_scaled`].
    fn coverage_scaled(&self, px: u32, stroke_scale: f32) -> Vec<u8>;
}

impl OwnedIconCoverage for OwnedIcon {
    fn coverage(&self, px: u32) -> Vec<u8> {
        icon_coverage_owned(self, px)
    }

    fn coverage_scaled(&self, px: u32, stroke_scale: f32) -> Vec<u8> {
        icon_coverage_owned_scaled(self, px, stroke_scale)
    }
}

#[inline]
pub fn icon_coverage_data(_icon: dynamic::IconData<'_>, _px: u32, _stroke_scale: f32) -> Vec<u8> {
    Vec::new()
}

/// Returns empty coverage when SVG icon rasterization is compiled out.
#[inline]
pub fn icon_coverage_scaled(_icon: &Icon, _px: u32, _stroke_scale: f32) -> Vec<u8> {
    Vec::new()
}

/// Returns empty coverage when SVG icon rasterization is compiled out.
#[doc(hidden)]
#[inline]
pub fn icon_coverage_placed(_icon: &Icon, _px: u32, _origin: [f32; 2]) -> Vec<u8> {
    Vec::new()
}

#[doc(hidden)]
#[inline]
pub fn num(_el: &str, _name: &str) -> f32 {
    0.0
}

#[doc(hidden)]
#[inline]
pub fn opacity(_v: Option<&str>) -> f32 {
    1.0
}

#[doc(hidden)]
#[inline]
pub fn numbers(_s: &str) -> Vec<f32> {
    Vec::new()
}

pub mod anim {
    use rune_motion::{AnimPlayback, AnimRate, PlaybackClock};

    use super::{Facing, IconCacheKey};
    use crate::atlas::{Atlas, GlyphQuad, InPlaceAtlas};

    /// Motion state of an animated icon at the sampled time.
    #[doc(hidden)]
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum AnimState {
        /// At least one track is actively interpolating right now.
        Moving,
        /// Sleep and wake once at the returned runtime timestamp (seconds).
        WaitingUntil(f64),
        /// All finite tracks have finished or playback is paused/seeked.
        Finished,
    }

    /// Output of [`crate::TextSystem::animated_icon_quad`].
    #[doc(hidden)]
    #[derive(Clone, Copy, Debug)]
    pub struct AnimatedQuad {
        pub quad: GlyphQuad,
        pub state: AnimState,
        pub changed: bool,
    }

    /// Playback sampling inputs for controlled animated-icon evaluation.
    #[doc(hidden)]
    #[derive(Clone, Copy, Debug)]
    pub struct PlaybackInput {
        pub playback: AnimPlayback,
        pub clock: PlaybackClock,
        pub reduced_motion: bool,
    }

    impl PlaybackInput {
        #[inline]
        pub const fn auto() -> Self {
            Self {
                playback: AnimPlayback::AUTO,
                clock: PlaybackClock::new(),
                reduced_motion: false,
            }
        }
    }

    #[derive(Default)]
    pub struct AnimatedIcons;

    impl AnimatedIcons {
        #[inline]
        pub fn estimated_bytes(&self) -> usize {
            0
        }

        #[cfg(any(test, feature = "test-hooks"))]
        #[inline]
        pub fn gauge_bytes(&self) -> usize {
            0
        }

        #[cfg(any(test, feature = "test-hooks"))]
        #[inline]
        pub fn slot_count(&self) -> usize {
            0
        }

        #[inline]
        pub fn has_any(&self) -> bool {
            false
        }

        #[inline]
        pub fn has_slots(&self) -> bool {
            false
        }

        #[inline]
        pub fn release_slots(&mut self) {}

        #[inline]
        pub fn trim(&mut self, _keep_held: bool) {}

        #[inline]
        pub fn evict_dynamic(&mut self, _id: u64) {}

        #[inline]
        pub fn begin_frame(&mut self) {}

        #[inline]
        pub fn is_finite(&self, _icon_key: IconCacheKey) -> bool {
            false
        }

        #[inline]
        pub fn clip_info(&self, _icon_key: IconCacheKey) -> Option<(f64, bool)> {
            None
        }

        #[inline]
        pub fn is_live_at(&self, _icon_key: IconCacheKey, _t: f64, _mount_t: f64) -> bool {
            false
        }

        #[inline]
        pub fn is_live_controlled(
            &self,
            _icon_key: IconCacheKey,
            _t: f64,
            _input: PlaybackInput,
        ) -> bool {
            false
        }

        #[allow(clippy::too_many_arguments)]
        #[inline]
        pub fn slots_ready(
            &self,
            _atlas: &Atlas,
            _icon_ptr: IconCacheKey,
            _sized: (u32, f32),
            _facing: Facing,
            _stroke_scale: f32,
            _rate: AnimRate,
            _playback: AnimPlayback,
            _scope_id: u64,
        ) -> bool {
            false
        }

        #[allow(clippy::too_many_arguments)]
        #[inline]
        pub fn frame_quad(
            &mut self,
            _atlas: &mut Atlas,
            _icon_ptr: IconCacheKey,
            _sized: (u32, f32),
            _origin: [f32; 2],
            _facing: Facing,
            _stroke_scale: f32,
            _rate: AnimRate,
            _t: f64,
            _mount_t: f64,
            _scope_id: u64,
        ) -> Option<AnimatedQuad> {
            None
        }

        #[allow(clippy::too_many_arguments)]
        #[inline]
        pub fn frame_quad_controlled(
            &mut self,
            _atlas: &mut Atlas,
            _icon_ptr: IconCacheKey,
            _sized: (u32, f32),
            _origin: [f32; 2],
            _facing: Facing,
            _stroke_scale: f32,
            _rate: AnimRate,
            _t: f64,
            _mount_t: f64,
            _input: PlaybackInput,
            _scope_id: u64,
        ) -> Option<AnimatedQuad> {
            None
        }

        #[allow(clippy::too_many_arguments)]
        #[inline]
        pub fn frame_quad_in_place(
            &mut self,
            _atlas: InPlaceAtlas<'_>,
            _icon_ptr: IconCacheKey,
            _sized: (u32, f32),
            _origin: [f32; 2],
            _facing: Facing,
            _stroke_scale: f32,
            _rate: AnimRate,
            _t: f64,
            _mount_t: f64,
            _scope_id: u64,
        ) -> Option<AnimatedQuad> {
            None
        }

        #[allow(clippy::too_many_arguments)]
        #[inline]
        pub fn frame_quad_in_place_controlled(
            &mut self,
            _atlas: InPlaceAtlas<'_>,
            _icon_ptr: IconCacheKey,
            _sized: (u32, f32),
            _origin: [f32; 2],
            _facing: Facing,
            _stroke_scale: f32,
            _rate: AnimRate,
            _t: f64,
            _mount_t: f64,
            _input: PlaybackInput,
            _scope_id: u64,
        ) -> Option<AnimatedQuad> {
            None
        }
    }
}

pub mod color {
    pub use rune_text_types::icon::IconKind;

    #[derive(Default)]
    pub struct ColorIcons;

    impl ColorIcons {
        #[inline]
        pub fn estimated_bytes(&self) -> usize {
            0
        }

        #[cfg(any(test, feature = "test-hooks"))]
        #[inline]
        pub fn gauge_bytes(&self) -> usize {
            0
        }

        #[inline]
        pub fn evict_dynamic(&mut self, _id: u64) {}

        #[inline]
        pub fn trim(&mut self) {}

        #[inline]
        pub fn trim_with_mode(&mut self, _keep_held: bool) {}

        #[inline]
        pub fn has_images(&self) -> bool {
            false
        }

        #[inline]
        pub fn release_images(&mut self) {}

        #[inline]
        pub fn begin_frame(&mut self) {}
    }

    #[cfg(not(any(feature = "icons", test)))]
    impl crate::raster::RasterState {
        /// Always returns [`IconKind::Mono`] when SVG icon rasterization is compiled out.
        #[doc(hidden)]
        #[inline]
        pub fn icon_kind(&mut self, _icon: &'static super::Icon) -> IconKind {
            IconKind::Mono
        }

        /// Always returns [`IconKind::Mono`] when SVG icon rasterization is compiled out.
        #[doc(hidden)]
        #[inline]
        pub fn icon_kind_source(&mut self, _icon: &super::IconSource) -> IconKind {
            IconKind::Mono
        }

        /// Always returns `None` when SVG icon rasterization is compiled out.
        #[inline]
        pub fn color_icon(
            &mut self,
            _icon: &'static super::Icon,
            _px: u32,
            _color: rune_core::color::Color,
            _one: bool,
        ) -> Option<&rune_image::pixels::Pixels> {
            None
        }

        /// Always returns `None` when SVG icon rasterization is compiled out.
        #[inline]
        pub fn color_icon_source(
            &mut self,
            _icon: &super::IconSource,
            _px: u32,
            _color: rune_core::color::Color,
            _one: bool,
        ) -> Option<&rune_image::pixels::Pixels> {
            None
        }

        /// Always returns `None` when SVG icon rasterization is compiled out.
        #[inline]
        pub fn color_icon_scaled(
            &mut self,
            _icon: &'static super::Icon,
            _px: u32,
            _color: rune_core::color::Color,
            _one: bool,
            _stroke_scale: f32,
        ) -> Option<&rune_image::pixels::Pixels> {
            None
        }

        /// Always returns `None` when SVG icon rasterization is compiled out.
        #[inline]
        pub fn color_icon_scaled_source(
            &mut self,
            _icon: &super::IconSource,
            _px: u32,
            _color: rune_core::color::Color,
            _one: bool,
            _stroke_scale: f32,
        ) -> Option<&rune_image::pixels::Pixels> {
            None
        }
    }
}

pub mod dynamic {
    use std::collections::VecDeque;
    use std::num::NonZeroU64;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    pub use rune_text_types::icon::IconData;
    use rune_text_types::icon::SvgLimits;
    pub use rune_text_types::icon::{
        DynamicIconError, DynamicIconId, DynamicIconLimits, IconCacheKey, IconSource, OwnedIcon,
    };

    static NEXT_CACHE_GEN: AtomicU64 = AtomicU64::new(1);

    /// Bounded, generation-fenced dynamic icon cache backed by a compact `VecDeque` (matching
    /// `icon::dynamic::DynamicIconCache` without the SVG rasterizer or gauge machinery).
    pub struct DynamicIconCache {
        limits: DynamicIconLimits,
        entries: VecDeque<(DynamicIconId, OwnedIcon)>,
        // Mirror `entries.len()` so `len` / `is_empty` stay `const fn`, matching `icon::dynamic::DynamicIconCache`.
        live: usize,
        bytes: usize,
        evictions: u64,
    }

    impl Default for DynamicIconCache {
        fn default() -> Self {
            Self::new(DynamicIconLimits::DEFAULT)
        }
    }

    impl DynamicIconCache {
        pub fn new(limits: DynamicIconLimits) -> Self {
            Self {
                limits,
                entries: VecDeque::new(),
                live: 0,
                bytes: 0,
                evictions: 0,
            }
        }

        #[inline]
        pub const fn limits(&self) -> DynamicIconLimits {
            self.limits
        }

        #[inline]
        pub const fn len(&self) -> usize {
            self.live
        }

        #[inline]
        pub const fn is_empty(&self) -> bool {
            self.live == 0
        }

        #[inline]
        pub const fn bytes(&self) -> usize {
            self.bytes
        }

        #[inline]
        pub const fn evictions(&self) -> u64 {
            self.evictions
        }

        #[inline]
        pub fn slot_capacity(&self) -> usize {
            self.entries.capacity()
        }

        #[cfg(any(test, feature = "test-hooks"))]
        #[doc(hidden)]
        #[inline]
        pub fn gauge_bytes(&self) -> usize {
            0
        }

        pub fn register_svg(
            &mut self,
            name: impl Into<Arc<str>>,
            raw_svg: &str,
        ) -> Result<DynamicIconId, DynamicIconError> {
            self.register_svg_with_limits(name, raw_svg, &SvgLimits::DEFAULT_ICON)
        }

        pub fn register_svg_with_limits(
            &mut self,
            name: impl Into<Arc<str>>,
            raw_svg: &str,
            svg_limits: &SvgLimits,
        ) -> Result<DynamicIconId, DynamicIconError> {
            let icon = OwnedIcon::from_restricted_svg_with_limits(name, raw_svg, svg_limits)?;
            self.register_owned(icon)
        }

        pub fn register_parts(
            &mut self,
            name: impl Into<Arc<str>>,
            view: f32,
            body: impl Into<Arc<str>>,
        ) -> Result<DynamicIconId, DynamicIconError> {
            self.register_owned(OwnedIcon::from_parts(name, view, body))
        }

        pub fn register_owned(
            &mut self,
            icon: OwnedIcon,
        ) -> Result<DynamicIconId, DynamicIconError> {
            self.register_owned_with_evict(icon, &mut |_| {})
        }

        #[doc(hidden)]
        pub fn register_owned_with_evict(
            &mut self,
            icon: OwnedIcon,
            on_evict: &mut impl FnMut(u64),
        ) -> Result<DynamicIconId, DynamicIconError> {
            if self.limits.max_entries == 0 {
                return Err(DynamicIconError::ZeroCapacity);
            }
            let bytes = icon.approx_bytes();
            if bytes > self.limits.max_bytes {
                return Err(DynamicIconError::ExceedsByteBudget {
                    bytes,
                    max_bytes: self.limits.max_bytes,
                });
            }
            if let Some(pos) = self
                .entries
                .iter()
                .position(|(_, existing)| existing.same_content(&icon))
                && let Some(entry) = self.entries.remove(pos)
            {
                let id = entry.0;
                self.entries.push_back(entry);
                return Ok(id);
            }
            self.evict_to_fit(
                self.limits.max_entries - 1,
                self.limits.max_bytes - bytes,
                on_evict,
            );
            // Reuse the lowest vacant slot so live entries never share a slot after eviction or
            // removal; by pigeonhole, `0..=len` always contains one while `len <= u32::MAX`.
            let Ok(max_slot) = u32::try_from(self.entries.len()) else {
                return Err(DynamicIconError::ZeroCapacity);
            };
            let Some(slot) = (0..=max_slot)
                .find(|&candidate| self.entries.iter().all(|(id, _)| id.slot() != candidate))
            else {
                return Err(DynamicIconError::ZeroCapacity);
            };
            let generation = loop {
                if let Some(nz) = NonZeroU64::new(NEXT_CACHE_GEN.fetch_add(1, Ordering::Relaxed)) {
                    break nz;
                }
            };
            let id = DynamicIconId::from_raw(slot, generation);
            self.bytes = self.bytes.saturating_add(bytes);
            self.entries.push_back((id, icon));
            self.live = self.entries.len();
            Ok(id)
        }

        pub fn get(&mut self, id: DynamicIconId) -> Option<OwnedIcon> {
            let pos = self.entries.iter().position(|(k, _)| *k == id)?;
            let entry = self.entries.remove(pos)?;
            let icon = entry.1.clone();
            self.entries.push_back(entry);
            Some(icon)
        }

        #[inline]
        pub fn peek(&self, id: DynamicIconId) -> Option<&OwnedIcon> {
            self.entries.iter().find(|(k, _)| *k == id).map(|(_, v)| v)
        }

        #[inline]
        pub fn contains(&self, id: DynamicIconId) -> bool {
            self.peek(id).is_some()
        }

        pub fn remove(&mut self, id: DynamicIconId) -> Option<OwnedIcon> {
            let pos = self.entries.iter().position(|(k, _)| *k == id)?;
            let (_, icon) = self.entries.remove(pos)?;
            self.bytes = self.bytes.saturating_sub(icon.approx_bytes());
            self.live = self.entries.len();
            Some(icon)
        }

        pub fn retain(&mut self, keep: impl FnMut(DynamicIconId, &OwnedIcon) -> bool) {
            self.retain_with_evict(keep, &mut |_| {});
        }

        #[doc(hidden)]
        pub fn retain_with_evict(
            &mut self,
            mut keep: impl FnMut(DynamicIconId, &OwnedIcon) -> bool,
            on_evict: &mut impl FnMut(u64),
        ) {
            let count = self.entries.len();
            for _ in 0..count {
                let keep_entry = match self.entries.front() {
                    Some((id, icon)) => keep(*id, icon),
                    None => break,
                };
                let Some((id, icon)) = self.entries.pop_front() else {
                    break;
                };
                if keep_entry {
                    self.entries.push_back((id, icon));
                } else {
                    self.bytes = self.bytes.saturating_sub(icon.approx_bytes());
                    self.live = self.entries.len();
                    on_evict(icon.id());
                }
            }
        }

        pub fn set_limits(&mut self, limits: DynamicIconLimits) {
            self.set_limits_with_evict(limits, &mut |_| {});
        }

        #[doc(hidden)]
        pub fn set_limits_with_evict(
            &mut self,
            limits: DynamicIconLimits,
            on_evict: &mut impl FnMut(u64),
        ) {
            self.limits = limits;
            self.evict_to_fit(limits.max_entries, limits.max_bytes, on_evict);
            self.trim();
        }

        pub fn clear(&mut self) {
            self.clear_with_evict(&mut |_| {});
        }

        #[doc(hidden)]
        pub fn clear_with_evict(&mut self, on_evict: &mut impl FnMut(u64)) {
            self.bytes = 0;
            self.live = 0;
            for (_, icon) in self.entries.drain(..) {
                on_evict(icon.id());
            }
            self.trim();
        }

        pub fn trim(&mut self) {
            self.entries.shrink_to(self.limits.shrink_min_capacity);
        }

        fn evict_to_fit(
            &mut self,
            max_entries: usize,
            max_bytes: usize,
            on_evict: &mut impl FnMut(u64),
        ) {
            while self.entries.len() > max_entries || self.bytes > max_bytes {
                let Some((_, removed)) = self.entries.pop_front() else {
                    break;
                };
                self.bytes = self.bytes.saturating_sub(removed.approx_bytes());
                self.live = self.entries.len();
                self.evictions = self.evictions.saturating_add(1);
                on_evict(removed.id());
            }
        }
    }
}

#[cfg(test)]
#[path = "stub_tests.rs"]
mod stub_tests;
