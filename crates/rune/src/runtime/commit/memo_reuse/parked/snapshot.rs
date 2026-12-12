//! Snapshotting eligible unmounted flattened memo/sibling spans into [`ParkedFlatSubtree`]
//! before `LayoutEngine::finish_flatten` clears outgoing Taffy slots.

#![forbid(unsafe_code)]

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

fn node_is_parkable(old: &Node, taffy: &LayoutEngine, outgoing_epoch: u64) -> bool {
    !old.is_moved_stub()
        && !old.path.is_empty()
        && !old.is_secure()
        && !old.in_secure()
        && !old.virtual_list()
        && !old.virtual_items()
        && (!old.has_text() || old.text_epoch() == outgoing_epoch)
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

/// Per-node heap byte ceiling for retaining a shaped [`crate::text::TextLayout`] inside a parked
/// subtree; larger single text nodes drop their layout on park so the subtree still parks cleanly.
const MAX_PARKED_NODE_LAYOUT_BYTES: usize = 64 << 10;
/// Base and per-byte layout cost constants mirroring `rune-text`'s `LAYOUT_BASE` / `LAYOUT_PER_BYTE`.
const PARKED_LAYOUT_BASE: usize = 1280;
const PARKED_LAYOUT_PER_BYTE: usize = 40;

#[inline]
fn vec_cap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(size_of::<T>())
}

fn estimate_text_layout_bytes(
    layout: &crate::text::TextLayout,
    spec: Option<&crate::el::TextSpec>,
    seen: &mut HashSet<usize>,
) -> usize {
    let rc_hdr = 2 * size_of::<usize>();
    let text_len = spec.map_or(0, |s| s.content_str().len());
    match layout {
        crate::text::TextLayout::Single(l) => {
            if seen.insert(std::rc::Rc::as_ptr(l).addr()) {
                rc_hdr
                    .saturating_add(PARKED_LAYOUT_BASE)
                    .saturating_add(text_len.saturating_mul(PARKED_LAYOUT_PER_BYTE))
            } else {
                0
            }
        }
        crate::text::TextLayout::Columns(c) => {
            let mut bytes = 0usize;
            if seen.insert(std::rc::Rc::as_ptr(c).addr()) {
                bytes = bytes
                    .saturating_add(rc_hdr)
                    .saturating_add(size_of_val(c.as_ref()))
                    .saturating_add(vec_cap_bytes(&c.columns));
            }
            if seen.insert(std::rc::Rc::as_ptr(&c.layout).addr()) {
                bytes = bytes
                    .saturating_add(rc_hdr)
                    .saturating_add(PARKED_LAYOUT_BASE)
                    .saturating_add(text_len.saturating_mul(PARKED_LAYOUT_PER_BYTE));
            }
            bytes
        }
        crate::text::TextLayout::Paragraphs(p) => {
            if !seen.insert(std::rc::Rc::as_ptr(p).addr()) {
                return 0;
            }
            let mut bytes = rc_hdr
                .saturating_add(size_of_val(p.as_ref()))
                .saturating_add(vec_cap_bytes(&p.paragraphs))
                .saturating_add(vec_cap_bytes(&p.line_widgets));
            for q in &p.paragraphs {
                if q.is_shaped() && seen.insert(std::rc::Rc::as_ptr(&q.layout).addr()) {
                    let para_len = q.end_byte().saturating_sub(q.start_byte());
                    bytes = bytes
                        .saturating_add(rc_hdr)
                        .saturating_add(PARKED_LAYOUT_BASE)
                        .saturating_add(para_len.saturating_mul(PARKED_LAYOUT_PER_BYTE));
                }
            }
            bytes
        }
        crate::text::TextLayout::Custom(c) => {
            if seen.insert(std::rc::Rc::as_ptr(c).addr()) {
                let mut bytes = rc_hdr
                    .saturating_add(size_of_val(c.as_ref()))
                    .saturating_add(vec_cap_bytes(&c.measured.lines));
                for line in &c.measured.lines {
                    bytes = bytes
                        .saturating_add(vec_cap_bytes(&line.clusters))
                        .saturating_add(vec_cap_bytes(&line.carets));
                }
                bytes
            } else {
                0
            }
        }
    }
}

