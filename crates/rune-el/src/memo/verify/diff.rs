//! Semantic structural diff between a reused [`memo`](crate::memo) subtree and a freshly built
//! verification probe, ignoring non-semantic closure pointer identity and prekeyed text caches.

use std::rc::Rc;
use std::sync::Arc;

use crate::El;
use crate::cold::{Cold, SharedBox};
use crate::el::{
    ElCold, ElColdSlot, ElFlags, ElPortalCold, Flow, TextDir, TextFlags, TextSpec, Visual,
    VisualColdSlot,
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

fn dbg_snippet(v: &impl std::fmt::Debug) -> String {
    const MAX: usize = 48;
    let s = format!("{v:?}");
    match s.char_indices().nth(MAX) {
        Some((at, _)) => [&s[..at], "…"].concat(),
        None => s,
    }
}

fn field_dbg(name: &str, a: &impl std::fmt::Debug, b: &impl std::fmt::Debug) -> String {
    let da = dbg_snippet(a);
    let db = dbg_snippet(b);
    if da == db {
        format!("{name} changed")
    } else {
        format!("{name} {da} -> {db}")
    }
}

fn field_opt_dbg<T: std::fmt::Debug>(name: &str, a: &Option<T>, b: &Option<T>) -> String {
    match (a, b) {
        (Some(x), Some(y)) => field_dbg(name, x, y),
        (None, Some(y)) => format!("{name} none -> {}", dbg_snippet(y)),
        (Some(x), None) => format!("{name} {} -> none", dbg_snippet(x)),
        (None, None) => format!("{name} changed"),
    }
}

fn field_opt_dbg_redacted<T: std::fmt::Debug>(
    name: &str,
    a: &Option<T>,
    b: &Option<T>,
    redacted: bool,
) -> String {
    if redacted {
        format!("{name} [redacted] -> [redacted]")
    } else {
        field_opt_dbg(name, a, b)
    }
}

fn field_opt_str<S: AsRef<str>>(
    name: &str,
    a: &Option<S>,
    b: &Option<S>,
    redacted: bool,
) -> String {
    if redacted {
        return format!("{name} [redacted] -> [redacted]");
    }
    match (a, b) {
        (Some(x), Some(y)) => format!("{name} {} -> {}", snippet(x.as_ref()), snippet(y.as_ref())),
        (None, Some(y)) => format!("{name} none -> {}", snippet(y.as_ref())),
        (Some(x), None) => format!("{name} {} -> none", snippet(x.as_ref())),
        (None, None) => format!("{name} changed"),
    }
}

fn field_opt_changed(name: &str, a: bool, b: bool) -> String {
    match (a, b) {
        (false, true) => format!("{name} none -> present"),
        (true, false) => format!("{name} present -> none"),
        _ => format!("{name} changed"),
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
    let secure = is_secure_el(reused, fresh);
    let root_path = match reused.key.as_deref().or_else(|| fresh.key.as_deref()) {
        Some(_) if secure => "/[redacted]".to_owned(),
        Some(k) => ["/", k].concat(),
        None => "/#0".to_owned(),
    };
    diff_el_at(reused, fresh, &root_path, secure, None)
}

fn diff_el_at(
    a: &El,
    b: &El,
    path: &str,
    inherited_secure: bool,
    inherited_flow: Option<Flow>,
) -> Option<MemoDiff> {
    let secure = inherited_secure || is_secure_el(a, b);
    if a.key.as_deref() != b.key.as_deref() {
        let detail = if secure {
            Some("[redacted] -> [redacted]".to_owned())
        } else {
            Some(format!("{:?} -> {:?}", a.key.as_deref(), b.key.as_deref()))
        };
        return Some(diff(path, "key", detail));
    }
    if a.role_name() != b.role_name() || a.explicit_group() != b.explicit_group() {
        let detail = if secure {
            Some("[redacted] -> [redacted]".to_owned())
        } else {
            Some(format!("{:?} -> {:?}", a.role_name(), b.role_name()))
        };
        return Some(diff(path, "role", detail));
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
    if let Some(d) = diff_visual(&a.vis, &b.vis, secure, path) {
        return Some(d);
    }
    let flow = crate::memo::built::explicit_child_flow(a, inherited_flow);
    if let Some(d) = diff_text(a, b, secure, flow, path) {
        return Some(d);
    }
    if !ElColdSlot::cold_ptr_eq(&a.cold, &b.cold)
        && let Some(d) = diff_el_cold(&a.cold, &b.cold, secure, path)
    {
        return Some(d);
    }
    if !Cold::ptr_eq(&a.handlers, &b.handlers)
        && let Some(d) = diff_handlers(&a.handlers, &b.handlers, secure, path)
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
                let child_secure = secure || is_secure_el(ea, eb);
                let child_path = match ea.key.as_deref().or_else(|| eb.key.as_deref()) {
                    Some(_) if child_secure => [path, "/[redacted]"].concat(),
                    Some(k) => [path, "/", k].concat(),
                    None => format!("{path}/#{idx}"),
                };
                if let Some(d) = diff_el_at(ea, eb, &child_path, child_secure, flow) {
                    return Some(d);
                }
                idx += 1;
            }
            (Some(ea), None) => {
                let a_len = idx + 1 + ca.count();
                let extra = child_key_label(ea, idx, secure);
                return Some(diff(
                    path,
                    "children",
                    Some(format!("{a_len} -> {idx} (removed {extra})")),
                ));
            }
            (None, Some(eb)) => {
                let b_len = idx + 1 + cb.count();
                let extra = child_key_label(eb, idx, secure);
                return Some(diff(
                    path,
                    "children",
                    Some(format!("{idx} -> {b_len} (added {extra})")),
                ));
            }
        }
    }
}

