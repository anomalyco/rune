use crate::el::ElFlags;

use super::*;

mod source;

pub(in crate::runtime) use source::{fit_room, fitted, pixel_ratio};
pub(in crate::runtime) use source::{FlattenTarget, Place};
use source::{
    ChildEnv, ColdMeta, FlattenEl, Picture, ScrollXChild, StyleBuf, apply_scroll_x_child,
    merge_path_handlers, picture_key, picture_side,
};

pub(crate) use super::path::in_scope;
pub(in crate::runtime) use super::path::node_path;
use super::path::push_segment;
#[cfg(test)]
use super::path::push_usize;

#[inline]
fn can_take_old_path(old: &Node, path_buf: &str) -> bool {
    !path_buf.is_empty()
        && !old.is_moved_stub()
        && old.path == path_buf
        && old.input.is_none()
        && old.focus.get().is_none_or(|f| f.return_to.is_none())
        && old.handlers.get().is_none_or(|h| h.on_focus_change.is_none() && h.on_focus_within_change.is_none())
}

#[inline]
fn resolve_path_and_id(
    path_buf: &str,
    new_idx: usize,
    memo_ctx: &mut memo_reuse::MemoFlattenCtx<'_>,
) -> (String, NodeId) {
    let old_limit = memo_ctx.old_present_len.min(memo_ctx.old_nodes.len());
    if memo_ctx.committing && memo_ctx.old_cursor < old_limit {
        let oi = memo_ctx.old_cursor;
        if can_take_old_path(&memo_ctx.old_nodes[oi], path_buf) {
            let old = &mut memo_ctx.old_nodes[oi];
            let id = old.id;
            let path = std::mem::take(&mut old.path);
            memo_ctx.taken_paths.push((oi as u32, new_idx as u32));
            memo_ctx.old_cursor = oi + 1;
            return (path, id);
        }
    }
    if let Some(&id) = memo_ctx.path_ids.get(path_buf) {
        if memo_ctx.committing
            && let Some(&oi) = memo_ctx.old_node_index.get(&id)
            && oi < old_limit
            && memo_ctx.old_nodes[oi].id == id
            && can_take_old_path(&memo_ctx.old_nodes[oi], path_buf)
        {
            let old = &mut memo_ctx.old_nodes[oi];
            let path = std::mem::take(&mut old.path);
            memo_ctx.taken_paths.push((oi as u32, new_idx as u32));
            memo_ctx.old_cursor = oi + 1;
            return (path, id);
        }
        return (path_buf.to_owned(), id);
    }
    let path = path_buf.to_owned();
    let id = NodeId(*memo_ctx.next_id);
    *memo_ctx.next_id += 1;
    memo_ctx.path_ids.insert(path.clone(), id);
    (path, id)
}

fn live_text_conflict(t: &TextSpec, input: Option<&InputSpec>) -> Option<&'static str> {
    if input.is_some() {
        Some("it is an editable text field")
    } else if t.redacted {
        Some("it is marked `.secure()`")
    } else if t.cold.positioned.is_some() {
        Some("it is a `positioned_text` element")
    } else if !t.spans.is_empty() {
        Some("it has rich `.spans(..)`")
    } else if t.reveal >= 0.0 {
        Some("it has streaming `.reveal(..)`")
    } else if t.cold.advance_in.is_some() {
        Some("it uses `.advance_in(..)`")
    } else if !t.cold.links.is_empty() {
        Some("it has inline `.link(..)` spans")
    } else if !t.cold.helps.is_empty() {
        Some("it has `.text_help(..)` ranges")
    } else if !t.cold.pills.is_empty() {
        Some("it has inline `.pill(..)` chips")
    } else if !t.cold.isolates.is_empty() {
        Some("it has bidi `.isolate(..)` ranges")
    } else if !t.cold.rings.is_empty() {
        Some("it has span border rings")
    } else if !t.cold.strikes.is_empty() {
        Some("it has `.strike(..)` ranges")
    } else if !t.cold.double_strikes.is_empty() {
        Some("it has `.double_strike(..)` ranges")
    } else if !t.cold.double_underlines.is_empty() {
        Some("it has `.double_underline(..)` ranges")
    } else if !t.cold.overlines.is_empty() {
        Some("it has `.overline(..)` ranges")
    } else if !t.cold.text_decorations.is_empty() {
        Some("it has `.text_decoration(..)` ranges")
    } else if !t.cold.span_boxes.is_empty() {
        Some("it has `.span_box(..)` ranges")
    } else if !t.cold.no_wrap_ranges.is_empty() {
        Some("it has `.no_wrap_range(..)` ranges")
    } else if !t.cold.case_ranges.is_empty() {
        Some("it has `.text_case_range(..)` ranges")
    } else if !t.cold.concealed.is_empty() {
        Some("it has `.conceal(..)` ranges")
    } else if !t.cold.replacements.is_empty() {
        Some("it has `.replace_range(..)` ranges")
    } else if !t.cold.span_styles.is_empty() {
        Some("it has `.span_family(..)` or `.span_features(..)` ranges")
    } else if !t.cold.highlights.is_empty() {
        Some("it has `.text_highlight(..)` ranges")
    } else if !t.cold.line_fills.is_empty() {
        Some("it has `.line_fills(..)`")
    } else if !t.cold.blocks.is_empty() {
        Some("it has rich paragraph blocks")
    } else if !t.cold.soft_breaks.is_empty() {
        Some("it has soft line breaks")
    } else if !t.cold.uncopied.is_empty() {
        Some("it has `.uncopied(..)` ranges")
    } else if !t.cold.a11y_replacements.is_empty() {
        Some("it has `.a11y_replace(..)` or `.a11y_exclude(..)` ranges")
    } else if t.cold.trailing_last_line.is_some() {
        Some("it has `.trailing_on_last_line(..)`")
    } else if !t.cold.line_widgets.is_empty() {
        Some("it has `.line_widget(..)`")
    } else if !t.cold.line_layouts.is_empty() {
        Some("it has `.line_layouts(..)`")
    } else if t.cold.text_columns.is_active() {
        Some("it has `.text_columns(..)`")
    } else {
        None
    }
}

