//! Out-of-line [`Clone`] implementations for [`VisualCold`], [`VisualRare`], and
//! [`VisualRareExtra`].
//!
//! Keeping these behind `#[inline(never)]` avoids duplicating multi-field clone bodies across
//! downstream codegen units while preserving exact field-by-field copy-on-write semantics.

use super::{VisualCold, VisualRare, VisualRareExtra};

impl Clone for VisualCold {
    #[inline(never)]
    fn clone(&self) -> Self {
        Self {
            rare: self.rare.clone(),
            icon: self.icon.clone(),
            clip: self.clip,
            hover_fill: self.hover_fill,
            press_fill: self.press_fill,
            group_opacity: self.group_opacity,
            clip_radius: self.clip_radius,
            clip_axes: self.clip_axes,
            clip_in_scroll: self.clip_in_scroll,
            clip_fade_while_moving: self.clip_fade_while_moving,
            clip_to_content: self.clip_to_content,
            icon_inked: self.icon_inked,
            icon_one_color: self.icon_one_color,
            hover_alone: self.hover_alone,
            mirror_rtl: self.mirror_rtl,
        }
    }
}

impl Clone for VisualRare {
    #[inline(never)]
    fn clone(&self) -> Self {
        Self {
            extra: self.extra.clone(),
            shadows: self.shadows.clone(),
            hover_motion: self.hover_motion.clone(),
            press_motion: self.press_motion.clone(),
            gradient: self.gradient.clone(),
            radial: self.radial.clone(),
            border_sides: self.border_sides,
            group_color: self.group_color,
            origin: self.origin,
            offset: self.offset,
            layer_opacity: self.layer_opacity,
            icon_turn: self.icon_turn,
            alpha_cast: self.alpha_cast,
            motion_intent: self.motion_intent,
            paint_order: self.paint_order,
            hover_motion_default: self.hover_motion_default,
            border_layout: self.border_layout,
            shadow_outside: self.shadow_outside,
            hover_pointer_only: self.hover_pointer_only,
            no_offset_snap: self.no_offset_snap,
            instant_motion: self.instant_motion,
        }
    }
}

impl Clone for VisualRareExtra {
    #[inline(never)]
    fn clone(&self) -> Self {
        Self {
            #[cfg(feature = "media")]
            surface: self.surface.clone(),
            surface_place: self.surface_place,
            border_bottom: self.border_bottom,
            border_linear: self.border_linear.clone(),
            border_dash: self.border_dash,
            border_dash_phase: self.border_dash_phase,
            blur_motion: self.blur_motion.clone(),
            clip_corners: self.clip_corners,
            cutouts: self.cutouts.clone(),
            icon_stroke_scale: self.icon_stroke_scale,
            icon_anim_rate: self.icon_anim_rate,
            icon_playback: self.icon_playback,
            offset_motion: self.offset_motion.clone(),
            outline: self.outline,
            shape: self.shape.clone(),
            shape_builder: self.shape_builder.clone(),
            grid: self.grid.clone(),
            grid_caret_color: self.grid_caret_color,
            grid_color: self.grid_color,
            dot_cycle: self.dot_cycle.clone(),
            pixels: self.pixels.clone(),
            pixels_fit: self.pixels_fit,
            pixels_wrap: self.pixels_wrap,
            pixels_tint: self.pixels_tint,
            web_image: self.web_image.clone(),
            image_filter: self.image_filter,
            image_menu: self.image_menu.clone(),
            effect: self.effect,
            shader: self.shader.clone(),
            backdrop_blur: self.backdrop_blur,
            backdrop_color_matrix: self.backdrop_color_matrix.clone(),
            hover_within: self.hover_within.clone(),
            group_fill: self.group_fill,
            group_border: self.group_border,
            hover_share: self.hover_share.clone(),
            group_focus: self.group_focus.clone(),
            group_motion: self.group_motion.clone(),
            cache_key: self.cache_key,
            scale_motion: self.scale_motion.clone(),
            text_color_motion: self.text_color_motion.clone(),
            rotate_motion: self.rotate_motion.clone(),
            rotate_y_motion: self.rotate_y_motion.clone(),
            rotate_x_motion: self.rotate_x_motion.clone(),
            child_exit: self.child_exit.clone(),
            child_exit_motion: self.child_exit_motion.clone(),
            child_exit_opacity_motion: self.child_exit_opacity_motion.clone(),
            keep_own_exit: self.keep_own_exit,
            enter_delay: self.enter_delay,
            exit_delay: self.exit_delay,
            flight_fit: self.flight_fit,
            flight_in_place: self.flight_in_place,
            launch_fill: self.launch_fill,
            hold_landing: self.hold_landing,
            row_face: self.row_face,
            adaptive_stream: self.adaptive_stream,
            press_color: self.press_color,
            hover_border: self.hover_border,
            press_border: self.press_border,
            brightness: self.brightness,
            hover_brightness: self.hover_brightness,
            press_brightness: self.press_brightness,
            hover_scale: self.hover_scale,
            group_scale: self.group_scale,
            hover_radius: self.hover_radius,
            group_radius: self.group_radius,
            brightness_motion: self.brightness_motion.clone(),
            color_matrix: self.color_matrix.clone(),
            ignores_invert_colors: self.ignores_invert_colors,
            font_smoothing: self.font_smoothing,
            blend_mode: self.blend_mode,
            layer_filter: self.layer_filter,
            layer_mips: self.layer_mips,
            layer_isolated: self.layer_isolated,
            paint_contain: self.paint_contain,
            motion_snaps: self.motion_snaps,
            reflow_motion: self.reflow_motion,
            glide_wrap: self.glide_wrap,
            reflow_turn: self.reflow_turn.clone(),
            hairline: self.hairline,
            growth_card: self.growth_card,
            paint_alpha: self.paint_alpha,
            blur: self.blur,
            rotate: self.rotate,
            rotate_y: self.rotate_y,
            rotate_x: self.rotate_x,
            perspective: self.perspective,
            perspective_origin: self.perspective_origin,
            slant: self.slant,
            affine: self.affine.clone(),
            transform_3d: self.transform_3d.clone(),
            mask: self.mask.clone(),
            motion_blur: self.motion_blur.clone(),
            mark: self.mark,
            screen_units: self.screen_units,
            screen_box: self.screen_box,
            no_occlude: self.no_occlude,
        }
    }
}
