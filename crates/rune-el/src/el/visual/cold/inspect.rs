//! Cold clip-only predicates and retained heap-byte accounting for [`VisualRare`] and
//! [`VisualRareExtra`].

use crate::color::Color;
use crate::el::motion::FlightFit;
use crate::el::{LinearMask, RadialGradient};
use crate::shape::Shape;

use super::{VisualRare, VisualRareExtra};

#[inline]
fn vec_cap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(std::mem::size_of::<T>())
}

#[inline]
fn opt_box_bytes<T>(opt: &Option<Box<T>>) -> usize {
    if opt.is_some() { std::mem::size_of::<T>() } else { 0 }
}

impl VisualRare {
    #[cold]
    #[inline(never)]
    pub(super) fn is_clip_only(&self) -> (bool, bool) {
        let Self {
            extra, shadows, hover_motion, press_motion, gradient, radial, border_sides,
            group_color, origin, offset, layer_opacity, icon_turn, alpha_cast, motion_intent,
            paint_order, hover_motion_default, border_layout: _, shadow_outside, hover_pointer_only,
            no_offset_snap, instant_motion,
        } = self;
        let ok = shadows.is_empty() && hover_motion.is_none() && press_motion.is_none()
            && gradient.is_none() && radial.is_none() && border_sides.is_none()
            && group_color.is_none() && origin.is_none() && *offset == [0.0; 2]
            && *layer_opacity == 1.0 && *icon_turn == 0.0 && *alpha_cast == 0
            && *motion_intent == crate::el::motion::MotionIntent::NONE && *paint_order == 0
            && !*hover_motion_default && !*shadow_outside
            && !*hover_pointer_only && !*no_offset_snap && !*instant_motion;
        if !ok { return (false, false); }
        extra.get().map_or((true, false), VisualRareExtra::is_clip_only)
    }

    /// Retained heap bytes owned directly by this `VisualRare` box (excluding its enclosing `Rc`
    /// header and any `VisualRareExtra` tail), used when callers deduplicate shared
    /// `Rc<VisualRareExtra>` separately.
    #[doc(hidden)] pub fn own_retained_bytes(&self) -> usize {
        let radial_bytes = self.radial.as_ref().map_or(0, |r| {
            std::mem::size_of::<RadialGradient>()
                .saturating_add(r.stops.len().saturating_mul(std::mem::size_of::<(f32, Color)>()))
        });
        std::mem::size_of::<Self>()
            .saturating_add(self.shadows.retained_bytes())
            .saturating_add(radial_bytes)
    }

    /// Retained heap bytes owned by this `VisualRare` box and any populated `VisualRareExtra` tail
    /// (excluding `VisualRare`'s enclosing `Rc` header, including `VisualRareExtra`'s `Rc` header).
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let extra_bytes = self
            .extra
            .get()
            .map_or(0, |e| rc_hdr.saturating_add(e.retained_bytes()));
        self.own_retained_bytes().saturating_add(extra_bytes)
    }
}

