//! Static and animated SVG icon quad placement on `TextSystem`.

use crate::*;

impl TextSystem {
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
        self.animated_icons.is_finite(icon as *const Icon as usize)
    }

    /// Natural clip duration in seconds and whether any track repeats indefinitely.
    #[doc(hidden)]
    pub fn icon_anim_clip_info(&mut self, icon: &'static Icon) -> Option<(f64, bool)> {
        if self.icon_kind(icon) != IconKind::AnimatedMono {
            return None;
        }
        let icon = icon::swapped(icon);
        self.animated_icons.clip_info(icon as *const Icon as usize)
    }

    /// Whether animated `icon` is still live (moving or waiting for a future segment) at runtime
    /// time `t` (with `mount_t` used for finite-duration icons).
    #[doc(hidden)]
    pub fn icon_anim_live(&mut self, icon: &'static Icon, t: f64, mount_t: f64) -> bool {
        if self.icon_kind(icon) != IconKind::AnimatedMono {
            return false;
        }
        let icon = icon::swapped(icon);
        self.animated_icons.is_live_at(icon as *const Icon as usize, t, mount_t)
    }

    /// Whether animated `icon` is live under `input` at runtime time `t`.
    #[doc(hidden)]
    pub fn icon_anim_live_with_playback(&mut self, icon: &'static Icon, t: f64, input: PlaybackInput) -> bool {
        if self.icon_kind(icon) != IconKind::AnimatedMono {
            return false;
        }
        let icon = icon::swapped(icon);
        self.animated_icons.is_live_controlled(icon as *const Icon as usize, t, input)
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
        self.animated_icons.slots_ready(&self.atlas, icon as *const Icon as usize, sized, facing, stroke_scale, rate, playback, scope_id)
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
        self.animated_icons.frame_quad(&mut self.atlas, icon as *const Icon as usize, sized, origin, facing, stroke_scale, rate, t, mount_t, scope_id)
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
        self.animated_icons.frame_quad_controlled(&mut self.atlas, icon as *const Icon as usize, sized, origin, facing, stroke_scale, rate, t, mount_t, input, scope_id)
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
        self.animated_icons.frame_quad_in_place(self.atlas.in_place(), icon as *const Icon as usize, sized, origin, facing, stroke_scale, rate, t, mount_t, scope_id)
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
        self.animated_icons.frame_quad_in_place_controlled(self.atlas.in_place(), icon as *const Icon as usize, sized, origin, facing, stroke_scale, rate, t, mount_t, input, scope_id)
    }

    /// The atlas quad for `icon` at `px` device pixels square, top-left at `origin`.
    pub fn icon_quad(&mut self, icon: &'static Icon, px: u32, origin: [f32; 2]) -> Option<GlyphQuad> {
        self.icon_quad_facing(icon, px, origin, Facing::Upright)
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
        // A mirrored drawing is cached apart, under the size's top bit; what the size falls short
        // of the canvas, in 64ths of a pixel, under the seven bits below it.
        let short = ((px as f32 - size) * 64.0).round().clamp(0.0, 63.0) as u32;
        let (stroke_q, stroke_scale) = icon::stroke_scale::quantize(stroke_scale);
        let key = IconKey {
            icon: icon as *const Icon as usize,
            size: px | (short << 24) | (u32::from(facing == Facing::Mirrored) << 31),
            stroke_scale: stroke_q,
        };
        let size = px as f32 - short as f32 / 64.0;
        let entry = match self.atlas.icons.get(&key) {
            Some(&e) => {
                if let Some(a) = e {
                    self.atlas.touch(a.page, a.w * a.h);
                }
                e
            }
            None => match self.cached_icon(icon, px, key).unwrap_or_else(|| rasterize_icon(icon, (px, size), facing, stroke_scale, &mut self.atlas)) {
                Rasterized::Placed(g) => {
                    self.atlas.icons.insert(key, Some(g));
                    Some(g)
                }
                Rasterized::Empty => {
                    self.atlas.icons.insert(key, None);
                    None
                }
                Rasterized::Unplaced => None,
            },
        };
        entry.map(|a| GlyphQuad {
            rect: [origin[0], origin[1], px as f32, px as f32],
            uv: [(a.x + 1) as f32, (a.page as u32 * ATLAS_SIZE + a.y + 1) as f32],
            ink: 0,
            byte: 0,
            color: 0,
            outline: None,
            lcd: false,
        })
    }
}
