//! Semantic structural diff between a reused [`memo`](crate::memo) subtree and a freshly built
//! verification probe, ignoring non-semantic closure pointer identity and prekeyed text caches.

use std::rc::Rc;
use std::sync::Arc;

use crate::El;
use crate::cold::{Cold, SharedBox};
use crate::el::{
    ElColdSlot, ElFlags, ElPortalCold, TextFlags, TextSpec, Visual, VisualCold, VisualColdSlot,
};

#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)] pub struct MemoDiff {
    pub path: String,
    #[doc(hidden)] pub kind: &'static str,
    pub detail: Option<String>,
}

#[inline]
fn f32_eq(a: f32, b: f32) -> bool {
    a == b || (a.is_nan() && b.is_nan())
}

#[inline]
fn opt_f32_eq(a: Option<f32>, b: Option<f32>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => f32_eq(x, y),
        _ => false,
    }
}

#[inline]
fn opt_box_eq<T: PartialEq>(a: &Option<Box<T>>, b: &Option<Box<T>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => **x == **y,
        _ => false,
    }
}

#[inline]
fn opt_rc_eq<T: ?Sized>(a: &Option<Rc<T>>, b: &Option<Rc<T>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => Rc::ptr_eq(x, y),
        _ => false,
    }
}

fn snippet(s: &str) -> String {
    const MAX: usize = 48;
    match s.char_indices().nth(MAX) {
        Some((at, _)) => format!("{:?}", [&s[..at], "…"].concat()),
        None => format!("{s:?}"),
    }
}

fn diff(path: &str, kind: &'static str, detail: Option<String>) -> MemoDiff {
    MemoDiff {
        path: path.to_owned(),
        kind,
        detail,
    }
}

#[doc(hidden)] pub fn diff_el(reused: &El, fresh: &El) -> Option<MemoDiff> {
    let root_path = match reused.key.as_deref().or_else(|| fresh.key.as_deref()) {
        Some(k) => ["/", k].concat(),
        None => "/#0".to_owned(),
    };
    diff_el_at(reused, fresh, &root_path)
}

fn diff_el_at(a: &El, b: &El, path: &str) -> Option<MemoDiff> {
    if a.key.as_deref() != b.key.as_deref() {
        return Some(diff(
            path,
            "key",
            Some(format!("{:?} -> {:?}", a.key.as_deref(), b.key.as_deref())),
        ));
    }
    if a.role_name() != b.role_name() || a.explicit_group() != b.explicit_group() {
        return Some(diff(
            path,
            "role",
            Some(format!("{:?} -> {:?}", a.role_name(), b.role_name())),
        ));
    }
    let ignored_flags = ElFlags::HAS_VIRTUAL | ElFlags::HAS_PORTAL | ElFlags::HAS_RETAINED | ElFlags::MEMO_EXTENDED | ElFlags::VIRTUAL_MOUNT;
    let (mut fa, mut fb) = (a.flags, b.flags);
    fa.set(ignored_flags, false);
    fb.set(ignored_flags, false);
    if fa != fb {
        return Some(diff(path, "flags", None));
    }
    if a.vis_flags != b.vis_flags {
        return Some(diff(path, "visual flags", None));
    }
    if !f32_eq(a.scale, b.scale) {
        return Some(diff(
            path,
            "scale",
            Some(format!("{} -> {}", a.scale, b.scale)),
        ));
    }
    if a.style != b.style {
        return Some(diff(path, "style", None));
    }
    if let Some(d) = diff_visual(&a.vis, &b.vis, path) {
        return Some(d);
    }
    if let Some(d) = diff_text(a, b, path) {
        return Some(d);
    }
    if !ElColdSlot::cold_ptr_eq(&a.cold, &b.cold)
        && let Some(d) = diff_el_cold(a, b, path)
    {
        return Some(d);
    }
    if !Cold::ptr_eq(&a.handlers, &b.handlers)
        && let Some(d) = diff_handlers(&a.handlers, &b.handlers, path)
    {
        return Some(d);
    }

    let mut ca = a.all_children();
    let mut cb = b.all_children();
    let mut idx = 0usize;
    loop {
        match (ca.next(), cb.next()) {
            (None, None) => return None,
            (Some(ea), Some(eb)) => {
                let child_path = match ea.key.as_deref().or_else(|| eb.key.as_deref()) {
                    Some(k) => [path, "/", k].concat(),
                    None => format!("{path}/#{idx}"),
                };
                if let Some(d) = diff_el_at(ea, eb, &child_path) {
                    return Some(d);
                }
                idx += 1;
            }
            (Some(ea), None) => {
                let a_len = idx + 1 + ca.count();
                let extra = ea
                    .key
                    .as_deref()
                    .map_or_else(|| format!("#{idx}"), str::to_owned);
                return Some(diff(
                    path,
                    "children",
                    Some(format!("{a_len} -> {idx} (removed {extra})")),
                ));
            }
            (None, Some(eb)) => {
                let b_len = idx + 1 + cb.count();
                let extra = eb
                    .key
                    .as_deref()
                    .map_or_else(|| format!("#{idx}"), str::to_owned);
                return Some(diff(
                    path,
                    "children",
                    Some(format!("{idx} -> {b_len} (added {extra})")),
                ));
            }
        }
    }
}

