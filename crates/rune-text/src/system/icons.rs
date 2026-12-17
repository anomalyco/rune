//! Thin forwarding methods on [`TextSystem`] for static, dynamic, colour, and animated SVG icons,
//! delegating to [`crate::raster::RasterState`] with a split borrow of `self.atlas`.

use std::sync::Arc;

use crate::*;

macro_rules! impl_anim_quad_ladder {
    (
        $(#[$doc:meta])*
        base = $base:ident,
        scaled = $scaled:ident,
        with_rate = $with_rate:ident,
        with_playback = $with_playback:ident,
        with_playback_source = $with_playback_source:ident,
    ) => {
        $(#[$doc])*
        #[doc(hidden)]
        #[allow(clippy::too_many_arguments)]
        #[inline]
        pub fn $base(
            &mut self, icon: &'static Icon, sized: (u32, f32), origin: [f32; 2], facing: Facing, t: f64, mount_t: f64, scope_id: u64,
        ) -> Option<AnimatedQuad> {
            self.$with_rate(icon, sized, origin, facing, 1.0, AnimRate::ICON_DEFAULT, t, mount_t, scope_id)
        }

        #[doc(hidden)]
        #[allow(clippy::too_many_arguments)]
        #[inline]
        pub fn $scaled(
            &mut self, icon: &'static Icon, sized: (u32, f32), origin: [f32; 2], facing: Facing, stroke_scale: f32, t: f64, mount_t: f64, scope_id: u64,
        ) -> Option<AnimatedQuad> {
            self.$with_rate(icon, sized, origin, facing, stroke_scale, AnimRate::ICON_DEFAULT, t, mount_t, scope_id)
        }

        #[doc(hidden)]
        #[allow(clippy::too_many_arguments)]
        #[inline]
        pub fn $with_rate(
            &mut self, icon: &'static Icon, sized: (u32, f32), origin: [f32; 2], facing: Facing, stroke_scale: f32, rate: AnimRate, t: f64, mount_t: f64, scope_id: u64,
        ) -> Option<AnimatedQuad> {
            self.raster.$with_rate(&mut self.atlas, icon, sized, origin, facing, stroke_scale, rate, t, mount_t, scope_id)
        }

        #[doc(hidden)]
        #[allow(clippy::too_many_arguments)]
        #[inline]
        pub fn $with_playback(
            &mut self, icon: &'static Icon, sized: (u32, f32), origin: [f32; 2], facing: Facing, stroke_scale: f32, rate: AnimRate, t: f64, mount_t: f64, input: PlaybackInput, scope_id: u64,
        ) -> Option<AnimatedQuad> {
            self.raster.$with_playback(&mut self.atlas, icon, sized, origin, facing, stroke_scale, rate, t, mount_t, input, scope_id)
        }

        #[doc(hidden)]
        #[allow(clippy::too_many_arguments)]
        #[inline]
        pub fn $with_playback_source(
            &mut self, icon: &IconSource, sized: (u32, f32), origin: [f32; 2], facing: Facing, stroke_scale: f32, rate: AnimRate, t: f64, mount_t: f64, input: PlaybackInput, scope_id: u64,
        ) -> Option<AnimatedQuad> {
            self.raster.$with_playback_source(&mut self.atlas, icon, sized, origin, facing, stroke_scale, rate, t, mount_t, input, scope_id)
        }
    };
}

macro_rules! impl_icon_quad_px_pair {
    (
        $(#[$meta:meta])*
        $static_fn:ident, $source_fn:ident $(, $facing:ident : Facing, $scale:ident : f32)? => ($f_expr:expr, $s_expr:expr)
    ) => {
        $(#[$meta])*
        #[inline]
        pub fn $static_fn(&mut self, icon: &'static Icon, px: u32, origin: [f32; 2] $(, $facing: Facing, $scale: f32)?) -> Option<GlyphQuad> {
            self.icon_quad_sized_scaled(icon, (px, px as f32), origin, $f_expr, $s_expr)
        }

        $(#[$meta])*
        #[inline]
        pub fn $source_fn(&mut self, icon: &IconSource, px: u32, origin: [f32; 2] $(, $facing: Facing, $scale: f32)?) -> Option<GlyphQuad> {
            self.icon_quad_sized_scaled_source(icon, (px, px as f32), origin, $f_expr, $s_expr)
        }
    };
}

impl TextSystem {
    /// Classifies `icon` (after applying any active icon swap) in a single cached FxHashMap
    /// lookup.
    #[doc(hidden)]
    #[inline]
    pub fn icon_kind(&mut self, icon: &'static Icon) -> IconKind {
        self.raster.icon_kind(icon)
    }

    /// Classifies either a static or dynamic [`IconSource`].
    #[doc(hidden)]
    #[inline]
    pub fn icon_kind_source(&mut self, icon: &IconSource) -> IconKind {
        self.raster.icon_kind_source(icon)
    }

    /// The colour image of `icon` at `px` device pixels square when its body names its own
    /// colours, its `currentColor` parts in `color`; None for a monochrome icon, which draws
    /// from the alpha atlas ([`Self::icon_quad`]).
    #[inline]
    pub fn color_icon(
        &mut self,
        icon: &'static Icon,
        px: u32,
        color: Color,
        one: bool,
    ) -> Option<&rune_image::pixels::Pixels> {
        self.raster.color_icon(icon, px, color, one)
    }

    /// Like [`Self::color_icon`], accepting either a static or dynamic [`IconSource`].
    #[inline]
    pub fn color_icon_source(
        &mut self,
        icon: &IconSource,
        px: u32,
        color: Color,
        one: bool,
    ) -> Option<&rune_image::pixels::Pixels> {
        self.raster.color_icon_source(icon, px, color, one)
    }

    /// Like [`Self::color_icon`], multiplying every stroked element's `stroke-width` by
    /// `stroke_scale` (sanitized and quantized into the cache key).
    #[inline]
    pub fn color_icon_scaled(
        &mut self,
        icon: &'static Icon,
        px: u32,
        color: Color,
        one: bool,
        stroke_scale: f32,
    ) -> Option<&rune_image::pixels::Pixels> {
        self.raster.color_icon_scaled(icon, px, color, one, stroke_scale)
    }

    /// Like [`Self::color_icon_scaled`], accepting either a static or dynamic [`IconSource`].
    #[inline]
    pub fn color_icon_scaled_source(
        &mut self,
        icon: &IconSource,
        px: u32,
        color: Color,
        one: bool,
        stroke_scale: f32,
    ) -> Option<&rune_image::pixels::Pixels> {
        self.raster
            .color_icon_scaled_source(icon, px, color, one, stroke_scale)
    }

    /// Read-only access to this `TextSystem`'s bounded dynamic icon cache.
    #[inline]
    pub fn dynamic_icons(&self) -> &DynamicIconCache {
        self.raster.dynamic_icons()
    }

    /// Mutable access to this `TextSystem`'s bounded dynamic icon cache.
    #[inline]
    pub fn dynamic_icons_mut(&mut self) -> &mut DynamicIconCache {
        self.raster.dynamic_icons_mut()
    }

    /// Purges derived atlas masks, colour icon rasters, dynamic classifications, and compiled SMIL
    /// plans associated with `icon_id` (`OwnedIcon::id`).
    #[inline]
    pub fn evict_dynamic_icon_caches(&mut self, icon_id: u64) {
        self.raster.evict_dynamic_icon_caches(&mut self.atlas, icon_id);
    }

    /// Updates dynamic icon cache limits and immediately purges derived caches for any LRU-evicted
    /// dynamic icons.
    #[inline]
    pub fn set_dynamic_icon_limits(&mut self, limits: DynamicIconLimits) {
        self.raster.set_dynamic_icon_limits(&mut self.atlas, limits);
    }

    /// Admits `raw_svg` through [`admit_icon_svg`], inserts (or deduplicates) it into the bounded
    /// dynamic icon cache, and purges derived caches for any LRU-evicted entries.
    #[inline]
    pub fn register_dynamic_icon_svg(
        &mut self,
        name: impl Into<Arc<str>>,
        raw_svg: &str,
    ) -> Result<DynamicIconId, DynamicIconError> {
        self.register_dynamic_icon_svg_with_limits(name, raw_svg, &SvgLimits::DEFAULT_ICON)
    }

    /// Like [`Self::register_dynamic_icon_svg`], validating against explicit [`SvgLimits`].
    #[inline]
    pub fn register_dynamic_icon_svg_with_limits(
        &mut self,
        name: impl Into<Arc<str>>,
        raw_svg: &str,
        svg_limits: &SvgLimits,
    ) -> Result<DynamicIconId, DynamicIconError> {
        self.raster
            .register_dynamic_icon_svg_with_limits(&mut self.atlas, name, raw_svg, svg_limits)
    }

    /// Inserts (or deduplicates) an [`OwnedIcon`] into the bounded dynamic icon cache and purges
    /// derived caches for any LRU-evicted entries.
    #[inline]
    pub fn register_dynamic_icon(&mut self, icon: OwnedIcon) -> Result<DynamicIconId, DynamicIconError> {
        self.raster.register_dynamic_icon(&mut self.atlas, icon)
    }

    /// Resolves a generation-fenced [`DynamicIconId`], touching LRU order and returning an
    /// [`OwnedIcon`] clone that stays valid across later cache eviction.
    #[inline]
    pub fn dynamic_icon(&mut self, id: DynamicIconId) -> Option<OwnedIcon> {
        self.raster.dynamic_icon(id)
    }

    /// Removes `id` from the dynamic icon cache and purges its derived raster/plan caches.
    #[inline]
    pub fn remove_dynamic_icon(&mut self, id: DynamicIconId) -> Option<OwnedIcon> {
        self.raster.remove_dynamic_icon(&mut self.atlas, id)
    }

    /// Retains only dynamic icons satisfying `keep`, purging derived caches for removed entries.
    #[inline]
    pub fn retain_dynamic_icons(&mut self, keep: impl FnMut(DynamicIconId, &OwnedIcon) -> bool) {
        self.raster.retain_dynamic_icons(&mut self.atlas, keep);
    }

    /// Clears all dynamic icons (preserving generation monotonicity) and purges their derived
    /// caches.
    #[inline]
    pub fn clear_dynamic_icons(&mut self) {
        self.raster.clear_dynamic_icons(&mut self.atlas);
    }

    /// Whether any monochrome animated icon has been classified in this `TextSystem` yet.
    #[doc(hidden)]
    #[inline]
    pub fn has_animated_icons(&self) -> bool {
        self.raster.has_animated_icons()
    }

    /// Whether `icon` is a finite-duration animated icon.
    #[doc(hidden)]
    #[inline]
    pub fn icon_anim_is_finite(&mut self, icon: &'static Icon) -> bool {
        self.raster.icon_anim_is_finite(icon)
    }

    /// Like [`Self::icon_anim_is_finite`], for either a static or dynamic [`IconSource`].
    #[doc(hidden)]
    #[inline]
    pub fn icon_anim_is_finite_source(&mut self, icon: &IconSource) -> bool {
        self.raster.icon_anim_is_finite_source(icon)
    }

    /// Natural clip duration in seconds and whether any track repeats indefinitely.
    #[doc(hidden)]
    #[inline]
    pub fn icon_anim_clip_info(&mut self, icon: &'static Icon) -> Option<(f64, bool)> {
        self.raster.icon_anim_clip_info(icon)
    }

    /// Like [`Self::icon_anim_clip_info`], for either a static or dynamic [`IconSource`].
    #[doc(hidden)]
    #[inline]
    pub fn icon_anim_clip_info_source(&mut self, icon: &IconSource) -> Option<(f64, bool)> {
        self.raster.icon_anim_clip_info_source(icon)
    }

    /// Whether animated `icon` is still live at runtime time `t`.
    #[doc(hidden)]
    #[inline]
    pub fn icon_anim_live(&mut self, icon: &'static Icon, t: f64, mount_t: f64) -> bool {
        self.raster.icon_anim_live(icon, t, mount_t)
    }

    /// Whether animated `icon` is live under `input` at runtime time `t`.
    #[doc(hidden)]
    #[inline]
    pub fn icon_anim_live_with_playback(&mut self, icon: &'static Icon, t: f64, input: PlaybackInput) -> bool {
        self.raster.icon_anim_live_with_playback(icon, t, input)
    }

    /// Like [`Self::icon_anim_live_with_playback`], for either a static or dynamic [`IconSource`].
    #[doc(hidden)]
    #[inline]
    pub fn icon_anim_live_with_playback_source(&mut self, icon: &IconSource, t: f64, input: PlaybackInput) -> bool {
        self.raster.icon_anim_live_with_playback_source(icon, t, input)
    }

    /// Whether both double-buffered atlas tiles for animated `icon` are already resident on
    /// non-evicted pages.
    #[doc(hidden)]
    #[inline]
    pub fn icon_anim_slots_ready(&self, icon: &'static Icon, sized: (u32, f32), facing: Facing, scope_id: u64) -> bool {
        self.icon_anim_slots_ready_with_playback(
            icon,
            sized,
            facing,
            1.0,
            AnimRate::ICON_DEFAULT,
            AnimPlayback::AUTO,
            scope_id,
        )
    }

    /// [`Self::icon_anim_slots_ready`] with an explicit `stroke_scale`.
    #[doc(hidden)]
    #[inline]
    pub fn icon_anim_slots_ready_scaled(
        &self,
        icon: &'static Icon,
        sized: (u32, f32),
        facing: Facing,
        stroke_scale: f32,
        scope_id: u64,
    ) -> bool {
        self.icon_anim_slots_ready_with_playback(
            icon,
            sized,
            facing,
            stroke_scale,
            AnimRate::ICON_DEFAULT,
            AnimPlayback::AUTO,
            scope_id,
        )
    }

    /// [`Self::icon_anim_slots_ready_scaled`] with an explicit sampling [`AnimRate`].
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    #[inline]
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
    #[inline]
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
        self.raster.icon_anim_slots_ready_with_playback(
            &self.atlas,
            icon,
            sized,
            facing,
            stroke_scale,
            rate,
            playback,
            scope_id,
        )
    }

    /// Like [`Self::icon_anim_slots_ready_with_playback`], for either a static or dynamic [`IconSource`].
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    #[inline]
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
        self.raster.icon_anim_slots_ready_with_playback_source(
            &self.atlas,
            icon,
            sized,
            facing,
            stroke_scale,
            rate,
            playback,
            scope_id,
        )
    }

    impl_anim_quad_ladder!(
        /// Evaluates monochrome animated `icon` into a double-buffered glyph-atlas tile, flipping
        /// between its two slots only when quantized coverage bytes change.
        base = animated_icon_quad,
        scaled = animated_icon_quad_scaled,
        with_rate = animated_icon_quad_with_rate,
        with_playback = animated_icon_quad_with_playback,
        with_playback_source = animated_icon_quad_with_playback_source,
    );

    impl_anim_quad_ladder!(
        /// Loop-step variant of [`Self::animated_icon_quad`] that updates only pre-allocated slots
        /// in place via [`atlas::InPlaceAtlas`] and cannot allocate in or evict from the glyph atlas.
        base = animated_icon_quad_in_place,
        scaled = animated_icon_quad_in_place_scaled,
        with_rate = animated_icon_quad_in_place_with_rate,
        with_playback = animated_icon_quad_in_place_with_playback,
        with_playback_source = animated_icon_quad_in_place_with_playback_source,
    );

    impl_icon_quad_px_pair!(
        /// The atlas quad for `icon` at `px` device pixels square, top-left at `origin`.
        icon_quad, icon_quad_source => (Facing::Upright, 1.0)
    );

    /// [`Self::icon_quad`], drawn facing `facing` (`El::mirror_in_rtl` mirrors it).
    #[doc(hidden)]
    #[inline]
    pub fn icon_quad_facing(
        &mut self,
        icon: &'static Icon,
        px: u32,
        origin: [f32; 2],
        facing: Facing,
    ) -> Option<GlyphQuad> {
        self.icon_quad_sized_scaled(icon, (px, px as f32), origin, facing, 1.0)
    }

    impl_icon_quad_px_pair!(
        /// [`Self::icon_quad_facing`] with an explicit `stroke_scale` (`El::icon_stroke_scale`).
        #[doc(hidden)]
        icon_quad_facing_scaled, icon_quad_facing_scaled_source, facing: Facing, stroke_scale: f32 => (facing, stroke_scale)
    );

    /// [`Self::icon_quad_facing`] for an icon `size` device pixels across on a `px` canvas.
    #[doc(hidden)]
    #[inline]
    pub fn icon_quad_sized(
        &mut self,
        icon: &'static Icon,
        sized: (u32, f32),
        origin: [f32; 2],
        facing: Facing,
    ) -> Option<GlyphQuad> {
        self.icon_quad_sized_scaled(icon, sized, origin, facing, 1.0)
    }

    /// [`Self::icon_quad_sized`] with an explicit `stroke_scale` (`El::icon_stroke_scale`).
    #[doc(hidden)]
    #[inline]
    pub fn icon_quad_sized_scaled(
        &mut self,
        icon: &'static Icon,
        sized: (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
    ) -> Option<GlyphQuad> {
        self.raster
            .icon_quad_sized_scaled(&mut self.atlas, icon, sized, origin, facing, stroke_scale)
    }

    /// Like [`Self::icon_quad_sized_scaled`], for either a static or dynamic [`IconSource`].
    #[doc(hidden)]
    #[inline]
    pub fn icon_quad_sized_scaled_source(
        &mut self,
        icon: &IconSource,
        sized: (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
    ) -> Option<GlyphQuad> {
        self.raster
            .icon_quad_sized_scaled_source(&mut self.atlas, icon, sized, origin, facing, stroke_scale)
    }
}
