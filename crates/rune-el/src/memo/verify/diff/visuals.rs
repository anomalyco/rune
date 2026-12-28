//! Semantic comparison and first-differing field details for [`VisualCold`], [`VisualRare`], and
//! [`VisualRareExtra`].

use std::rc::Rc;
use std::sync::Arc;

use crate::cold::Cold;
use crate::el::{VisualCold, VisualRare, VisualRareExtra};

use super::{field_opt_changed, field_opt_dbg, field_opt_dbg_redacted, opt_rc_eq};

macro_rules! cmp_opt_rc_eq {
    ($a:expr, $b:expr, $name:literal) => {{
        let same = match (&$a, $b) {
            (None, None) => true,
            (Some(x), Some(y)) => Rc::ptr_eq(x, y) || **x == **y,
            _ => false,
        };
        if !same {
            return Some(field_opt_dbg($name, &$a, $b));
        }
    }};
}

pub(super) fn diff_visual_cold(
    a: &VisualCold,
    b: &VisualCold,
    is_secure: bool,
) -> Option<String> {
    let VisualCold {
        rare,
        icon,
        clip,
        hover_fill,
        press_fill,
        group_opacity,
        clip_radius,
        clip_axes,
        clip_in_scroll,
        clip_fade_while_moving,
        clip_to_content,
        icon_inked,
        icon_one_color,
        hover_alone,
        mirror_rtl,
    } = b;
    cmp_opt_eq!(a.clip, clip, "clip");
    cmp_eq!(a.clip_axes, clip_axes, "clip_axes");
    cmp_opt_f32!(a.clip_radius, clip_radius, "clip_radius");
    cmp_eq!(a.clip_in_scroll, clip_in_scroll, "clip_in_scroll");
    cmp_eq!(a.clip_fade_while_moving, clip_fade_while_moving, "clip_fade_while_moving");
    cmp_eq!(a.clip_to_content, clip_to_content, "clip_to_content");
    let same_icon = match (&a.icon, icon) {
        (None, None) => true,
        (Some((ia, ca)), Some((ib, cb))) => ia.same_identity(ib) && ca == cb,
        _ => false,
    };
    if !same_icon {
        return Some(field_opt_dbg_redacted("icon", &a.icon, icon, is_secure));
    }
    cmp_eq!(a.icon_inked, icon_inked, "icon_inked");
    cmp_eq!(a.icon_one_color, icon_one_color, "icon_one_color");
    cmp_opt_eq!(a.group_opacity, group_opacity, "group_opacity");
    cmp_opt_eq!(a.hover_fill, hover_fill, "hover_fill");
    cmp_opt_eq!(a.press_fill, press_fill, "press_fill");
    cmp_eq!(a.hover_alone, hover_alone, "hover_alone");
    cmp_eq!(a.mirror_rtl, mirror_rtl, "mirror_rtl");
    if Cold::ptr_eq(&a.rare, rare) {
        None
    } else {
        diff_visual_rare(&a.rare, rare, is_secure)
    }
}

fn diff_visual_rare(a: &VisualRare, b: &VisualRare, is_secure: bool) -> Option<String> {
    let VisualRare {
        extra,
        shadows,
        hover_motion,
        press_motion,
        gradient,
        radial,
        border_sides,
        group_color,
        origin,
        offset,
        layer_opacity,
        icon_turn,
        alpha_cast,
        motion_intent,
        paint_order,
        hover_motion_default,
        border_layout,
        shadow_outside,
        hover_pointer_only,
        no_offset_snap,
        instant_motion,
    } = b;
    cmp_opt_eq!(a.border_sides, border_sides, "border_sides");
    cmp_eq!(a.border_layout, border_layout, "border_layout");
    cmp_eq!(a.shadows, shadows, "shadows");
    cmp_eq!(a.alpha_cast, alpha_cast, "alpha_cast");
    cmp_eq!(a.shadow_outside, shadow_outside, "shadow_outside");
    cmp_opt_box!(a.radial, radial, "radial");
    cmp_opt_rc_eq!(a.hover_motion, hover_motion, "hover_motion");
    cmp_eq!(a.hover_motion_default, hover_motion_default, "hover_motion_default");
    cmp_opt_rc_eq!(a.press_motion, press_motion, "press_motion");
    cmp_opt_eq!(a.group_color, group_color, "group_color");
    cmp_eq!(a.hover_pointer_only, hover_pointer_only, "hover_pointer_only");
    cmp_opt_rc_eq!(a.gradient, gradient, "gradient");
    cmp_opt_eq!(a.origin, origin, "origin");
    cmp_eq!(a.motion_intent, motion_intent, "motion_intent");
    cmp_eq!(a.instant_motion, instant_motion, "instant_motion");
    cmp_eq!(a.no_offset_snap, no_offset_snap, "no_offset_snap");
    cmp_eq!(a.offset, offset, "offset");
    cmp_f32!(a.layer_opacity, layer_opacity, "layer_opacity");
    cmp_f32!(a.icon_turn, icon_turn, "icon_turn");
    cmp_eq!(a.paint_order, paint_order, "paint_order");
    if Cold::ptr_eq(&a.extra, extra) {
        None
    } else {
        diff_visual_rare_extra(&a.extra, extra, is_secure)
    }
}