fn prepare_text(
    text: &mut Option<crate::cold::SharedBox<TextSpec>>,
    input: Option<&InputSpec>,
    scale: f32,
    flow: Option<crate::el::Flow>,
) -> (Option<u64>, bool) {
    if let Some(t) = text
        && let dir = crate::el::step_text_dir(t.dir(), crate::el::TextDirEvent::Flatten(flow))
        // A field Ctrl+Shift set reads that way, every line of it — unless byte-order mode locks LTR.
        && let dir = if dir == crate::el::TextDir::ByteOrder {
            dir
        } else {
            input.and_then(|i| i.edit.forced_dir()).map_or(dir, crate::el::TextDir::Fixed)
        }
        && t.dir() != dir
    {
        t.set_dir(dir);
        t.clear_shape();
    }
    if let Some(t) = text
        && t.cold.live.is_some()
        && let Some(reason) = live_text_conflict(t, input)
    {
        #[cfg(debug_assertions)]
        crate::tooling::perf_warn::live_text_ignored(t.cold.live_source, reason);
        #[cfg(not(debug_assertions))]
        let _ = reason;
        t.cold.live = None;
        t.cold.live_reflow = false;
        #[cfg(debug_assertions)]
        {
            t.cold.live_source = None;
        }
    }
    if let Some(t) = text
        && t.cold.live_reflow
        && let Some(live) = t.cold.live.clone()
    {
        let cur = live.get();
        if t.source_text() != &*cur {
            t.replace_content(cur.to_string());
            t.remap_inline_boxes_for_live();
        }
    }
    if let Some(t) = text && t.redacted {
        // Rich links carry URLs and can expose them through hover, copy and tree children.
        let t: &mut TextSpec = t;
        let keep_revealed_deco = input.is_none() && t.cold.secure_revealed;
        t.selectable = false;
        if let Some(cold) = t.cold.get_mut_if_some() {
            cold.text_indent = 0.0;
            if cold.rare.get().is_some() {
                let (strikes, highlights) = if keep_revealed_deco {
                    let rare = &mut *cold.rare;
                    (std::mem::take(&mut rare.strikes), std::mem::take(&mut rare.highlights))
                } else {
                    (Vec::new(), Vec::new())
                };
                cold.clear_content_ranges(true);
                if let Some(rare) = cold.rare.get_mut_if_some() {
                    rare.strikes = strikes;
                    rare.highlights = highlights;
                    rare.trailing_last_line = None;
                    rare.hanging_indent = crate::text::HangingIndent::None;
                    rare.line_layouts.clear();
                    rare.advance_in = None;
                    rare.live = None;
                    rare.live_reflow = false;
                }
            }
        }
    }
    if input.is_some_and(|i| i.edit.is_hidden_multiline()) && let Some(t) = text {
        // The fixed mask stays one line even in a field narrower than twelve bullets.
        if t.wrap { t.wrap = false; }
    } else if input.is_none()
        && let Some(t) = text
        && t.redacted
    {
        t.set_case(None);
        if !t.cold.secure_revealed {
            t.conceal();
        }
    }
    if let Some(pt) = text.as_deref().and_then(TextSpec::positioned) {
        let secure_measure = text.as_ref().is_some_and(|t| t.redacted);
        let vb = pt.view_box_size().map_or(0u64, |[w, h]| {
            u64::from(w.to_bits()).wrapping_mul(0x517c_c1b7_2722_0a95) ^ u64::from(h.to_bits()).rotate_left(17)
        });
        let key = pt.id().wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ vb ^ 0x706f_7369_7469_6f6e;
        return (Some(if secure_measure { 0 } else { key }), secure_measure);
    }
    if input.is_none()
        && text.as_ref().is_some_and(|t| !t.cold.isolates.is_empty() || !t.cold.pills.is_empty())
        && let Some(t) = text
    {
        t.apply_isolates();
    }
    if input.is_none()
        && text.as_ref().is_some_and(|t| t.redacted || t.has_display_projection() || !t.cold.rings.is_empty())
        && let Some(t) = text
    {
        t.apply_case();
    }
    if text.as_ref().is_some_and(|t| t.redacted || t.shape().is_none_or(|s| s.0 != scale.to_bits()))
        && let Some(t) = text
    {
        t.key_shape_with(input, scale);
    }
    let measure = text.as_ref().map(|t| t.shape().map_or(0, |s| s.1) ^ u64::from(t.wrap) ^ (u64::from(t.truncate || t.truncate_fade) << 1)
        ^ ((t.max_lines as u64) << 2)
        ^ (u64::from(input.is_some_and(|i| i.edit.is_revealed()) || t.cold.secure_revealed) << 3)
        ^ (u64::from(t.wrap_anywhere()) << 4) ^ (u64::from(t.greedy()) << 5) ^ (u64::from(t.by_line) << 6)
        ^ ((t.elide() as u64) << 7)
        ^ match t.cold.align_y { Align::Start => 0, Align::Center => 1u64 << 9, Align::End => 2u64 << 9 }
        ^ if t.cold.text_indent == 0.0 { 0 } else { u64::from(t.cold.text_indent.to_bits()).wrapping_mul(0x517c_c1b7_2722_0a95) }
        ^ match t.cold.hanging_indent.hash_bits() { (0, 0) => 0, (tag, bits) => (u64::from(bits) | (u64::from(tag) << 32)).wrapping_mul(0x9e37_79b9_7f4a_7c15) }
        ^ t.cold.advance_in.as_ref().map_or(0, |(run, at)| run.hash.rotate_left(3) ^ (*at as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
        ^ t.cold.trailing_last_line.map_or(0, |tr| 0x7472_6169_6c69_6e67u64 ^ u64::from(tr.gap.to_bits()).wrapping_mul(0x517c_c1b7_2722_0a95) ^ u64::from(tr.child).rotate_left(13))
        ^ crate::text::mix_line_widgets(0, &t.cold.line_widgets)
        ^ crate::text::mix_line_layouts(0, &t.cold.line_layouts)
        ^ super::text_layout::placeholder_measure_key(input, t, scale).rotate_left(29));
    // Secure leaves remeasure without retaining a content-derived dictionary oracle.
    let secure_measure = text.as_ref().is_some_and(|t| t.redacted);
    let measure = if secure_measure { Some(0) } else { measure };
    (measure, secure_measure)
}

/// Text, an icon, and a text field's placeholder, caret and selection that weren't given a
/// colour take the window's foreground ([`Cx::foreground`]), as CSS text takes `color`.
/// A text field with its own [`El::color`] already derives its uninked defaults from that colour.
fn take_foreground(
    text: &mut Option<crate::cold::SharedBox<TextSpec>>,
    input: Option<&mut InputSpec>,
    vis: &mut Visual,
    foreground: Option<Color>,
) {
    let Some(fg) = foreground else { return };
    let text_inked = text.as_ref().is_some_and(|t| t.inked());
    if let Some(t) = text && !t.inked() && t.color != fg {
        t.color = fg;
    }
    if let Some(i) = input && !text_inked {
        if !i.placeholder_inked {
            i.placeholder_color = fg.alpha(0.4);
        }
        if !i.caret_inked {
            i.caret = fg;
        }
        if !i.selection_inked {
            i.selection = fg.alpha(0.2);
        }
    }
    if !vis.icon_inked && vis.icon.as_ref().is_some_and(|(_, c)| *c != fg) && let Some((_, c)) = &mut vis.cold_mut().icon {
        *c = fg;
    }
}

/// The `El::hover_motion_within` pair a node goes by: its own, else its anchor's, else its
/// parent's.
#[inline(always)]
fn inherit_hover_within(
    vis: &Visual,
    above: Option<&crate::el::Anchor>,
    parent: Option<usize>,
    nodes: &[Node],
) -> Option<Rc<(Anim, Anim)>> {
    if vis.hover_within.is_none() && above.is_none() && parent.is_none_or(|p| nodes[p].hover_within.is_none()) {
        return None;
    }
    inherit_hover_within_slow(vis, above, parent, nodes)
}

#[inline(never)]
fn inherit_hover_within_slow(
    vis: &Visual,
    above: Option<&crate::el::Anchor>,
    parent: Option<usize>,
    nodes: &[Node],
) -> Option<Rc<(Anim, Anim)>> {
    vis.hover_within.clone().or_else(|| {
        above
            .and_then(|a| nodes.iter().position(|n| n.key.as_ref() == Some(&a.key)))
            .and_then(|j| nodes[j].hover_within.clone())
            .or_else(|| parent.and_then(|p| nodes[p].hover_within.clone()))
    })
}

#[inline(always)]
fn needs_node_cold(c: &crate::el::ElCold, meta: &ColdMeta) -> bool {
    let base = meta.trace_namespace.is_some() || meta.memo.is_some() || meta.pixel_aspect.is_some() || meta.aspect_fit.is_some()
        || meta.input.is_some() || !meta.focus.is_empty()
        || meta.static_scale.to_bits() != 1.0f32.to_bits()
        || meta.time_scale.to_bits() != 1.0f32.to_bits()
        || c.label.is_some() || c.help.is_some() || c.transition.is_some()
        || !c.live.is_empty() || c.scroll.is_some() || c.matched.is_some()
        || c.wheel_scrolls.is_some()
        || c.stick_bottom_stop.is_some()
        || c.scroll_snap.is_some()
        || c.above.is_some() || c.above_boundary.is_some() || c.span_y_of.is_some() || c.growth.is_some() || c.sticky.is_some()
        || c.portal.as_deref().is_some_and(|p| p.overlay_target.is_some() || p.meta.is_some() || p.escape_band.is_some() || p.owns_portal)
        || c.trace_name.is_some() || c.ride_bottom.is_some() || c.looping.is_some() || c.loop_times.is_some() || c.frame_motion.is_some() || c.opacity_motion.is_some()
        || c.transition_motion.is_some() || c.transition_opacity_motion.is_some() || c.enter_in_instant || c.matched_motion.is_some()
        || c.lead.is_some() || c.glide.is_some() || c.material.is_some() || c.native_view.is_some()
        || c.help_cut || c.help_cut_target.is_some() || c.help_cut_rest != 0 || c.help_side.is_some() || c.help_delay.is_some() || c.help_anchor.is_some() || c.help_open || !c.data.is_empty()
        || c.trailing_space_on_double_click.is_some()
        || c.scroll_axes != crate::el::ScrollAxes::Y
        || c.scroll_edges != crate::el::ScrollEdges::default()
        || c.a11y != crate::el::A11y::default();
    #[cfg(debug_assertions)]
    let base = base || c.scroll_source.is_some();
    base
}

#[inline(always)]
fn node_cold_meta_only(meta: ColdMeta) -> NodeCold {
    NodeCold {
        elided: None,
        input: meta.input,
        focus: meta.focus,
        static_scale: meta.static_scale,
        time_scale: meta.time_scale,
        trace_name: None, trace_namespace: meta.trace_namespace, ride_bottom: None, label: None, live: Vec::new(),
        run_layout: None, tabular_layout: None, live_text_seen: None, live_placeholder: None, looping: None, loop_times: None, frame_motion: None, opacity_motion: None, lead: None,
        transition: None, transition_motion: None, transition_opacity_motion: None, enter_in_instant: false, matched: None, matched_motion: None, above: None, above_boundary: None, portal: None, span_y_of: None, resolved_anchor: None, scroll: None, scroll_axes: crate::el::ScrollAxes::Y,
        scroll_edges: crate::el::ScrollEdges::default(), wheel_scrolls: None, stick_bottom_stop: None, scroll_snap: None, sticky: None, growth: None, glide: None,
        a11y: crate::el::A11y::EMPTY, pixel_aspect: meta.pixel_aspect, aspect_fit: meta.aspect_fit,
        material: None, native_view: None, help: None, help_icons: Vec::new(), help_cut: false, help_cut_target: None, help_cut_rest: 0, help_side: None, help_delay: None, help_anchor: None, help_open: false, data: Vec::new(),
        trailing_space_on_double_click: None,
        memo: meta.memo,
        #[cfg(debug_assertions)]
        scroll_source: None,
    }
}

macro_rules! take_field {
    (move, $e:expr) => { $e };
    (clone, $e:expr) => { $e.clone() };
}

macro_rules! take_portal {
    (move, $e:expr) => { $e.and_then(|p| (*p).into_node()) };
    (clone, $e:expr) => { $e.as_deref().and_then(crate::el::ElPortalCold::to_node) };
}

macro_rules! node_cold_from {
    ($mode:ident, $c:ident, $m:ident) => {{
        let mut above = take_field!($mode, $c.above);
        if $m.mirror && let Some(a) = &mut above { crate::el::mirror_anchor(a); }
        let matched = take_field!($mode, $c.matched).map(|id| (id, $c.motion));
        let help_side = if $m.mirror { $c.help_side.map(crate::el::mirror_side) } else { $c.help_side };
        NodeCold {
            elided: None,
            input: $m.input,
            focus: $m.focus,
            static_scale: $m.static_scale,
            time_scale: $m.time_scale,
            trace_name: $c.trace_name, trace_namespace: $m.trace_namespace,
            ride_bottom: $c.ride_bottom,
            label: take_field!($mode, $c.label), live: take_field!($mode, $c.live),
            run_layout: None, tabular_layout: None, live_text_seen: None, live_placeholder: None,
            looping: take_field!($mode, $c.looping), loop_times: $c.loop_times, frame_motion: take_field!($mode, $c.frame_motion),
            opacity_motion: take_field!($mode, $c.opacity_motion), lead: $c.lead,
            transition: take_field!($mode, $c.transition), transition_motion: take_field!($mode, $c.transition_motion), transition_opacity_motion: take_field!($mode, $c.transition_opacity_motion),
            enter_in_instant: $c.enter_in_instant,
            matched, matched_motion: take_field!($mode, $c.matched_motion), above, above_boundary: take_field!($mode, $c.above_boundary), portal: take_portal!($mode, $c.portal), span_y_of: take_field!($mode, $c.span_y_of), resolved_anchor: None,
            scroll: $c.scroll, scroll_axes: $c.scroll_axes, scroll_edges: $c.scroll_edges,
            wheel_scrolls: take_field!($mode, $c.wheel_scrolls),
            stick_bottom_stop: take_field!($mode, $c.stick_bottom_stop),
            scroll_snap: take_field!($mode, $c.scroll_snap),
            sticky: take_field!($mode, $c.sticky), growth: take_field!($mode, $c.growth),
            glide: $c.glide, a11y: take_field!($mode, $c.a11y),
            pixel_aspect: $m.pixel_aspect, aspect_fit: $m.aspect_fit, material: $c.material, native_view: take_field!($mode, $c.native_view),
            help: take_field!($mode, $c.help), help_icons: take_field!($mode, $c.help_icons), help_cut: $c.help_cut, help_cut_target: take_field!($mode, $c.help_cut_target), help_cut_rest: $c.help_cut_rest, help_side, help_delay: $c.help_delay, help_anchor: take_field!($mode, $c.help_anchor), help_open: $c.help_open,
            data: take_field!($mode, $c.data),
            trailing_space_on_double_click: $c.trailing_space_on_double_click,
            memo: $m.memo,
            #[cfg(debug_assertions)]
            scroll_source: $c.scroll_source,
        }
    }};
}

#[inline(never)]
fn pack_cold_owned(cold: crate::cold::Cold<crate::el::ElCold>, meta: ColdMeta) -> crate::cold::Cold<NodeCold> {
    let Some(c_ref) = cold.get() else { return crate::cold::Cold::from_owned(node_cold_meta_only(meta)); };
    if !needs_node_cold(c_ref, &meta) { return crate::cold::Cold::default(); }
    let c = cold.into_owned();
    crate::cold::Cold::from_owned(node_cold_from!(move, c, meta))
}

#[inline(never)]
fn pack_cold_ref(c: Option<&crate::el::ElCold>, meta: ColdMeta) -> crate::cold::Cold<NodeCold> {
    let Some(c) = c else { return crate::cold::Cold::from_owned(node_cold_meta_only(meta)); };
    if !needs_node_cold(c, &meta) { return crate::cold::Cold::default(); }
    crate::cold::Cold::from_owned(node_cold_from!(clone, c, meta))
}

pub(in crate::runtime) fn flatten_with_buf(el: El, at: Place, t: &mut FlattenTarget<'_, '_>) -> (SlotId, bool) {
    if t.path_buf.capacity() < t.path_buf.len() + 128 { t.path_buf.reserve(128); }
    flatten_owned(el, at, t)
}

// Keep both monomorphizations in this module's codegen unit alongside its private helpers
// (`push_segment`, `prepare_text`, `take_foreground`, `inherit_hover_within`, `pack_cold_*`)
// so LLVM retains intra-CGU attributes and layout under `codegen-units = 16, lto = false`.
#[inline(never)]
fn flatten_owned(el: El, at: Place, t: &mut FlattenTarget<'_, '_>) -> (SlotId, bool) {
    rune_taffy::maybe_grow(|| flatten_node(el, at, t))
}

#[inline(never)]
fn flatten_ref(el: &El, at: Place, t: &mut FlattenTarget<'_, '_>) -> (SlotId, bool) {
    rune_taffy::maybe_grow(|| flatten_node(el, at, t))
}

#[inline(always)]
fn flatten_node<E: FlattenEl>(mut el: E, at: Place, t: &mut FlattenTarget<'_, '_>) -> (SlotId, bool) {
    let Place { parent, index, motion, in_row, parent_row, parent_sx } = at;
    let scale = t.scale;
    let el_ref = el.as_el();
    if parent_sx.is_none()
        && let Some(slot) = memo_reuse::try_reuse_memo(el_ref, parent, t.path_buf, index, motion, in_row, scale, t.taffy, t.nodes, t.memo_ctx)
    {
        return (slot, false);
    }
    if let crate::el::VirtualFlat::Reuse(list_id) = el_ref.cold.virtual_flat {
        if parent_sx.is_none()
            && let Some(slot) = memo_reuse::try_reuse_virtual_list(el_ref, list_id.get(), parent, t.path_buf, index, motion, in_row, scale, t.taffy, t.nodes, t.memo_ctx)
        {
            return (slot, false);
        }
        t.memo_ctx.missed_virtual_memo = true;
    }
    if el_ref.flags.has(ElFlags::HAS_VIRTUAL) && el_ref.memo.is_some() {
        t.memo_ctx.missed_virtual_memo = true;
    }
    let (record_built, record_list) = if parent_sx.is_none() {
        let built_pair = el_ref.memo_built().filter(|b| b.reusable && memo_reuse::same_root_el(el_ref, b, false))
            .map(|b| (b.id, false))
            .or_else(|| el_ref.cold.expanded_memo.as_ref().filter(|b| b.reusable && memo_reuse::same_root_el(el_ref, b, true)).map(|b| (b.id, true)));
        let list_id = match el_ref.cold.virtual_flat {
            crate::el::VirtualFlat::Record(id) => Some(id.get()),
            _ => None,
        };
        if built_pair.is_some() || list_id.is_some() {
            let (inherited, hover_within) = memo_reuse::inherited_for(parent, t.nodes, motion, in_row, scale, t.memo_ctx.foreground);
            (
                built_pair.map(|(id, expanded)| (id, expanded, inherited, hover_within.clone())),
                list_id.map(|id| (id, inherited, hover_within)),
            )
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };
    let portal_meta = el_ref.cold.get()
        .and_then(|c| c.portal.as_deref())
        .and_then(|p| p.meta.as_ref());
    let prev_len = t.path_buf.len();
    let saved_path = if let Some(meta) = portal_meta {
        let saved = std::mem::take(t.path_buf);
        super::path::push_portal_root(t.path_buf, &meta.owner_path, meta.slot, el_ref.key.as_deref());
        Some(saved)
    } else {
        push_segment(t.path_buf, el_ref.key.as_deref(), index);
        None
    };
    let me = t.nodes.len();
    let (path, id) = resolve_path_and_id(t.path_buf, me, t.memo_ctx);
    let motion = el_ref.cold.motion.or_else(|| portal_meta.and_then(|m| m.owner_motion)).unwrap_or(motion);
    let parent_is_stack = parent.is_some_and(|p| t.nodes[p].growth.is_some());
    let flags = el_ref.flags;
    let animate_layout = flags.has(ElFlags::ANIMATE_LAYOUT);
    let in_row = if (el_ref.cold.above.is_some() || portal_meta.is_some()) && (animate_layout || in_row == RowLayout::Horizontal) {
        RowLayout::Free
    } else if animate_layout && in_row == RowLayout::Snaps {
        RowLayout::Horizontal
    } else {
        in_row
    };
    let animated_changes = el_ref.cold.animated_changes;
    let instant_changes = flags.has(ElFlags::INSTANT_CHANGES)
        || ((portal_meta.is_some_and(|m| m.owner_instant_changes) || parent.is_some_and(|p| t.nodes[p].instant_changes())) && !animated_changes);
    let instant_entrances = el_ref.cold.instant_entrances
        || portal_meta.is_some_and(|m| m.owner_instant_entrances)
        || parent.is_some_and(|p| t.nodes[p].instant_entrances());
    let trace_namespace = el_ref.cold.trace_namespace
        .or_else(|| portal_meta.and_then(|m| m.owner_trace_namespace))
        .or_else(|| parent.and_then(|p| t.nodes[p].trace_namespace));
    let memo = el_ref.memo.as_ref().and_then(|b| b.identity.clone()).or_else(|| {
        el_ref.cold.get().and_then(|c| {
            c.expanded_memo.as_ref().and_then(|b| b.identity.clone()).or_else(|| c.memo_identity.clone())
        })
    });
    let parent_flow = match portal_meta {
        Some(m) if m.owner_directed => m.owner_flow,
        _ => parent.map_or(crate::el::Flow::Ltr, |p| t.nodes[p].flow),
    };
    let (flow, dir_effect) = crate::el::step_direction(parent_flow, crate::el::DirEvent::of(el_ref));
    let directed = flags.dir().is_some()
        || portal_meta.is_some_and(|m| m.owner_directed)
        || parent.is_some_and(|p| t.nodes[p].directed());
    let inert = flags.has(ElFlags::INERT)
        || portal_meta.is_some_and(|m| m.owner_inert)
        || parent.is_some_and(|p| t.nodes[p].inert);
    let selection_off = crate::el::selection_off(
        el_ref.cold.selection_enabled,
        portal_meta.is_some_and(|m| m.owner_selection_off) || parent.is_some_and(|p| t.nodes[p].selection_off),
    );
    let mirror = dir_effect == crate::el::DirEffect::Mirror;
    let (mut s, mut input) = el.new_scratch();
    if let Some(sx) = parent_sx { apply_scroll_x_child(el.style_mut(&mut s), sx); }
    let (measure, secure_measure) = {
        let text = el.text_mut(&mut s);
        if text.is_some() { prepare_text(text, input.as_deref(), scale, directed.then_some(flow)) } else { (None, false) }
    };
    if t.memo_ctx.foreground.is_some() {
        let (text_m, vis_m) = el.text_and_vis_mut(&mut s);
        take_foreground(text_m, input.as_deref_mut(), vis_m, t.memo_ctx.foreground);
    }
    if el.vis(&s).border_layout {
        let (style, vis) = el.style_mut_and_vis(&mut s);
        device::border(style, vis, scale);
    }
    if let Some(metrics) = el.as_el().cold.list_disc { device::disc(el.style_mut(&mut s), metrics, scale); }
    if mirror {
        crate::el::mirror_visual(el.vis_mut(&mut s));
        if el.as_el().text.as_deref().is_some_and(TextSpec::has_text_gradient)
            && let Some(t) = el.text_mut(&mut s)
            && let Some(grad) = t.cold.text_gradient.as_deref_mut()
        {
            grad.mirror_x();
        }
    }
    let hover_within = inherit_hover_within(el.vis(&s), el.as_el().cold.above.as_ref(), parent, t.nodes);
    let pixel_aspect = el.vis(&s).pixels.as_ref()
        .filter(|_| {
            el.vis(&s).pixels_wrap.is_none() && {
                let st = el.style(&s);
                let sz = st.size();
                st.aspect_ratio().is_none() && sz.width.is_auto() != sz.height.is_auto()
            }
        })
        .map(pixel_ratio);
    let picture = pixel_aspect.filter(|&r| r > 0.0).map(|ratio| (ratio, picture_side(el.style_mut(&mut s))));
    if let Some((ratio, Picture::Styled)) = picture { el.style_mut(&mut s).set_aspect_ratio(Some(ratio)); }
    let measure = measure.or(picture.filter(|p| p.1 == Picture::Measured).map(|p| picture_key(p.0)));
    let aspect_fit = {
        let af = el.as_el().cold.aspect_fit;
        (af > 0.0).then(|| {
            let room = fit_room(el.style(&s), parent_row);
            Box::new((af, el.replace_style(&mut s, room)))
        })
    };
    let child_sx = {
        let r = el.as_el();
        let c = &*r.cold;
        if c.scroll.is_some() && c.scroll_axes.x() {
            let scroll_axes = c.scroll_axes;
            let total_children = r.memo.as_ref().map_or(0, |b| b.children.children.len()) + r.children.len();
            if total_children == 1 {
                el.style_mut(&mut s).set_flex_direction(FlexDirection::Row);
                Some(ScrollXChild::Single { vertical: scroll_axes.y() })
            } else {
                if !scroll_axes.y() { el.style_mut(&mut s).set_flex_direction(FlexDirection::Row); }
                Some(ScrollXChild::Many { vertical: scroll_axes.y() })
            }
        } else {
            None
        }
    };
    let el_r = el.as_el();
    let role = el_r.role_name();
    let pin = crate::el::Pin::of(el_r);
    let vis_flags = el_r.vis_flags;
    let static_scale = el_r.scale;
    let time_scale = el_r.cold.time_scale;
    let option_as_alt = el_r.cold.option_as_alt;
    let ime_purpose = el_r.cold.ime_purpose;
    let window_drag = el_r.window_drag_mode();
    let virtual_list = el_r.cold.virtual_estimate.is_some();
    let virtual_items = el_r.cold.virtual_items.is_some();
    let mut focus = el_r.cold.focus.clone();
    if (focus.disabled || focus.opt_out) && (focus.enabled || !focus.opt_out) {
        let f = &mut *focus;
        f.enabled = false;
        f.opt_out = true;
    }
    let on_path = el_r.cold.get().and_then(|c| c.on_path.clone());
    let child_count = if on_path.is_some() {
        el_r.memo.as_ref().map_or(0, |b| b.children.children.len()) + el_r.children.len()
    } else {
        0
    };
    if parent.is_some()
        && let Some(c) = el.as_el().cold.get()
        && !c.live.is_empty()
    {
        let mut live_w: Option<Dimension> = None;
        let mut live_h: Option<Dimension> = None;
        let prev_old = (t.memo_ctx.committing && !t.memo_ctx.lands)
            .then(|| t.memo_ctx.old_node_index.get(&id).copied())
            .flatten()
            .filter(|&oi| oi < t.memo_ctx.old_present_len && oi < t.memo_ctx.old_nodes.len())
            .map(|oi| &t.memo_ctx.old_nodes[oi])
            .filter(|old| !old.is_moved_stub() && old.id == id);
        for b in &c.live {
            let is_height = match b.property {
                crate::live::Property::Width => false,
                crate::live::Property::Height => true,
                _ => continue,
            };
            // Keep an in-flight smoothed spring's last laid-out Taffy length across unrelated commits
            // (and debug live_only checks) instead of jumping to its resting target.
            let dim = if b.enter.is_some()
                && let Some(old) = prev_old
                && old.cold.get().is_some_and(|oc| {
                    oc.live.iter().any(|pb| pb.property == b.property && std::sync::Arc::ptr_eq(&pb.source, &b.source))
                })
            {
                let sz = t.taffy.style(old.taffy).size();
                Some(if is_height { sz.height } else { sz.width })
            } else {
                let raw = match t.memo_ctx.live_clock {
                    Some((clock, now)) => Some(b.peek_f32_at(clock, now)),
                    None => b.peek_f32(),
                };
                raw.and_then(super::live_size::sanitize_live_size).map(length)
            };
            if is_height { live_h = dim; } else { live_w = dim; }
        }
        if let Some(w) = live_w { el.style_mut(&mut s).set_width(w); }
        if let Some(h) = live_h { el.style_mut(&mut s).set_height(h); }
    }
    let (key, mut handlers, mut text, vis, cold, style, children) = el.finish(s);
    if selection_off { crate::el::apply_selection_off(&mut text, &mut handlers); }
    let extra_children = if let Some(bind) = on_path {
        let mut patch = crate::el::PathBind::default();
        bind(&path, &mut patch);
        merge_path_handlers(&mut handlers, &mut patch);
        patch.children
    } else {
        Vec::new()
    };
    let in_flow = {
        let st = style.as_ref();
        !matches!(st.position(), Position::Absolute | Position::Fixed) && st.display() != Display::None
    };
    let cold = if E::cold_is_empty(&cold)
        && trace_namespace.is_none()
        && memo.is_none()
        && pixel_aspect.is_none()
        && aspect_fit.is_none()
        && input.is_none()
        && focus.is_empty()
        && static_scale.to_bits() == 1.0f32.to_bits()
        && time_scale.to_bits() == 1.0f32.to_bits()
    {
        crate::cold::Cold::default()
    } else {
        E::pack_cold(cold, ColdMeta { trace_namespace, memo, mirror, pixel_aspect, aspect_fit, input, focus, static_scale, time_scale })
    };
    let mut node_flags = types::NodeFlags::default();
    node_flags.set_in_row(in_row);
    node_flags.set(types::NodeFlags::WIDTH_LEADS, flags.has(ElFlags::WIDTH_LEADS));
    node_flags.set(types::NodeFlags::INSTANT_CHANGES, instant_changes);
    node_flags.set(types::NodeFlags::ANIMATED_CHANGES, animated_changes);
    node_flags.set(types::NodeFlags::INSTANT_ENTRANCES, instant_entrances);
    node_flags.set(types::NodeFlags::STREAMING, flags.has(ElFlags::STREAMING));
    node_flags.set(types::NodeFlags::WHOLE, flags.has(ElFlags::WHOLE));
    node_flags.set(types::NodeFlags::DIRECTED, directed);
    node_flags.set_pin(pin);
    node_flags.set(types::NodeFlags::VIRTUAL_MOUNT, flags.has(ElFlags::VIRTUAL_MOUNT));
    node_flags.set(types::NodeFlags::VIRTUAL_LIST, virtual_list);
    node_flags.set(types::NodeFlags::VIRTUAL_ITEMS, virtual_items);
    node_flags.set(types::NodeFlags::SELECTION_GROUP, flags.has(ElFlags::SELECTION_GROUP));
    node_flags.set_window_drag(window_drag);
    node_flags.set(types::NodeFlags::IME_CURSOR, flags.has(ElFlags::IME_CURSOR));
    node_flags.set_ime_option_as_alt(option_as_alt);
    node_flags.set_ime_purpose(ime_purpose);
    node_flags.set(types::NodeFlags::IN_FLOW, in_flow);
    node_flags.set(types::NodeFlags::REBUILT, true);
    node_flags.set(types::NodeFlags::REPAINTED, true);
    t.nodes.push(Node {
        id, path, key, role, parent, text, text_layout: None,
        handlers, cold, vis, hover_within, text_epoch: 0,
        target: [0.0; 4], local: MRect::ZERO, inset: [0.0; 4],
        motion, taffy: SlotId(0), epoch: crate::runtime::paint_keep::next_epoch(),
        flags: node_flags, vis_flags, inert, selection_off, flow,
    });
    if t.nodes[me].focus.caret_browsing
        && !t.nodes[me].focus.opt_out
        && !selection_off
        && t.nodes[me].input.is_none()
        && (t.nodes[me].selection_group() || t.nodes[me].text.as_ref().is_some_and(|t| t.selectable && !t.redacted))
    {
        t.nodes[me].cold_mut().focus.enabled = true;
    }
    let child_in_row = match in_row {
        RowLayout::Free if parent_is_stack => if animate_layout { RowLayout::Horizontal } else { RowLayout::Snaps },
        r => r,
    };
    let row = matches!(style.as_ref().flex_direction(), FlexDirection::Row | FlexDirection::RowReverse);
    let attach_taffy = t.nodes[me].text.as_ref().is_none_or(|t| t.cold.inline_boxes.is_empty() && t.cold.trailing_last_line.is_none() && t.cold.line_widgets.is_empty());
    let child_mark = t.taffy.begin_children();
    let env = ChildEnv { me, motion, in_row: child_in_row, row, sx: child_sx, attach_taffy };
    let mut children_dirty = E::flatten_children(children, env, t);
    for (k, extra) in extra_children.into_iter().enumerate() {
        let (kid, kid_dirty) = flatten_owned(extra, env.place(child_count + k), t);
        if attach_taffy { t.taffy.push_child(kid); }
        children_dirty |= kid_dirty;
    }
    if let Some(saved) = saved_path {
        *t.path_buf = saved;
    } else {
        t.path_buf.truncate(prev_len);
    }
    let (slot, dirty) = t.taffy.sync_node(id.0, me as u32, style.into_owned(), measure, secure_measure, child_mark, children_dirty);
    t.nodes[me].taffy = slot;
    let needs_row_check = record_list.is_some() || record_built.as_ref().is_some_and(|(_, expanded, ..)| *expanded);
    let rows_reusable = !needs_row_check || memo_reuse::nodes_reusable(&t.nodes[me..]);
    if rows_reusable {
        if let Some((built_id, _, inherited, hover_within)) = record_built {
            t.memo_ctx.pending.push(memo_reuse::PendingFlat {
                built_id, is_list: false, start: me, len: t.nodes.len() - me, inherited, hover_within,
            });
        }
        if let Some((list_id, inherited, hover_within)) = record_list {
            t.memo_ctx.pending.push(memo_reuse::PendingFlat {
                built_id: list_id, is_list: true, start: me, len: t.nodes.len() - me, inherited, hover_within,
            });
        }
    }
    (slot, dirty)
}

#[cfg(test)]
#[path = "flatten_tests.rs"]
mod flatten_tests;
