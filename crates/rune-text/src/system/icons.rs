//! Static, dynamic, and animated SVG icon quad placement plus bounded dynamic icon registration on
//! `TextSystem`.

use std::sync::Arc;

use crate::icon::dynamic::IconData;
use crate::*;

impl TextSystem {
    /// Read-only access to this `TextSystem`'s bounded dynamic icon cache.
    #[inline]
    pub fn dynamic_icons(&self) -> &DynamicIconCache {
        &self.dynamic_icons
    }

    /// Mutable access to this `TextSystem`'s bounded dynamic icon cache.
    ///
    /// Prefer [`Self::register_dynamic_icon`], [`Self::remove_dynamic_icon`],
    /// [`Self::retain_dynamic_icons`], [`Self::clear_dynamic_icons`], and
    /// [`Self::set_dynamic_icon_limits`] when you also want evicted icons' derived atlas, colour,
    /// and SMIL-plan caches purged immediately.
    #[inline]
    pub fn dynamic_icons_mut(&mut self) -> &mut DynamicIconCache {
        &mut self.dynamic_icons
    }

    /// Purges derived atlas masks, colour icon rasters, dynamic classifications, and compiled SMIL
    /// plans associated with `icon_id` (`OwnedIcon::id`). Useful when sharing an external
    /// [`DynamicIconCache`] across windows.
    pub fn evict_dynamic_icon_caches(&mut self, icon_id: u64) {
        self.atlas.evict_dynamic_icon(icon_id);
        self.color_icons.evict_dynamic(icon_id);
        self.animated_icons.evict_dynamic(icon_id);
    }

    /// Updates dynamic icon cache limits and immediately purges derived caches for any LRU-evicted
    /// dynamic icons.
    pub fn set_dynamic_icon_limits(&mut self, limits: DynamicIconLimits) {
        let (atlas, color_icons, animated_icons) =
            (&mut self.atlas, &mut self.color_icons, &mut self.animated_icons);
        self.dynamic_icons.set_limits_with_evict(limits, &mut |evicted_id| {
            atlas.evict_dynamic_icon(evicted_id);
            color_icons.evict_dynamic(evicted_id);
            animated_icons.evict_dynamic(evicted_id);
        });
    }

    /// Admits `raw_svg` through [`admit_icon_svg`], inserts (or deduplicates) it into the bounded
    /// dynamic icon cache, and purges derived caches for any LRU-evicted entries.
    pub fn register_dynamic_icon_svg(
        &mut self,
        name: impl Into<Arc<str>>,
        raw_svg: &str,
    ) -> Result<DynamicIconId, DynamicIconError> {
        self.register_dynamic_icon_svg_with_limits(name, raw_svg, &SvgLimits::DEFAULT_ICON)
    }

    /// Like [`Self::register_dynamic_icon_svg`], validating against explicit [`SvgLimits`].
    pub fn register_dynamic_icon_svg_with_limits(
        &mut self,
        name: impl Into<Arc<str>>,
        raw_svg: &str,
        svg_limits: &SvgLimits,
    ) -> Result<DynamicIconId, DynamicIconError> {
        let icon = OwnedIcon::from_restricted_svg_with_limits(name, raw_svg, svg_limits)?;
        self.register_dynamic_icon(icon)
    }

    /// Inserts (or deduplicates) an [`OwnedIcon`] into the bounded dynamic icon cache and purges
    /// derived caches for any LRU-evicted entries.
    pub fn register_dynamic_icon(
        &mut self,
        icon: OwnedIcon,
    ) -> Result<DynamicIconId, DynamicIconError> {
        let (atlas, color_icons, animated_icons) =
            (&mut self.atlas, &mut self.color_icons, &mut self.animated_icons);
        self.dynamic_icons.register_owned_with_evict(icon, &mut |evicted_id| {
            atlas.evict_dynamic_icon(evicted_id);
            color_icons.evict_dynamic(evicted_id);
            animated_icons.evict_dynamic(evicted_id);
        })
    }

