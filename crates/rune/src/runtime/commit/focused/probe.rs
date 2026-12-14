//! Eligibility predicates, definite-size ancestor checks, and node-equality verification for
//! [`super`] focused-input commits and purity probes.

use super::*;
use crate::edit::Key;

pub(super) fn is_pure_focused_action(
    action: &Action,
    inp: &InputSpec,
    app_ime_composing: bool,
) -> bool {
    match action {
        Action::Ime(Ime::Preedit(..) | Ime::Commit(_) | Ime::Select(_)) => !app_ime_composing,
        Action::EditCommands(_) => true,
        Action::Key {
            ev,
            stage: false,
            ..
        } => {
            if ev.mods.alt || ev.mods.cmd || ev.mods.ctrl || ev.mods.logo {
                return false;
            }
            match &ev.key {
                Key::Text(_)
                | Key::Backspace
                | Key::Delete
                | Key::Left
                | Key::Right
                | Key::Up
                | Key::Down
                | Key::Home
                | Key::End => true,
                Key::Enter => {
                    !inp.single_line
                        && inp.edit.return_inserts_newline()
                        && inp.submit.is_none()
                        && !ev.mods.shift
                }
                _ => false,
            }
        }
        _ => false,
    }
}

pub(super) fn focused_node_in_place_eligible(
    node: &Node,
    live: &crate::edit::TextEdit,
    text_epoch: u64,
) -> bool {
    let Some(inp) = node.input.as_deref() else {
        return false;
    };
    let Some(spec) = node.text_spec() else {
        return false;
    };
    if node.text_layout().is_none() || node.text_epoch() != text_epoch {
        return false;
    }
    if live.is_secure()
        || live.is_rich()
        || !live.is_plain()
        || live.has_display_transforms()
        || inp.edit.is_rich()
        || !inp.edit.is_plain()
        || inp.edit.has_display_transforms()
        || inp.concealed_override.is_some()
        || inp.replacements_override.is_some()
    {
        return false;
    }
    if !inp.decorations.is_empty()
        || !inp.decoration_strikes.is_empty()
        || !inp.decoration_double_strikes.is_empty()
        || !inp.decoration_double_underlines.is_empty()
        || !inp.decoration_overlines.is_empty()
        || !inp.decoration_lines.is_empty()
        || !inp.highlights.is_empty()
        || !inp.line_fills.is_empty()
        || !inp.line_widgets.is_empty()
        || !inp.line_layouts.is_empty()
        || !inp.no_wrap_ranges.is_empty()
        || !inp.span_styles.is_empty()
        || !inp.spellcheck_skip.is_empty()
    {
        return false;
    }
    if !spec.spans.is_empty()
        || !spec.cold.blocks.is_empty()
        || !spec.cold.pills.is_empty()
        || !spec.cold.span_boxes.is_empty()
        || !spec.cold.inline_boxes.is_empty()
        || !spec.cold.line_widgets.is_empty()
        || !spec.cold.no_wrap_ranges.is_empty()
        || !spec.cold.span_styles.is_empty()
        || !spec.cold.line_layouts.is_empty()
        || !spec.cold.highlights.is_empty()
        || !spec.cold.line_fills.is_empty()
        || !spec.cold.strikes.is_empty()
        || !spec.cold.soft_breaks.is_empty()
        || spec.cold.trailing_last_line.is_some()
        || spec.cold.live.is_some()
        || spec.cold.advance_in.is_some()
        || spec.cold.text_columns.is_active()
        || spec.positioned().is_some()
        || spec.has_text_path()
        || spec.has_display_projection()
        || spec.reveal >= 0.0
        || spec.truncate
        || spec.truncate_fade
        || spec.max_lines > 0
    {
        return false;
    }
    true
}

pub(super) fn node_has_definite_width(taffy: &LayoutEngine, nodes: &[Node], idx: usize) -> bool {
    use taffy::util::MaybeResolve;
    let mut cur = Some(idx);
    let mut steps = 0usize;
    while let Some(i) = cur {
        let Some(n) = nodes.get(i) else { return false };
        let st = taffy.style(n.taffy);
        let w = st.size().width;
        if !w.is_auto() && w.maybe_resolve(None, |_, _| 0.0).is_some() {
            return true;
        }
        let pct = !w.is_auto() && w.maybe_resolve(Some(1.0), |_, _| 0.0).is_some();
        let flex_row_fixed = !pct
            && st.flex_grow() > 0.0
            && !st.flex_basis().is_auto()
            && !st.min_size().width.is_auto()
            && n.parent().is_some_and(|p| {
                let ps = taffy.style(nodes[p].taffy);
                ps.display() == Display::Flex
                    && matches!(
                        ps.flex_direction(),
                        FlexDirection::Row | FlexDirection::RowReverse
                    )
            });
        if !pct && !flex_row_fixed {
            return false;
        }
        if i == 0 {
            return true;
        }
        steps += 1;
        if steps > nodes.len() {
            return false;
        }
        cur = n.parent();
    }
    false
}

