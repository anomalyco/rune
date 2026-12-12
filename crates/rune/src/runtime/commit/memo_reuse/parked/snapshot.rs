//! Snapshotting eligible unmounted flattened memo/sibling spans into [`ParkedFlatSubtree`]
//! before `LayoutEngine::finish_flatten` clears outgoing Taffy slots.

use std::cmp::Reverse;

use super::*;

#[inline]
fn attach_taffy_children(n: &Node) -> bool {
    n.text().is_none_or(|t| {
        t.cold.inline_boxes.is_empty()
            && t.cold.trailing_last_line.is_none()
            && t.cold.line_widgets.is_empty()
    })
}

fn node_is_parkable(old: &Node, taffy: &LayoutEngine) -> bool {
    !old.is_moved_stub()
        && !old.path.is_empty()
        && !old.is_secure()
        && !old.in_secure()
        && !old.virtual_list()
        && !old.virtual_items()
        && taffy.can_reuse(old.id.0, old.taffy)
        && old.handlers.get().is_none_or(|h| h.modal.is_none())
        && old
            .vis
            .cold
            .get()
            .is_none_or(|v| v.pixels.is_none() && v.image_menu.is_none() && !v.has_surface())
        && old.text().is_none_or(|t| {
            t.cold.live.is_none() && !t.cold.pills.iter().any(crate::text::PillChip::has_image)
        })
        && old.cold.get().and_then(|c| c.rare.get()).is_none_or(|r| {
            r.input.is_none()
                && r.live.is_empty()
                && r.retired_size_frac == 0
                && r.live_placeholder.is_none()
                && r.aspect_fit.is_none()
                && r.pixel_aspect.is_none()
                && r.above.is_none()
                && r.portal.is_none()
                && r.native_view.is_none()
                && r.scroll_chrome.is_none()
                && r.growth.is_none()
        })
}

