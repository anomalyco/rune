//! Semantic structural diff between a reused [`memo`](crate::memo) subtree and a freshly built
//! verification probe, ignoring non-semantic closure pointer identity and prekeyed text caches.

use std::rc::Rc;
use std::sync::Arc;

use crate::El;
use crate::cold::{Cold, SharedBox};
use crate::el::{
    ElCold, ElColdSlot, ElFlags, ElPortalCold, FocusSpec, Handlers, InputSpec, TextFlags,
    TextSpec, Visual, VisualCold, VisualColdSlot,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MemoDiff {
    pub(super) path: String,
    pub(super) kind: &'static str,
    pub(super) detail: Option<String>,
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
    MemoDiff { path: path.to_owned(), kind, detail }
}

pub(super) fn diff_el(reused: &El, fresh: &El) -> Option<MemoDiff> {
    let root_path = match reused.key.as_deref().or_else(|| fresh.key.as_deref()) {
        Some(k) => ["/", k].concat(),
        None => "/#0".to_owned(),
    };
    diff_el_at(reused, fresh, &root_path)
}

fn diff_el_at(a: &El, b: &El, path: &str) -> Option<MemoDiff> {
    if a.key.as_deref() != b.key.as_deref() {
        return Some(diff(path, "key", Some(format!("{:?} -> {:?}", a.key.as_deref(), b.key.as_deref()))));
    }
    if a.role_name() != b.role_name() {
        return Some(diff(path, "role", Some(format!("{:?} -> {:?}", a.role_name(), b.role_name()))));
    }
    let ignored_flags = ElFlags::HAS_VIRTUAL | ElFlags::MEMO_EXTENDED | ElFlags::VIRTUAL_MOUNT;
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
        return Some(diff(path, "scale", Some(format!("{} -> {}", a.scale, b.scale))));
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
                let extra = ea.key.as_deref().map_or_else(|| format!("#{idx}"), str::to_owned);
                return Some(diff(path, "children", Some(format!("{a_len} -> {idx} (removed {extra})"))));
            }
            (None, Some(eb)) => {
                let b_len = idx + 1 + cb.count();
                let extra = eb.key.as_deref().map_or_else(|| format!("#{idx}"), str::to_owned);
                return Some(diff(path, "children", Some(format!("{idx} -> {b_len} (added {extra})"))));
            }
        }
    }
}

fn diff_visual(a: &Visual, b: &Visual, path: &str) -> Option<MemoDiff> {
    if a.fill != b.fill {
        return Some(diff(path, "fill", None));
    }
    if a.radii().into_iter().zip(b.radii()).any(|(x, y)| !f32_eq(x, y)) {
        return Some(diff(path, "radius", None));
    }
    if !f32_eq(a.opacity, b.opacity) {
        return Some(diff(path, "opacity", Some(format!("{:.3} -> {:.3}", a.opacity, b.opacity))));
    }
    if !VisualColdSlot::extra_ptr_eq(&a.cold, &b.cold) {
        if *a.box_paint() != *b.box_paint() {
            return Some(diff(path, "box paint", None));
        }
        if !VisualColdSlot::cold_ptr_eq(&a.cold, &b.cold) && !same_visual_cold_semantic(&a.cold, &b.cold) {
            return Some(diff(path, "visuals", None));
        }
    }
    None
}