    /// Resolves a generation-fenced [`DynamicIconId`], touching LRU order and returning an
    /// [`OwnedIcon`] clone that stays valid across later cache eviction.
    #[inline]
    pub fn dynamic_icon(&mut self, id: DynamicIconId) -> Option<OwnedIcon> {
        self.dynamic_icons.get(id)
    }

    /// Removes `id` from the dynamic icon cache and purges its derived raster/plan caches.
    pub fn remove_dynamic_icon(&mut self, id: DynamicIconId) -> Option<OwnedIcon> {
        let removed = self.dynamic_icons.remove(id)?;
        self.evict_dynamic_icon_caches(removed.id());
        Some(removed)
    }

    /// Retains only dynamic icons satisfying `keep`, purging derived caches for removed entries.
    pub fn retain_dynamic_icons(&mut self, keep: impl FnMut(DynamicIconId, &OwnedIcon) -> bool) {
        let (atlas, color_icons, animated_icons) =
            (&mut self.atlas, &mut self.color_icons, &mut self.animated_icons);
        self.dynamic_icons.retain_with_evict(keep, &mut |evicted_id| {
            atlas.evict_dynamic_icon(evicted_id);
            color_icons.evict_dynamic(evicted_id);
            animated_icons.evict_dynamic(evicted_id);
        });
    }

    /// Clears all dynamic icons (preserving generation monotonicity) and purges their derived
    /// caches.
    pub fn clear_dynamic_icons(&mut self) {
        let (atlas, color_icons, animated_icons) =
            (&mut self.atlas, &mut self.color_icons, &mut self.animated_icons);
        self.dynamic_icons.clear_with_evict(&mut |evicted_id| {
            atlas.evict_dynamic_icon(evicted_id);
            color_icons.evict_dynamic(evicted_id);
            animated_icons.evict_dynamic(evicted_id);
        });
    }

    /// Whether any monochrome animated icon has been classified in this `TextSystem` yet.
    /// Single boolean guard keeping static-only apps free of any animated-icon check in `El::cache`.
    #[doc(hidden)]
    #[inline]
    pub fn has_animated_icons(&self) -> bool {
        self.animated_icons.has_any()
    }

    /// Whether `icon` is a finite-duration animated icon (so callers should track mount-relative
    /// time rather than sampling the global runtime clock).
    #[doc(hidden)]
    #[inline]
    pub fn icon_anim_is_finite(&mut self, icon: &'static Icon) -> bool {
        let icon = icon::swapped(icon);
        self.animated_icons.is_finite(IconCacheKey::Static(icon as *const Icon as usize))
    }

    /// Like [`Self::icon_anim_is_finite`], for either a static or dynamic [`IconSource`].
    #[doc(hidden)]
    #[inline]
    pub fn icon_anim_is_finite_source(&mut self, icon: &IconSource) -> bool {
        let (_, key) = icon.resolved();
        self.animated_icons.is_finite(key)
    }

    /// Natural clip duration in seconds and whether any track repeats indefinitely.
    #[doc(hidden)]
    #[inline]
    pub fn icon_anim_clip_info(&mut self, icon: &'static Icon) -> Option<(f64, bool)> {
        if self.icon_kind(icon) != IconKind::AnimatedMono {
            return None;
        }
        let icon = icon::swapped(icon);
        self.animated_icons.clip_info(IconCacheKey::Static(icon as *const Icon as usize))
    }

    /// Like [`Self::icon_anim_clip_info`], for either a static or dynamic [`IconSource`].
    #[doc(hidden)]
    #[inline]
    pub fn icon_anim_clip_info_source(&mut self, icon: &IconSource) -> Option<(f64, bool)> {
        if self.icon_kind_source(icon) != IconKind::AnimatedMono {
            return None;
        }
        let (_, key) = icon.resolved();
        self.animated_icons.clip_info(key)
    }

