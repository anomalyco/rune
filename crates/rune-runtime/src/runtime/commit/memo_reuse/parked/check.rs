//! Eligibility validation, live-virtual-list row filtering, and backing-byte estimation for
//! [`super::snapshot`].

#![forbid(unsafe_code)]

use super::*;

#[inline]
#[doc(hidden)] pub fn is_descendant_path(candidate: &str, ancestor: &str) -> bool {
    !ancestor.is_empty()
        && candidate.len() > ancestor.len()
        && candidate.starts_with(ancestor)
        && candidate.as_bytes()[ancestor.len()] == b'/'
}

#[inline]
#[doc(hidden)] pub fn attach_taffy_children(n: &Node) -> bool {
    n.text().is_none_or(|t| {
        t.cold.inline_boxes.is_empty()
            && t.cold.trailing_last_line.is_none()
            && t.cold.line_widgets.is_empty()
    })
}

#[inline]
#[doc(hidden)] pub fn scope_eq(
    a: &crate::runtime::selectable::virtual_selection::Scope,
    b: &crate::runtime::selectable::virtual_selection::Scope,
) -> bool {
    a.group_path == b.group_path
        && a.inert == b.inert
        && a.selection_off == b.selection_off
        && a.freeze_while_selected == b.freeze_while_selected
        && a.in_secure == b.in_secure
}

#[inline]
#[doc(hidden)] pub fn rect_bits_eq(a: MRect, b: MRect) -> bool {
    a.x.to_bits() == b.x.to_bits()
        && a.y.to_bits() == b.y.to_bits()
        && a.w.to_bits() == b.w.to_bits()
        && a.h.to_bits() == b.h.to_bits()
}

/// Returns `true` when `old_nodes[start]` is a direct row memo (or lives inside an unmounted row)
/// whose enclosing `Node::virtual_list()` in `old_nodes` is **still mounted** this commit.
///
/// Skipping these individual `ParkedKey::Memo` rows avoids a parking storm and cold-memory
/// hoarding during virtual scrolling or dynamic list churn while keeping full warm
/// `ParkedSubtrees` parking intact for unmounted tabs, `region`s, and whole unmounted
/// `FlatTarget::List` lists.
#[inline]
#[doc(hidden)] pub fn under_mounted_virtual_list(
    old_nodes: &[Node],
    start: usize,
    taffy: &LayoutEngine,
) -> bool {
    let mut child = start;
    while let Some(p) = old_nodes[child].parent() {
        let pn = &old_nodes[p];
        if pn.virtual_list() {
            return taffy.is_used_this_commit(pn.id.0)
                && (child == start || !taffy.is_used_this_commit(old_nodes[child].id.0));
        }
        child = p;
    }
    false
}

#[inline]
#[doc(hidden)] pub fn virtual_has_offscreen_focus_or_pin(v: &crate::el::virtual_list::VirtualList) -> bool {
    let offscreen_focus = v
        .focused_row
        .as_deref()
        .and_then(|k| v.index_of(k))
        .is_some_and(|i| !v.is_mounted(i));
    let offscreen_pin = !v.selection.pins.texts().is_empty()
        || v.selection
            .pins
            .rows()
            .iter()
            .filter_map(|k| v.index_of(k))
            .any(|i| !v.is_mounted(i));
    offscreen_focus || offscreen_pin
}

fn virtual_node_is_parkable(
    old: &Node,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
) -> bool {
    let Some(v) = virtuals.get(old.path.as_str()) else {
        return false;
    };
    v.indexed
        && v.mounted.is_some()
        && v.measured_env().is_some()
        && !v.has_unhydrated_prefix()
        && v.reveal_selected.is_none()
        && !v.selection.scope.in_secure
        && !virtual_has_offscreen_focus_or_pin(v)
}