fn snapshot_flat_subtree(
    key: ParkedKey,
    flat: &FlattenedMemo,
    old_nodes: &[Node],
    tables: &types::NodeTables,
    taffy: &LayoutEngine,
    text_epoch: u64,
    nested_flats: Box<[NestedFlat]>,
) -> Option<ParkedFlatSubtree> {
    let end = flat.start.checked_add(flat.len)?;
    if !(MIN_PARK_LEN..=MAX_PARKED_NODES).contains(&flat.len)
        || flat.start == 0
        || end > old_nodes.len()
    {
        return None;
    }
    let slice = &old_nodes[flat.start..end];
    if slice[0].id != flat.root_id || slice[flat.len - 1].id != flat.last_id {
        return None;
    }
    let old_parent = slice[0].parent()?;
    if old_parent >= flat.start {
        return None;
    }
    let is_sibling = matches!(key, ParkedKey::Sibling(_));
    for (k, old) in slice.iter().enumerate() {
        if !node_is_parkable(old, taffy) || taffy.measure_hash(old.id.0).is_none() {
            return None;
        }
        match old.parent() {
            Some(p) if p == old_parent && (k == 0 || is_sibling) => {}
            Some(p) if p >= flat.start && p < flat.start + k => {}
            _ => return None,
        }
    }

    let len = flat.len;
    let mut nodes = Vec::with_capacity(len);
    let mut styles = Vec::with_capacity(len);
    let mut measures = Vec::new();
    let mut motions = Vec::new();
    let mut hover_withins = Vec::new();
    let mut child_counts = vec![0u32; len];
    let mut extra_bytes = 0usize;

    for (k, old) in slice.iter().enumerate() {
        let rel_parent = match old.parent() {
            Some(p) if p >= flat.start => Some(p - flat.start),
            _ => None,
        };
        if let Some(rp) = rel_parent
            && attach_taffy_children(&slice[rp])
        {
            child_counts[rp] += 1;
        }
        styles.push(taffy.style(old.taffy).clone());
        if let Some(m) = taffy.measure_hash(old.id.0).flatten() {
            measures.push((k as u32, m));
        }

        let mut n = old.clone();
        n.id = NodeId(0);
        n.taffy = PARKED_TAFFY_SENTINEL;
        n.epoch = 0;
        n.target = [0.0; 4];
        n.local = MRect::ZERO;
        n.clear_inset();
        n.set_parent(rel_parent);
        n.set_scale_track(false);
        n.set_group_fade(false);
        n.set_collapsing(false);
        n.set_virtual_mount(false);
        n.clear_commit_marks();
        n.set_elided(None);
        n.clear_run_layout();
        n.clear_tabular_layout();
        if n.has_text()
            && !matches!(
                n.text_layout(),
                Some(crate::text::TextLayout::Paragraphs(_))
            )
        {
            n.set_text_layout(None);
            n.set_text_epoch(0);
        }
        if n.motion_idx >= 2 && n.motion_idx != types::NodeTables::OVERFLOW {
            motions.push((k as u32, tables.node_motion(&n)));
            n.motion_idx = types::NodeTables::DEFAULT_MOTION;
        }
        if n.hover_within_idx >= 1 && n.hover_within_idx != types::NodeTables::OVERFLOW {
            if let Some(hw) = tables.node_hover_within(&n) {
                hover_withins.push((k as u32, hw));
            }
            n.hover_within_idx = types::NodeTables::NO_HOVER_WITHIN;
        }
        if let Some(ex) = n.cold.extra() {
            extra_bytes = extra_bytes.saturating_add(size_of_val(ex));
        }
        nodes.push(n);
    }

    let mut child_ends = Vec::with_capacity(len);
    let mut offsets = Vec::with_capacity(len);
    let mut total_edges = 0u32;
    for count in child_counts {
        offsets.push(total_edges);
        total_edges += count;
        child_ends.push(total_edges);
    }
    let mut children = vec![0u32; total_edges as usize];
    for (k, n) in nodes.iter().enumerate() {
        if let Some(rp) = n.parent()
            && attach_taffy_children(&slice[rp])
        {
            children[offsets[rp] as usize] = k as u32;
            offsets[rp] += 1;
        }
    }

    let estimated_bytes = extra_bytes
        .saturating_add(nodes.len().saturating_mul(size_of::<Node>()))
        .saturating_add(styles.len().saturating_mul(size_of::<CompactStyle>()))
        .saturating_add(measures.len().saturating_mul(size_of::<(u32, u64)>()))
        .saturating_add(child_ends.len().saturating_mul(size_of::<u32>()))
        .saturating_add(children.len().saturating_mul(size_of::<u32>()))
        .saturating_add(motions.len().saturating_mul(size_of::<(u32, Spring)>()))
        .saturating_add(
            hover_withins
                .len()
                .saturating_mul(size_of::<(u32, (Anim, Anim))>()),
        )
        .saturating_add(nested_flats.len().saturating_mul(size_of::<NestedFlat>()));

    Some(ParkedFlatSubtree {
        key,
        root_id: flat.root_id,
        inherited: flat.inherited,
        hover_within: flat.hover_within,
        text_epoch,
        nodes: nodes.into_boxed_slice(),
        styles: styles.into_boxed_slice(),
        measures: measures.into_boxed_slice(),
        child_ends: child_ends.into_boxed_slice(),
        children: children.into_boxed_slice(),
        motions: motions.into_boxed_slice(),
        hover_withins: hover_withins.into_boxed_slice(),
        nested_flats,
        estimated_bytes,
        #[cfg(not(target_arch = "wasm32"))]
        parked_at: ParkedAt::Pending,
    })
}