    /// Whether animated `icon` is still live (moving or waiting for a future segment) at runtime
    /// time `t` (with `mount_t` used for finite-duration icons).
    #[doc(hidden)]
    #[inline]
    pub fn icon_anim_live(&mut self, icon: &'static Icon, t: f64, mount_t: f64) -> bool {
        if self.icon_kind(icon) != IconKind::AnimatedMono {
            return false;
        }
        let icon = icon::swapped(icon);
        self.animated_icons.is_live_at(IconCacheKey::Static(icon as *const Icon as usize), t, mount_t)
    }

    /// Whether animated `icon` is live under `input` at runtime time `t`.
    #[doc(hidden)]
    #[inline]
    pub fn icon_anim_live_with_playback(&mut self, icon: &'static Icon, t: f64, input: PlaybackInput) -> bool {
        if self.icon_kind(icon) != IconKind::AnimatedMono {
            return false;
        }
        let icon = icon::swapped(icon);
        self.animated_icons.is_live_controlled(IconCacheKey::Static(icon as *const Icon as usize), t, input)
    }

    /// Like [`Self::icon_anim_live_with_playback`], for either a static or dynamic [`IconSource`].
    #[doc(hidden)]
    #[inline]
    pub fn icon_anim_live_with_playback_source(
        &mut self,
        icon: &IconSource,
        t: f64,
        input: PlaybackInput,
    ) -> bool {
        if self.icon_kind_source(icon) != IconKind::AnimatedMono {
            return false;
        }
        let (_, key) = icon.resolved();
        self.animated_icons.is_live_controlled(key, t, input)
    }

    /// Whether both double-buffered atlas tiles for animated `icon` are already resident on
    /// non-evicted pages, so a loop-only step can update it in place without allocating or
    /// evicting a glyph page.
    #[doc(hidden)]
    pub fn icon_anim_slots_ready(
        &self,
        icon: &'static Icon,
        sized: (u32, f32),
        facing: Facing,
        scope_id: u64,
    ) -> bool {
        self.icon_anim_slots_ready_scaled(icon, sized, facing, 1.0, scope_id)
    }

    /// [`Self::icon_anim_slots_ready`] with an explicit `stroke_scale` (`El::icon_stroke_scale`).
    #[doc(hidden)]
    pub fn icon_anim_slots_ready_scaled(
        &self,
        icon: &'static Icon,
        sized: (u32, f32),
        facing: Facing,
        stroke_scale: f32,
        scope_id: u64,
    ) -> bool {
        self.icon_anim_slots_ready_with_rate(icon, sized, facing, stroke_scale, AnimRate::ICON_DEFAULT, scope_id)
    }

    /// [`Self::icon_anim_slots_ready_scaled`] with an explicit sampling [`AnimRate`].
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn icon_anim_slots_ready_with_rate(
        &self,
        icon: &'static Icon,
        sized: (u32, f32),
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        scope_id: u64,
    ) -> bool {
        self.icon_anim_slots_ready_with_playback(icon, sized, facing, stroke_scale, rate, AnimPlayback::AUTO, scope_id)
    }

    /// [`Self::icon_anim_slots_ready_with_rate`] with explicit [`AnimPlayback`].
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn icon_anim_slots_ready_with_playback(
        &self,
        icon: &'static Icon,
        sized: (u32, f32),
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        playback: AnimPlayback,
        scope_id: u64,
    ) -> bool {
        let icon = icon::swapped(icon);
        self.animated_icons.slots_ready(
            &self.atlas,
            IconCacheKey::Static(icon as *const Icon as usize),
            sized,
            facing,
            stroke_scale,
            rate,
            playback,
            scope_id,
        )
    }

    /// Like [`Self::icon_anim_slots_ready_with_playback`], for either a static or dynamic
    /// [`IconSource`].
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn icon_anim_slots_ready_with_playback_source(
        &self,
        icon: &IconSource,
        sized: (u32, f32),
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        playback: AnimPlayback,
        scope_id: u64,
    ) -> bool {
        let (_, key) = icon.resolved();
        self.animated_icons.slots_ready(&self.atlas, key, sized, facing, stroke_scale, rate, playback, scope_id)
    }