pub(super) fn node_has_definite_height(taffy: &LayoutEngine, nodes: &[Node], idx: usize) -> bool {
    use taffy::util::MaybeResolve;
    let mut cur = Some(idx);
    let mut steps = 0usize;
    while let Some(i) = cur {
        let Some(n) = nodes.get(i) else { return false };
        let st = taffy.style(n.taffy);
        let h = st.size().height;
        if !h.is_auto() && h.maybe_resolve(None, |_, _| 0.0).is_some() {
            return true;
        }
        let pct = !h.is_auto() && h.maybe_resolve(Some(1.0), |_, _| 0.0).is_some();
        let flex_col_fixed = !pct
            && st.flex_grow() > 0.0
            && !st.flex_basis().is_auto()
            && !st.min_size().height.is_auto()
            && n.parent().is_some_and(|p| {
                let ps = taffy.style(nodes[p].taffy);
                ps.display() == Display::Flex
                    && matches!(
                        ps.flex_direction(),
                        FlexDirection::Column | FlexDirection::ColumnReverse
                    )
            });
        if !pct && !flex_col_fixed {
            return false;
        }
        if i == 0 {
            return true;
        }
        steps += 1;
        if steps > nodes.len() {
            return false;
        }
        cur = n.parent();
    }
    false
}

pub(super) fn probe_nodes_pure(
    old: &[Node],
    new: &[Node],
    reused: &[memo_reuse::ReusedSpan],
    focused_idx: usize,
    node_id: NodeId,
    region_path: Option<&str>,
) -> bool {
    if let Some(rpath) = region_path {
        let Some(old_start) = old.iter().position(|n| n.path.as_str() == rpath) else {
            return false;
        };
        let Some(new_start) = new.iter().position(|n| n.path.as_str() == rpath) else {
            return false;
        };
        if old_start != new_start {
            return false;
        }
        let mut old_end = old_start + 1;
        while old_end < old.len() && old[old_end].parent().is_some_and(|p| p >= old_start) {
            old_end += 1;
        }
        let mut new_end = new_start + 1;
        while new_end < new.len() && new[new_end].parent().is_some_and(|p| p >= new_start) {
            new_end += 1;
        }
        if old.len() - old_end != new.len() - new_end {
            return false;
        }
        let container_same_size = old[old_start].local.w.to_bits()
            == new[new_start].local.w.to_bits()
            && old[old_start].local.h.to_bits() == new[new_start].local.h.to_bits();
        if !same_sibling_node(&old[old_start], &new[new_start], container_same_size) {
            return false;
        }
        let mut span_idx = 0usize;
        for i in 0..old_start {
            if !same_node_or_reused(old, new, reused, &mut span_idx, i, i, container_same_size) {
                return false;
            }
        }
        for k in 0..(old.len() - old_end) {
            if !same_node_or_reused(
                old,
                new,
                reused,
                &mut span_idx,
                old_end + k,
                new_end + k,
                container_same_size,
            ) {
                return false;
            }
        }
        return true;
    }
    if old.len() != new.len() || focused_idx >= new.len() {
        return false;
    }
    if old[focused_idx].id != node_id || new[focused_idx].id != node_id {
        return false;
    }
    if !same_focused_node_shell(&old[focused_idx], &new[focused_idx]) {
        return false;
    }
    let focused_same_size = old[focused_idx].local.w.to_bits()
        == new[focused_idx].local.w.to_bits()
        && old[focused_idx].local.h.to_bits() == new[focused_idx].local.h.to_bits();
    let mut span_idx = 0usize;
    let mut i = 0usize;
    while i < old.len() {
        if i == focused_idx {
            i += 1;
            continue;
        }
        while span_idx < reused.len()
            && reused[span_idx].new_start + reused[span_idx].len <= i
        {
            span_idx += 1;
        }
        if let Some(span) = reused.get(span_idx)
            && i >= span.new_start
            && i < span.new_start + span.len
        {
            if span.same_path
                && span.old_start == span.new_start
                && (focused_idx < span.new_start || focused_idx >= span.new_start + span.len)
            {
                i = span.new_start + span.len;
                continue;
            }
            if old[i].is_moved_stub() {
                return false;
            }
        }
        if old[i].is_moved_stub()
            || new[i].is_moved_stub()
            || !same_sibling_node(&old[i], &new[i], focused_same_size)
        {
            return false;
        }
        i += 1;
    }
    true
}