fn node_is_parkable(
    old: &Node,
    taffy: &LayoutEngine,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    outgoing_epoch: u64,
) -> bool {
    let is_vlist = old.virtual_list();
    !old.is_moved_stub()
        && !old.path.is_empty()
        && !old.is_secure()
        && !old.in_secure()
        && (!is_vlist || virtual_node_is_parkable(old, virtuals))
        && !old.virtual_items()
        && (!old.has_text() || old.text_epoch() == outgoing_epoch)
        && taffy.can_reuse(old.id.0, old.taffy)
        && old.handlers.get().is_none_or(|h| h.modal.is_none())
        && old
            .vis
            .cold
            .get()
            .is_none_or(|v| v.image_menu.is_none() && !v.has_surface())
        && old.text().is_none_or(|t| {
            t.cold.live.is_none() && !t.cold.pills.iter().any(crate::text::PillChip::has_image)
        })
        && old.cold.get().and_then(|c| c.rare.get()).is_none_or(|r| {
            r.input.is_none()
                && !r.live.iter().any(|b| {
                    matches!(
                        b.property,
                        crate::live::Property::Width | crate::live::Property::Height
                    )
                })
                && r.retired_size_frac == 0
                && r.live_placeholder.is_none()
                && r.aspect_fit.is_none()
                && r.above.is_none()
                && r.portal.is_none()
                && r.native_view.is_none()
                && (r.growth.is_none() || is_vlist)
        })
}