    /// Evaluates monochrome animated `icon` into a double-buffered glyph-atlas tile, flipping
    /// between its two slots only when quantized coverage bytes change.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn animated_icon_quad(
        &mut self,
        icon: &'static Icon,
        sized: (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        t: f64,
        mount_t: f64,
        scope_id: u64,
    ) -> Option<AnimatedQuad> {
        self.animated_icon_quad_with_rate(icon, sized, origin, facing, 1.0, AnimRate::ICON_DEFAULT, t, mount_t, scope_id)
    }

    /// [`Self::animated_icon_quad`] with an explicit `stroke_scale` (`El::icon_stroke_scale`).
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn animated_icon_quad_scaled(
        &mut self,
        icon: &'static Icon,
        sized: (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
        t: f64,
        mount_t: f64,
        scope_id: u64,
    ) -> Option<AnimatedQuad> {
        self.animated_icon_quad_with_rate(icon, sized, origin, facing, stroke_scale, AnimRate::ICON_DEFAULT, t, mount_t, scope_id)
    }

    /// [`Self::animated_icon_quad_scaled`] with an explicit sampling [`AnimRate`].
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn animated_icon_quad_with_rate(
        &mut self,
        icon: &'static Icon,
        sized: (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        t: f64,
        mount_t: f64,
        scope_id: u64,
    ) -> Option<AnimatedQuad> {
        let icon = icon::swapped(icon);
        self.animated_icons.frame_quad(
            &mut self.atlas,
            IconCacheKey::Static(icon as *const Icon as usize),
            sized,
            origin,
            facing,
            stroke_scale,
            rate,
            t,
            mount_t,
            scope_id,
        )
    }

    /// [`Self::animated_icon_quad_with_rate`] with explicit [`PlaybackInput`].
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn animated_icon_quad_with_playback(
        &mut self,
        icon: &'static Icon,
        sized: (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        t: f64,
        mount_t: f64,
        input: PlaybackInput,
        scope_id: u64,
    ) -> Option<AnimatedQuad> {
        let icon = icon::swapped(icon);
        self.animated_icons.frame_quad_controlled(
            &mut self.atlas,
            IconCacheKey::Static(icon as *const Icon as usize),
            sized,
            origin,
            facing,
            stroke_scale,
            rate,
            t,
            mount_t,
            input,
            scope_id,
        )
    }

    /// Like [`Self::animated_icon_quad_with_playback`], for either a static or dynamic
    /// [`IconSource`].
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn animated_icon_quad_with_playback_source(
        &mut self,
        icon: &IconSource,
        sized: (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        t: f64,
        mount_t: f64,
        input: PlaybackInput,
        scope_id: u64,
    ) -> Option<AnimatedQuad> {
        let (_, key) = icon.resolved();
        self.animated_icons.frame_quad_controlled(
            &mut self.atlas,
            key,
            sized,
            origin,
            facing,
            stroke_scale,
            rate,
            t,
            mount_t,
            input,
            scope_id,
        )
    }

    /// Loop-step variant of [`Self::animated_icon_quad`] that updates only pre-allocated slots in
    /// place via [`atlas::InPlaceAtlas`] and cannot allocate in or evict from the glyph atlas.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn animated_icon_quad_in_place(
        &mut self,
        icon: &'static Icon,
        sized: (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        t: f64,
        mount_t: f64,
        scope_id: u64,
    ) -> Option<AnimatedQuad> {
        self.animated_icon_quad_in_place_with_rate(icon, sized, origin, facing, 1.0, AnimRate::ICON_DEFAULT, t, mount_t, scope_id)
    }

    /// [`Self::animated_icon_quad_in_place`] with an explicit `stroke_scale` (`El::icon_stroke_scale`).
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn animated_icon_quad_in_place_scaled(
        &mut self,
        icon: &'static Icon,
        sized: (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
        t: f64,
        mount_t: f64,
        scope_id: u64,
    ) -> Option<AnimatedQuad> {
        self.animated_icon_quad_in_place_with_rate(icon, sized, origin, facing, stroke_scale, AnimRate::ICON_DEFAULT, t, mount_t, scope_id)
    }

    /// [`Self::animated_icon_quad_in_place_scaled`] with an explicit sampling [`AnimRate`].
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn animated_icon_quad_in_place_with_rate(
        &mut self,
        icon: &'static Icon,
        sized: (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        t: f64,
        mount_t: f64,
        scope_id: u64,
    ) -> Option<AnimatedQuad> {
        let icon = icon::swapped(icon);
        self.animated_icons.frame_quad_in_place(
            self.atlas.in_place(),
            IconCacheKey::Static(icon as *const Icon as usize),
            sized,
            origin,
            facing,
            stroke_scale,
            rate,
            t,
            mount_t,
            scope_id,
        )
    }

    /// [`Self::animated_icon_quad_in_place_with_rate`] with explicit [`PlaybackInput`].
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn animated_icon_quad_in_place_with_playback(
        &mut self,
        icon: &'static Icon,
        sized: (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        t: f64,
        mount_t: f64,
        input: PlaybackInput,
        scope_id: u64,
    ) -> Option<AnimatedQuad> {
        let icon = icon::swapped(icon);
        self.animated_icons.frame_quad_in_place_controlled(
            self.atlas.in_place(),
            IconCacheKey::Static(icon as *const Icon as usize),
            sized,
            origin,
            facing,
            stroke_scale,
            rate,
            t,
            mount_t,
            input,
            scope_id,
        )
    }

    /// Like [`Self::animated_icon_quad_in_place_with_playback`], for either a static or dynamic
    /// [`IconSource`].
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn animated_icon_quad_in_place_with_playback_source(
        &mut self,
        icon: &IconSource,
        sized: (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        t: f64,
        mount_t: f64,
        input: PlaybackInput,
        scope_id: u64,
    ) -> Option<AnimatedQuad> {
        let (_, key) = icon.resolved();
        self.animated_icons.frame_quad_in_place_controlled(
            self.atlas.in_place(),
            key,
            sized,
            origin,
            facing,
            stroke_scale,
            rate,
            t,
            mount_t,
            input,
            scope_id,
        )
    }

    /// The atlas quad for `icon` at `px` device pixels square, top-left at `origin`.
    pub fn icon_quad(&mut self, icon: &'static Icon, px: u32, origin: [f32; 2]) -> Option<GlyphQuad> {
        self.icon_quad_facing(icon, px, origin, Facing::Upright)
    }

    /// Like [`Self::icon_quad`], accepting either a static or dynamic [`IconSource`].
    pub fn icon_quad_source(&mut self, icon: &IconSource, px: u32, origin: [f32; 2]) -> Option<GlyphQuad> {
        self.icon_quad_facing_scaled_source(icon, px, origin, Facing::Upright, 1.0)
    }

    /// [`Self::icon_quad`], drawn facing `facing` (`El::mirror_in_rtl` mirrors it).
    #[doc(hidden)]
    pub fn icon_quad_facing(&mut self, icon: &'static Icon, px: u32, origin: [f32; 2], facing: Facing) -> Option<GlyphQuad> {
        self.icon_quad_sized(icon, (px, px as f32), origin, facing)
    }

    /// [`Self::icon_quad_facing`] with an explicit `stroke_scale` (`El::icon_stroke_scale`).
    #[doc(hidden)]
    pub fn icon_quad_facing_scaled(
        &mut self,
        icon: &'static Icon,
        px: u32,
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
    ) -> Option<GlyphQuad> {
        self.icon_quad_sized_scaled(icon, (px, px as f32), origin, facing, stroke_scale)
    }

    /// Like [`Self::icon_quad_facing_scaled`], for either a static or dynamic [`IconSource`].
    #[doc(hidden)]
    pub fn icon_quad_facing_scaled_source(
        &mut self,
        icon: &IconSource,
        px: u32,
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
    ) -> Option<GlyphQuad> {
        self.icon_quad_sized_scaled_source(icon, (px, px as f32), origin, facing, stroke_scale)
    }

    /// [`Self::icon_quad_facing`] for an icon `size` device pixels across on a `px` canvas, `px`
    /// the size rounded up: the drawing keeps its exact scale where the size isn't whole.
    #[doc(hidden)]
    pub fn icon_quad_sized(&mut self, icon: &'static Icon, sized: (u32, f32), origin: [f32; 2], facing: Facing) -> Option<GlyphQuad> {
        self.icon_quad_sized_scaled(icon, sized, origin, facing, 1.0)
    }

    /// [`Self::icon_quad_sized`] with an explicit `stroke_scale` (`El::icon_stroke_scale`).
    #[doc(hidden)]
    pub fn icon_quad_sized_scaled(
        &mut self,
        icon: &'static Icon,
        (px, size): (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
    ) -> Option<GlyphQuad> {
        let icon = icon::swapped(icon);
        let key_id = IconCacheKey::Static(icon as *const Icon as usize);
        self.icon_quad_inner(Some(icon), IconData::from_icon(icon), key_id, (px, size), origin, facing, stroke_scale)
    }

    /// Like [`Self::icon_quad_sized_scaled`], for either a static or dynamic [`IconSource`].
    /// Dynamic icons bypass the cross-launch disk `mask_cache` so transient runtime icons never
    /// bloat `masks.icons` or evict startup catalog masks.
    #[doc(hidden)]
    pub fn icon_quad_sized_scaled_source(
        &mut self,
        icon: &IconSource,
        sized: (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
    ) -> Option<GlyphQuad> {
        match icon {
            IconSource::Static(ic) => self.icon_quad_sized_scaled(ic, sized, origin, facing, stroke_scale),
            IconSource::Dynamic(owned) => {
                let key_id = IconCacheKey::Dynamic(owned.id());
                self.icon_quad_inner(None, IconData::from_owned(owned), key_id, sized, origin, facing, stroke_scale)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn icon_quad_inner(
        &mut self,
        static_icon: Option<&'static Icon>,
        data: IconData<'_>,
        icon_key: IconCacheKey,
        (px, size): (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
    ) -> Option<GlyphQuad> {
        // A mirrored drawing is cached apart, under the size's top bit; what the size falls short
        // of the canvas, in 64ths of a pixel, under the seven bits below it.
        let short = ((px as f32 - size) * 64.0).round().clamp(0.0, 63.0) as u32;
        let (stroke_q, stroke_scale) = icon::stroke_scale::quantize(stroke_scale);
        let key = IconKey {
            icon: icon_key,
            size: px | (short << 24) | (u32::from(facing == Facing::Mirrored) << 31),
            stroke_scale: stroke_q,
        };
        let size = px as f32 - short as f32 / 64.0;
        let entry = match self.atlas.icons.get(&key) {
            Some(&e) => {
                if let Some(a) = e {
                    self.atlas.touch(u16::from(a.page), a.texels());
                }
                e
            }
            None => {
                let hit = static_icon.and_then(|ic| self.cached_icon(ic, px, key));
                match hit.unwrap_or_else(|| rasterize_icon(data, (px, size), facing, stroke_scale, &mut self.atlas)) {
                    Rasterized::Placed(g) => {
                        self.atlas.icons.insert(key, Some(g));
                        Some(g)
                    }
                    Rasterized::Empty => {
                        self.atlas.icons.insert(key, None);
                        None
                    }
                    Rasterized::Unplaced => None,
                }
            }
        };
        entry.map(|a| GlyphQuad {
            rect: [origin[0], origin[1], px as f32, px as f32],
            uv: [(u32::from(a.x) + 1) as f32, (u32::from(a.page) * ATLAS_SIZE + u32::from(a.y) + 1) as f32],
            ink: 0,
            byte: 0,
            color: 0,
            outline: None,
            lcd: false,
        })
    }
}