fn same_node_or_reused(
    old: &[Node],
    new: &[Node],
    reused: &[memo_reuse::ReusedSpan],
    span_idx: &mut usize,
    oi: usize,
    ni: usize,
    check_size: bool,
) -> bool {
    while *span_idx < reused.len()
        && reused[*span_idx].new_start + reused[*span_idx].len <= ni
    {
        *span_idx += 1;
    }
    if let Some(span) = reused.get(*span_idx)
        && ni >= span.new_start
        && ni < span.new_start + span.len
        && span.same_path
        && span.old_start + (ni - span.new_start) == oi
    {
        return true;
    }
    !old[oi].is_moved_stub()
        && !new[ni].is_moved_stub()
        && same_sibling_node(&old[oi], &new[ni], check_size)
}

fn same_sibling_node(old: &Node, new: &Node, check_size: bool) -> bool {
    if old.id != new.id
        || old.path != new.path
        || old.key != new.key
        || old.role_tag != new.role_tag
        || old.vis_flags != new.vis_flags
        || !old.flags.same_for_epoch(new.flags)
        || old.a11y != new.a11y
        || old.label != new.label
        || old.help != new.help
        || old.focus.enabled != new.focus.enabled
        || old.focus.disabled != new.focus.disabled
        || old.focus.opt_out != new.focus.opt_out
        || old.focus.order != new.focus.order
        || old.focus.selected != new.focus.selected
        || old.scroll != new.scroll
        || !memo_reuse::same_visual(&old.vis, &new.vis)
    {
        return false;
    }
    if check_size
        && (old.local.w.to_bits() != new.local.w.to_bits()
            || old.local.h.to_bits() != new.local.h.to_bits())
    {
        return false;
    }
    let same_text = match (old.text_spec(), new.text_spec()) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.style == b.style
                && a.color == b.color
                && a.wrap == b.wrap
                && a.align == b.align
                && a.truncate == b.truncate
                && a.truncate_fade == b.truncate_fade
                && a.max_lines == b.max_lines
                && a.exact_lines == b.exact_lines
                && a.justify == b.justify
                && a.dir() == b.dir()
                && a.display_str(old.input.as_deref()) == b.display_str(new.input.as_deref())
                && a.spans.as_slice() == b.spans.as_slice()
        }
        _ => false,
    };
    if !same_text {
        return false;
    }
    match (old.input.as_deref(), new.input.as_deref()) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.edit.text == b.edit.text
                && a.edit.focused == b.edit.focused
                && a.placeholder == b.placeholder
        }
        _ => false,
    }
}

fn same_focused_node_shell(old: &Node, new: &Node) -> bool {
    if old.id != new.id
        || old.path != new.path
        || old.key != new.key
        || old.parent() != new.parent()
        || old.role_tag != new.role_tag
        || old.vis_flags != new.vis_flags
        || !old.flags.same_for_epoch(new.flags)
        || old.a11y != new.a11y
        || old.label != new.label
        || old.help != new.help
        || old.focus.disabled != new.focus.disabled
        || old.focus.opt_out != new.focus.opt_out
        || !memo_reuse::same_visual(&old.vis, &new.vis)
    {
        return false;
    }
    let (Some(a), Some(b)) = (old.text_spec(), new.text_spec()) else {
        return false;
    };
    if a.style != b.style
        || a.color != b.color
        || a.wrap != b.wrap
        || a.align != b.align
        || a.truncate != b.truncate
        || a.truncate_fade != b.truncate_fade
        || a.max_lines != b.max_lines
        || a.exact_lines != b.exact_lines
        || a.justify != b.justify
        || a.dir() != b.dir()
        || !a.spans.is_empty()
        || !b.spans.is_empty()
    {
        return false;
    }
    let (Some(ia), Some(ib)) = (old.input.as_deref(), new.input.as_deref()) else {
        return false;
    };
    ia.single_line == ib.single_line
        && ia.placeholder == ib.placeholder
        && ia.placeholder_color == ib.placeholder_color
        && ia.placeholder_style == ib.placeholder_style
        && ia.caret == ib.caret
        && ia.selection == ib.selection
        && ia.caret_blink == ib.caret_blink
        && ia.caret_style == ib.caret_style
        && ia.animate_layout == ib.animate_layout
        && ia.read_only == ib.read_only
        && ia.local_only == ib.local_only
        && ia.input_budget == ib.input_budget
        && ia.revealed_override == ib.revealed_override
        && ia.line_home_end_override == ib.line_home_end_override
        && ia.return_inserts_newline_override == ib.return_inserts_newline_override
        && ia.byte_order_override == ib.byte_order_override
        && ia.spellcheck == ib.spellcheck
        && ia.selection_style == ib.selection_style
        && ia.input_mode == ib.input_mode
        && ia.enter_key_hint == ib.enter_key_hint
        && ia.autofill == ib.autofill
        && ia.change.is_some() == ib.change.is_some()
        && ia.selection_change.is_some() == ib.selection_change.is_some()
        && ia.submit.is_some() == ib.submit.is_some()
        && ia.key.is_some() == ib.key.is_some()
        && ia.paste.is_some() == ib.paste.is_some()
}