fn diff_visual(a: &Visual, b: &Visual, secure: bool, path: &str) -> Option<MemoDiff> {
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
            && let Some(detail) = diff_visual_cold(&a.cold, &b.cold, secure)
        {
            return Some(diff(path, "visuals", Some(detail)));
        }
    }
    None
}

fn is_secure_node(el: &El) -> bool {
    el.cold.a11y.secure
        || el.text.as_ref().is_some_and(|t| t.redacted)
        || el.cold.input.as_ref().is_some_and(|i| i.secure || i.edit.is_secure())
}

pub(super) fn is_secure_el(a: &El, b: &El) -> bool {
    is_secure_node(a) || is_secure_node(b)
}

fn child_key_label(el: &El, idx: usize, parent_secure: bool) -> String {
    match el.key.as_deref() {
        Some(_) if parent_secure || is_secure_node(el) => "[redacted]".to_owned(),
        Some(k) => k.to_owned(),
        None => format!("#{idx}"),
    }
}

fn diff_text(a: &El, b: &El, secure: bool, flow: Option<Flow>, path: &str) -> Option<MemoDiff> {
    let (ta, tb) = match (&a.text, &b.text) {
        (None, None) => return None,
        (Some(_), None) => return Some(diff(path, "text", Some("present -> none".to_owned()))),
        (None, Some(_)) => return Some(diff(path, "text", Some("none -> present".to_owned()))),
        (Some(ta), Some(tb)) => (ta, tb),
    };
    if SharedBox::ptr_eq(ta, tb) && a.cold.input.is_none() && b.cold.input.is_none() {
        return None;
    }
    // Cold path: align a memo-sealed text whose pending isolates were eagerly folded at
    // `Built::new` time against a fresh unsealed `El` carrying those same pending isolates.
    let can_norm = a.cold.input.is_none() && b.cold.input.is_none();
    let norm_b = (can_norm
        && ta.flags.has_sealed_isolates()
        && ta.cold.get().is_none_or(|c| c.isolates_slice().is_empty())
        && tb.can_seal_isolates())
    .then(|| tb.clone_with_isolates(None))
    .flatten();
    let norm_a = (can_norm
        && norm_b.is_none()
        && tb.flags.has_sealed_isolates()
        && tb.cold.get().is_none_or(|c| c.isolates_slice().is_empty())
        && ta.can_seal_isolates())
    .then(|| ta.clone_with_isolates(None))
    .flatten();
    let (ta, tb): (&TextSpec, &TextSpec) =
        (norm_a.as_ref().unwrap_or(ta), norm_b.as_ref().unwrap_or(tb));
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
            let detail = if secure {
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
    let (mut tfa, mut tfb) = if norm_a.is_some() || norm_b.is_some() {
        (ta.flags.without_sealed_isolates(), tb.flags.without_sealed_isolates())
    } else {
        (ta.flags, tb.flags)
    };
    tfa.set(ignored_text_flags, false);
    tfb.set(ignored_text_flags, false);
    if let Some(f) = flow
        && !ta.redacted
        && !tb.redacted
        && a.cold.input.is_none()
        && b.cold.input.is_none()
    {
        let fixed = TextDir::Fixed(f);
        if tfa.dir() == TextDir::Auto {
            tfa.set_dir(fixed);
        }
        if tfb.dir() == TextDir::Auto {
            tfb.set_dir(fixed);
        }
    }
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
        || a.no_drag_selection != b.no_drag_selection
        || a.lang != b.lang
        || a.isolates_slice() != b.isolates_slice()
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
        && ra.span_hovers == rb.span_hovers
        && ra.on_link.is_some() == rb.on_link.is_some()
        && ra.on_link_secondary.is_some() == rb.on_link_secondary.is_some()
        && ra.on_link_hover.is_some() == rb.on_link_hover.is_some()
        && ra.on_link_focus.is_some() == rb.on_link_focus.is_some()
        && ra.on_hover_offset.is_some() == rb.on_hover_offset.is_some() && ra.word_at.is_some() == rb.word_at.is_some()
        && ra.caret == rb.caret
        && ra.caret_style == rb.caret_style
        && ra.selection_style == rb.selection_style
        && ra.uncopied == rb.uncopied
        && ra.rings == rb.rings
        && ra.hanging_indent == rb.hanging_indent
        && ra.line_layouts == rb.line_layouts
        && ra.middle_truncate == rb.middle_truncate
        && opt_box_eq(&ra.middle_truncate_options, &rb.middle_truncate_options)
        && ra.ellipsis == rb.ellipsis
        && ra.ellipsis_el == rb.ellipsis_el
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
        && ra.word_break == rb.word_break
        && ra.wrap_trailing_spaces == rb.wrap_trailing_spaces
        && ra.text_wrap == rb.text_wrap
        && ra.text_box_trim == rb.text_box_trim
        && ra.text_box_edge == rb.text_box_edge
        && ra.word_spacing.to_bits() == rb.word_spacing.to_bits()
        && ra.font_width.ratio().to_bits() == rb.font_width.ratio().to_bits()
        && ra.font_synthesis == rb.font_synthesis
        && ra.text_columns == rb.text_columns
        && ra.inline_boxes == rb.inline_boxes
        && ra.inline_anchors == rb.inline_anchors
        && ra.trailing_last_line == rb.trailing_last_line
        && ra.line_widgets == rb.line_widgets
        && ra.highlights == rb.highlights
        && ra.line_fills == rb.line_fills
        && ra.soft_breaks == rb.soft_breaks
        && ra.pills.len() == rb.pills.len()
        && ra.pill_colors == rb.pill_colors
        && ra.rich_style == rb.rich_style
        && ra.text_stroke == rb.text_stroke
        && ra.text_shadows == rb.text_shadows
        && ra.text_stroke_ranges == rb.text_stroke_ranges
        && ra.text_shadow_ranges == rb.text_shadow_ranges
        && ra.code_block_style == rb.code_block_style
        && opt_box_eq(&ra.text_gradient, &rb.text_gradient)
        && match (&ra.text_path, &rb.text_path) {
            (None, None) => true,
            (Some(pa), Some(pb)) => pa.eq_bits(pb),
            _ => false,
        }
        && ra.grid_cell_extras == rb.grid_cell_extras
}

fn diff_el_cold(a: &ElCold, b: &ElCold, secure: bool, path: &str) -> Option<MemoDiff> {
    if a.label != b.label {
        let detail = if secure {
            Some("[redacted] -> [redacted]".to_owned())
        } else {
            Some(format!("{:?} -> {:?}", a.label.as_deref(), b.label.as_deref()))
        };
        return Some(diff(path, "label", detail));
    }
    if a.focus.disabled != b.focus.disabled {
        return Some(diff(
            path,
            "disabled",
            Some(format!("{} -> {}", a.focus.disabled, b.focus.disabled)),
        ));
    }
    if a.a11y != b.a11y {
        return Some(diff(path, "a11y", diff_a11y(&a.a11y, &b.a11y, secure)));
    }
    if !Cold::ptr_eq(&a.focus, &b.focus) && !same_focus_semantic(&a.focus, &b.focus) {
        return Some(diff(path, "focus", None));
    }
    if let Some(d) = diff_input(&a.input, &b.input, secure, path) {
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
    if let Some(d) = diff_portal(&a.portal, &b.portal, secure, path) {
        return Some(d);
    }
    if a.live.len() != b.live.len()
        || !a
            .live
            .iter()
            .zip(&b.live)
            .all(|(x, y)| x.matches_for_diff(y))
    {
        return Some(diff(path, "live binding", None));
    }
    if let Some(detail) = diff_el_cold_other(a, b, secure) {
        return Some(diff(path, "element properties", Some(detail)));
    }
    None
}

fn diff_portal(
    a: &Option<Box<ElPortalCold>>,
    b: &Option<Box<ElPortalCold>>,
    secure: bool,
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
                if let Some(d) =
                    diff_el_at(&ea.content, &eb.content, &format!("{path}/portal#{i}"), secure, None)
                {
                    return Some(d);
                }
            }
            None
        }
        _ => Some(diff(path, "portal", None)),
    }
}

