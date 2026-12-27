//! The incremental accessibility walk over [`WalkCache`]: matches last turn's nodes, propagates
//! clean subtrees bottom-up, and walks top-down reusing every subtree that didn't change.

use rune_a11y::Role;

use super::super::super::key_index::{NodeIx, Relations};
use super::super::super::node::{self, A11yModalMask};
use super::super::super::roles;
use super::super::scroll;
use super::super::walk::{self, WalkCtx, WalkOut, merge_set_size};
use super::super::{ROOT, Walk, element_id, link_id, mix};

const S1_GONE: u8 = 1 << 0;
const S1_MODAL_GONE: u8 = 1 << 1;
const S1_IN_STICKY: u8 = 1 << 2;
const S1_IN_CLIP: u8 = 1 << 3;
const S1_IN_LEAF_CONTROL: u8 = 1 << 4;
const S1_ANC_FOCUS_DISABLED: u8 = 1 << 5;
const S1_ANC_INVISIBLE: u8 = 1 << 6;
const S1_ANC_EXITING: u8 = 1 << 7;
#[cfg(any(test, feature = "test-helpers"))]
use super::A11yWalkStats;
use super::buf::{CachedNode, Span, propagate_proxy_focus, propagate_set_size};
use super::hash::{
    InhState, input_focus_hash, live_geom_hash, node_geom_hash, node_has_relation, step_child_inh,
};
use super::skip::{SkipCtx, UNCLAIMED_SCAN_LIMIT, match_old_index, premark_tail_anc, try_skip_interior};
use super::{
    A11yWalkOutcome, F_CARET_BROWSE, F_DYNAMIC, F_EMITTED, F_HAD_TAIL_CHILD, F_HAS_RELATION,
    F_IS_TF, F_SUB_CARET, F_SUB_INNER_TF, F_SUB_MASK, F_SUB_REL, F_SUB_SCROLLER,
    F_SUB_STICKY_OR_CLIP, F_SUB_VIRTUAL, F_SUB_WATCH_OR_DYN, F_SUBTREE_GONE, F_VIRTUAL_LIST,
    F_VIRTUAL_ROW, NONE, WalkCache,
};
use crate::runtime::semantic::SemanticView;

