//! Opportunistic same-slot reuse for unchanged keyed and unkeyed positional plain leaves and
//! 1-level wrapper->leaf rows.
//!
//! When flattening a plain element during a committing pass whose `old_nodes[old_cursor]`
//! subtree matches in path, key/index, flags, inherited state, style, visual, text, and child
//! shape, moves the committed `Node` slice via [`Node::take_moved`] into a `same_path`, `moved`
//! [`memo_reuse::ReusedSpan`] so path hashing, Taffy sync, text prep, `apply`, and
//! `preserve_unchanged_epochs` skip untouched cells/rows with bit-exact parity.

#![forbid(unsafe_code)]

use super::*;

pub(super) const MAX_PLAIN_REUSE_CHILDREN: usize = 4;

#[cfg(test)]
thread_local! {
    static PLAIN_SLOT_REUSE_HITS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static PLAIN_SLOT_COALESCED_MERGES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn plain_slot_reuse_hits() -> u64 {
    PLAIN_SLOT_REUSE_HITS.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn plain_slot_coalesced_merges() -> u64 {
    PLAIN_SLOT_COALESCED_MERGES.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn reset_plain_slot_reuse_hits() {
    PLAIN_SLOT_REUSE_HITS.with(|c| c.set(0));
    PLAIN_SLOT_COALESCED_MERGES.with(|c| c.set(0));
}

#[inline]
fn path_tail<'a>(old_path: &'a str, parent_path: &str) -> Option<&'a str> {
    if old_path.is_empty() {
        return None;
    }
    if parent_path.is_empty() {
        Some(old_path)
    } else {
        old_path
            .strip_prefix(parent_path)
            .and_then(|r| r.strip_prefix('/'))
    }
}

#[cfg(any(debug_assertions, test))]
#[inline]
fn keyed_path_matches(old_path: &str, parent_path: &str, key: &str) -> bool {
    let Some(tail) = path_tail(old_path, parent_path) else {
        return false;
    };
    !tail.contains('/') && super::segment_matches_key(tail, key)
}

#[inline]
fn unkeyed_path_matches(old_path: &str, parent_path: &str, index: usize) -> bool {
    let Some(digits) = path_tail(old_path, parent_path).and_then(|t| t.strip_prefix('#')) else {
        return false;
    };
    let b = digits.as_bytes();
    if index < 10 {
        return b.len() == 1 && b[0] == b'0' + index as u8;
    }
    if b.is_empty() || b[0] == b'0' {
        return false;
    }
    let mut parsed = 0usize;
    for &c in b {
        if !c.is_ascii_digit() {
            return false;
        }
        let Some(next) = parsed
            .checked_mul(10)
            .and_then(|v| v.checked_add((c - b'0') as usize))
        else {
            return false;
        };
        parsed = next;
    }
    parsed == index
}

#[inline(always)]
fn color_bits_eq(a: Color, b: Color) -> bool {
    a.r.to_bits() == b.r.to_bits()
        && a.g.to_bits() == b.g.to_bits()
        && a.b.to_bits() == b.b.to_bits()
        && a.a.to_bits() == b.a.to_bits()
}

#[inline(always)]
fn plain_vis_eq(a: &Visual, b: &Visual) -> bool {
    color_bits_eq(a.fill, b.fill)
        && a.radius.to_bits() == b.radius.to_bits()
        && a.opacity.to_bits() == b.opacity.to_bits()
        && a.cold.is_empty()
        && b.cold.is_empty()
        && (crate::el::VisualColdSlot::extra_ptr_eq(&a.cold, &b.cold) || {
            let (ab, bb) = (a.box_paint(), b.box_paint());
            color_bits_eq(ab.border, bb.border)
                && color_bits_eq(ab.hover, bb.hover)
                && color_bits_eq(ab.press, bb.press)
                && ab.corners.map(f32::to_bits) == bb.corners.map(f32::to_bits)
                && ab.border_width.to_bits() == bb.border_width.to_bits()
        })
}

#[inline]
fn plain_text_eq(
    new_t: &TextSpec,
    old_t: &TextSpec,
    scale_bits: u32,
    foreground: Option<Color>,
) -> bool {
    let TextSpec {
        content: _,
        spans,
        style_ref: _,
        cold,
        shape_key: _,
        color,
        shape_scale: _,
        reveal,
        max_lines,
        flags,
        align,
        wrap,
        truncate,
        truncate_fade,
        justify,
        selectable,
        redacted,
        exact_lines,
        by_line,
        reveal_unit,
    } = new_t;
    if cold.get().is_some()
        || old_t.cold.get().is_some()
        || !spans.is_empty()
        || !old_t.spans.is_empty()
        || *redacted
        || old_t.redacted
        || *selectable
        || old_t.selectable
        || *reveal >= 0.0
        || old_t.reveal >= 0.0
        || new_t.has_display_projection()
        || old_t.has_display_projection()
        || new_t.is_input_plain_content()
        || old_t.is_input_plain_content()
        || old_t.shape_scale != scale_bits
        || new_t.content_str() != old_t.content_str()
    {
        return false;
    }
    let expected_dir =
        crate::el::step_text_dir(new_t.dir(), crate::el::TextDirEvent::Flatten(None));
    let mut expected_flags = *flags;
    expected_flags.set(crate::el::TextFlags::SHAPE_KEYED, true);
    expected_flags.set_dir(expected_dir);
    let expected_color = match foreground {
        Some(fg) if !new_t.inked() => fg,
        _ => *color,
    };
    expected_flags == old_t.flags
        && color_bits_eq(old_t.color, expected_color)
        && (TextSpec::style_ptr_eq(new_t, old_t) || old_t.style_ref.matches(new_t.style))
        && *max_lines == old_t.max_lines
        && reveal.to_bits() == old_t.reveal.to_bits()
        && *align == old_t.align
        && *wrap == old_t.wrap
        && *truncate == old_t.truncate
        && *truncate_fade == old_t.truncate_fade
        && *justify == old_t.justify
        && *exact_lines == old_t.exact_lines
        && *by_line == old_t.by_line
        && *reveal_unit == old_t.reveal_unit
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn plain_node_matches(
    el: &El,
    old: &Node,
    is_root: bool,
    expected_flags: types::NodeFlags,
    motion: Spring,
    parent_hover_within_idx: u8,
    scale_bits: u32,
    foreground: Option<Color>,
    taffy: &LayoutEngine,
    tables: &types::NodeTables,
) -> bool {
    if old.is_moved_stub()
        || old.has_table_overflow()
        || old.cold.get().is_some()
        || !old.handlers.is_empty()
        || !el.cold.is_empty()
        || el.cold.has_memo()
        || !el.handlers.is_empty()
        || el.role == crate::el::RoleTag::CUSTOM
        || el.role != old.role_tag
        || el.vis_flags != crate::el::VisualFlags::default()
        || old.vis_flags != crate::el::VisualFlags::default()
        || el.scale.to_bits() != 1.0f32.to_bits()
        || el.style.is_hidden()
        || matches!(el.style.position(), Position::Absolute | Position::Fixed)
    {
        return false;
    }
    let mut el_flags = el.flags;
    if is_root {
        el_flags.set(crate::el::ElFlags::VIRTUAL_MOUNT, false);
    }
    if el_flags != crate::el::ElFlags::default() {
        return false;
    }
    let mut old_flags = old.flags;
    old_flags.clear_commit_marks();
    old_flags.set(types::NodeFlags::SCALE_TRACK, false);
    old_flags.set(types::NodeFlags::GROUP_FADE, false);
    old_flags.set(types::NodeFlags::VIRTUAL_MOUNT, false);
    if old_flags != expected_flags
        || old.hover_within_idx != parent_hover_within_idx
        || tables.node_motion(old) != motion
        || !plain_vis_eq(&el.vis, &old.vis)
    {
        return false;
    }
    match (el.text.as_deref(), old.text()) {
        (None, None) => {}
        (Some(new_t), Some(old_t)) => {
            if !plain_text_eq(new_t, old_t, scale_bits, foreground) {
                return false;
            }
        }
        _ => return false,
    }
    taffy.can_reuse(old.id.0, old.taffy) && el.style == *taffy.style(old.taffy)
}

struct MatchedPlainRoot {
    parent_idx: usize,
    oi: usize,
    old_root_parent: Option<usize>,
    root_flags: types::NodeFlags,
    new_vm: bool,
    root_in_whole_rows: bool,
    can_coalesce_parent: bool,
    hw_idx: u8,
}

/// Validates that `el` at `at` matches `t.memo_ctx.old_nodes[old_cursor]` using a pointer-free
/// `NodeId` + inline `ElKey` path proof (falling back to positional tail verification only for
/// non-first / virtual-list unkeyed siblings).
#[inline]
fn match_plain_root(el: &El, at: Place, t: &FlattenTarget<'_, '_>) -> Option<MatchedPlainRoot> {
    let parent_idx = at.parent?;
    if at.parent_sx.is_some()
        || !t.memo_ctx.committing
        || !el.cold.is_empty()
        || el.cold.has_memo()
        || t.memo_ctx.frozen_texts.is_some_and(|m| !m.is_empty())
    {
        return None;
    }
    let old_limit = t.memo_ctx.old_present_len.min(t.memo_ctx.old_nodes.len());
    let oi = t.memo_ctx.old_cursor;
    if oi >= old_limit {
        return None;
    }
    let parent_node = &t.nodes[parent_idx];
    if parent_node.id == NodeId(0)
        || parent_node.hidden()
        || parent_node.in_secure()
        || parent_node.is_secure()
        || parent_node.directed()
        || parent_node.flow() != crate::el::Flow::Ltr
        || parent_node.trace_namespace.is_some()
        || parent_node.text().is_some()
        || parent_node.hover_within_idx == types::NodeTables::OVERFLOW
    {
        return None;
    }
    let old_nodes = &t.memo_ctx.old_nodes[..old_limit];
    let old_root = &old_nodes[oi];
    // `!old_root.cold.get().is_some()` also proves `old_root` was not a relocated portal root
    // (every portal root populates `NodeRare::portal.meta`), so its path is strictly
    // `node_path(old_parent.path, old_root.key, ordinal)`.
    if old_root.is_moved_stub() || old_root.cold.get().is_some() {
        return None;
    }
    // Reject reuse if the old parent was a text node (e.g. `line_widgets` parent promoting
    // children into hit targets), already moved, or a different parent `NodeId` (whose path
    // bijection with `path_ids` proves `old_parent.path == t.path_buf` with zero heap deref).
    let old_parent_idx = old_root.parent()?;
    let old_parent = old_nodes.get(old_parent_idx)?;
    if old_parent.is_moved_stub() || old_parent.text().is_some() || old_parent.id != parent_node.id
    {
        return None;
    }
    debug_assert_eq!(old_parent.path.as_str(), t.path_buf.as_str());
    let key = el.key.as_deref();
    match key {
        Some(k) => {
            if old_root.key.as_deref() != Some(k) {
                return None;
            }
            #[cfg(debug_assertions)]
            debug_assert!(keyed_path_matches(old_root.path.as_str(), t.path_buf, k));
        }
        None => {
            if old_root.key.is_some() {
                return None;
            }
            let fast_first_unkeyed = at.index == 0
                && oi == old_parent_idx + 1
                && !parent_node.virtual_list()
                && !parent_node.virtual_items();
            if !fast_first_unkeyed
                && !unkeyed_path_matches(old_root.path.as_str(), t.path_buf, at.index)
            {
                return None;
            }
            debug_assert!(unkeyed_path_matches(
                old_root.path.as_str(),
                t.path_buf,
                at.index
            ));
        }
    }
    let mut root_flags = types::NodeFlags::default();
    root_flags.set_in_row(at.in_row);
    root_flags.set(
        types::NodeFlags::INSTANT_CHANGES,
        parent_node.instant_changes(),
    );
    root_flags.set(
        types::NodeFlags::INSTANT_ENTRANCES,
        parent_node.instant_entrances(),
    );
    root_flags.set(types::NodeFlags::INERT, parent_node.inert());
    root_flags.set(types::NodeFlags::SELECTION_OFF, parent_node.selection_off());
    root_flags.set(types::NodeFlags::IN_FLOW, true);
    root_flags.set(
        types::NodeFlags::FREEZE_WHILE_SELECTED,
        parent_node.freeze_while_selected(),
    );
    let root_in_whole_rows = parent_node.in_whole_rows() || el.style.whole_rows_column();
    root_flags.set(types::NodeFlags::IN_WHOLE_ROWS, root_in_whole_rows);
    let hw_idx = parent_node.hover_within_idx;
    if !plain_node_matches(
        el,
        old_root,
        true,
        root_flags,
        at.motion,
        hw_idx,
        t.scale.to_bits(),
        t.memo_ctx.foreground,
        t.taffy,
        t.memo_ctx.tables,
    ) {
        return None;
    }
    let new_vm = el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT);
    // Coalesce contiguous *keyed* plain siblings under non-growth, non-virtual-mount parents (and
    // 2D grids / horizontal virtual lists where `VirtualList::uses_growth_rows()` is false) so
    // downstream `TreeScanSummary::carry_range`, `place_with_reused`, and `apply` run in O(spans)
    // instead of O(cells). Keep unkeyed siblings uncoalesced so every unkeyed `ReusedSpan` root
    // stays individually visible at `span.new_start` to `apply/unkeyed.rs`.
    let can_coalesce_parent = key.is_some()
        && !parent_node.virtual_mount()
        && parent_node.growth.is_none()
        && at.in_row == RowLayout::Free
        && (!parent_node.virtual_list() || {
            let pst = t.taffy.style(parent_node.taffy);
            pst.display() == taffy::style::Display::Grid
                || matches!(
                    pst.flex_direction(),
                    FlexDirection::Row | FlexDirection::RowReverse
                )
        });
    Some(MatchedPlainRoot {
        parent_idx,
        oi,
        old_root_parent: Some(old_parent_idx),
        root_flags,
        new_vm,
        root_in_whole_rows,
        can_coalesce_parent,
        hw_idx,
    })
}

#[inline(always)]
fn take_reused_node(slot: &mut Node, parent_idx: usize, virtual_mount: bool) -> Node {
    let mut n = Node::take_moved(slot);
    n.flags.set(types::NodeFlags::REBUILT, true);
    n.flags.set(types::NodeFlags::REPAINTED, false);
    n.set_scale_track(false);
    n.set_group_fade(false);
    n.set_virtual_mount(virtual_mount);
    n.set_parent(Some(parent_idx));
    n.target = [0.0; 4];
    n.local = MRect::ZERO;
    n
}

#[inline]
fn record_reused_span(
    t: &mut FlattenTarget<'_, '_>,
    m: &MatchedPlainRoot,
    new_start: usize,
    span_len: usize,
) {
    if m.can_coalesce_parent
        && let Some(last) = t.memo_ctx.reused.last_mut()
        && last.same_path
        && last.moved
        && last.new_start + last.len == new_start
        && last.old_start + last.len == m.oi
        && t.nodes[last.new_start].parent() == Some(m.parent_idx)
        && t.memo_ctx.old_nodes[last.old_start].parent() == m.old_root_parent
        && t.nodes[last.new_start].virtual_mount() == m.new_vm
        && t.nodes[last.new_start].key.as_deref().is_some()
        && t.nodes[last.new_start].cold.get().is_none()
        && t.nodes[last.new_start].handlers.is_empty()
        && t.nodes[last.new_start].flow() == crate::el::Flow::Ltr
        && !t.nodes[last.new_start].virtual_list()
    {
        last.len += span_len;
        #[cfg(test)]
        PLAIN_SLOT_COALESCED_MERGES.with(|c| c.set(c.get().wrapping_add(1)));
    } else {
        t.memo_ctx.reused.push(memo_reuse::ReusedSpan {
            new_start,
            old_start: m.oi,
            len: span_len,
            same_path: true,
            moved: true,
        });
    }
    #[cfg(test)]
    PLAIN_SLOT_REUSE_HITS.with(|c| c.set(c.get().wrapping_add(1)));
}

#[inline]
fn reused_spans_cover_exact(
    spans: &[memo_reuse::ReusedSpan],
    mut cur_new: usize,
    mut cur_old: usize,
    len: usize,
) -> bool {
    let target_new = cur_new + len;
    for s in spans {
        if !s.same_path || !s.moved || s.new_start != cur_new || s.old_start != cur_old {
            return false;
        }
        cur_new += s.len;
        cur_old += s.len;
    }
    cur_new == target_new
}

/// Opportunistically reuses an unchanged keyed or unkeyed positional plain leaf or 1-level
/// wrapper->leaf subtree from `t.memo_ctx.old_nodes[old_cursor]` as a `same_path`, `moved`
/// [`memo_reuse::ReusedSpan`], skipping path hashing, Taffy reconciliation, text preparation, and
/// `apply`/`PaintKeep` diffing while failing closed on any non-plain element, handler, cold
/// metadata, or inherited change.
#[inline]
pub(super) fn try_reuse_plain_same_slot(
    el: &El,
    at: Place,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<(SlotId, bool)> {
    let child_len = el.children.len();
    if child_len > MAX_PLAIN_REUSE_CHILDREN || (child_len > 0 && el.text.is_some()) {
        return None;
    }
    let old_limit = t.memo_ctx.old_present_len.min(t.memo_ctx.old_nodes.len());
    let span_len = 1 + child_len;
    let end = t.memo_ctx.old_cursor.checked_add(span_len)?;
    if end > old_limit {
        return None;
    }
    let matched = match_plain_root(el, at, t)?;
    let oi = matched.oi;
    let old_nodes = &t.memo_ctx.old_nodes[..old_limit];
    if end < old_limit && old_nodes[end].parent().is_some_and(|p| p >= oi) {
        return None;
    }
    if child_len > 0 {
        let parent_node = &t.nodes[matched.parent_idx];
        // Fast pre-check over child identity and text content so 1-dirty-leaf rows (e.g. steady
        // child 0 + mutated child 1) bail before comparing styles on unchanged earlier children.
        for (k, child) in el.children.iter().enumerate() {
            let old_child = &old_nodes[oi + 1 + k];
            if !child.children.is_empty()
                || old_child.parent() != Some(oi)
                || old_child.cold.get().is_some()
                || old_child.key.as_deref() != child.key.as_deref()
            {
                return None;
            }
            if let (Some(nt), Some(ot)) = (child.text.as_deref(), old_child.text())
                && nt.content_str() != ot.content_str()
            {
                return None;
            }
        }
        let child_in_row = match at.in_row {
            RowLayout::Free if parent_node.growth.is_some() => RowLayout::Snaps,
            r => r,
        };
        let mut child_flags = matched.root_flags;
        child_flags.set_in_row(child_in_row);
        let (scale_bits, fg) = (t.scale.to_bits(), t.memo_ctx.foreground);
        for (k, child) in el.children.iter().enumerate() {
            child_flags.set(
                types::NodeFlags::IN_WHOLE_ROWS,
                matched.root_in_whole_rows || child.style.whole_rows_column(),
            );
            let old_child = &old_nodes[oi + 1 + k];
            if !plain_node_matches(
                child,
                old_child,
                false,
                child_flags,
                at.motion,
                matched.hw_idx,
                scale_bits,
                fg,
                t.taffy,
                t.memo_ctx.tables,
            ) {
                return None;
            }
            debug_assert_eq!(
                old_child.path.as_str(),
                node_path(old_nodes[oi].path.as_str(), child.key.as_deref(), k).as_str()
            );
        }
    }
    let new_start = t.nodes.len();
    let root_taffy = t.memo_ctx.old_nodes[oi].taffy;
    for k in 0..span_len {
        let slot = &mut t.memo_ctx.old_nodes[oi + k];
        t.taffy.reuse_slot(slot.taffy, (new_start + k) as u32);
        let n = take_reused_node(
            slot,
            if k == 0 {
                matched.parent_idx
            } else {
                new_start
            },
            k == 0 && matched.new_vm,
        );
        // Preserve `n.inset_idx` from the moved `old` node (`plain_node_matches` guarantees
        // identical style and `!old.has_table_overflow()`).
        t.nodes.push(n);
    }
    t.memo_ctx.old_cursor = end;
    record_reused_span(t, &matched, new_start, span_len);
    Some((root_taffy, false))
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn flatten_plain_container_body<C, I, F>(
    matched: MatchedPlainRoot,
    key: types::NodeKey,
    role_tag: crate::el::RoleTag,
    vis_flags: crate::el::VisualFlags,
    vis: Visual,
    style: CompactStyle,
    at: Place,
    children: I,
    mut flatten_child: F,
    t: &mut FlattenTarget<'_, '_>,
) -> (SlotId, bool)
where
    I: ExactSizeIterator<Item = C>,
    F: FnMut(C, Place, &mut FlattenTarget<'_, '_>) -> (SlotId, bool),
{
    let oi = matched.oi;
    let old_limit = t.memo_ctx.old_present_len.min(t.memo_ctx.old_nodes.len());
    let (old_id, old_taffy, old_motion_idx, old_layout_flags) = {
        let r = &t.memo_ctx.old_nodes[oi];
        (r.id, r.taffy, r.motion_idx, r.layout_flags)
    };
    let parent_is_stack = t.nodes[matched.parent_idx].growth.is_some();
    let me = t.nodes.len();
    let mut node_flags = matched.root_flags;
    node_flags.set(types::NodeFlags::VIRTUAL_MOUNT, matched.new_vm);
    node_flags.set(types::NodeFlags::REBUILT, true);
    node_flags.set(types::NodeFlags::REPAINTED, true);
    types::reserve_quarter_octave(t.nodes, 1);
    t.nodes.push(Node {
        id: old_id,
        path: types::NodePath::empty(),
        key,
        handlers: crate::cold::Cold::default(),
        cold: types::NodeColdSlot::default(),
        vis: Visual::default(),
        target: [0.0; 4],
        local: MRect::ZERO,
        taffy: old_taffy,
        epoch: 0,
        flags: node_flags,
        parent_idx: types::ParentIdx::from_option(Some(matched.parent_idx)),
        role_tag,
        vis_flags,
        hover_within_idx: matched.hw_idx,
        motion_idx: old_motion_idx,
        inset_idx: types::NodeTables::ZERO_INSET,
        layout_flags: old_layout_flags,
    });
    t.memo_ctx.old_cursor = oi + 1;
    let env = ChildEnv {
        me,
        motion: at.motion,
        in_row: match at.in_row {
            RowLayout::Free if parent_is_stack => RowLayout::Snaps,
            r => r,
        },
        row: matches!(
            style.flex_direction(),
            FlexDirection::Row | FlexDirection::RowReverse
        ),
        sx: None,
        attach_taffy: false,
    };
    let reused_before = t.memo_ctx.reused.len();
    let frozen_before = t.memo_ctx.frozen_applied;
    let mut stack_kids = [SlotId(0); 64];
    let mut overflow_kids: Vec<SlotId> = Vec::new();
    let mut child_mark: Option<usize> = None;
    let mut all_reused = true;
    let mut children_dirty = false;
    let total_children = children.len();
    for (j, c) in children.enumerate() {
        let (child_node_idx, child_oi) = (t.nodes.len(), t.memo_ctx.old_cursor);
        let expected_kid_taffy = (all_reused && child_oi < old_limit)
            .then(|| {
                let oc = &t.memo_ctx.old_nodes[child_oi];
                (!oc.is_moved_stub() && oc.parent() == Some(oi)).then_some(oc.taffy)
            })
            .flatten();
        let (kid, kid_dirty) = flatten_child(c, env.place(j), t);
        children_dirty |= kid_dirty;
        if all_reused {
            if !kid_dirty
                && expected_kid_taffy == Some(kid)
                && t.memo_ctx.old_cursor == child_oi + (t.nodes.len() - child_node_idx)
            {
                if j < stack_kids.len() {
                    stack_kids[j] = kid;
                } else {
                    if overflow_kids.is_empty() {
                        overflow_kids.reserve(total_children.saturating_sub(stack_kids.len()));
                    }
                    overflow_kids.push(kid);
                }
            } else {
                all_reused = false;
                child_mark = Some(t.taffy.begin_children());
                for &s in &stack_kids[..j.min(stack_kids.len())] {
                    t.taffy.push_child(s);
                }
                for &s in &overflow_kids {
                    t.taffy.push_child(s);
                }
                t.taffy.push_child(kid);
            }
        } else {
            t.taffy.push_child(kid);
        }
    }
    let subtree_nodes = t.nodes.len() - (me + 1);
    let end_oi = oi + 1 + subtree_nodes;
    let can_reuse_root = all_reused
        && !children_dirty
        && t.memo_ctx.frozen_applied == frozen_before
        && t.memo_ctx.old_cursor == end_oi
        && t.taffy.can_reuse(old_id.0, old_taffy)
        && (end_oi == old_limit || t.memo_ctx.old_nodes[end_oi].parent().is_none_or(|p| p < oi))
        && reused_spans_cover_exact(
            &t.memo_ctx.reused[reused_before..],
            me + 1,
            oi + 1,
            subtree_nodes,
        );
    if can_reuse_root {
        let slot = &mut t.memo_ctx.old_nodes[oi];
        t.taffy.reuse_slot(old_taffy, me as u32);
        t.nodes[me] = take_reused_node(slot, matched.parent_idx, matched.new_vm);
        t.memo_ctx.reused.truncate(reused_before);
        record_reused_span(t, &matched, me, 1 + subtree_nodes);
        return (old_taffy, false);
    }
    let mark = child_mark.unwrap_or_else(|| {
        let m = t.taffy.begin_children();
        for &s in &stack_kids[..total_children.min(stack_kids.len())] {
            t.taffy.push_child(s);
        }
        for &s in &overflow_kids {
            t.taffy.push_child(s);
        }
        m
    });
    debug_assert!(!t.memo_ctx.old_nodes[oi].is_moved_stub());
    t.nodes[me].path = t.memo_ctx.old_nodes[oi].path.clone();
    t.nodes[me].vis = vis;
    t.nodes[me].epoch = crate::runtime::paint_keep::next_epoch();
    let (slot, dirty) = t.taffy.sync_node_hinted(
        old_id.0,
        Some(old_taffy),
        me as u32,
        style,
        None,
        false,
        mark,
        children_dirty,
    );
    t.nodes[me].taffy = slot;
    (slot, dirty)
}

/// Flattens a plain `N`-child container (`children.len() > MAX_PLAIN_REUSE_CHILDREN`) matching
/// `old_nodes[old_cursor]`. When every child reuses contiguously in place, reuses the container
/// slot via `taffy.reuse_slot` + `Node::take_moved` and coalesces the whole container + children
/// into the preceding keyed `ReusedSpan`; otherwise reconciles the container cleanly with Taffy.
#[inline]
pub(super) fn try_flatten_plain_container_owned(
    mut el: El,
    at: Place,
    t: &mut FlattenTarget<'_, '_>,
) -> Result<(SlotId, bool), El> {
    let Some(matched) = match_plain_root(&el, at, t) else {
        return Err(el);
    };
    let prev_len = t.path_buf.len();
    push_segment(t.path_buf, el.key.as_deref(), at.index);
    let key = el.key.take_node_key();
    let vis = std::mem::take(&mut el.vis);
    let style = std::mem::take(&mut el.style);
    let mut children = std::mem::take(&mut el.children);
    let out = flatten_plain_container_body(
        matched,
        key,
        el.role,
        el.vis_flags,
        vis,
        style,
        at,
        children.drain(..),
        super::flatten_owned,
        t,
    );
    crate::el::pool::recycle_children(children);
    t.path_buf.truncate(prev_len);
    Ok(out)
}

/// Borrowed `&El` counterpart of [`try_flatten_plain_container_owned`].
#[inline]
pub(super) fn try_flatten_plain_container_ref(
    el: &El,
    at: Place,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<(SlotId, bool)> {
    let matched = match_plain_root(el, at, t)?;
    let prev_len = t.path_buf.len();
    push_segment(t.path_buf, el.key.as_deref(), at.index);
    let out = flatten_plain_container_body(
        matched,
        el.key.to_node_key(),
        el.role,
        el.vis_flags,
        el.vis.clone(),
        el.style.clone(),
        at,
        el.children.iter(),
        super::flatten_ref,
        t,
    );
    t.path_buf.truncate(prev_len);
    Some(out)
}

#[cfg(test)]
#[path = "plain_reuse_tests.rs"]
mod plain_reuse_tests;
#[cfg(test)]
#[path = "plain_reuse_unkeyed_tests.rs"]
mod plain_reuse_unkeyed_tests;