macro_rules! cmp_eq {
    ($a:expr, $b:expr, $name:literal) => {{
        let (lhs, rhs) = (&$a, $b);
        if lhs != rhs {
            return Some(super::field_dbg($name, lhs, rhs));
        }
    }};
}

macro_rules! cmp_opt_eq {
    ($a:expr, $b:expr, $name:literal) => {{
        let (lhs, rhs) = (&$a, $b);
        if lhs != rhs {
            return Some(super::field_opt_dbg($name, lhs, rhs));
        }
    }};
    ($a:expr, $b:expr, $name:literal, $redacted:expr) => {{
        let (lhs, rhs) = (&$a, $b);
        if lhs != rhs {
            return Some(super::field_opt_dbg_redacted($name, lhs, rhs, $redacted));
        }
    }};
}

macro_rules! cmp_f32 {
    ($a:expr, $b:expr, $name:literal) => {{
        let (lhs, rhs) = (&$a, $b);
        if !super::f32_eq(*lhs, *rhs) {
            return Some(super::field_dbg($name, lhs, rhs));
        }
    }};
}

macro_rules! cmp_opt_f32 {
    ($a:expr, $b:expr, $name:literal) => {{
        let (lhs, rhs) = (&$a, $b);
        if !super::opt_f32_eq(*lhs, *rhs) {
            return Some(super::field_opt_dbg($name, lhs, rhs));
        }
    }};
}