fn estimate_nodes_backing_bytes(nodes: &[Node]) -> usize {
    let rc_hdr = 2 * size_of::<usize>();
    let mut seen: HashSet<usize> = HashSet::default();
    let mut bytes = 0usize;
    for n in nodes {
        if let Some(p) = n.path.as_rc()
            && seen.insert(std::ptr::from_ref(p.as_ref()).cast::<u8>().addr())
        {
            bytes = bytes.saturating_add(rc_hdr).saturating_add(p.len());
        }
        if let Some(k) = n.key.as_ref()
            && seen.insert(std::ptr::from_ref(k.as_ref()).cast::<u8>().addr())
        {
            bytes = bytes.saturating_add(rc_hdr).saturating_add(k.len());
        }
        if let Some(h) = n.handlers.get()
            && seen.insert(std::ptr::from_ref(h).addr())
        {
            bytes = bytes.saturating_add(rc_hdr).saturating_add(size_of_val(h));
            if let Some(r) = h.rare.get()
                && seen.insert(std::ptr::from_ref(r).addr())
            {
                bytes = bytes.saturating_add(rc_hdr).saturating_add(size_of_val(r));
            }
        }
        if let Some(ex) = n.vis.cold.extra_get()
            && seen.insert(std::ptr::from_ref(ex).addr())
        {
            bytes = bytes.saturating_add(rc_hdr).saturating_add(size_of_val(ex));
            if let Some(vc) = ex.cold.get()
                && seen.insert(std::ptr::from_ref(vc).addr())
            {
                bytes = bytes.saturating_add(rc_hdr).saturating_add(size_of_val(vc));
                if let Some(vr) = vc.rare.get()
                    && seen.insert(std::ptr::from_ref(vr).addr())
                {
                    bytes = bytes
                        .saturating_add(rc_hdr)
                        .saturating_add(vr.retained_bytes());
                }
            }
        }
        if let Some(ex) = n.cold.extra() {
            bytes = bytes.saturating_add(size_of_val(ex));
            if let Some(tn) = ex.text.as_ref() {
                let spec: &crate::el::TextSpec = &tn.spec;
                if seen.insert(std::ptr::from_ref(spec).addr()) {
                    bytes = bytes
                        .saturating_add(rc_hdr)
                        .saturating_add(spec.retained_bytes(&mut seen));
                }
                if let Some(layout) = n.text_layout() {
                    bytes = bytes.saturating_add(estimate_text_layout_bytes(
                        layout,
                        Some(spec),
                        &mut seen,
                    ));
                }
            }
            if let Some(c) = ex.cold.get()
                && seen.insert(std::ptr::from_ref(c).addr())
            {
                bytes = bytes.saturating_add(c.retained_bytes(&mut seen, false));
            }
        }
    }
    bytes
}

struct SortedSpan {
    start: usize,
    len: usize,
    target: FlatTarget,
    inherited: InheritedFlatten,
    hover_within: Option<(Anim, Anim)>,
}

fn collect_nested_spans(
    sorted_spans: &[SortedSpan],
    outer_key: ParkedKey,
    start: usize,
    end: usize,
) -> Box<[NestedFlat]> {
    let outer_target = outer_key.flat_target();
    let first = sorted_spans.partition_point(|s| s.start < start);
    let mut nested = Vec::new();
    for s in &sorted_spans[first..] {
        if s.start >= end {
            break;
        }
        if s.target != outer_target && s.len > 0 && s.start + s.len <= end {
            nested.push(NestedFlat {
                target: s.target,
                offset: (s.start - start) as u32,
                len: s.len as u32,
                inherited: s.inherited,
                hover_within: s.hover_within,
            });
        }
    }
    nested.into_boxed_slice()
}

