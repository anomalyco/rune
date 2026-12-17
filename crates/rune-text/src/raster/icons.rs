//! Static, dynamic, and animated SVG icon quad placement plus bounded dynamic icon registration on
//! [`RasterState`].

use std::sync::Arc;

use super::RasterState;
use crate::atlas::{ATLAS_SIZE, Atlas, IconKey, Rasterized};
use crate::icon::dynamic::IconData;
use crate::icon::{
    self, DynamicIconCache, DynamicIconError, DynamicIconId, DynamicIconLimits, Facing, Icon,
    IconCacheKey, IconSource, OwnedIcon, SvgLimits, rasterize_icon,
};
use crate::{AnimPlayback, AnimRate, AnimatedQuad, GlyphQuad, IconKind, PlaybackInput};

#[inline]
fn static_icon_key(icon: &'static Icon) -> IconCacheKey {
    IconCacheKey::Static(std::ptr::from_ref(icon::swapped(icon)).addr())
}

macro_rules! with_dynamic_evict {
    ($self:expr, $atlas:expr, |$dc:ident, $evict:ident| $body:expr) => {{
        let (atlas, color_icons, animated_icons) =
            ($atlas, &mut $self.color_icons, &mut $self.animated_icons);
        let mut $evict = |evicted_id| {
            atlas.evict_dynamic_icon(evicted_id);
            color_icons.evict_dynamic(evicted_id);
            animated_icons.evict_dynamic(evicted_id);
        };
        let $dc = &mut $self.dynamic_icons;
        $body
    }};
}