impl VisualRareExtra {
    #[cold]
    #[inline(never)]
    fn is_clip_only(&self) -> (bool, bool) {
        let Self {
            #[cfg(feature = "media")] surface,
            surface_place, border_bottom, border_linear, border_dash, border_dash_phase,
            blur_motion, clip_corners, cutouts, icon_stroke_scale, icon_anim_rate, icon_playback,
            offset_motion, outline, shape, shape_builder, grid, grid_caret_color, grid_color, dot_cycle, glyph_run,
            pixels, pixels_fit, pixels_wrap, pixels_tint, web_image, image_filter, image_menu,
            effect, shader, backdrop_blur, backdrop_color_matrix, hover_within, group_fill,
            group_border, hover_share, group_focus, group_motion, cache_key, scale_motion,
            text_color_motion,
            rotate_motion, rotate_y_motion, rotate_x_motion, child_exit, child_exit_motion,
            child_exit_opacity_motion, keep_own_exit, enter_delay, exit_delay, flight_fit, flight_in_place,
            launch_fill, hold_landing, row_face, adaptive_stream, press_color, hover_border,
            press_border, brightness, hover_brightness, press_brightness, hover_scale, group_scale,
            hover_radius, group_radius, brightness_motion, color_matrix, ignores_invert_colors,
            font_smoothing,
            blend_mode, layer_filter, layer_mips, layer_isolated, paint_contain, motion_snaps, reflow_motion,
            glide_wrap, reflow_turn, hairline, growth_card, paint_alpha, blur, rotate, rotate_y,
            rotate_x, perspective, perspective_origin, slant, affine, transform_3d, mask, motion_blur, render_effect, mark,
            screen_units, screen_box, no_occlude,
        } = self;
        #[cfg(feature = "media")]
        let surface_ok = surface.is_none();
        #[cfg(not(feature = "media"))]
        let surface_ok = true;
        let ok = surface_ok
            && (*clip_corners).is_none_or(|cs| cs.iter().all(|c| c.is_finite() && *c >= 0.0))
            && *surface_place == crate::SurfacePlace::CENTRED && border_bottom.is_none()
            && border_linear.is_none() && border_dash.is_none() && *border_dash_phase == 0.0
            && blur_motion.is_none() && cutouts.is_empty() && *icon_stroke_scale == 1.0
            && *icon_anim_rate == crate::AnimRate::ICON_DEFAULT
            && *icon_playback == crate::AnimPlayback::AUTO && offset_motion.is_none()
            && outline.is_none() && shape.is_none() && shape_builder.is_none() && grid.is_none()
            && grid_caret_color.is_none() && grid_color.is_none() && dot_cycle.is_none() && glyph_run.is_none()
            && pixels.is_none() && pixels_fit.is_none() && pixels_wrap.is_none()
            && pixels_tint.is_none() && web_image.is_none()
            && *image_filter == crate::ImageFilter::Linear && image_menu.is_none()
            && effect.is_none() && shader.is_none() && *backdrop_blur == 0.0
            && backdrop_color_matrix.is_none() && hover_within.is_none() && group_fill.is_none()
            && group_border.is_none() && hover_share.is_none() && group_focus.is_none()
            && group_motion.is_none() && cache_key.is_none() && scale_motion.is_none()
            && text_color_motion.is_none()
            && rotate_motion.is_none() && rotate_y_motion.is_none() && rotate_x_motion.is_none()
            && child_exit.is_none() && child_exit_motion.is_none()
            && child_exit_opacity_motion.is_none() && !*keep_own_exit && *enter_delay == 0.0 && *exit_delay == 0.0
            && *flight_fit == FlightFit::Cover && !*flight_in_place && launch_fill.is_none()
            && !*hold_landing && row_face.is_none() && adaptive_stream.is_none()
            && press_color.is_none() && hover_border.is_none() && press_border.is_none()
            && *brightness == 1.0 && hover_brightness.is_none() && press_brightness.is_none()
            && hover_scale.is_none() && group_scale.is_none() && hover_radius.is_none()
            && group_radius.is_none() && brightness_motion.is_none() && color_matrix.is_none()
            && ignores_invert_colors.is_none()
            && font_smoothing.is_none()
            && *blend_mode == crate::blend_mode::BlendMode::Normal
            && *layer_filter == crate::LayerFilter::Linear && !*layer_mips && !*layer_isolated
            && paint_contain.is_none() && !*motion_snaps && !*reflow_motion && !*glide_wrap
            && reflow_turn.is_none() && !*hairline && growth_card.is_none() && *paint_alpha == 1.0
            && *blur == 0.0 && *rotate == 0.0 && *rotate_y == 0.0 && *rotate_x == 0.0
            && *perspective == 0.0 && perspective_origin.is_none() && *slant == 0.0 && affine.is_none() && transform_3d.is_none()
            && mask.is_none() && motion_blur.is_none() && render_effect.is_none() && *mark == 0
            && *screen_units == crate::el::ScreenUnitOverride::INHERIT && !*screen_box
            && !*no_occlude;
        (ok, clip_corners.is_some())
    }
    /// Retained heap bytes owned by this `VisualRareExtra` box (excluding the enclosing `Rc`
    /// header).
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let border_linear_bytes = self.border_linear.as_ref().map_or(0, |r| {
            std::mem::size_of::<RadialGradient>()
                .saturating_add(r.stops.len().saturating_mul(std::mem::size_of::<(f32, Color)>()))
        });
        let mask_bytes = self.mask.as_ref().map_or(0, |m| {
            std::mem::size_of::<LinearMask>()
                .saturating_add(m.stops.len().saturating_mul(std::mem::size_of::<(f32, f32)>()))
        });
        let shape_bytes = self.shape.as_ref().map_or(0, |s| {
            rc_hdr
                .saturating_add(std::mem::size_of::<Shape>())
                .saturating_add(s.retained_bytes())
        });
        let builder_bytes = self
            .shape_builder
            .as_ref()
            .map_or(0, |sb| rc_hdr.saturating_add(sb.retained_bytes()));
        let grid_bytes = self
            .grid
            .as_ref()
            .map_or(0, |g| rc_hdr.saturating_add(g.retained_bytes()));
        std::mem::size_of::<Self>()
            .saturating_add(vec_cap_bytes(&self.cutouts))
            .saturating_add(opt_box_bytes(&self.blur_motion))
            .saturating_add(opt_box_bytes(&self.offset_motion))
            .saturating_add(border_linear_bytes)
            .saturating_add(shape_bytes)
            .saturating_add(builder_bytes)
            .saturating_add(grid_bytes)
            .saturating_add(opt_box_bytes(&self.dot_cycle))
            .saturating_add(opt_box_bytes(&self.glyph_run))
            .saturating_add(opt_box_bytes(&self.reflow_turn))
            .saturating_add(opt_box_bytes(&self.scale_motion))
            .saturating_add(opt_box_bytes(&self.text_color_motion))
            .saturating_add(opt_box_bytes(&self.rotate_motion))
            .saturating_add(opt_box_bytes(&self.rotate_y_motion))
            .saturating_add(opt_box_bytes(&self.rotate_x_motion))
            .saturating_add(opt_box_bytes(&self.child_exit))
            .saturating_add(opt_box_bytes(&self.child_exit_motion))
            .saturating_add(opt_box_bytes(&self.child_exit_opacity_motion))
            .saturating_add(opt_box_bytes(&self.brightness_motion))
            .saturating_add(opt_box_bytes(&self.backdrop_color_matrix))
            .saturating_add(opt_box_bytes(&self.color_matrix))
            .saturating_add(opt_box_bytes(&self.affine))
            .saturating_add(opt_box_bytes(&self.transform_3d))
            .saturating_add(mask_bytes)
            .saturating_add(opt_box_bytes(&self.motion_blur))
            .saturating_add(self.render_effect.as_ref().map_or(0, |re| {
                std::mem::size_of::<rune_paint::RenderEffectChain>()
                    .saturating_add(re.retained_bytes())
            }))
    }
}