fn diff_visual_rare_extra(
    a: &VisualRareExtra,
    b: &VisualRareExtra,
    is_secure: bool,
) -> Option<String> {
    let VisualRareExtra {
        #[cfg(feature = "media")]
        surface,
        surface_place,
        border_bottom,
        border_linear,
        border_dash,
        border_dash_phase,
        blur_motion,
        clip_corners,
        cutouts,
        icon_stroke_scale,
        icon_anim_rate,
        icon_playback,
        offset_motion,
        outline,
        shape,
        shape_builder,
        grid,
        grid_caret_color,
        grid_color,
        dot_cycle,
        glyph_run,
        pixels,
        pixels_fit,
        pixels_wrap,
        pixels_tint,
        web_image,
        image_filter,
        image_menu,
        effect,
        shader,
        backdrop_blur,
        backdrop_color_matrix,
        hover_within,
        group_fill,
        group_border,
        hover_share,
        group_focus,
        group_motion,
        cache_key,
        scale_motion,
        text_color_motion,
        rotate_motion,
        rotate_y_motion,
        rotate_x_motion,
        child_exit,
        child_exit_motion,
        child_exit_opacity_motion,
        keep_own_exit,
        enter_delay,
        exit_delay,
        flight_fit,
        flight_in_place,
        launch_fill,
        hold_landing,
        row_face,
        adaptive_stream,
        press_color,
        hover_border,
        press_border,
        brightness,
        hover_brightness,
        press_brightness,
        hover_scale,
        group_scale,
        hover_radius,
        group_radius,
        brightness_motion,
        color_matrix,
        ignores_invert_colors,
        font_smoothing,
        blend_mode,
        layer_filter,
        layer_mips,
        layer_isolated,
        paint_contain,
        motion_snaps,
        reflow_motion,
        reflow_turn,
        glide_wrap,
        hairline,
        growth_card,
        paint_alpha,
        blur,
        rotate,
        rotate_y,
        rotate_x,
        perspective,
        perspective_origin,
        slant,
        affine,
        transform_3d,
        mask,
        motion_blur,
        render_effect,
        mark,
        screen_units,
        screen_box,
        no_occlude,
    } = b;
    #[cfg(feature = "media")]
    {
        let same_surface = match (&a.surface, surface) {
            (None, None) => true,
            (Some((sa, fa)), Some((sb, fb))) => sa.key() == sb.key() && fa == fb,
            _ => false,
        };
        if !same_surface {
            return Some(field_opt_changed("surface", a.surface.is_some(), surface.is_some()));
        }
    }
    cmp_eq!(a.surface_place, surface_place, "surface_place");
    cmp_opt_eq!(a.border_bottom, border_bottom, "border_bottom");
    cmp_opt_box!(a.border_linear, border_linear, "border_linear");
    cmp_opt_eq!(a.border_dash, border_dash, "border_dash");
    cmp_f32!(a.border_dash_phase, border_dash_phase, "border_dash_phase");
    cmp_opt_box!(a.blur_motion, blur_motion, "blur_motion");
    cmp_opt_eq!(a.clip_corners, clip_corners, "clip_corners");
    cmp_eq!(a.cutouts, cutouts, "cutouts");
    cmp_f32!(a.icon_stroke_scale, icon_stroke_scale, "icon_stroke_scale");
    cmp_eq!(a.icon_anim_rate, icon_anim_rate, "icon_anim_rate");
    cmp_eq!(a.icon_playback, icon_playback, "icon_playback");
    cmp_opt_box!(a.offset_motion, offset_motion, "offset_motion");
    cmp_opt_eq!(a.outline, outline, "outline");
    if a.shape != *shape {
        return Some(field_opt_changed("shape", a.shape.is_some(), shape.is_some()));
    }
    if a.shape_builder.is_some() != shape_builder.is_some() {
        return Some(field_opt_changed(
            "shape_builder",
            a.shape_builder.is_some(),
            shape_builder.is_some(),
        ));
    }
    if !same_grid(&a.grid, grid) {
        return Some(field_opt_changed("grid", a.grid.is_some(), grid.is_some()));
    }
    cmp_opt_eq!(a.grid_caret_color, grid_caret_color, "grid_caret_color");
    cmp_opt_eq!(a.grid_color, grid_color, "grid_color");
    cmp_opt_box!(a.dot_cycle, dot_cycle, "dot_cycle");
    cmp_opt_box!(a.glyph_run, glyph_run, "glyph_run");
    let same_pixels = match (&a.pixels, pixels) {
        (None, None) => true,
        (Some(pa), Some(pb)) => Arc::ptr_eq(&pa.source, &pb.source),
        _ => false,
    };
    if !same_pixels {
        return Some(field_opt_changed("pixels", a.pixels.is_some(), pixels.is_some()));
    }
    cmp_opt_eq!(a.pixels_fit, pixels_fit, "pixels_fit");
    cmp_opt_eq!(a.pixels_wrap, pixels_wrap, "pixels_wrap");
    cmp_opt_eq!(a.pixels_tint, pixels_tint, "pixels_tint");
    if a.web_image != *web_image {
        return Some(if is_secure {
            "web_image [redacted] -> [redacted]".to_owned()
        } else {
            field_opt_dbg("web_image", &a.web_image, web_image)
        });
    }
    cmp_eq!(a.image_filter, image_filter, "image_filter");
    if a.image_menu.is_some() != image_menu.is_some() {
        return Some(field_opt_changed("image_menu", a.image_menu.is_some(), image_menu.is_some()));
    }
    cmp_opt_eq!(a.effect, effect, "effect");
    if !(opt_rc_eq(&a.shader, shader) || a.shader == *shader) {
        return Some(field_opt_changed("shader", a.shader.is_some(), shader.is_some()));
    }
    cmp_f32!(a.backdrop_blur, backdrop_blur, "backdrop_blur");
    cmp_opt_box!(a.backdrop_color_matrix, backdrop_color_matrix, "backdrop_color_matrix");
    cmp_opt_rc_eq!(a.hover_within, hover_within, "hover_within");
    cmp_opt_eq!(a.group_fill, group_fill, "group_fill");
    cmp_opt_eq!(a.group_border, group_border, "group_border");
    cmp_opt_str!(a.hover_share, hover_share, "hover_share", is_secure);
    cmp_opt_str!(a.group_focus, group_focus, "group_focus", is_secure);
    cmp_opt_rc_eq!(a.group_motion, group_motion, "group_motion");
    cmp_opt_eq!(a.cache_key, cache_key, "cache_key", is_secure);
    cmp_opt_box!(a.scale_motion, scale_motion, "scale_motion");
    cmp_opt_box!(a.text_color_motion, text_color_motion, "text_color_motion");
    cmp_opt_box!(a.rotate_motion, rotate_motion, "rotate_motion");
    cmp_opt_box!(a.rotate_y_motion, rotate_y_motion, "rotate_y_motion");
    cmp_opt_box!(a.rotate_x_motion, rotate_x_motion, "rotate_x_motion");
    cmp_opt_box!(a.child_exit, child_exit, "child_exit");
    cmp_opt_box!(a.child_exit_motion, child_exit_motion, "child_exit_motion");
    cmp_opt_box!(
        a.child_exit_opacity_motion,
        child_exit_opacity_motion,
        "child_exit_opacity_motion"
    );
    cmp_eq!(a.keep_own_exit, keep_own_exit, "keep_own_exit");
    cmp_f32!(a.enter_delay, enter_delay, "enter_delay");
    cmp_f32!(a.exit_delay, exit_delay, "exit_delay");
    cmp_eq!(a.flight_fit, flight_fit, "flight_fit");
    cmp_eq!(a.flight_in_place, flight_in_place, "flight_in_place");
    cmp_opt_eq!(a.launch_fill, launch_fill, "launch_fill");
    cmp_eq!(a.hold_landing, hold_landing, "hold_landing");
    cmp_opt_str!(a.row_face, row_face, "row_face", is_secure);
    cmp_opt_f32!(a.adaptive_stream, adaptive_stream, "adaptive_stream");
    cmp_opt_eq!(a.press_color, press_color, "press_color");
    cmp_opt_eq!(a.hover_border, hover_border, "hover_border");
    cmp_opt_eq!(a.press_border, press_border, "press_border");
    cmp_f32!(a.brightness, brightness, "brightness");
    cmp_opt_f32!(a.hover_brightness, hover_brightness, "hover_brightness");
    cmp_opt_f32!(a.press_brightness, press_brightness, "press_brightness");
    cmp_opt_f32!(a.hover_scale, hover_scale, "hover_scale");
    cmp_opt_f32!(a.group_scale, group_scale, "group_scale");
    cmp_opt_f32!(a.hover_radius, hover_radius, "hover_radius");
    cmp_opt_f32!(a.group_radius, group_radius, "group_radius");
    cmp_opt_box!(a.brightness_motion, brightness_motion, "brightness_motion");
    cmp_opt_box!(a.color_matrix, color_matrix, "color_matrix");
    cmp_opt_eq!(a.ignores_invert_colors, ignores_invert_colors, "ignores_invert_colors");
    cmp_opt_eq!(a.font_smoothing, font_smoothing, "font_smoothing");
    cmp_eq!(a.blend_mode, blend_mode, "blend_mode");
    cmp_eq!(a.layer_filter, layer_filter, "layer_filter");
    cmp_eq!(a.layer_mips, layer_mips, "layer_mips");
    cmp_eq!(a.layer_isolated, layer_isolated, "layer_isolated");
    cmp_opt_eq!(a.paint_contain, paint_contain, "paint_contain");
    cmp_eq!(a.motion_snaps, motion_snaps, "motion_snaps");
    cmp_eq!(a.reflow_motion, reflow_motion, "reflow_motion");
    cmp_opt_box!(a.reflow_turn, reflow_turn, "reflow_turn");
    cmp_eq!(a.glide_wrap, glide_wrap, "glide_wrap");
    cmp_eq!(a.hairline, hairline, "hairline");
    cmp_opt_eq!(a.growth_card, growth_card, "growth_card");
    cmp_f32!(a.paint_alpha, paint_alpha, "paint_alpha");
    cmp_f32!(a.blur, blur, "blur");
    cmp_f32!(a.rotate, rotate, "rotate");
    cmp_f32!(a.rotate_y, rotate_y, "rotate_y");
    cmp_f32!(a.rotate_x, rotate_x, "rotate_x");
    cmp_f32!(a.perspective, perspective, "perspective");
    cmp_opt_eq!(a.perspective_origin, perspective_origin, "perspective_origin");
    cmp_f32!(a.slant, slant, "slant");
    cmp_opt_box!(a.affine, affine, "affine");
    cmp_opt_box!(a.transform_3d, transform_3d, "transform_3d");
    cmp_opt_box!(a.mask, mask, "mask");
    cmp_opt_box!(a.motion_blur, motion_blur, "motion_blur");
    cmp_opt_box!(a.render_effect, render_effect, "render_effect");
    cmp_eq!(a.mark, mark, "mark");
    cmp_eq!(a.screen_units, screen_units, "screen_units");
    cmp_eq!(a.screen_box, screen_box, "screen_box");
    cmp_eq!(a.no_occlude, no_occlude, "no_occlude");
    None
}

fn same_grid(a: &Option<Rc<crate::el::grid::Grid>>, b: &Option<Rc<crate::el::grid::Grid>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            Rc::ptr_eq(x, y)
                || (x.cols == y.cols
                    && x.cell == y.cell
                    && x.caret == y.caret
                    && x.rows.len() == y.rows.len()
                    && x.rows.iter().zip(&y.rows).all(|(p, q)| {
                        Rc::ptr_eq(p, q)
                            || (p.wraps == q.wraps
                                && p.wrap_spacer == q.wrap_spacer
                                && p.byte_order == q.byte_order
                                && p.line.content == q.line.content
                                && p.line.color == q.line.color
                                && p.line.inked() == q.line.inked()
                                && p.line.cold.text_decorations == q.line.cold.text_decorations
                                && p.line.cold.links.len() == q.line.cold.links.len()
                                && p.cells.len() == q.cells.len()
                                && p.line.cold.grid_cell_extras == q.line.cold.grid_cell_extras
                                && p.fills.len() == q.fills.len())
                    }))
        }
        _ => false,
    }
}