fn validate_flat_slice(
    key: ParkedKey,
    flat: &FlattenedMemo,
    old_nodes: &[Node],
    taffy: &LayoutEngine,
    outgoing_epoch: u64,
) -> bool {
    let Some(end) = flat.start.checked_add(flat.len) else {
        return false;
    };
    if !(MIN_PARK_LEN..=MAX_PARKED_NODES).contains(&flat.len)
        || flat.start == 0
        || end > old_nodes.len()
    {
        return false;
    }
    let slice = &old_nodes[flat.start..end];
    if slice[0].id != flat.root_id || slice[flat.len - 1].id != flat.last_id {
        return false;
    }
    let Some(old_parent) = slice[0].parent() else {
        return false;
    };
    if old_parent >= flat.start {
        return false;
    }
    let is_sibling = matches!(key, ParkedKey::Sibling(_));
    for (k, old) in slice.iter().enumerate() {
        if !node_is_parkable(old, taffy, outgoing_epoch) || taffy.measure_hash(old.id.0).is_none() {
            return false;
        }
        match old.parent() {
            Some(p) if p == old_parent && (k == 0 || is_sibling) => {}
            Some(p) if p >= flat.start && p < flat.start + k => {}
            _ => return false,
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn build_parked_subtree(
    key: ParkedKey,
    flat: &FlattenedMemo,
    old_nodes: &[Node],
    tables: &types::NodeTables,
    taffy: &LayoutEngine,
    outgoing_epoch: u64,
    nested_flats: Box<[NestedFlat]>,
    max_bytes: usize,
) -> Option<ParkedFlatSubtree> {
    let slice = &old_nodes[flat.start..flat.start + flat.len];
    let len = flat.len;
    let mut nodes = Vec::with_capacity(len);
    let mut styles = Vec::with_capacity(len);
    let mut measures = Vec::new();
    let mut motions = Vec::new();
    let mut hover_withins = Vec::new();
    let mut child_counts = vec![0u32; len];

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
        // Retain bounded `TextLayout` handles when `text_epoch` and `scale` match and the node is
        // unelided/non-redacted/non-run-shared; `estimate_nodes_backing_bytes` accounts for every
        // retained layout against `MAX_PARKED_BYTES` and `rune.runtime.memo.cold`.
        if n.has_text() {
            let keep_layout = old.elided.is_none()
                && old.text_epoch() == outgoing_epoch
                && old.text_spec().is_some_and(|spec| {
                    !spec.redacted
                        && spec.cold.advance_in.is_none()
                        && spec
                            .shape()
                            .is_some_and(|(sb, _)| sb == flat.inherited.scale_bits)
                })
                && old.text_layout().is_some_and(|layout| {
                    if matches!(layout, crate::text::TextLayout::Paragraphs(_)) {
                        return false;
                    }
                    let mut probe = HashSet::default();
                    estimate_text_layout_bytes(layout, old.text_spec(), &mut probe)
                        <= MAX_PARKED_NODE_LAYOUT_BYTES
                });
            if !keep_layout {
                n.set_text_layout(None);
                n.set_text_epoch(0);
            }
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

    let estimated_bytes = estimate_nodes_backing_bytes(&nodes)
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
    if estimated_bytes > max_bytes {
        return None;
    }

    Some(ParkedFlatSubtree {
        key,
        root_id: flat.root_id,
        inherited: flat.inherited,
        hover_within: flat.hover_within,
        text_epoch: outgoing_epoch,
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
///
/// Preserves Pass 1's staged outgoing snapshots across measurement retries of the same commit
/// (`memo.park_staging_commit == Some(commit_seq)`), filtering out any span that the retry pass
/// mounted while skipping parking altogether when the outgoing committed `text_epoch` already
/// lags `incoming_text_epoch`.
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn stage_unmounted_for_park(
    memo: &mut crate::memo::MemoCache,
    old_nodes: &[Node],
    tables: &types::NodeTables,
    taffy: &LayoutEngine,
    pending: &[PendingFlat],
    incoming_text_epoch: u64,
    commit_seq: u64,
) {
    let same_commit_retry = memo.park_staging_commit == Some(commit_seq);
    let outgoing_epoch = memo.committed_text_epoch;
    if outgoing_epoch != incoming_text_epoch {
        memo.park_staging.clear();
        memo.park_staging_commit = Some(commit_seq);
        return;
    }
    if !same_commit_retry {
        memo.park_staging.clear();
        memo.park_staging_commit = Some(commit_seq);
    }

    let mut pending_memos: HashSet<u64> = HashSet::default();
    let mut pending_siblings: HashSet<SiblingSpanKey> = HashSet::default();
    if same_commit_retry && !memo.park_staging.is_empty() {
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
        memo.park_staging.retain(|entry| {
            let in_pending = match entry.key {
                ParkedKey::Memo(id) => pending_memos.contains(&id),
                ParkedKey::Sibling(k) => pending_siblings.contains(&k),
            };
            !in_pending && !taffy.is_used_this_commit(entry.root_id.0)
        });
    }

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

    if pending_memos.is_empty() && pending_siblings.is_empty() {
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
    }
    let already_staged = |key: ParkedKey, staging: &[ParkedFlatSubtree]| {
        staging.iter().any(|entry| entry.key == key)
    };
    candidates.retain(|&(key, _, _)| {
        let in_pending = match key {
            ParkedKey::Memo(id) => pending_memos.contains(&id),
            ParkedKey::Sibling(k) => pending_siblings.contains(&k),
        };
        !in_pending && !already_staged(key, &memo.park_staging)
    });
    if candidates.is_empty() {
        return;
    }

    // Build one sorted span index for O(M log M) nested-span lookup instead of scanning both
    // maps per candidate.
    let mut all_spans = Vec::with_capacity(memo.flattened.len() + memo.flattened_siblings.len());
    for (&id, nf) in &memo.flattened {
        if nf.len > 0 {
            all_spans.push(SortedSpan {
                start: nf.start,
                len: nf.len,
                target: FlatTarget::Memo(id),
                inherited: nf.inherited,
                hover_within: nf.hover_within,
            });
        }
    }
    for (&k, nf) in &memo.flattened_siblings {
        if nf.len > 0 {
            all_spans.push(SortedSpan {
                start: nf.start,
                len: nf.len,
                target: FlatTarget::Sibling(k),
                inherited: nf.inherited,
                hover_within: nf.hover_within,
            });
        }
    }
    all_spans.sort_unstable_by_key(|s| (s.start, Reverse(s.len)));
    candidates.sort_unstable_by_key(|&(_, start, len)| (start, Reverse(len)));

    let max_bytes = memo.parked.byte_budget();
    let mut staged_nodes: usize = memo.park_staging.iter().map(|e| e.nodes.len()).sum();
    let mut staged_bytes: usize = memo.park_staging.iter().map(|e| e.estimated_bytes).sum();
    let mut covered: Vec<(usize, usize)> = Vec::new();
    let old_live = &old_nodes[..old_present_len];

    for (key, start, len) in candidates {
        if memo.park_staging.len() >= MAX_PARKED_SUBTREES
            || staged_nodes.saturating_add(len) > MAX_PARKED_NODES
            || staged_bytes >= max_bytes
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
        // Validate eligibility before allocating nested-span metadata or node clones.
        if !validate_flat_slice(key, flat, old_live, taffy, outgoing_epoch) {
            continue;
        }
        let nested = collect_nested_spans(&all_spans, key, start, end);
        if let Some(parked) = build_parked_subtree(
            key,
            flat,
            old_live,
            tables,
            taffy,
            outgoing_epoch,
            nested,
            max_bytes.saturating_sub(staged_bytes),
        ) {
            staged_nodes += parked.nodes.len();
            staged_bytes = staged_bytes.saturating_add(parked.estimated_bytes);
            covered.push((start, end));
            memo.park_staging.push(parked);
        }
    }
}