/// Snapshots eligible unmounted flattened memo/sibling spans into `memo.park_staging` before
/// `taffy.finish_flatten()` recycles their outgoing Taffy slots.
pub(in crate::runtime) fn stage_unmounted_for_park(
    memo: &mut crate::memo::MemoCache,
    old_nodes: &[Node],
    tables: &types::NodeTables,
    taffy: &LayoutEngine,
    pending: &[PendingFlat],
    text_epoch: u64,
) {
    memo.park_staging.clear();
    let old_present_len = memo.present_len.min(old_nodes.len());
    if old_present_len < MIN_PARK_LEN
        || (memo.flattened.is_empty() && memo.flattened_siblings.is_empty())
    {
        return;
    }

    let eligible = |flat: &FlattenedMemo| -> bool {
        (MIN_PARK_LEN..=MAX_PARKED_NODES).contains(&flat.len)
            && flat.start > 0
            && flat.start + flat.len <= old_present_len
            && !old_nodes[flat.start].is_moved_stub()
            && taffy.can_reuse(flat.root_id.0, old_nodes[flat.start].taffy)
    };
    let mut candidates: Vec<(ParkedKey, usize, usize)> = Vec::new();
    for (&id, flat) in &memo.flattened {
        if eligible(flat) {
            candidates.push((ParkedKey::Memo(id), flat.start, flat.len));
        }
    }
    for (&key, flat) in &memo.flattened_siblings {
        if eligible(flat) {
            candidates.push((ParkedKey::Sibling(key), flat.start, flat.len));
        }
    }
    if candidates.is_empty() {
        return;
    }

    let mut pending_memos: HashSet<u64> = HashSet::default();
    let mut pending_siblings: HashSet<SiblingSpanKey> = HashSet::default();
    for p in pending {
        match p.target {
            FlatTarget::Memo(id) => {
                pending_memos.insert(id);
            }
            FlatTarget::Sibling(k) => {
                pending_siblings.insert(k);
            }
            FlatTarget::List(_) => {}
        }
    }
    candidates.retain(|&(key, _, _)| match key {
        ParkedKey::Memo(id) => !pending_memos.contains(&id),
        ParkedKey::Sibling(k) => !pending_siblings.contains(&k),
    });
    if candidates.is_empty() {
        return;
    }

    // Visit outer enclosing spans first so nested spans collapse into `outer.nested_flats`.
    candidates.sort_unstable_by_key(|&(_, start, len)| (start, Reverse(len)));
    let mut covered: Vec<(usize, usize)> = Vec::new();
    let mut staged_nodes = 0usize;

    for (key, start, len) in candidates {
        if memo.park_staging.len() >= MAX_PARKED_SUBTREES
            || staged_nodes.saturating_add(len) > MAX_PARKED_NODES
        {
            break;
        }
        let end = start + len;
        if covered.iter().any(|&(cs, ce)| start >= cs && end <= ce) {
            continue;
        }
        let Some(flat) = (match key {
            ParkedKey::Memo(id) => memo.flattened.get(&id),
            ParkedKey::Sibling(k) => memo.flattened_siblings.get(&k),
        }) else {
            continue;
        };

        let mut nested = Vec::new();
        for (&nid, nf) in &memo.flattened {
            if key != ParkedKey::Memo(nid)
                && nf.len > 0
                && nf.start >= start
                && nf.start + nf.len <= end
            {
                nested.push(NestedFlat {
                    target: FlatTarget::Memo(nid),
                    offset: (nf.start - start) as u32,
                    len: nf.len as u32,
                    inherited: nf.inherited,
                    hover_within: nf.hover_within,
                });
            }
        }
        for (&nk, nf) in &memo.flattened_siblings {
            if key != ParkedKey::Sibling(nk)
                && nf.len > 0
                && nf.start >= start
                && nf.start + nf.len <= end
            {
                nested.push(NestedFlat {
                    target: FlatTarget::Sibling(nk),
                    offset: (nf.start - start) as u32,
                    len: nf.len as u32,
                    inherited: nf.inherited,
                    hover_within: nf.hover_within,
                });
            }
        }

        if let Some(parked) = snapshot_flat_subtree(
            key,
            flat,
            &old_nodes[..old_present_len],
            tables,
            taffy,
            text_epoch,
            nested.into_boxed_slice(),
        ) {
            staged_nodes += parked.nodes.len();
            covered.push((start, end));
            memo.park_staging.push(parked);
        }
    }
}