macro_rules! impl_raster_anim_quad_ladder {
    (
        with_rate = $with_rate:ident,
        with_playback = $with_playback:ident,
        with_playback_source = $with_playback_source:ident,
        atlas = |$a:ident| $atlas:expr,
        rate_target = $rate_target:ident,
        controlled_target = $controlled_target:ident,
    ) => {
        #[allow(clippy::too_many_arguments)]
        pub(crate) fn $with_rate(
            &mut self,
            $a: &mut Atlas,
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
            let key = static_icon_key(icon);
            self.animated_icons.$rate_target(
                $atlas,
                key,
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

        #[allow(clippy::too_many_arguments)]
        pub(crate) fn $with_playback(
            &mut self,
            $a: &mut Atlas,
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
            let key = static_icon_key(icon);
            self.animated_icons.$controlled_target(
                $atlas,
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

        #[allow(clippy::too_many_arguments)]
        pub(crate) fn $with_playback_source(
            &mut self,
            $a: &mut Atlas,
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
            self.animated_icons.$controlled_target(
                $atlas,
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
    };
}

impl RasterState {
    #[inline]
    pub(crate) fn dynamic_icons(&self) -> &DynamicIconCache {
        &self.dynamic_icons
    }

    #[inline]
    pub(crate) fn dynamic_icons_mut(&mut self) -> &mut DynamicIconCache {
        &mut self.dynamic_icons
    }

    pub(crate) fn evict_dynamic_icon_caches(&mut self, atlas: &mut Atlas, icon_id: u64) {
        atlas.evict_dynamic_icon(icon_id);
        self.color_icons.evict_dynamic(icon_id);
        self.animated_icons.evict_dynamic(icon_id);
    }

    pub(crate) fn set_dynamic_icon_limits(&mut self, atlas: &mut Atlas, limits: DynamicIconLimits) {
        with_dynamic_evict!(self, atlas, |dc, ev| dc
            .set_limits_with_evict(limits, &mut ev));
    }

    pub(crate) fn register_dynamic_icon_svg_with_limits(
        &mut self,
        atlas: &mut Atlas,
        name: impl Into<Arc<str>>,
        raw_svg: &str,
        svg_limits: &SvgLimits,
    ) -> Result<DynamicIconId, DynamicIconError> {
        let icon = OwnedIcon::from_restricted_svg_with_limits(name, raw_svg, svg_limits)?;
        self.register_dynamic_icon(atlas, icon)
    }

    pub(crate) fn register_dynamic_icon(
        &mut self,
        atlas: &mut Atlas,
        icon: OwnedIcon,
    ) -> Result<DynamicIconId, DynamicIconError> {
        with_dynamic_evict!(self, atlas, |dc, ev| dc
            .register_owned_with_evict(icon, &mut ev))
    }

    #[inline]
    pub(crate) fn dynamic_icon(&mut self, id: DynamicIconId) -> Option<OwnedIcon> {
        self.dynamic_icons.get(id)
    }

    pub(crate) fn remove_dynamic_icon(
        &mut self,
        atlas: &mut Atlas,
        id: DynamicIconId,
    ) -> Option<OwnedIcon> {
        let removed = self.dynamic_icons.remove(id)?;
        self.evict_dynamic_icon_caches(atlas, removed.id());
        Some(removed)
    }

    pub(crate) fn retain_dynamic_icons(
        &mut self,
        atlas: &mut Atlas,
        keep: impl FnMut(DynamicIconId, &OwnedIcon) -> bool,
    ) {
        with_dynamic_evict!(self, atlas, |dc, ev| dc.retain_with_evict(keep, &mut ev));
    }

    pub(crate) fn clear_dynamic_icons(&mut self, atlas: &mut Atlas) {
        with_dynamic_evict!(self, atlas, |dc, ev| dc.clear_with_evict(&mut ev));
    }

    #[inline]
    pub(crate) fn has_animated_icons(&self) -> bool {
        self.animated_icons.has_any()
    }

    #[inline]
    pub(crate) fn icon_anim_is_finite(&mut self, icon: &'static Icon) -> bool {
        self.animated_icons.is_finite(static_icon_key(icon))
    }

    #[inline]
    pub(crate) fn icon_anim_is_finite_source(&mut self, icon: &IconSource) -> bool {
        self.animated_icons.is_finite(icon.resolved().1)
    }

    #[inline]
    pub(crate) fn icon_anim_clip_info(&mut self, icon: &'static Icon) -> Option<(f64, bool)> {
        if self.icon_kind(icon) != IconKind::AnimatedMono {
            return None;
        }
        self.animated_icons.clip_info(static_icon_key(icon))
    }

    #[inline]
    pub(crate) fn icon_anim_clip_info_source(&mut self, icon: &IconSource) -> Option<(f64, bool)> {
        if self.icon_kind_source(icon) != IconKind::AnimatedMono {
            return None;
        }
        self.animated_icons.clip_info(icon.resolved().1)
    }

    #[inline]
    pub(crate) fn icon_anim_live(&mut self, icon: &'static Icon, t: f64, mount_t: f64) -> bool {
        self.icon_kind(icon) == IconKind::AnimatedMono
            && self
                .animated_icons
                .is_live_at(static_icon_key(icon), t, mount_t)
    }

    #[inline]
    pub(crate) fn icon_anim_live_with_playback(
        &mut self,
        icon: &'static Icon,
        t: f64,
        input: PlaybackInput,
    ) -> bool {
        self.icon_kind(icon) == IconKind::AnimatedMono
            && self
                .animated_icons
                .is_live_controlled(static_icon_key(icon), t, input)
    }

    #[inline]
    pub(crate) fn icon_anim_live_with_playback_source(
        &mut self,
        icon: &IconSource,
        t: f64,
        input: PlaybackInput,
    ) -> bool {
        self.icon_kind_source(icon) == IconKind::AnimatedMono
            && self
                .animated_icons
                .is_live_controlled(icon.resolved().1, t, input)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn icon_anim_slots_ready_with_playback(
        &self,
        atlas: &Atlas,
        icon: &'static Icon,
        sized: (u32, f32),
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        playback: AnimPlayback,
        scope_id: u64,
    ) -> bool {
        self.animated_icons.slots_ready(
            atlas,
            static_icon_key(icon),
            sized,
            facing,
            stroke_scale,
            rate,
            playback,
            scope_id,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn icon_anim_slots_ready_with_playback_source(
        &self,
        atlas: &Atlas,
        icon: &IconSource,
        sized: (u32, f32),
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        playback: AnimPlayback,
        scope_id: u64,
    ) -> bool {
        self.animated_icons.slots_ready(
            atlas,
            icon.resolved().1,
            sized,
            facing,
            stroke_scale,
            rate,
            playback,
            scope_id,
        )
    }

    impl_raster_anim_quad_ladder!(
        with_rate = animated_icon_quad_with_rate,
        with_playback = animated_icon_quad_with_playback,
        with_playback_source = animated_icon_quad_with_playback_source,
        atlas = |a| a,
        rate_target = frame_quad,
        controlled_target = frame_quad_controlled,
    );

    impl_raster_anim_quad_ladder!(
        with_rate = animated_icon_quad_in_place_with_rate,
        with_playback = animated_icon_quad_in_place_with_playback,
        with_playback_source = animated_icon_quad_in_place_with_playback_source,
        atlas = |a| a.in_place(),
        rate_target = frame_quad_in_place,
        controlled_target = frame_quad_in_place_controlled,
    );

    pub(crate) fn icon_quad_sized_scaled(
        &mut self,
        atlas: &mut Atlas,
        icon: &'static Icon,
        sized: (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
    ) -> Option<GlyphQuad> {
        let icon = icon::swapped(icon);
        let key_id = IconCacheKey::Static(std::ptr::from_ref(icon).addr());
        self.icon_quad_inner(
            atlas,
            Some(icon),
            IconData::from_icon(icon),
            key_id,
            sized,
            origin,
            facing,
            stroke_scale,
        )
    }

    pub(crate) fn icon_quad_sized_scaled_source(
        &mut self,
        atlas: &mut Atlas,
        icon: &IconSource,
        sized: (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
    ) -> Option<GlyphQuad> {
        match icon {
            IconSource::Static(ic) => {
                self.icon_quad_sized_scaled(atlas, ic, sized, origin, facing, stroke_scale)
            }
            IconSource::Dynamic(owned) => {
                let key_id = IconCacheKey::Dynamic(owned.id());
                self.icon_quad_inner(
                    atlas,
                    None,
                    IconData::from_owned(owned),
                    key_id,
                    sized,
                    origin,
                    facing,
                    stroke_scale,
                )
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn icon_quad_inner(
        &mut self,
        atlas: &mut Atlas,
        static_icon: Option<&'static Icon>,
        data: IconData<'_>,
        icon_key: IconCacheKey,
        (px, size): (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
    ) -> Option<GlyphQuad> {
        let short = ((px as f32 - size) * 64.0).round().clamp(0.0, 63.0) as u32;
        let (stroke_q, stroke_scale) = icon::stroke_scale::quantize(stroke_scale);
        let key = IconKey {
            icon: icon_key,
            size: px | (short << 24) | (u32::from(facing == Facing::Mirrored) << 31),
            stroke_scale: stroke_q,
        };
        let size = px as f32 - short as f32 / 64.0;
        let entry = match atlas.icons.get(&key) {
            Some(&e) => {
                if let Some(a) = e {
                    atlas.touch_mask(a);
                }
                e
            }
            None => {
                let hit = static_icon.and_then(|ic| self.cached_icon(atlas, ic, px, key));
                match hit.unwrap_or_else(|| {
                    rasterize_icon(data, (px, size), facing, stroke_scale, atlas)
                }) {
                    Rasterized::Placed(g) => {
                        atlas.icons.insert(key, Some(g));
                        Some(g)
                    }
                    Rasterized::Empty => {
                        atlas.icons.insert(key, None);
                        None
                    }
                    Rasterized::Unplaced => None,
                }
            }
        };
        entry.map(|a| GlyphQuad {
            rect: [origin[0], origin[1], px as f32, px as f32],
            uv: [
                (u32::from(a.x) + 1) as f32,
                (u32::from(a.page) * ATLAS_SIZE + u32::from(a.y) + 1) as f32,
            ],
            ink: 0,
            byte: 0,
            color: 0,
            outline: None,
            lcd: false,
        })
    }
}