fn same_visual_cold_semantic(a: &VisualCold, b: &VisualCold) -> bool {
    let VisualCold {
        rare, icon, clip, hover_fill, press_fill, group_opacity, clip_radius,
        clip_axes, clip_in_scroll, clip_fade_while_moving, clip_to_content,
        icon_inked, icon_one_color, hover_alone, mirror_rtl,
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
        #[cfg(feature = "media")] surface,
        surface_place, border_bottom, border_sides, border_layout, border_dash, border_dash_phase, shadows, alpha_cast, shadow_outside, blur_motion,
        clip_corners, cutouts, icon_stroke_scale, icon_anim_rate, icon_playback, gradient, radial, outline, shape, shape_builder,
        grid, dot_cycle, pixels, pixels_fit, pixels_wrap, pixels_tint, web_image, image_filter, image_menu, effect, shader, backdrop_blur, backdrop_color_matrix, hover_motion, hover_motion_default, hover_within, press_motion,
        group_color, group_fill, group_border, hover_share, hover_pointer_only, group_focus, group_motion, icon_turn, cache_key, offset_motion, scale_motion,
        origin, rotate_motion, rotate_y_motion, rotate_x_motion, child_exit, child_exit_motion, child_exit_opacity_motion, enter_delay, exit_delay, motion_intent, instant_motion, flight_crop, flight_in_place,
        hold_landing, row_face, press_color, hover_border, press_border, brightness, hover_brightness, press_brightness, hover_scale, group_scale, hover_radius, group_radius, brightness_motion, color_matrix, ignores_invert_colors, blend_mode, paint_contain, motion_snaps, hairline, no_offset_snap, growth_card, offset, paint_alpha, layer_opacity, blur, rotate, rotate_y, rotate_x, perspective, slant, affine, transform_3d, mask, motion_blur, mark, paint_order, screen_units, screen_box,
    } = b;
    ({
        #[cfg(feature = "media")]
        match (&a.surface, surface) {
            (None, None) => true,
            (Some((sa, fa)), Some((sb, fb))) => sa.key() == sb.key() && fa == fb,
            _ => false,
        }
        #[cfg(not(feature = "media"))]
        { true }
    }) && a.surface_place == *surface_place && a.border_bottom == *border_bottom && a.border_sides == *border_sides
        && a.border_layout == *border_layout && a.border_dash == *border_dash && f32_eq(a.border_dash_phase, *border_dash_phase)
        && a.shadows == *shadows && a.alpha_cast == *alpha_cast && a.shadow_outside == *shadow_outside && opt_box_eq(&a.blur_motion, blur_motion)
        && a.clip_corners == *clip_corners && a.cutouts == *cutouts
        && f32_eq(a.icon_stroke_scale, *icon_stroke_scale) && a.icon_anim_rate == *icon_anim_rate && a.icon_playback == *icon_playback
        && opt_box_eq(&a.gradient, gradient) && opt_box_eq(&a.radial, radial) && a.outline == *outline
        && a.shape == *shape && a.shape_builder.is_some() == shape_builder.is_some()
        && match (&a.grid, grid) {
            (None, None) => true,
            (Some(x), Some(y)) => {
                Rc::ptr_eq(x, y)
                    || (x.cols == y.cols && x.cell == y.cell && x.caret == y.caret && x.rows.len() == y.rows.len()
                        && x.rows.iter().zip(&y.rows).all(|(p, q)| {
                            Rc::ptr_eq(p, q)
                                || (p.wraps == q.wraps && p.byte_order == q.byte_order
                                    && p.line.content == q.line.content && p.cells.len() == q.cells.len() && p.fills.len() == q.fills.len())
                        }))
            }
            _ => false,
        }
        && opt_box_eq(&a.dot_cycle, dot_cycle)
        && match (&a.pixels, pixels) {
            (None, None) => true,
            (Some(pa), Some(pb)) => Arc::ptr_eq(&pa.source, &pb.source),
            _ => false,
        }
        && a.pixels_fit == *pixels_fit && a.pixels_wrap == *pixels_wrap && a.pixels_tint == *pixels_tint
        && a.web_image == *web_image && a.image_filter == *image_filter && a.image_menu.is_some() == image_menu.is_some()
        && a.effect == *effect && (opt_rc_eq(&a.shader, shader) || a.shader == *shader) && f32_eq(a.backdrop_blur, *backdrop_blur) && opt_box_eq(&a.backdrop_color_matrix, backdrop_color_matrix)
        && match (&a.hover_motion, hover_motion) { (None, None) => true, (Some(x), Some(y)) => Rc::ptr_eq(x, y) || **x == **y, _ => false }
        && a.hover_motion_default == *hover_motion_default
        && match (&a.hover_within, hover_within) { (None, None) => true, (Some(x), Some(y)) => Rc::ptr_eq(x, y) || **x == **y, _ => false }
        && match (&a.press_motion, press_motion) { (None, None) => true, (Some(x), Some(y)) => Rc::ptr_eq(x, y) || **x == **y, _ => false }
        && a.group_color == *group_color && a.group_fill == *group_fill && a.group_border == *group_border
        && a.hover_share == *hover_share && a.hover_pointer_only == *hover_pointer_only && a.group_focus == *group_focus
        && match (&a.group_motion, group_motion) { (None, None) => true, (Some(x), Some(y)) => Rc::ptr_eq(x, y) || **x == **y, _ => false }
        && f32_eq(a.icon_turn, *icon_turn) && a.cache_key == *cache_key
        && opt_box_eq(&a.offset_motion, offset_motion) && opt_box_eq(&a.scale_motion, scale_motion) && a.origin == *origin
        && opt_box_eq(&a.rotate_motion, rotate_motion) && opt_box_eq(&a.rotate_y_motion, rotate_y_motion) && opt_box_eq(&a.rotate_x_motion, rotate_x_motion)
        && opt_box_eq(&a.child_exit, child_exit) && opt_box_eq(&a.child_exit_motion, child_exit_motion)
        && opt_box_eq(&a.child_exit_opacity_motion, child_exit_opacity_motion) && f32_eq(a.enter_delay, *enter_delay) && f32_eq(a.exit_delay, *exit_delay)
        && a.motion_intent == *motion_intent && a.instant_motion == *instant_motion
        && a.flight_crop == *flight_crop && a.flight_in_place == *flight_in_place && a.hold_landing == *hold_landing && a.row_face == *row_face
        && a.press_color == *press_color && a.hover_border == *hover_border && a.press_border == *press_border
        && f32_eq(a.brightness, *brightness) && opt_f32_eq(a.hover_brightness, *hover_brightness) && opt_f32_eq(a.press_brightness, *press_brightness)
        && opt_f32_eq(a.hover_scale, *hover_scale) && opt_f32_eq(a.group_scale, *group_scale)
        && opt_f32_eq(a.hover_radius, *hover_radius) && opt_f32_eq(a.group_radius, *group_radius)
        && opt_box_eq(&a.brightness_motion, brightness_motion) && opt_box_eq(&a.color_matrix, color_matrix) && a.ignores_invert_colors == *ignores_invert_colors && a.blend_mode == *blend_mode
        && a.paint_contain == *paint_contain && a.motion_snaps == *motion_snaps && a.hairline == *hairline && a.no_offset_snap == *no_offset_snap && a.growth_card == *growth_card
        && a.offset == *offset && f32_eq(a.paint_alpha, *paint_alpha) && f32_eq(a.layer_opacity, *layer_opacity) && f32_eq(a.blur, *blur)
        && f32_eq(a.rotate, *rotate) && f32_eq(a.rotate_y, *rotate_y) && f32_eq(a.rotate_x, *rotate_x) && f32_eq(a.perspective, *perspective) && f32_eq(a.slant, *slant)
        && opt_box_eq(&a.affine, affine) && opt_box_eq(&a.transform_3d, transform_3d) && opt_box_eq(&a.mask, mask) && opt_box_eq(&a.motion_blur, motion_blur)
        && a.mark == *mark && a.paint_order == *paint_order && a.screen_units == *screen_units && a.screen_box == *screen_box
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
            Some(format!("{:.1}pt/{} -> {:.1}pt/{}", ta.style.size, ta.style.weight, tb.style.size, tb.style.weight)),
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
    if tfa != tfb || !f32_eq(ta.reveal, tb.reveal) || ta.max_lines != tb.max_lines || ta.align != tb.align
        || ta.wrap != tb.wrap || ta.truncate != tb.truncate || ta.truncate_fade != tb.truncate_fade
        || ta.justify != tb.justify || ta.selectable != tb.selectable || ta.redacted != tb.redacted
        || ta.exact_lines != tb.exact_lines || ta.by_line != tb.by_line || ta.reveal_unit != tb.reveal_unit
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
    if a.selection != b.selection || a.copy_prefix != b.copy_prefix || !f32_eq(a.span_radius, b.span_radius)
        || !f32_eq(a.text_indent, b.text_indent) || !f32_eq(a.fade_em, b.fade_em) || a.copy_breaks != b.copy_breaks
        || a.align_y != b.align_y || a.mono_tab_columns != b.mono_tab_columns || a.link_cursor != b.link_cursor
        || a.secure_revealed != b.secure_revealed
        || a.secure_concealed != b.secure_concealed
    {
        return false;
    }
    if Cold::ptr_eq(&a.rare, &b.rare) {
        return true;
    }
    let (ra, rb) = (&*a.rare, &*b.rare);
    ra.live_reflow == rb.live_reflow && ra.positioned.is_some() == rb.positioned.is_some()
        && ra.links == rb.links && ra.helps == rb.helps
        && ra.on_link.is_some() == rb.on_link.is_some()
        && ra.on_link_secondary.is_some() == rb.on_link_secondary.is_some()
        && ra.on_link_hover.is_some() == rb.on_link_hover.is_some()
        && ra.on_link_focus.is_some() == rb.on_link_focus.is_some()
        && ra.caret == rb.caret && ra.caret_style == rb.caret_style && ra.selection_style == rb.selection_style
        && ra.uncopied == rb.uncopied && ra.rings == rb.rings && ra.hanging_indent == rb.hanging_indent
        && ra.line_layouts == rb.line_layouts && ra.middle_truncate == rb.middle_truncate
        && ra.strikes == rb.strikes && ra.double_strikes == rb.double_strikes
        && ra.double_underlines == rb.double_underlines && ra.overlines == rb.overlines
        && ra.text_decorations == rb.text_decorations && ra.span_boxes == rb.span_boxes
        && ra.no_wrap_ranges == rb.no_wrap_ranges && ra.case_ranges == rb.case_ranges
        && ra.concealed == rb.concealed && ra.replacements == rb.replacements
        && ra.source_uncopied == rb.source_uncopied && ra.a11y_replacements == rb.a11y_replacements
        && ra.source_a11y_replacements == rb.source_a11y_replacements && ra.span_styles == rb.span_styles
        && ra.font_features == rb.font_features && ra.line_height_mode == rb.line_height_mode
        && ra.text_columns == rb.text_columns && ra.inline_boxes == rb.inline_boxes
        && ra.inline_anchors == rb.inline_anchors && ra.trailing_last_line == rb.trailing_last_line
        && ra.line_widgets == rb.line_widgets && ra.highlights == rb.highlights && ra.line_fills == rb.line_fills
        && ra.soft_breaks == rb.soft_breaks && ra.pills.len() == rb.pills.len() && ra.isolates == rb.isolates
        && ra.pill_colors == rb.pill_colors && ra.rich_style == rb.rich_style && ra.text_stroke == rb.text_stroke
        && ra.text_shadows == rb.text_shadows && ra.code_block_style == rb.code_block_style
        && opt_box_eq(&ra.text_gradient, &rb.text_gradient)
        && match (&ra.text_path, &rb.text_path) {
            (None, None) => true,
            (Some(pa), Some(pb)) => pa.eq_bits(pb),
            _ => false,
        }
}