fn diff_visual(a: &Visual, b: &Visual, path: &str) -> Option<MemoDiff> {
    if a.fill != b.fill {
        return Some(diff(path, "fill", None));
    }
    if a.radii()
        .into_iter()
        .zip(b.radii())
        .any(|(x, y)| !f32_eq(x, y))
    {
        return Some(diff(path, "radius", None));
    }
    if !f32_eq(a.opacity, b.opacity) {
        return Some(diff(
            path,
            "opacity",
            Some(format!("{:.3} -> {:.3}", a.opacity, b.opacity)),
        ));
    }
    if !VisualColdSlot::extra_ptr_eq(&a.cold, &b.cold) {
        if *a.box_paint() != *b.box_paint() {
            return Some(diff(path, "box paint", None));
        }
        if !VisualColdSlot::cold_ptr_eq(&a.cold, &b.cold)
            && !same_visual_cold_semantic(&a.cold, &b.cold)
        {
            return Some(diff(path, "visuals", None));
        }
    }
    None
}

fn same_visual_cold_semantic(a: &VisualCold, b: &VisualCold) -> bool {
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
    a.clip == *clip
        && a.clip_axes == *clip_axes
        && opt_f32_eq(a.clip_radius, *clip_radius)
        && a.clip_in_scroll == *clip_in_scroll
        && a.clip_fade_while_moving == *clip_fade_while_moving
        && a.clip_to_content == *clip_to_content
        && match (&a.icon, icon) {
            (None, None) => true,
            (Some((ia, ca)), Some((ib, cb))) => ia.same_identity(ib) && ca == cb,
            _ => false,
        }
        && a.icon_inked == *icon_inked
        && a.icon_one_color == *icon_one_color
        && a.group_opacity == *group_opacity
        && a.hover_fill == *hover_fill
        && a.press_fill == *press_fill
        && a.hover_alone == *hover_alone
        && a.mirror_rtl == *mirror_rtl
        && (crate::cold::Cold::ptr_eq(&a.rare, rare) || same_visual_rare_semantic(&a.rare, rare))
}