macro_rules! cmp_opt_box {
    ($a:expr, $b:expr, $name:literal) => {{
        let (lhs, rhs) = (&$a, $b);
        if !super::opt_box_eq(lhs, rhs) {
            return Some(super::field_opt_dbg($name, lhs, rhs));
        }
    }};
}

macro_rules! cmp_opt_str {
    ($a:expr, $b:expr, $name:literal, $redacted:expr) => {{
        let (lhs, rhs) = (&$a, $b);
        if lhs != rhs {
            return Some(super::field_opt_str($name, lhs, rhs, $redacted));
        }
    }};
}

#[path = "diff/a11y.rs"]
mod a11y;
#[path = "diff/handlers.rs"]
mod handlers;
#[path = "diff/props.rs"]
mod props;
#[path = "diff/visuals.rs"]
mod visuals;
use a11y::diff_a11y;
use handlers::{diff_handlers, diff_input, same_focus_semantic};
use props::diff_el_cold_other;
use visuals::diff_visual_cold;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Direction;
    use crate::el::{OverlayTarget, col, text, text_input};
    use crate::memo::Built;

    #[test]
    fn diff_el_accepts_sealed_explicit_dir_and_rejects_real_dir_changes() {
        const POPOVERS: OverlayTarget = OverlayTarget::new("verify-dir-popovers");
        let build = || {
            col()
                .dir(Direction::Ltr)
                .portal(POPOVERS, text("portal"))
                .child(text("plain").key("p"))
                .child(text("rtl").dir(Direction::Rtl).key("r"))
                .child(text("auto").dir(Direction::Auto).key("a"))
        };
        let (built, _) = Built::new(build(), 1.0, false, None);
        assert_eq!(built.children.children[0].text.as_deref().unwrap().dir(), TextDir::Fixed(Flow::Ltr));
        let reused = built.placeholder(Some(Rc::from("m")));
        super::super::verify_memo_hit(&reused, &built, "m", true, std::panic::Location::caller(), &mut || build());

        // Explicit-dir memo root and shared (unsealed) `TextSpec` both match unsealed `fresh`.
        let (rb, _) = Built::new(text("root").dir(Direction::Rtl), 1.0, false, None);
        assert_eq!(diff_el(&rb.placeholder(None), &text("root").dir(Direction::Rtl)), None);

        let mut shared_el = text("shared");
        shared_el.text.as_mut().unwrap().key_shape(1.0);
        let _keep = shared_el.text.as_ref().unwrap().clone();
        let (sb, _) = Built::new(col().dir(Direction::Ltr).child(shared_el), 1.0, false, None);
        assert_eq!(sb.children.children[0].text.as_deref().unwrap().dir(), TextDir::Auto);
        assert_eq!(diff_el(&sb.placeholder(None), &col().dir(Direction::Ltr).child(text("shared"))), None);

        // Real `TextDir` mismatches under explicit `dir(Ltr)` must still fail with `"text options"`.
        let (ltr_built, _) = Built::new(col().dir(Direction::Ltr).child(text("plain")), 1.0, false, None);
        let ltr_reused = ltr_built.placeholder(None);
        assert_eq!(
            diff_el(&ltr_reused, &col().dir(Direction::Ltr).child(text("plain").dir_by_paragraph())).map(|d| d.kind),
            Some("text options"),
        );
        assert_eq!(
            diff_el(&ltr_reused, &col().dir(Direction::Ltr).child(text("plain").text_byte_order(true))).map(|d| d.kind),
            Some("text options"),
        );
        let mut rtl_leaf = text("plain");
        rtl_leaf.text.as_mut().unwrap().set_dir(TextDir::Fixed(Flow::Rtl));
        assert_eq!(
            diff_el(&ltr_reused, &col().dir(Direction::Ltr).child(rtl_leaf)).map(|d| d.kind),
            Some("text options"),
        );

        // Portals reset inherited flow to `None`, so `Auto -> Fixed(Ltr | Rtl)` is rejected.
        let (pb, _) = Built::new(col().dir(Direction::Ltr).portal(POPOVERS, text("portal")), 1.0, false, None);
        let p_reused = pb.placeholder(None);
        for target in [Flow::Ltr, Flow::Rtl] {
            let mut p_leaf = text("portal");
            p_leaf.text.as_mut().unwrap().set_dir(TextDir::Fixed(target));
            assert_eq!(
                diff_el(&p_reused, &col().dir(Direction::Ltr).portal(POPOVERS, p_leaf)).map(|d| d.kind),
                Some("text options"),
            );
        }

        // Redacted and `InputSpec` leaves are never normalized.
        let mut red_leaf = text("plain");
        red_leaf.text.as_mut().unwrap().redacted = true;
        assert_eq!(
            diff_el(&ltr_reused, &col().dir(Direction::Ltr).child(red_leaf)).map(|d| d.kind),
            Some("text options"),
        );
        let edit = crate::edit::TextEdit::new("field");
        let st = crate::tok::TextStyle::new(14.0, 400.0);
        let inp_a = col().dir(Direction::Ltr).child(text_input(&edit, st));
        let mut inp_b_leaf = text_input(&edit, st);
        inp_b_leaf.text.as_mut().unwrap().set_dir(TextDir::Fixed(Flow::Ltr));
        assert_eq!(
            diff_el(&inp_a, &col().dir(Direction::Ltr).child(inp_b_leaf)).map(|d| d.kind),
            Some("text options"),
        );
    }

    #[test]
    fn diff_el_accepts_sealed_isolates_and_rejects_real_changes() {
        use crate::el::rich;
        use crate::memo::{MemoVerifyMode, clear_verify_mode, set_verify_mode};
        use crate::text::Span;

        let build = || {
            col().dir(Direction::Ltr).child(
                rich("run npm now", vec![Span::new(4, 7).bold()])
                    .isolate(4..7, Direction::Ltr)
                    .key("cmd"),
            )
        };
        let (built, _) = Built::new(build(), 1.0, false, None);
        let reused = built.placeholder(Some(Rc::from("iso")));
        let leaf = built.children.children[0].text.as_deref().unwrap();
        assert!(leaf.flags.has_sealed_isolates());
        assert!(leaf.cold.get().unwrap().isolates.is_none());

        set_verify_mode(MemoVerifyMode::STRICT);
        super::super::verify_memo_hit(
            &reused,
            &built,
            "iso",
            true,
            std::panic::Location::caller(),
            &mut || build(),
        );
        clear_verify_mode();
        assert_eq!(diff_el(&reused, &build().key("iso")), None);

        // Changed isolate range, direction, removal, addition, content, and span are rejected.
        let wrong_range = col().dir(Direction::Ltr).child(
            rich("run npm now", vec![Span::new(4, 7).bold()])
                .isolate(0..3, Direction::Ltr)
                .key("cmd"),
        );
        assert!(diff_el(&reused, &wrong_range.key("iso")).is_some());
        let wrong_dir = col().dir(Direction::Ltr).child(
            rich("run npm now", vec![Span::new(4, 7).bold()])
                .isolate(4..7, Direction::Rtl)
                .key("cmd"),
        );
        assert!(diff_el(&reused, &wrong_dir.key("iso")).is_some());
        let removed = col().dir(Direction::Ltr).child(
            rich("run npm now", vec![Span::new(4, 7).bold()]).key("cmd"),
        );
        assert!(diff_el(&reused, &removed.key("iso")).is_some());
        let wrong_text = col().dir(Direction::Ltr).child(
            rich("run npx now", vec![Span::new(4, 7).bold()])
                .isolate(4..7, Direction::Ltr)
                .key("cmd"),
        );
        assert!(diff_el(&reused, &wrong_text.key("iso")).is_some());
        let wrong_span = col().dir(Direction::Ltr).child(
            rich("run npm now", vec![Span::new(0, 3).bold()])
                .isolate(4..7, Direction::Ltr)
                .key("cmd"),
        );
        assert!(diff_el(&reused, &wrong_span.key("iso")).is_some());

        // Plain sealed text rejects an added isolate, and literal unsealed marks are not equated.
        let (plain_built, _) = Built::new(text("run npm now"), 1.0, false, None);
        assert!(diff_el(&plain_built.placeholder(None), &text("run npm now").isolate(4..7, Direction::Ltr)).is_some());
        let literal = text("run \u{2066}npm\u{2069} now").uncopied(4..7).uncopied(10..13);
        assert!(diff_el(&literal, &text("run npm now").isolate(4..7, Direction::Ltr)).is_some());

        // Unsealed isolate inside `.secure()` matches itself and rejects direction drift.
        let sec_fresh = || col().secure().child(text("run npm now").isolate(4..7, Direction::Ltr));
        let (sec_built, _) = Built::new(sec_fresh(), 1.0, false, None);
        assert_eq!(diff_el(&sec_built.placeholder(None), &sec_fresh()), None);
        assert!(diff_el(
            &sec_built.placeholder(None),
            &col().secure().child(text("run npm now").isolate(4..7, Direction::Rtl)),
        ).is_some());

        // Bug #5: sealed `.isolate()` rejects a fresh node with identical literal marks + uncopied.
        let (inner_built, _) = Built::new(text("run npm now").isolate(4..7, Direction::Ltr), 1.0, false, None);
        assert!(diff_el(&inner_built.placeholder(None), &literal).is_some());

        // Nested memo sealed outside `.secure()` matches fresh unsealed isolate inside `.secure()`.
        let wrapped = col().secure().child(inner_built.placeholder(None));
        assert_eq!(diff_el(&wrapped, &sec_fresh()), None);

        // Bug #6: OOB-only `cold.isolates` is left unsealed and does not false-positive in `diff_el`.
        let make_oob = || {
            let mut e = text("hi");
            e.text.as_mut().unwrap().cold.isolates = Some(Box::new(vec![(0, 99, Direction::Ltr)]));
            e
        };
        let (oob_built, _) = Built::new(make_oob(), 1.0, false, None);
        assert_eq!(diff_el(&oob_built.placeholder(None), &make_oob()), None);
    }
}