/// Incremental accessibility walk backed by `cache`. Skips rehashing `spoken_text` / `label`
/// for every node whose `epoch` is preserved, and reuses cached `Slot` / child / scroller /
/// sticky / modal-live ranges for clean subtrees under matching inherited context.
#[doc(hidden)] pub fn walk_cached(
    view: SemanticView<'_>,
    modal_mask: Option<&A11yModalMask>,
    rels: &Relations<'_>,
    cache: &mut WalkCache,
    full: bool,
    caret_sel_hash: u64,
) -> A11yWalkOutcome {
    let (n_nodes, slot_cap) = (view.live_len(), view.slot_cap());
    let (scale_bits, web_focus, expand_static, modal_active) = (
        view.scale().to_bits(),
        view.web_focus(),
        view.a11y_expand_static_text_runs(),
        modal_mask.is_some(),
    );
    let labelled_buttons_keep_text = view.labelled_buttons_keep_text();
    let (has_sticky, has_virtuals, has_exiting, nodes_gen, presence_gen) = (
        view.has_sticky(),
        view.has_virtuals(),
        view.has_exiting(),
        view.nodes_gen(),
        view.presence_gen(),
    );

    let can_use_prev = !full
        && !cache.prev.nodes.is_empty()
        && cache.scale_bits == scale_bits
        && cache.web_focus == web_focus
        && cache.labelled_buttons_keep_text == labelled_buttons_keep_text
        && cache.prev.expand_static_text_runs == expand_static;
    let commits = view.commits();
    let live_text_gen = view.live_text_gen();
    let tree_changed = commits != cache.prev_commits || nodes_gen != cache.prev_nodes_gen;
    let presence_changed = presence_gen != cache.prev_presence_gen;
    let same_topology = can_use_prev
        && !tree_changed
        && !presence_changed
        && !has_exiting
        && !cache.prev_has_exiting
        && !cache.prev_has_non_contiguous
        && cache.prev.nodes.len() == n_nodes
        && cache.prev.slot_to_dfs.len() == slot_cap
        && cache
            .prev
            .nodes
            .first()
            .is_none_or(|r| (r.flags & F_HAD_TAIL_CHILD) == 0);
    let relations_dirty = tree_changed
        || presence_changed
        || live_text_gen != cache.prev_live_text_gen
        || modal_active != cache.prev_modal_active
        || cache.prev_has_exiting;
    let caret_dirty = tree_changed
        || live_text_gen != cache.prev_live_text_gen
        || caret_sel_hash != cache.prev_caret_sel_hash;

    // Step 1: Populate dense DFS mapping & dirty tracker, match `old[i]`, compute `end[i]`,
    // scalar `geom_hash[i]`, and node flags (all scratch arrays indexed by dense DFS position).
    if same_topology {
        cache.next.populate_dfs_from(&cache.prev);
    } else {
        cache.next.populate_dfs_walk(view, slot_cap, n_nodes);
    }
    let dfs_len = cache.next.dfs_to_slot.len();
    cache.reset_scan_scratch(dfs_len);
    if !can_use_prev || (!tree_changed && presence_changed) {
        cache.dirty.invalidate();
    } else if same_topology {
        cache.dirty.populate_identity(slot_cap, true, true);
    } else {
        cache.dirty.populate_from_tracker(
            view.a11y_deltas(),
            cache.prev_nodes_gen,
            nodes_gen,
            cache.prev.slot_to_dfs.len(),
            slot_cap,
        );
    }
    let unclaimed_small = !same_topology
        && cache
            .dirty
            .can_scan_unclaimed_gaps(cache.prev.slot_to_dfs.len(), UNCLAIMED_SCAN_LIMIT);
    if !same_topology && (has_exiting || view.present_count() < n_nodes) {
        premark_tail_anc(view, &cache.next.slot_to_dfs, has_exiting, &mut cache.tail_anc);
    }
    let skip_ctx = SkipCtx {
        present_count: view.present_count(),
        same_topology,
        modal_clean: !modal_active && !cache.prev_modal_active,
        relations_dirty,
        caret_dirty,
        tree_changed,
        gens_clean: view.text_fill_gen() == cache.prev_text_fill_gen
            && view.live_layout_gen() == cache.prev_live_layout_gen
            && live_text_gen == cache.prev_live_text_gen,
        drawn_gen_same: view.drawn_gen() == cache.prev_drawn_gen,
        drawn_scale_empty: view.drawn_scale().is_empty() && cache.prev_drawn_scale.is_empty(),
    };
    let (mut cursor, mut has_any_exiting, mut has_non_contiguous, mut all_own_clean) =
        (0usize, false, false, can_use_prev);
    #[cfg(any(test, feature = "test-helpers"))]
    let mut geom_hashed = 0usize;
    let mut i = 0usize;
    while i < dfs_len {
        let slot = cache.next.dfs_to_slot[i] as usize;
        let n = view.node(slot);
        let parent_slot = n.parent();
        let parent = cache.next.dfs_map().parent_dfs(parent_slot).filter(|&p| p < i);
        if !same_topology {
            if let Some(pos) = parent.and_then(|p| cache.open.iter().rposition(|&r| r == p)) {
                for r in cache.open.drain(pos + 1..) {
                    cache.end[r] = i as u32;
                }
            } else {
                while let Some(&r) = cache.open.last()
                    && parent_slot.is_none_or(|p| !view.contains_descendant(cache.next.dfs_to_slot[r] as usize, p))
                {
                    cache.end[r] = i as u32;
                    cache.open.pop();
                }
            }
            let contiguous = parent_slot.map_or_else(
                || cache.open.is_empty(),
                |_| parent.is_some_and(|p| cache.open.last() == Some(&p)),
            );
            if !contiguous || has_non_contiguous {
                has_non_contiguous = true;
                cache.tail_anc[i] = true;
                let cur_map = cache.next.dfs_map();
                let mut cur = cur_map.parent_dfs(parent_slot);
                while let Some(a) = cur {
                    if cache.tail_anc[a] {
                        break;
                    }
                    cache.tail_anc[a] = true;
                    cur = cur_map.parent_dfs(view.node(cur_map.slot(a)).parent());
                }
            }
            cache.open.push(i);
        }
        let is_input = n.input.is_some();
        let has_help_cut_target = n.has_help_cut_target();
        if is_input {
            cache.input_watch.push((slot, input_focus_hash(view, n)));
        }
        if has_help_cut_target {
            cache.help_cut_watch.push((
                slot as u32,
                view.node_help_text(slot)
                    .and_then(|s| NodeIx::from_usize(s.len())),
            ));
        }
        if n.has_live_geometry() {
            cache.live_geom_watch.push((slot, NONE, NONE, 0));
        }
        let is_exiting = has_exiting && view.is_exiting(n.id);
        has_any_exiting |= is_exiting;

        let mut flags = 0u16;
        if is_input || n.has_live_range() || has_help_cut_target {
            flags |= F_DYNAMIC | F_SUB_WATCH_OR_DYN;
        } else if n.has_live_geometry() {
            flags |= F_SUB_WATCH_OR_DYN;
        }
        if n.scroll.is_some() {
            flags |= F_SUB_SCROLLER;
        }
        if node_has_relation(n) {
            flags |= F_HAS_RELATION | F_SUB_REL;
        }
        if !is_input && (view.is_caret_browsing_node(n) || n.selection_group()) {
            flags |= F_CARET_BROWSE | F_SUB_CARET;
        }
        if has_virtuals {
            if view.contains_virtual(&n.path) {
                flags |= F_VIRTUAL_LIST | F_SUB_VIRTUAL;
            }
            if parent.is_some_and(|p| (cache.node_flags[p] & F_VIRTUAL_LIST) != 0) {
                flags |= F_VIRTUAL_ROW | F_SUB_VIRTUAL;
            }
        }
        let anc_gone = parent.is_some_and(|p| (cache.node_flags[p] & F_SUBTREE_GONE) != 0);
        let subtree_gone = anc_gone || n.a11y.hidden || n.hidden() || n.inert() || n.vis.opacity <= 0.01;
        if subtree_gone {
            flags |= F_SUBTREE_GONE;
        }
        let in_scene = !subtree_gone && view.scene_contains(n.id);
        let anc_s1 = parent.map_or(0u8, |p| cache.step1_flags[p]);
        let gone = (anc_s1 & S1_GONE) != 0
            || subtree_gone
            || is_exiting
            || !in_scene
            || crate::runtime::is_elided_inline_child_tree(view.tree(), view.geom(), slot);
        let modal_gone = (anc_s1 & S1_MODAL_GONE) != 0
            || (!gone && modal_mask.is_some_and(|m| !m.visible(slot)));
        let is_sticky_own = has_sticky && view.has_sticky_at(slot);
        let has_sticky_own = view.has_anchor(slot) || is_sticky_own;
        let has_proxy_clip = n.a11y.more.as_deref().is_some_and(|m| m.proxy.clip);
        if has_sticky_own || has_proxy_clip {
            flags |= F_SUB_STICKY_OR_CLIP;
        }
        let in_sticky = (anc_s1 & S1_IN_STICKY) != 0 || has_sticky_own;
        let anc_in_clip = (anc_s1 & S1_IN_CLIP) != 0;
        let anc_in_leaf = (anc_s1 & S1_IN_LEAF_CONTROL) != 0;
        let has_children = crate::a11y::has_present_child(view, slot);
        let p_role = if !gone && !modal_gone && has_children && !anc_in_leaf {
            let can_focus_here = (anc_s1
                & (S1_ANC_FOCUS_DISABLED | S1_ANC_INVISIBLE | S1_ANC_EXITING))
                == 0
                && !is_exiting
                && !n.inert()
                && n.vis.opacity > 0.0
                && { let (w, h) = view.node_size(n); w > 0.0 && h > 0.0 }
                && view.allowed(slot)
                && view.locally_focusable(n);
            node::role_without_text_s1(view, slot, can_focus_here)
        } else {
            None
        };
        let is_tf = !gone
            && !modal_gone
            && !is_sticky_own
            && !anc_in_leaf
            && !anc_in_clip
            && has_children
            && !n.is_secure()
            && n.text_spec().is_none()
            && n.input.is_none()
            && n.vis.grid.is_none()
            && !n.a11y.more.as_deref().is_some_and(|m| {
                m.proxy.clip || m.proxy.scroll_y.is_some() || m.proxy.omit_bounds
            })
            && p_role.is_some_and(scroll::is_transform_container_role);
        let entering_shift = parent.map_or([0.0, 0.0], |p| cache.child_shift[p]);
        let mut child_shift = if is_tf {
            let d = view.drawn_at(slot);
            [-f64::from(d[0]), -f64::from(d[1])]
        } else {
            entering_shift
        };
        if let Some([sx, sy]) = scroll::scroll_shift(view, slot) {
            child_shift = [child_shift[0] + sx, child_shift[1] + sy];
        }
        let mut child_s1 = 0u8;
        if gone || n.is_secure() {
            child_s1 |= S1_GONE;
        }
        if modal_gone {
            child_s1 |= S1_MODAL_GONE;
        }
        if in_sticky {
            child_s1 |= S1_IN_STICKY;
        }
        if is_tf {
            flags |= F_IS_TF;
        }
        if anc_in_clip || has_proxy_clip {
            child_s1 |= S1_IN_CLIP;
        }
        if anc_in_leaf || p_role.is_some_and(roles::leaf_control) {
            child_s1 |= S1_IN_LEAF_CONTROL;
        }
        if (anc_s1 & S1_ANC_FOCUS_DISABLED) != 0 || n.focus.disabled {
            child_s1 |= S1_ANC_FOCUS_DISABLED;
        }
        if (anc_s1 & S1_ANC_INVISIBLE) != 0
            || n.inert()
            || !matches!(n.vis.opacity.partial_cmp(&0.0), Some(std::cmp::Ordering::Greater))
        {
            child_s1 |= S1_ANC_INVISIBLE;
        }
        if (anc_s1 & S1_ANC_EXITING) != 0 || is_exiting {
            child_s1 |= S1_ANC_EXITING;
        }
        cache.child_shift.push(child_shift);
        cache.step1_flags.push(child_s1);

        let geom = if subtree_gone {
            0
        } else {
            #[cfg(any(test, feature = "test-helpers"))]
            {
                geom_hashed += 1;
            }
            node_geom_hash(
                view,
                slot,
                n,
                modal_mask,
                has_sticky,
                is_exiting,
                in_scene,
                entering_shift,
                is_tf,
                in_sticky,
            )
        };
        cache.geom_hashes.push(geom);
        cache.node_flags.push(flags);

        if !can_use_prev {
            i += 1;
            continue;
        }
        let o = if same_topology {
            let r = &cache.prev.nodes[i];
            debug_assert_eq!(r.id, n.id);
            debug_assert_eq!(r.flags & F_HAD_TAIL_CHILD, 0);
            cache.end[i] = r.end;
            i
        } else {
            let found = match_old_index(
                &cache.prev.nodes,
                cache.prev.dfs_map(),
                &cache.dirty,
                unclaimed_small,
                &mut cursor,
                &mut cache.by_id,
                slot,
                n.id,
            );
            let Some(o) = found else {
                all_own_clean = false;
                i += 1;
                continue;
            };
            o
        };
        cache.old[i] = o as u32;
        let r = &cache.prev.nodes[o];
        let same_epoch = r.epoch == n.epoch();
        let had_tail = !same_topology && (r.flags & F_HAD_TAIL_CHILD) != 0;
        if same_epoch && !is_input {
            cache.own_clean[i] = true;
            if same_topology || (!had_tail && !cache.tail_anc[i]) {
                cache.content_clean[i] = true;
            }
        } else {
            all_own_clean = false;
        }
        let combined = flags | r.flags;
        if same_epoch
            && (flags & F_SUBTREE_GONE) == (r.flags & F_SUBTREE_GONE)
            && r.geom_hash == geom
            && (combined & F_DYNAMIC) == 0
            && !(relations_dirty && (combined & F_HAS_RELATION) != 0)
            && !(caret_dirty && (combined & F_CARET_BROWSE) != 0)
            && !(tree_changed && (combined & (F_VIRTUAL_LIST | F_VIRTUAL_ROW)) != 0)
            && !had_tail
            && (same_topology || !cache.tail_anc[i])
        {
            cache.walk_clean[i] = true;
        }
        if cache.dirty.is_valid()
            && let Some(skip_len) = try_skip_interior(
                view,
                cache,
                &skip_ctx,
                i,
                o,
                child_s1,
                child_shift,
                has_non_contiguous,
            )
        {
            cursor = o + skip_len;
            i += skip_len;
            continue;
        }
        i += 1;
    }
    cache.open.clear();

    // Step 2: Bottom-up subtree isomorphism, cleanliness, and subtree summary flag propagation.
    let skip_step3 = same_topology && live_text_gen == cache.prev_live_text_gen && all_own_clean;
    let cur_map = cache.next.dfs_map();
    if same_topology {
        let mut skip_idx = cache.skipped_ranges_scratch.len();
        let mut i = dfs_len;
        while i > 0 {
            i -= 1;
            if skip_idx > 0 {
                let (s_root, s_end) = cache.skipped_ranges_scratch[skip_idx - 1];
                if i + 1 == s_end {
                    skip_idx -= 1;
                    i = s_root;
                }
            }
            if let Some(p) = cur_map.parent_dfs(view.node(cur_map.slot(i)).parent()).filter(|&p| p < i) {
                if !skip_step3 && !cache.content_clean[i] {
                    cache.content_clean[p] = false;
                }
                if !cache.walk_clean[i] {
                    cache.walk_clean[p] = false;
                }
                let child_flags = cache.node_flags[i];
                cache.node_flags[p] |= child_flags & F_SUB_MASK;
                if (child_flags & (F_IS_TF | F_SUB_INNER_TF)) != 0 {
                    cache.node_flags[p] |= F_SUB_INNER_TF;
                }
            }
        }
    } else if can_use_prev {
        let mut skip_idx = cache.skipped_ranges_scratch.len();
        let mut i = dfs_len;
        while i > 0 {
            i -= 1;
            if skip_idx > 0 {
                let (s_root, s_end) = cache.skipped_ranges_scratch[skip_idx - 1];
                if i + 1 == s_end {
                    skip_idx -= 1;
                    i = s_root;
                }
            }
            let o = cache.old[i];
            if cache.tail_anc[i]
                || o == NONE
                || (cache.prev.nodes[o as usize].end - o) != (cache.end[i] - i as u32)
            {
                cache.content_clean[i] = false;
                cache.walk_clean[i] = false;
            }
            if let Some(p) = cur_map.parent_dfs(view.node(cur_map.slot(i)).parent()).filter(|&p| p < i) {
                let up = (i - p) as u32;
                let op = cache.old[p];
                let same_pos = o != NONE
                    && op != NONE
                    && op.checked_add(up) == Some(o)
                    && cache.prev.nodes[o as usize].up == up;
                if !same_pos || !cache.content_clean[i] {
                    cache.content_clean[p] = false;
                }
                if !same_pos || !cache.walk_clean[i] {
                    cache.walk_clean[p] = false;
                }
                let child_flags = cache.node_flags[i];
                cache.node_flags[p] |= child_flags & F_SUB_MASK;
                if (child_flags & (F_IS_TF | F_SUB_INNER_TF)) != 0 {
                    cache.node_flags[p] |= F_SUB_INNER_TF;
                }
            }
        }
    } else {
        for i in (0..dfs_len).rev() {
            if let Some(p) = cur_map.parent_dfs(view.node(cur_map.slot(i)).parent()).filter(|&p| p < i) {
                let child_flags = cache.node_flags[i];
                cache.node_flags[p] |= child_flags & F_SUB_MASK;
                if (child_flags & (F_IS_TF | F_SUB_INNER_TF)) != 0 {
                    cache.node_flags[p] |= F_SUB_INNER_TF;
                }
            }
        }
    }

    // Step 3: Incremental `content_prints` (skipped when topology and all own-content prints hold).
    #[cfg(any(test, feature = "test-helpers"))]
    let mut stats = A11yWalkStats { geom_hashed, ..Default::default() };
    if !skip_step3 {
        cache.compute_content_prints(
            view,
            has_non_contiguous,
            #[cfg(any(test, feature = "test-helpers"))]
            &mut stats,
        );
    }

    // Step 4: Top-down walk, jumping over clean subtrees whose inherited context matches.
    let root_walk = Walk {
        clip_y: [0.0, view.viewport().1],
        ..Walk::default()
    };
    let mut root_inh = InhState::default();
    root_inh.walk = root_walk;
    root_inh.hash = root_inh.compute_hash(Role::Window, true, false);

    let cold_or_grown =
        cache.prev.slots.is_empty() || dfs_len > cache.prev.nodes.len().saturating_mul(2);
    let ak_slot_cap = if cold_or_grown {
        cache.prev.slots.len().max(dfs_len / 2 + 2)
    } else {
        cache.prev.slots.len()
    }
    .clamp(1, dfs_len.saturating_add(1));
    let kid_cap = if cold_or_grown {
        cache.prev.kids.len().max(dfs_len / 2 + 1)
    } else {
        cache.prev.kids.len()
    }
    .min(dfs_len);
    cache.next.clear_for_walk(dfs_len, root_walk, ak_slot_cap, kid_cap);
    cache.long_fields.clear();
    cache.kid_prints.clear();
    cache.kid_prints.reserve(ak_slot_cap);
    cache.kid_prints.push(0);
    cache.slot_is_new.clear();
    cache.slot_is_new.reserve(ak_slot_cap);
    cache.slot_is_new.push(true);
    cache.child_inh.resize(dfs_len, InhState::default());
    cache.spoken.clear();
    cache.open.clear();

    let focused = view.focused_index();
    let focused_dfs = focused.and_then(|f| cache.next.dfs_map().dfs_of(f));
    let link_focus = view.link_focus();
    let (mut focus, mut proxy_focus, mut i) = (ROOT, None, 0usize);
    while i < dfs_len {
        while let Some(&r) = cache.open.last()
            && (cache.end[r] as usize) <= i
        {
            cache.next.close_node(r);
            cache.open.pop();
        }
        let slot = cache.next.dfs_to_slot[i] as usize;
        let n = view.node(slot);
        let parent_dfs = cache.next.dfs_map().parent_dfs(n.parent()).filter(|&p| p < i);
        let entering = parent_dfs.map_or(root_inh, |p| cache.child_inh[p]);
        let o = cache.old[i];

        if cache.walk_clean[i]
            && !entering.parent_is_leaf_control()
            && o != NONE
            && cache.prev.nodes[o as usize].inh_hash == entering.hash
        {
            let (o, end, cur_slot) = (o as usize, cache.end[i] as usize, entering.walk.slot);
            let len = end - i;
            let root_up = parent_dfs.map_or(0, |p| (i - p) as u32);
            let r = cache.copy_subtree(i, o, len, cur_slot, root_up, entering.walk.shift);
            if let Some((sz, level)) = r.top_set_size {
                let incoming = (sz.get(), level);
                merge_set_size(&mut cache.next.slots[cur_slot].set_size, incoming);
                propagate_set_size(&cache.open, &mut cache.next.nodes, cur_slot, incoming);
            }
            if let Some(pf) = r.first_proxy_focus {
                proxy_focus.get_or_insert(pf);
                propagate_proxy_focus(&cache.open, &mut cache.next.nodes, pf);
            }
            if let Some(f) = focused
                && let Some(fd) = focused_dfs
                && (i..end).contains(&fd)
                && (cache.prev.nodes[o + (fd - i)].flags & F_EMITTED) != 0
            {
                let fn_node = view.node(f);
                let id = element_id(fn_node.id);
                focus = link_focus
                    .filter(|&k| fn_node.text().is_some_and(|t| k < t.cold.links.len()))
                    .map_or(id, |k| link_id(fn_node.id, k));
            }
            #[cfg(any(test, feature = "test-helpers"))]
            {
                stats.subtrees_skipped += 1;
                stats.nodes_skipped += len;
            }
            i = end;
            continue;
        }

        let (own_c, sub_c) = if !has_non_contiguous && cache.content_clean[i] {
            let prev_r = &cache.prev.nodes[o as usize];
            (prev_r.own_content, prev_r.sub_content)
        } else {
            (cache.own_content[i], cache.content[i])
        };
        let (slots_s, kids_s, scrollers_s, sticky_s, modal_s) = (
            Span::start(cache.next.slots.len()),
            Span::start(cache.next.kids.len()),
            Span::start(cache.next.scrollers.len()),
            Span::start(cache.next.sticky.len()),
            Span::start(cache.next.modal_live.len()),
        );
        let outer_slot = entering.walk.slot;
        let mut w = entering.walk;
        let res = {
            let mut out = WalkOut {
                slots: &mut cache.next.slots,
                kids: &mut cache.next.kids,
                scrollers: &mut cache.next.scrollers,
                sticky_nodes: &mut cache.next.sticky,
                long_fields: &mut cache.long_fields,
                modal_hidden_live: &mut cache.next.modal_live,
                spoken: &mut cache.spoken,
                focus: &mut focus,
                proxy_focus: &mut proxy_focus,
            };
            let ctx = WalkCtx {
                modal_mask,
                rels,
                focused,
                has_sticky,
                has_exiting,
            };
            walk::visit_node(view, slot, &mut w, sub_c, &ctx, &mut out)
        };
        let mut rec_flags = cache.node_flags[i];
        if res.emitted {
            rec_flags |= F_EMITTED;
            cache.kid_prints[outer_slot] = mix(cache.kid_prints[outer_slot], element_id(n.id).0);
            cache.kid_prints.push(0);
            cache.slot_is_new.push(true);
        }
        if cache.tail_anc[i] {
            rec_flags |= F_HAD_TAIL_CHILD;
        }
        cache.next.nodes[i] = CachedNode {
            id: n.id,
            epoch: n.epoch(),
            up: parent_dfs.map_or(0, |p| (i - p) as u32),
            end: cache.end[i],
            own_content: own_c,
            sub_content: sub_c,
            geom_hash: cache.geom_hashes[i],
            inh_hash: entering.hash,
            flags: rec_flags,
            child_s1: cache.step1_flags[i],
            slots: slots_s,
            kids: kids_s,
            scrollers: scrollers_s,
            sticky: sticky_s,
            modal_live: modal_s,
            outer_slot: outer_slot as u32,
            top_set_size: None,
            first_proxy_focus: None,
        };
        cache.next.node_shift[i] = entering.walk.shift;
        cache.open.push(i);
        if let Some((target, size, level)) = res.set_size_for_parent {
            propagate_set_size(&cache.open, &mut cache.next.nodes, target, (size, level));
        }
        if let Some(pf) = res.proxy_focus {
            propagate_proxy_focus(&cache.open, &mut cache.next.nodes, pf);
        }
        if (cache.end[i] as usize) > i + 1 || cache.tail_anc[i] {
            cache.child_inh[i] =
                step_child_inh(view, slot, &entering, w, &cache.next.slots, has_exiting);
        }
        #[cfg(any(test, feature = "test-helpers"))]
        {
            stats.nodes_visited += 1;
        }
        i += 1;
    }
    while let Some(r) = cache.open.pop() {
        cache.next.close_node(r);
    }

    // Step 5: Finalize root and newly visited slots (copied slots keep their final pre-mute print).
    cache.next.slots[0].print = walk::root_print(view);
    for (k, s) in cache.next.slots.iter_mut().enumerate() {
        if cache.slot_is_new[k] {
            s.print = mix(
                mix(s.print, cache.kid_prints[k]),
                s.set_size.map_or(0, |(sz, _)| sz as u64 + 1),
            );
        }
    }

    let same_commits = can_use_prev && commits == cache.prev_commits;
    let modal_changed = !can_use_prev || modal_active != cache.prev_modal_active;
    std::mem::swap(&mut cache.prev, &mut cache.next);
    cache.prev.expand_static_text_runs = expand_static;
    cache.focus = proxy_focus.unwrap_or(focus).0;
    cache.proxy_focus = proxy_focus;
    cache.scale_bits = scale_bits;
    cache.web_focus = web_focus;
    cache.labelled_buttons_keep_text = labelled_buttons_keep_text;
    cache.prev_commits = commits;
    cache.prev_live_text_gen = live_text_gen;
    cache.prev_live_layout_gen = view.live_layout_gen();
    cache.prev_nodes_gen = nodes_gen;
    cache.prev_presence_gen = presence_gen;
    let drawn_gen = view.drawn_gen();
    if cache.prev_drawn_gen != drawn_gen || cache.prev_drawn.len() != view.drawn().len() {
        cache.prev_drawn.clear();
        if view.has_spatial_nodes() {
            cache.prev_drawn.extend((0..view.drawn().len()).map(|s| {
                if view.is_alive(s) { view.drawn_at(s) } else { [0.0; 4] }
            }));
        } else {
            cache.prev_drawn.extend_from_slice(view.drawn());
        }
        cache.prev_drawn_scale.clear();
        cache.prev_drawn_scale.extend_from_slice(view.drawn_scale());
        cache.prev_drawn_gen = drawn_gen;
    }
    cache.prev_text_fill_gen = view.text_fill_gen();
    cache.prev_caret_sel_hash = caret_sel_hash;
    cache.prev_modal_active = modal_active;
    cache.prev_has_exiting = has_any_exiting;
    cache.prev_has_non_contiguous = has_non_contiguous;
    cache.scrolled_since_walk = false;
    cache.prev_focused = focused.and_then(NodeIx::from_usize);
    let prev = &cache.prev;
    let step1_flags = &cache.step1_flags;
    let prev_map = prev.dfs_map();
    cache.live_geom_watch.retain_mut(|(slot, s0, s1, hash)| {
        let slot = *slot;
        let Some(d) = prev_map.dfs_of(slot) else {
            return false;
        };
        let slots = &prev.slots[prev.nodes[d].slots.range()];
        if slots.is_empty() && (step1_flags[d] & S1_IN_CLIP) == 0 {
            return false;
        }
        let first = slots.iter().filter_map(|s| s.element).find(|&e| e != slot);
        let last = first.and_then(|f| {
            slots
                .iter()
                .rev()
                .filter_map(|s| s.element)
                .find(|&e| e != slot && e != f)
        });
        *s0 = first.map_or(NONE, |e| e as u32);
        *s1 = last.map_or(NONE, |e| e as u32);
        *hash = live_geom_hash(view, slot, *s0, *s1);
        true
    });

    A11yWalkOutcome {
        relations_dirty: full || relations_dirty,
        same_commits,
        tree_changed: full || tree_changed,
        caret_dirty: full || caret_dirty,
        modal_changed,
        #[cfg(any(test, feature = "test-helpers"))]
        stats,
    }
}