fn same_visual_rare_semantic(a: &crate::el::VisualRare, b: &crate::el::VisualRare) -> bool {
    let crate::el::VisualRare {
        #[cfg(feature = "media")]
        surface,
        surface_place,
        border_bottom,
        border_linear,
        border_sides,
        border_layout,
        border_dash,
        border_dash_phase,
        shadows,
        alpha_cast,
        shadow_outside,
        blur_motion,
        clip_corners,
        cutouts,
        icon_stroke_scale,
        icon_anim_rate,
        icon_playback,
        gradient,
        radial,
        outline,
        shape,
        shape_builder,
        grid,
        grid_caret_color,
        grid_color,
        dot_cycle,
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
        hover_motion,
        hover_motion_default,
        hover_within,
        press_motion,
        group_color,
        group_fill,
        group_border,
        hover_share,
        hover_pointer_only,
        group_focus,
        group_motion,
        icon_turn,
        cache_key,
        offset_motion,
        scale_motion,
        origin,
        rotate_motion,
        rotate_y_motion,
        rotate_x_motion,
        child_exit,
        child_exit_motion,
        child_exit_opacity_motion,
        enter_delay,
        exit_delay,
        motion_intent,
        instant_motion,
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
        blend_mode,
        paint_contain,
        motion_snaps,
        reflow_motion,
        reflow_turn,
        glide_wrap,
        hairline,
        no_offset_snap,
        growth_card,
        offset,
        paint_alpha,
        layer_opacity,
        blur,
        rotate,
        rotate_y,
        rotate_x,
        perspective,
        slant,
        affine,
        transform_3d,
        mask,
        motion_blur,
        mark,
        paint_order,
        screen_units,
        screen_box,
        no_occlude,
    } = b;
    ({
        #[cfg(feature = "media")]
        match (&a.surface, surface) {
            (None, None) => true,
            (Some((sa, fa)), Some((sb, fb))) => sa.key() == sb.key() && fa == fb,
            _ => false,
        }
        #[cfg(not(feature = "media"))]
        {
            true
        }
    }) && a.surface_place == *surface_place
        && a.border_bottom == *border_bottom
        && opt_box_eq(&a.border_linear, border_linear)
        && a.border_sides == *border_sides
        && a.border_layout == *border_layout
        && a.border_dash == *border_dash
        && f32_eq(a.border_dash_phase, *border_dash_phase)
        && a.shadows == *shadows
        && a.alpha_cast == *alpha_cast
        && a.shadow_outside == *shadow_outside
        && opt_box_eq(&a.blur_motion, blur_motion)
        && a.clip_corners == *clip_corners
        && a.cutouts == *cutouts
        && f32_eq(a.icon_stroke_scale, *icon_stroke_scale)
        && a.icon_anim_rate == *icon_anim_rate
        && a.icon_playback == *icon_playback
        && opt_box_eq(&a.gradient, gradient)
        && opt_box_eq(&a.radial, radial)
        && a.outline == *outline
        && a.shape == *shape
        && a.shape_builder.is_some() == shape_builder.is_some()
        && match (&a.grid, grid) {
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
        && a.grid_caret_color == *grid_caret_color
        && a.grid_color == *grid_color
        && opt_box_eq(&a.dot_cycle, dot_cycle)
        && match (&a.pixels, pixels) {
            (None, None) => true,
            (Some(pa), Some(pb)) => Arc::ptr_eq(&pa.source, &pb.source),
            _ => false,
        }
        && a.pixels_fit == *pixels_fit
        && a.pixels_wrap == *pixels_wrap
        && a.pixels_tint == *pixels_tint
        && a.web_image == *web_image
        && a.image_filter == *image_filter
        && a.image_menu.is_some() == image_menu.is_some()
        && a.effect == *effect
        && (opt_rc_eq(&a.shader, shader) || a.shader == *shader)
        && f32_eq(a.backdrop_blur, *backdrop_blur)
        && opt_box_eq(&a.backdrop_color_matrix, backdrop_color_matrix)
        && match (&a.hover_motion, hover_motion) {
            (None, None) => true,
            (Some(x), Some(y)) => Rc::ptr_eq(x, y) || **x == **y,
            _ => false,
        }
        && a.hover_motion_default == *hover_motion_default
        && match (&a.hover_within, hover_within) {
            (None, None) => true,
            (Some(x), Some(y)) => Rc::ptr_eq(x, y) || **x == **y,
            _ => false,
        }
        && match (&a.press_motion, press_motion) {
            (None, None) => true,
            (Some(x), Some(y)) => Rc::ptr_eq(x, y) || **x == **y,
            _ => false,
        }
        && a.group_color == *group_color
        && a.group_fill == *group_fill
        && a.group_border == *group_border
        && a.hover_share == *hover_share
        && a.hover_pointer_only == *hover_pointer_only
        && a.group_focus == *group_focus
        && match (&a.group_motion, group_motion) {
            (None, None) => true,
            (Some(x), Some(y)) => Rc::ptr_eq(x, y) || **x == **y,
            _ => false,
        }
        && f32_eq(a.icon_turn, *icon_turn)
        && a.cache_key == *cache_key
        && opt_box_eq(&a.offset_motion, offset_motion)
        && opt_box_eq(&a.scale_motion, scale_motion)
        && a.origin == *origin
        && opt_box_eq(&a.rotate_motion, rotate_motion)
        && opt_box_eq(&a.rotate_y_motion, rotate_y_motion)
        && opt_box_eq(&a.rotate_x_motion, rotate_x_motion)
        && opt_box_eq(&a.child_exit, child_exit)
        && opt_box_eq(&a.child_exit_motion, child_exit_motion)
        && opt_box_eq(&a.child_exit_opacity_motion, child_exit_opacity_motion)
        && f32_eq(a.enter_delay, *enter_delay)
        && f32_eq(a.exit_delay, *exit_delay)
        && a.motion_intent == *motion_intent
        && a.instant_motion == *instant_motion
        && a.flight_fit == *flight_fit
        && a.flight_in_place == *flight_in_place
        && a.launch_fill == *launch_fill
        && a.hold_landing == *hold_landing
        && a.row_face == *row_face
        && opt_f32_eq(a.adaptive_stream, *adaptive_stream)
        && a.press_color == *press_color
        && a.hover_border == *hover_border
        && a.press_border == *press_border
        && f32_eq(a.brightness, *brightness)
        && opt_f32_eq(a.hover_brightness, *hover_brightness)
        && opt_f32_eq(a.press_brightness, *press_brightness)
        && opt_f32_eq(a.hover_scale, *hover_scale)
        && opt_f32_eq(a.group_scale, *group_scale)
        && opt_f32_eq(a.hover_radius, *hover_radius)
        && opt_f32_eq(a.group_radius, *group_radius)
        && opt_box_eq(&a.brightness_motion, brightness_motion)
        && opt_box_eq(&a.color_matrix, color_matrix)
        && a.ignores_invert_colors == *ignores_invert_colors
        && a.blend_mode == *blend_mode
        && a.paint_contain == *paint_contain
        && a.motion_snaps == *motion_snaps && a.reflow_motion == *reflow_motion && opt_box_eq(&a.reflow_turn, reflow_turn)
        && a.glide_wrap == *glide_wrap
        && a.hairline == *hairline
        && a.no_offset_snap == *no_offset_snap
        && a.growth_card == *growth_card
        && a.offset == *offset
        && f32_eq(a.paint_alpha, *paint_alpha)
        && f32_eq(a.layer_opacity, *layer_opacity)
        && f32_eq(a.blur, *blur)
        && f32_eq(a.rotate, *rotate)
        && f32_eq(a.rotate_y, *rotate_y)
        && f32_eq(a.rotate_x, *rotate_x)
        && f32_eq(a.perspective, *perspective)
        && f32_eq(a.slant, *slant)
        && opt_box_eq(&a.affine, affine)
        && opt_box_eq(&a.transform_3d, transform_3d)
        && opt_box_eq(&a.mask, mask)
        && opt_box_eq(&a.motion_blur, motion_blur)
        && a.mark == *mark
        && a.paint_order == *paint_order
        && a.screen_units == *screen_units
        && a.screen_box == *screen_box
        && a.no_occlude == *no_occlude
}

fn is_secure_el(a: &El, b: &El) -> bool {
    a.cold.a11y.secure
        || b.cold.a11y.secure
        || a.text.as_ref().is_some_and(|t| t.redacted)
        || b.text.as_ref().is_some_and(|t| t.redacted)
        || a.cold.input.as_ref().is_some_and(|i| i.edit.is_secure())
        || b.cold.input.as_ref().is_some_and(|i| i.edit.is_secure())
}

fn diff_text(a: &El, b: &El, path: &str) -> Option<MemoDiff> {
    let (ta, tb) = match (&a.text, &b.text) {
        (None, None) => return None,
        (Some(_), None) => return Some(diff(path, "text", Some("present -> none".to_owned()))),
        (None, Some(_)) => return Some(diff(path, "text", Some("none -> present".to_owned()))),
        (Some(ta), Some(tb)) => (ta, tb),
    };
    if SharedBox::ptr_eq(ta, tb) && a.cold.input.is_none() && b.cold.input.is_none() {
        return None;
    }
    let same_live = match (&ta.cold.live, &tb.cold.live) {
        (None, None) => false,
        (Some(la), Some(lb)) => {
            if !Arc::ptr_eq(&la.source, &lb.source) {
                return Some(diff(path, "live text", None));
            }
            true
        }
        _ => return Some(diff(path, "live text", None)),
    };
    if !same_live {
        let ca = ta.display_str(a.cold.input.as_deref());
        let cb = tb.display_str(b.cold.input.as_deref());
        if ca != cb {
            let detail = if is_secure_el(a, b) {
                Some("[redacted] -> [redacted]".to_owned())
            } else {
                Some(format!("{} -> {}", snippet(ca), snippet(cb)))
            };
            return Some(diff(path, "text", detail));
        }
    }
    if ta.style != tb.style {
        return Some(diff(
            path,
            "text style",
            Some(format!(
                "{:.1}pt/{} -> {:.1}pt/{}",
                ta.style.size, ta.style.weight, tb.style.size, tb.style.weight
            )),
        ));
    }
    if ta.color != tb.color {
        return Some(diff(path, "text color", None));
    }
    if ta.spans != tb.spans {
        return Some(diff(path, "text spans", None));
    }
    let ignored_text_flags = TextFlags::SHAPE_KEYED | TextFlags::INPUT_PLAIN_CONTENT;
    let (mut tfa, mut tfb) = (ta.flags, tb.flags);
    tfa.set(ignored_text_flags, false);
    tfb.set(ignored_text_flags, false);
    if tfa != tfb
        || !f32_eq(ta.reveal, tb.reveal)
        || ta.max_lines != tb.max_lines
        || ta.align != tb.align
        || ta.wrap != tb.wrap
        || ta.truncate != tb.truncate
        || ta.truncate_fade != tb.truncate_fade
        || ta.justify != tb.justify
        || ta.selectable != tb.selectable
        || ta.redacted != tb.redacted
        || ta.exact_lines != tb.exact_lines
        || ta.by_line != tb.by_line
        || ta.reveal_unit != tb.reveal_unit
    {
        return Some(diff(path, "text options", None));
    }
    if !Cold::ptr_eq(&ta.cold, &tb.cold) && !same_text_cold(ta, tb) {
        return Some(diff(path, "text extras", None));
    }
    None
}

fn same_text_cold(ta: &TextSpec, tb: &TextSpec) -> bool {
    let (a, b) = (&ta.cold, &tb.cold);
    if a.selection != b.selection
        || a.copy_prefix != b.copy_prefix
        || !f32_eq(a.span_radius, b.span_radius)
        || !f32_eq(a.text_indent, b.text_indent)
        || !f32_eq(a.fade_em, b.fade_em)
        || a.copy_breaks != b.copy_breaks
        || a.align_y != b.align_y
        || a.mono_tab_columns != b.mono_tab_columns
        || a.secure_revealed != b.secure_revealed
        || a.secure_concealed != b.secure_concealed
        || a.lang != b.lang
    {
        return false;
    }
    if Cold::ptr_eq(&a.rare, &b.rare) {
        return true;
    }
    let (ra, rb) = (&*a.rare, &*b.rare);
    ra.live_reflow == rb.live_reflow
        && ra.positioned.is_some() == rb.positioned.is_some()
        && ra.links == rb.links
        && ra.link_cursor == rb.link_cursor
        && ra.helps == rb.helps
        && ra.on_link.is_some() == rb.on_link.is_some()
        && ra.on_link_secondary.is_some() == rb.on_link_secondary.is_some()
        && ra.on_link_hover.is_some() == rb.on_link_hover.is_some()
        && ra.on_link_focus.is_some() == rb.on_link_focus.is_some()
        && ra.on_hover_offset.is_some() == rb.on_hover_offset.is_some()
        && ra.caret == rb.caret
        && ra.caret_style == rb.caret_style
        && ra.selection_style == rb.selection_style
        && ra.uncopied == rb.uncopied
        && ra.rings == rb.rings
        && ra.hanging_indent == rb.hanging_indent
        && ra.line_layouts == rb.line_layouts
        && ra.middle_truncate == rb.middle_truncate
        && opt_box_eq(&ra.middle_truncate_options, &rb.middle_truncate_options)
        && ra.strikes == rb.strikes
        && ra.double_strikes == rb.double_strikes
        && ra.double_underlines == rb.double_underlines
        && ra.overlines == rb.overlines
        && ra.text_decorations == rb.text_decorations
        && ra.span_boxes == rb.span_boxes
        && ra.no_wrap_ranges == rb.no_wrap_ranges
        && ra.case_ranges == rb.case_ranges
        && ra.concealed == rb.concealed
        && ra.replacements == rb.replacements
        && ra.source_uncopied == rb.source_uncopied
        && ra.a11y_replacements == rb.a11y_replacements
        && ra.source_a11y_replacements == rb.source_a11y_replacements
        && ra.span_styles == rb.span_styles
        && ra.font_features == rb.font_features
        && ra.line_height_mode == rb.line_height_mode
        && ra.text_columns == rb.text_columns
        && ra.inline_boxes == rb.inline_boxes
        && ra.inline_anchors == rb.inline_anchors
        && ra.trailing_last_line == rb.trailing_last_line
        && ra.line_widgets == rb.line_widgets
        && ra.highlights == rb.highlights
        && ra.line_fills == rb.line_fills
        && ra.soft_breaks == rb.soft_breaks
        && ra.pills.len() == rb.pills.len()
        && ra.isolates == rb.isolates
        && ra.pill_colors == rb.pill_colors
        && ra.rich_style == rb.rich_style
        && ra.text_stroke == rb.text_stroke
        && ra.text_shadows == rb.text_shadows
        && ra.code_block_style == rb.code_block_style
        && opt_box_eq(&ra.text_gradient, &rb.text_gradient)
        && match (&ra.text_path, &rb.text_path) {
            (None, None) => true,
            (Some(pa), Some(pb)) => pa.eq_bits(pb),
            _ => false,
        }
        && ra.grid_cell_extras == rb.grid_cell_extras
}

fn diff_el_cold(el_a: &El, el_b: &El, path: &str) -> Option<MemoDiff> {
    let (a, b) = (&*el_a.cold, &*el_b.cold);
    if a.label != b.label {
        return Some(diff(
            path,
            "label",
            Some(format!(
                "{:?} -> {:?}",
                a.label.as_deref(),
                b.label.as_deref()
            )),
        ));
    }
    if a.focus.disabled != b.focus.disabled {
        return Some(diff(
            path,
            "disabled",
            Some(format!("{} -> {}", a.focus.disabled, b.focus.disabled)),
        ));
    }
    if a.a11y != b.a11y {
        return Some(diff(path, "a11y", None));
    }
    if !Cold::ptr_eq(&a.focus, &b.focus) && !same_focus_semantic(&a.focus, &b.focus) {
        return Some(diff(path, "focus", None));
    }
    if let Some(d) = diff_input(&a.input, &b.input, is_secure_el(el_a, el_b), path) {
        return Some(d);
    }
    if a.help != b.help
        || a.help_icons != b.help_icons
        || a.help_cut != b.help_cut
        || a.help_cut_target != b.help_cut_target
        || a.help_cut_rest != b.help_cut_rest
        || a.help_side != b.help_side
        || a.help_delay.map(f64::to_bits) != b.help_delay.map(f64::to_bits)
        || a.help_anchor != b.help_anchor
        || a.help_open != b.help_open
    {
        return Some(diff(path, "help", None));
    }
    let (vr_a, vr_b) = (
        a.virtual_rows.as_ref().map(|r| r.count),
        b.virtual_rows.as_ref().map(|r| r.count),
    );
    if vr_a != vr_b {
        return Some(diff(
            path,
            "virtual rows",
            Some(format!("{vr_a:?} -> {vr_b:?}")),
        ));
    }
    if let Some(d) = diff_portal(&a.portal, &b.portal, path) {
        return Some(d);
    }
    if a.live.len() != b.live.len()
        || !a.live.iter().zip(&b.live).all(|(x, y)| {
            Arc::ptr_eq(&x.source, &y.source)
                && x.property == y.property
                && x.enter == y.enter
                && x.leave == y.leave
        })
    {
        return Some(diff(path, "live binding", None));
    }
    if !same_el_cold_other(a, b) {
        return Some(diff(path, "element properties", None));
    }
    None
}

fn diff_portal(
    a: &Option<Box<ElPortalCold>>,
    b: &Option<Box<ElPortalCold>>,
    path: &str,
) -> Option<MemoDiff> {
    match (a, b) {
        (None, None) => None,
        (Some(pa), Some(pb)) => {
            if pa.overlay_target != pb.overlay_target || pa.escape_band != pb.escape_band {
                return Some(diff(path, "portal", None));
            }
            if pa.portals.len() != pb.portals.len() {
                return Some(diff(
                    path,
                    "portal",
                    Some(format!(
                        "{} -> {} entries",
                        pa.portals.len(),
                        pb.portals.len()
                    )),
                ));
            }
            for (i, (ea, eb)) in pa.portals.iter().zip(&pb.portals).enumerate() {
                if ea.target != eb.target {
                    return Some(diff(path, "portal target", None));
                }
                if let Some(d) = diff_el_at(&ea.content, &eb.content, &format!("{path}/portal#{i}"))
                {
                    return Some(d);
                }
            }
            None
        }
        _ => Some(diff(path, "portal", None)),
    }
}

#[path = "diff/handlers.rs"]
mod handlers;
use handlers::{diff_handlers, diff_input, same_el_cold_other, same_focus_semantic};