fn diff_el_cold(el_a: &El, el_b: &El, path: &str) -> Option<MemoDiff> {
    let (a, b) = (&*el_a.cold, &*el_b.cold);
    if a.label != b.label {
        return Some(diff(path, "label", Some(format!("{:?} -> {:?}", a.label.as_deref(), b.label.as_deref()))));
    }
    if a.focus.disabled != b.focus.disabled {
        return Some(diff(path, "disabled", Some(format!("{} -> {}", a.focus.disabled, b.focus.disabled))));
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
    if a.help != b.help || a.help_icons != b.help_icons || a.help_cut != b.help_cut
        || a.help_cut_target != b.help_cut_target || a.help_cut_rest != b.help_cut_rest
        || a.help_side != b.help_side || a.help_delay.map(f64::to_bits) != b.help_delay.map(f64::to_bits)
        || a.help_anchor != b.help_anchor || a.help_open != b.help_open
    {
        return Some(diff(path, "help", None));
    }
    let (vr_a, vr_b) = (a.virtual_rows.as_ref().map(|r| r.count), b.virtual_rows.as_ref().map(|r| r.count));
    if vr_a != vr_b {
        return Some(diff(path, "virtual rows", Some(format!("{vr_a:?} -> {vr_b:?}"))));
    }
    if let Some(d) = diff_portal(&a.portal, &b.portal, path) {
        return Some(d);
    }
    if a.live.len() != b.live.len()
        || !a.live.iter().zip(&b.live).all(|(x, y)| {
            Arc::ptr_eq(&x.source, &y.source) && x.property == y.property && x.enter == y.enter && x.leave == y.leave
        })
    {
        return Some(diff(path, "live binding", None));
    }
    if !same_el_cold_other(a, b) {
        return Some(diff(path, "element properties", None));
    }
    None
}

fn diff_portal(a: &Option<Box<ElPortalCold>>, b: &Option<Box<ElPortalCold>>, path: &str) -> Option<MemoDiff> {
    match (a, b) {
        (None, None) => None,
        (Some(pa), Some(pb)) => {
            if pa.overlay_target != pb.overlay_target || pa.escape_band != pb.escape_band {
                return Some(diff(path, "portal", None));
            }
            if pa.portals.len() != pb.portals.len() {
                return Some(diff(path, "portal", Some(format!("{} -> {} entries", pa.portals.len(), pb.portals.len()))));
            }
            for (i, (ea, eb)) in pa.portals.iter().zip(&pb.portals).enumerate() {
                if ea.target != eb.target {
                    return Some(diff(path, "portal target", None));
                }
                if let Some(d) = diff_el_at(&ea.content, &eb.content, &format!("{path}/portal#{i}")) {
                    return Some(d);
                }
            }
            None
        }
        _ => Some(diff(path, "portal", None)),
    }
}

fn same_focus_semantic(a: &FocusSpec, b: &FocusSpec) -> bool {
    let FocusSpec {
        physical, focus_lost, enabled, opt_out, disabled, press_focus, autofocus, landmark_entry, tab_always,
        order, group, directional, selected, reveal_selected, selected_row, preserve_on_press,
        ring, ring_radius, within, ring_off, flat_within, within_keyboard, ring_for, ring_always,
        ring_except, default, press_on_return, highlight, fill, border, follows, return_to, below,
        hover_below, wheel_dismiss, set_value, step, step_limit, key_up, key, key_preview,
        caret_browsing, caret_row_stops,
    } = b;
    a.physical.is_some() == physical.is_some() && a.focus_lost.is_some() == focus_lost.is_some()
        && a.enabled == *enabled && a.opt_out == *opt_out && a.disabled == *disabled
        && a.press_focus == *press_focus && a.autofocus == *autofocus && a.landmark_entry == *landmark_entry && a.tab_always == *tab_always
        && a.order == *order && a.group == *group && a.directional == *directional
        && a.selected == *selected && a.reveal_selected == *reveal_selected && a.selected_row == *selected_row
        && a.preserve_on_press == *preserve_on_press && a.ring == *ring && opt_f32_eq(a.ring_radius, *ring_radius)
        && a.within == *within && a.ring_off == *ring_off && a.flat_within == *flat_within
        && a.within_keyboard == *within_keyboard && a.ring_for == *ring_for && a.ring_always == *ring_always
        && a.ring_except == *ring_except && a.default == *default && a.press_on_return == *press_on_return
        && a.highlight == *highlight && a.fill == *fill && a.border == *border && a.follows == *follows
        && a.return_to == *return_to && a.below == *below && a.hover_below == *hover_below
        && a.wheel_dismiss == *wheel_dismiss && a.set_value.is_some() == set_value.is_some()
        && a.step.is_some() == step.is_some() && a.step_limit.is_some() == step_limit.is_some()
        && a.key_up.is_some() == key_up.is_some() && a.key.is_some() == key.is_some()
        && a.key_preview.is_some() == key_preview.is_some()
        && a.caret_browsing == *caret_browsing && a.caret_row_stops == *caret_row_stops
}

fn diff_input(a: &Option<Box<InputSpec>>, b: &Option<Box<InputSpec>>, secure: bool, path: &str) -> Option<MemoDiff> {
    let (ia, ib) = match (a, b) {
        (None, None) => return None,
        (Some(ia), Some(ib)) => (ia, ib),
        _ => return Some(diff(path, "input", None)),
    };
    if ia.edit.focused != ib.edit.focused {
        return Some(diff(path, "input focus", Some(format!("{} -> {}", ia.edit.focused, ib.edit.focused))));
    }
    if ia.edit.text != ib.edit.text {
        let detail = if secure {
            Some("[redacted] -> [redacted]".to_owned())
        } else {
            Some(format!("{} -> {}", snippet(&ia.edit.text), snippet(&ib.edit.text)))
        };
        return Some(diff(path, "input text", detail));
    }
    if ia.edit.anchor != ib.edit.anchor || ia.edit.focus != ib.edit.focus {
        return Some(diff(path, "input selection", None));
    }
    if ia.edit.is_secure() != ib.edit.is_secure() || ia.edit.is_revealed() != ib.edit.is_revealed()
        || ia.edit.preedit() != ib.edit.preedit()
    {
        return Some(diff(path, "input state", None));
    }
    if ia.animate_layout != ib.animate_layout || ia.placeholder != ib.placeholder
        || ia.placeholder_color != ib.placeholder_color || ia.placeholder_style != ib.placeholder_style
        || ia.caret != ib.caret || ia.selection != ib.selection || ia.single_line != ib.single_line
        || ia.input_budget != ib.input_budget || ia.placeholder_inked != ib.placeholder_inked
        || ia.caret_inked != ib.caret_inked || ia.caret_blink != ib.caret_blink
        || ia.caret_style != ib.caret_style || ia.selection_inked != ib.selection_inked
        || ia.model_flags != ib.model_flags || ia.revealed_override != ib.revealed_override
        || ia.line_home_end_override != ib.line_home_end_override
        || ia.return_inserts_newline_override != ib.return_inserts_newline_override
        || ia.concealed_override != ib.concealed_override || ia.replacements_override != ib.replacements_override
        || ia.byte_order_override != ib.byte_order_override || ia.decorations != ib.decorations
        || ia.decoration_strikes != ib.decoration_strikes || ia.decoration_double_strikes != ib.decoration_double_strikes
        || ia.decoration_double_underlines != ib.decoration_double_underlines
        || ia.decoration_overlines != ib.decoration_overlines || ia.decoration_lines != ib.decoration_lines
        || ia.highlights != ib.highlights
        || ia.line_fills != ib.line_fills || ia.line_widgets != ib.line_widgets || ia.line_layouts != ib.line_layouts
        || ia.no_wrap_ranges != ib.no_wrap_ranges || ia.rich_style != ib.rich_style
        || ia.code_block_style != ib.code_block_style || ia.field_menu_disabled != ib.field_menu_disabled
        || ia.spellcheck != ib.spellcheck || ia.spellcheck_skip != ib.spellcheck_skip
        || ia.reveal_caret_on_focus != ib.reveal_caret_on_focus
        || ia.select_all_on_focus != ib.select_all_on_focus
        || ia.drag_selection != ib.drag_selection || ia.read_only != ib.read_only
        || ia.local_only != ib.local_only || ia.selection_style != ib.selection_style
        || ia.input_mode != ib.input_mode
        || ia.enter_key_hint != ib.enter_key_hint
        || ia.autofill != ib.autofill
    {
        return Some(diff(path, "input", None));
    }
    None
}

fn same_el_cold_other(a: &ElCold, b: &ElCold) -> bool {
    let ElCold {
        rare, focus: _, memo: _, input: _, transition, a11y: _, label: _, help: _, motion,
        time_scale, scroll, scroll_axes, help_cut: _, help_open: _, help_side: _,
        selection_enabled, trailing_space_on_double_click, freeze_while_selected,
    } = b;
    a.motion == *motion
        && opt_box_eq(&a.transition, transition)
        && a.scroll == *scroll
        && a.scroll_axes == *scroll_axes
        && f32_eq(a.time_scale, *time_scale)
        && a.selection_enabled == *selection_enabled
        && a.trailing_space_on_double_click == *trailing_space_on_double_click
        && a.freeze_while_selected == *freeze_while_selected
        && (crate::cold::Cold::ptr_eq(&a.rare, rare) || same_el_rare_other(&a.rare, rare))
}

fn same_el_rare_other(a: &crate::el::ElRare, b: &crate::el::ElRare) -> bool {
    let crate::el::ElRare {
        looping, loop_times, trace_name, trace_namespace, ride_bottom, role: _, live: _,
        above, above_boundary, portal: _, span_y_of, frame_motion, opacity_motion, lead,
        animated_changes, instant_entrances, option_as_alt, ime_purpose, window_resize,
        transition_motion, transition_opacity_motion, enter_in_instant, matched, matched_motion,
        sticky, scroll_edges, growth, virtual_estimate, virtual_axis, virtual_grid, virtual_grid_full_rows,
        virtual_rows: _, virtual_rows_version, virtual_rows_append_only, virtual_selection_skip_eager,
        virtual_overscan, virtual_row_heights, virtual_row_heights_version, virtual_row_estimates,
        virtual_row_estimates_version, virtual_row_set_pos, virtual_row_labels, virtual_sticky_headers, virtual_visible_inset, virtual_items,
        retained, retained_layer, glide, help_icons: _,
        help_cut_target: _, help_cut_rest: _, help_delay: _, help_anchor: _,
        large_content, material, native_view, aspect_fit, list_disc, wheel_scrolls, stick_bottom_stop,
        scroll_snap, on_path, data: _, expanded_memo: _, memo_identity: _, virtual_flat: _,
        scroll_source: _, virtual_source: _, virtual_append_source: _, virtual_items_source: _,
    } = b;
    opt_box_eq(&a.looping, looping) && a.loop_times == *loop_times && a.trace_name == *trace_name
        && a.trace_namespace == *trace_namespace && opt_f32_eq(a.ride_bottom, *ride_bottom)
        && a.above == *above && a.above_boundary == *above_boundary && a.span_y_of == *span_y_of
        && opt_box_eq(&a.frame_motion, frame_motion) && opt_box_eq(&a.opacity_motion, opacity_motion)
        && a.lead == *lead && a.animated_changes == *animated_changes && a.instant_entrances == *instant_entrances
        && a.option_as_alt == *option_as_alt && a.ime_purpose == *ime_purpose && a.window_resize == *window_resize
        && opt_box_eq(&a.transition_motion, transition_motion)
        && opt_box_eq(&a.transition_opacity_motion, transition_opacity_motion) && a.enter_in_instant == *enter_in_instant
        && a.matched == *matched && opt_box_eq(&a.matched_motion, matched_motion)
        && opt_box_eq(&a.sticky, sticky)
        && a.scroll_edges == *scroll_edges && opt_box_eq(&a.growth, growth)
        && opt_f32_eq(a.virtual_estimate, *virtual_estimate) && a.virtual_axis == *virtual_axis && a.virtual_grid == *virtual_grid
        && a.virtual_grid_full_rows == *virtual_grid_full_rows
        && a.virtual_rows_version == *virtual_rows_version && a.virtual_rows_append_only == *virtual_rows_append_only
        && a.virtual_selection_skip_eager == *virtual_selection_skip_eager && a.virtual_overscan == *virtual_overscan
        && a.virtual_row_heights.is_some() == virtual_row_heights.is_some()
        && a.virtual_row_heights_version == *virtual_row_heights_version
        && a.virtual_row_estimates.is_some() == virtual_row_estimates.is_some()
        && a.virtual_row_estimates_version == *virtual_row_estimates_version
        && a.virtual_row_set_pos.is_some() == virtual_row_set_pos.is_some()
        && a.virtual_row_labels.is_some() == virtual_row_labels.is_some()
        && a.virtual_sticky_headers == *virtual_sticky_headers
        && a.virtual_visible_inset == *virtual_visible_inset
        && a.virtual_items.is_some() == virtual_items.is_some() && a.retained.is_some() == retained.is_some()
        && match (&a.retained_layer, retained_layer) { (Some(x), Some(y)) => x.same_bits(y), (None, None) => true, _ => false }
        && a.glide == *glide && opt_box_eq(&a.large_content, large_content) && a.material == *material
        && a.native_view == *native_view && f32_eq(a.aspect_fit, *aspect_fit) && a.list_disc == *list_disc
        && a.wheel_scrolls == *wheel_scrolls
        && a.stick_bottom_stop == *stick_bottom_stop && a.scroll_snap == *scroll_snap
        && a.on_path.is_some() == on_path.is_some()
}

fn diff_handlers(a: &Handlers, b: &Handlers, path: &str) -> Option<MemoDiff> {
    let Handlers {
        rare, on_press, on_secondary_press, on_hover, on_hover_change,
        press_scale, press_offset, cursor, no_disabled_cursor,
        press_on_down,
    } = b;
    if a.cursor != *cursor {
        return Some(diff(path, "cursor", Some(format!("{:?} -> {:?}", a.cursor, cursor))));
    }
    let hot_options = a.no_disabled_cursor == *no_disabled_cursor
        && opt_f32_eq(a.press_scale, *press_scale)
        && a.press_offset == *press_offset
        && a.press_on_down == *press_on_down;
    if !hot_options {
        return Some(diff(path, "handler options", None));
    }
    let hot_presence = a.on_press.is_some() == on_press.is_some()
        && a.on_secondary_press.is_some() == on_secondary_press.is_some()
        && a.on_hover.is_some() == on_hover.is_some()
        && a.on_hover_change.is_some() == on_hover_change.is_some();
    if !hot_presence {
        return Some(diff(path, "handler presence", None));
    }
    if crate::cold::Cold::ptr_eq(&a.rare, rare) {
        return None;
    }
    diff_handlers_rare(&a.rare, rare, path)
}

fn diff_handlers_rare(a: &crate::el::HandlersRare, b: &crate::el::HandlersRare, path: &str) -> Option<MemoDiff> {
    let crate::el::HandlersRare {
        on_a11y_action, custom_a11y_actions, on_magic_tap, on_paste, on_window_focus, on_spellcheck, on_spellcheck_languages,
        modal, on_escape, on_back_gesture, key_layer, key_layer_up, menu_bar_key, menu_shortcut, menu_shortcut_fallback, on_double_press,
        on_middle_press, modified_presses, on_any_press, on_pressing_change, on_focus_change, on_focus_within_change,
        hover_delay, hover_tracks_bounds, wheel_passes_below, on_pointer_move, pointer_lock, gestures, on_drag,
        drag_out, drag_threshold, click_slop, touch_at_once, touch_drag_axis, claims_drag_axis, edge_drags,
        long_press, system_context_menu, keymap, control_click_presses, on_drag_start, on_drag_end, drop, app_drag,
        app_drop, on_at_bottom, on_scroll_snap, on_growth_settled, on_anim_complete, on_far_from_bottom, on_visible_rows, on_fully_visible_rows, on_visible_rows_detail,
        on_layout, on_layout_exact, on_screen_layout, on_drawn_layout, on_visible, on_intersection, on_mount, drawn_rect,
        reveal_caret, on_scroll_offset, selection_copy, selection_copy_html, virtual_document_copy,
        on_selection_change, local_only, sites: _,
    } = b;
    let same_options = a.on_layout_exact == *on_layout_exact && a.local_only == *local_only
        && a.hover_delay == *hover_delay && a.hover_tracks_bounds == *hover_tracks_bounds
        && a.wheel_passes_below == *wheel_passes_below
        && a.drag_threshold == *drag_threshold && opt_f32_eq(a.click_slop, *click_slop)
        && a.touch_at_once == *touch_at_once && a.touch_drag_axis == *touch_drag_axis
        && a.claims_drag_axis == *claims_drag_axis
        && a.control_click_presses == *control_click_presses
        && match (&a.modal, modal) {
            (None, None) => true,
            (Some(ma), Some(mb)) => {
                ma.dismiss.is_some() == mb.dismiss.is_some() && ma.outside == mb.outside
                    && ma.wheel_outside == mb.wheel_outside && ma.secondary_repost == mb.secondary_repost
                    && ma.scope == mb.scope
            }
            _ => false,
        }
        && match (&a.custom_a11y_actions, custom_a11y_actions) {
            (None, None) => true,
            (Some(xa), Some(xb)) => xa.len() == xb.len() && xa.iter().zip(xb.iter()).all(|(x, y)| x.id == y.id && x.label == y.label),
            _ => false,
        }
        && match (&a.modified_presses, modified_presses) {
            (None, None) => true,
            (Some(ma), Some(mb)) => ma.len() == mb.len() && ma.iter().zip(mb.iter()).all(|(x, y)| x.mods == y.mods),
            _ => false,
        }
        && a.on_paste.as_ref().map(|p| p.rich) == on_paste.as_ref().map(|p| p.rich)
        && a.on_spellcheck.as_ref().map(|(on, _)| *on) == on_spellcheck.as_ref().map(|(on, _)| *on)
        && a.on_far_from_bottom.as_ref().map(|(d, bas, _)| (d, bas)) == on_far_from_bottom.as_ref().map(|(d, bas, _)| (d, bas))
        && a.virtual_document_copy.as_ref().map(|v| v.revision) == virtual_document_copy.as_ref().map(|v| v.revision)
        && match (&a.drawn_rect, drawn_rect) { (None, None) => true, (Some(la), Some(lb)) => Arc::ptr_eq(&la.source, &lb.source), _ => false }
        && match (&a.reveal_caret, reveal_caret) { (None, None) => true, (Some(la), Some(lb)) => Arc::ptr_eq(&la.source, &lb.source), _ => false }
        && a.gestures.as_ref().map(|g| &g.buttons) == gestures.as_ref().map(|g| &g.buttons)
        && a.app_drag.as_ref().map(|d| &d.preview) == app_drag.as_ref().map(|d| &d.preview)
        && match (&a.app_drop, app_drop) {
            (None, None) => true,
            (Some(da), Some(db)) => da.drops.same_shape(&db.drops),
            _ => false,
        };
    if !same_options {
        return Some(diff(path, "handler options", None));
    }
    let same_presence = a.on_a11y_action.is_some() == on_a11y_action.is_some()
        && a.on_magic_tap.is_some() == on_magic_tap.is_some()
        && a.on_window_focus.is_some() == on_window_focus.is_some()
        && a.on_spellcheck_languages.is_some() == on_spellcheck_languages.is_some()
        && a.on_escape.is_some() == on_escape.is_some()
        && a.on_back_gesture.is_some() == on_back_gesture.is_some()
        && a.key_layer.is_some() == key_layer.is_some() && a.key_layer_up.is_some() == key_layer_up.is_some()
        && a.menu_bar_key.is_some() == menu_bar_key.is_some()
        && a.menu_shortcut.is_some() == menu_shortcut.is_some()
        && a.menu_shortcut_fallback.is_some() == menu_shortcut_fallback.is_some()
        && a.on_double_press.is_some() == on_double_press.is_some()
        && a.on_middle_press.is_some() == on_middle_press.is_some()
        && a.on_any_press.is_some() == on_any_press.is_some()
        && a.on_pressing_change.is_some() == on_pressing_change.is_some()
        && a.on_focus_change.is_some() == on_focus_change.is_some()
        && a.on_focus_within_change.is_some() == on_focus_within_change.is_some()
        && a.on_pointer_move.is_some() == on_pointer_move.is_some() && a.pointer_lock.is_some() == pointer_lock.is_some()
        && a.on_drag.is_some() == on_drag.is_some() && a.drag_out.is_some() == drag_out.is_some()
        && a.edge_drags.is_some() == edge_drags.is_some() && a.long_press.is_some() == long_press.is_some()
        && a.system_context_menu.is_some() == system_context_menu.is_some()
        && a.keymap.is_some() == keymap.is_some()
        && a.on_drag_start.is_some() == on_drag_start.is_some() && a.on_drag_end.is_some() == on_drag_end.is_some()
        && a.drop.is_some() == drop.is_some()
        && a.on_at_bottom.is_some() == on_at_bottom.is_some() && a.on_scroll_snap.is_some() == on_scroll_snap.is_some()
        && a.on_growth_settled.is_some() == on_growth_settled.is_some()
        && a.on_anim_complete.is_some() == on_anim_complete.is_some()
        && a.on_visible_rows.is_some() == on_visible_rows.is_some()
        && a.on_fully_visible_rows.is_some() == on_fully_visible_rows.is_some()
        && a.on_visible_rows_detail.is_some() == on_visible_rows_detail.is_some()
        && a.on_layout.is_some() == on_layout.is_some() && a.on_screen_layout.is_some() == on_screen_layout.is_some()
        && a.on_drawn_layout.is_some() == on_drawn_layout.is_some() && a.on_visible.is_some() == on_visible.is_some()
        && a.on_intersection.is_some() == on_intersection.is_some() && a.on_mount.is_some() == on_mount.is_some()
        && a.on_scroll_offset.is_some() == on_scroll_offset.is_some()
        && a.selection_copy.is_some() == selection_copy.is_some()
        && a.selection_copy_html.is_some() == selection_copy_html.is_some()
        && a.on_selection_change.is_some() == on_selection_change.is_some();
    if !same_presence {
        return Some(diff(path, "handler presence", None));
    }
    None
}