#[doc(hidden)] pub fn validate_flat_slice(
    key: ParkedKey,
    flat: &FlattenedMemo,
    old_nodes: &[Node],
    taffy: &LayoutEngine,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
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
        if is_sibling && old.virtual_list() {
            return false;
        }
        if !node_is_parkable(old, taffy, virtuals, outgoing_epoch)
            || taffy.measure_hash(old.id.0).is_none()
        {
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

/// Runs a nested byte-accounting helper (`&mut HashSet<usize> -> usize`) against both immutable
/// `memo_owned` and reusable `local_seen` without cloning `memo_owned`.
///
/// When `memo_owned` is non-empty, discovers the helper's touched `Rc` addresses in a tiny cleared
/// `probe` scratch set, pre-seeds any address already present in `memo_owned` into `local_seen`,
/// and returns the exact deduplicated byte count (identical to cloning `memo_owned`).
#[inline]
fn measure_dedup_against_memo(
    memo_owned: &HashSet<usize>,
    local_seen: &mut HashSet<usize>,
    probe: &mut HashSet<usize>,
    mut measure: impl FnMut(&mut HashSet<usize>) -> usize,
) -> usize {
    if memo_owned.is_empty() {
        return measure(local_seen);
    }
    probe.clear();
    let raw = measure(probe);
    let mut needs_rerun = false;
    for &addr in probe.iter() {
        if memo_owned.contains(&addr) {
            local_seen.insert(addr);
            needs_rerun = true;
        } else if local_seen.contains(&addr) {
            needs_rerun = true;
        }
    }
    if !needs_rerun {
        local_seen.extend(probe.drain());
        return raw;
    }
    measure(local_seen)
}

/// Estimates backing bytes of `nodes`, deduplicating `Rc`s already owned by `memo_owned` (read
/// immutably with zero cloning) and within this subtree using reusable cleared `local_seen` and
/// `probe` scratch sets.
#[doc(hidden)] pub fn estimate_nodes_backing_bytes(
    nodes: &[Node],
    memo_owned: &HashSet<usize>,
    local_seen: &mut HashSet<usize>,
    probe: &mut HashSet<usize>,
) -> usize {
    let rc_hdr = 2 * size_of::<usize>();
    local_seen.clear();
    let mut bytes = 0usize;
    for n in nodes {
        if let Some(addr) = n.path.ptr_addr()
            && !memo_owned.contains(&addr)
            && local_seen.insert(addr)
        {
            bytes = bytes
                .saturating_add(types::NodePath::HEADER_BYTES)
                .saturating_add(n.path.len());
        }
        if let Some((_, k)) = n.key.shared_heap_info() {
            let addr = std::ptr::from_ref(k).cast::<u8>().addr();
            if !memo_owned.contains(&addr) && local_seen.insert(addr) {
                bytes = bytes.saturating_add(rc_hdr).saturating_add(k.len());
            }
        }
        if let Some(h) = n.handlers.get() {
            let addr = std::ptr::from_ref(h).addr();
            if !memo_owned.contains(&addr) && local_seen.insert(addr) {
                let inline_bytes = measure_dedup_against_memo(memo_owned, local_seen, probe, |s| {
                    h.inline_closure_heap_bytes_dedup(s)
                });
                bytes = bytes
                    .saturating_add(rc_hdr)
                    .saturating_add(size_of_val(h))
                    .saturating_add(inline_bytes);
                if let Some(m) = h.mid.get() {
                    let m_addr = std::ptr::from_ref(m).addr();
                    if !memo_owned.contains(&m_addr) && local_seen.insert(m_addr) {
                        let mid_bytes =
                            measure_dedup_against_memo(memo_owned, local_seen, probe, |s| {
                                m.own_closure_heap_bytes_dedup(s)
                            });
                        bytes = bytes
                            .saturating_add(rc_hdr)
                            .saturating_add(size_of_val(m))
                            .saturating_add(mid_bytes);
                        if let Some(r) = m.rare.get() {
                            let r_addr = std::ptr::from_ref(r).addr();
                            if !memo_owned.contains(&r_addr) && local_seen.insert(r_addr) {
                                let rare_bytes = measure_dedup_against_memo(
                                    memo_owned,
                                    local_seen,
                                    probe,
                                    |s| r.closure_heap_bytes_dedup(s),
                                );
                                bytes = bytes
                                    .saturating_add(rc_hdr)
                                    .saturating_add(size_of_val(r))
                                    .saturating_add(rare_bytes);
                            }
                        }
                    }
                }
            }
        }
        if let Some(ex) = n.vis.cold.extra_get() {
            let addr = std::ptr::from_ref(ex).addr();
            if !memo_owned.contains(&addr) && local_seen.insert(addr) {
                bytes = bytes.saturating_add(rc_hdr).saturating_add(size_of_val(ex));
                if let Some(vc) = ex.cold.get() {
                    let vc_addr = std::ptr::from_ref(vc).addr();
                    if !memo_owned.contains(&vc_addr) && local_seen.insert(vc_addr) {
                        bytes = bytes.saturating_add(rc_hdr).saturating_add(size_of_val(vc));
                        if let Some(vr) = vc.rare.get() {
                            let vr_addr = std::ptr::from_ref(vr).addr();
                            if !memo_owned.contains(&vr_addr) && local_seen.insert(vr_addr) {
                                bytes = bytes
                                    .saturating_add(rc_hdr)
                                    .saturating_add(vr.own_retained_bytes());
                                if let Some(vre) = vr.extra.get() {
                                    let vre_addr = std::ptr::from_ref(vre).addr();
                                    if !memo_owned.contains(&vre_addr)
                                        && local_seen.insert(vre_addr)
                                    {
                                        bytes = bytes
                                            .saturating_add(rc_hdr)
                                            .saturating_add(vre.retained_bytes());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some(ex) = n.cold.extra() {
            bytes = bytes.saturating_add(size_of_val(ex));
            if let Some(tn) = ex.text.as_ref() {
                let spec: &crate::el::TextSpec = &tn.spec;
                let addr = std::ptr::from_ref(spec).addr();
                if !memo_owned.contains(&addr) && local_seen.insert(addr) {
                    let spec_bytes =
                        measure_dedup_against_memo(memo_owned, local_seen, probe, |s| {
                            spec.retained_bytes(s)
                        });
                    bytes = bytes.saturating_add(rc_hdr).saturating_add(spec_bytes);
                }
            }
            if let Some(c) = ex.cold.get() {
                let addr = std::ptr::from_ref(c).addr();
                if !memo_owned.contains(&addr) && local_seen.insert(addr) {
                    let cold_bytes =
                        measure_dedup_against_memo(memo_owned, local_seen, probe, |s| {
                            c.retained_bytes(s, false)
                        });
                    bytes = bytes.saturating_add(cold_bytes);
                }
            }
        }
    }
    bytes
}