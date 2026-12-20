//! Narrow admission and pre-publish validation for empty, reused, out-of-flow exterior
//! `OverlayTarget` leaves during `CommitKind::Remount` `LayoutBoundary` passes.


use super::*;
use super::{
    RemountBoundaryBlocker, fixed_box_edges_ok, is_auto_or_fixed_lpa, is_fixed_lpa,
    node_has_boundary_hazard,
};

const OVERLAY_PORTAL: RemountBoundaryBlocker =
    RemountBoundaryBlocker::CrossBoundary(CrossBoundarySubreason::OverlayPortal);
const INLINE_TARGET_NAMES: usize = 8;

/// Pre-move snapshot of an eligible reused empty exterior `OverlayTarget` leaf, verified before
/// `EmitCtx::emit_range` replaces moved `self.nodes` entries with `moved_stub`s and re-validated
/// against the new tree before publishing.
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct ExteriorOverlayTarget {
    #[doc(hidden)] pub old_idx: usize,
    #[doc(hidden)] pub new_idx: Option<usize>,
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub path: types::NodePath,
    #[doc(hidden)] pub old_parent_idx: usize,
    #[doc(hidden)] pub parent_id: NodeId,
    #[doc(hidden)] pub taffy: SlotId,
    #[doc(hidden)] pub target: crate::el::OverlayTarget,
    #[doc(hidden)] pub old_box: BoxLayout,
    #[doc(hidden)] pub old_local: MRect,
    #[doc(hidden)] pub old_target: [f32; 4],
    #[doc(hidden)] pub old_inset: [f32; 4],
}

#[inline]
fn node_portal(n: &Node) -> Option<&crate::el::NodePortalCold> {
    n.cold
        .get()
        .and_then(|c| c.rare.get())
        .and_then(|r| r.portal.as_deref())
}

#[inline]
fn is_fixed_dim(d: Dimension) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::LENGTH_TAG && raw.value().is_finite()
}

#[inline]
fn is_auto_or_fixed_dim(d: Dimension) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::AUTO_TAG
        || (raw.tag() == CompactLength::LENGTH_TAG && raw.value().is_finite())
}

#[inline]
fn mrect_bit_exact(a: MRect, b: MRect) -> bool {
    a.x.to_bits() == b.x.to_bits()
        && a.y.to_bits() == b.y.to_bits()
        && a.w.to_bits() == b.w.to_bits()
        && a.h.to_bits() == b.h.to_bits()
}

fn is_oof_fixed_overlay_target_style(st: &CompactStyle, parent_st: &CompactStyle) -> bool {
    if st.position() != Position::Absolute
        || !parent_st.position().is_positioned()
        || st.display() == Display::None
        || CoreStyle::is_replaced(st)
        || CoreStyle::is_compressible_replaced(st)
        || OofItemStyle::is_table(st)
        || st.aspect_ratio().is_some()
        || CoreStyle::scrollbar_width(st) != 0.0
        || fixed_box_edges_ok(st).is_none()
    {
        return false;
    }
    let sz = st.size();
    let ins = st.inset();
    let min_sz = st.min_size();
    let max_sz = st.max_size();
    if !is_auto_or_fixed_dim(sz.width)
        || !is_auto_or_fixed_dim(sz.height)
        || ![min_sz.width, min_sz.height, max_sz.width, max_sz.height]
            .into_iter()
            .all(is_auto_or_fixed_lpa)
    {
        return false;
    }
    let x_fixed = (is_fixed_lpa(ins.left) && is_fixed_lpa(ins.right))
        || ((is_fixed_lpa(ins.left) || is_fixed_lpa(ins.right)) && is_fixed_dim(sz.width));
    let y_fixed = (is_fixed_lpa(ins.top) && is_fixed_lpa(ins.bottom))
        || ((is_fixed_lpa(ins.top) || is_fixed_lpa(ins.bottom)) && is_fixed_dim(sz.height));
    x_fixed && y_fixed
}

#[inline]
fn leaf_flags_clean(n: &Node) -> bool {
    !n.is_moved_stub()
        && !n.hidden()
        && !n.collapsing()
        && !n.in_flow()
        && n.scroll.is_none()
        && n.growth.is_none()
        && !n.virtual_list()
        && !n.virtual_items()
        && n.text().is_none()
        && n.input.is_none()
        && !n.ime_cursor()
        && !n.is_secure()
        && !node_has_boundary_hazard(n)
}

fn validate_empty_exterior_overlay_target(
    taffy: &LayoutEngine,
    nodes: &[Node],
    geom: types::NodeGeom<'_>,
    old_scroll_idx: usize,
    old_scroll_end: usize,
    old_idx: usize,
    portal: &crate::el::NodePortalCold,
) -> Result<ExteriorOverlayTarget, RemountBoundaryBlocker> {
    let Some(target) = portal.overlay_target.as_ref() else {
        return Err(OVERLAY_PORTAL);
    };
    if portal.owns_portal || portal.meta.is_some() || target.name().is_empty() {
        return Err(OVERLAY_PORTAL);
    }
    let n = &nodes[old_idx];
    if n.id == NodeId(0) || n.path.is_empty() || !leaf_flags_clean(n) {
        return Err(OVERLAY_PORTAL);
    }
    if n.cold.get().is_some_and(|c| c.pixel_aspect.is_some()) {
        return Err(RemountBoundaryBlocker::SizingOrEpoch);
    }
    let Some(old_parent_idx) = n.parent().filter(|&p| p < old_idx) else {
        return Err(OVERLAY_PORTAL);
    };
    if (old_scroll_idx..old_scroll_end).contains(&old_parent_idx) {
        return Err(OVERLAY_PORTAL);
    }
    let parent = &nodes[old_parent_idx];
    if parent.id == NodeId(0) || parent.is_moved_stub() {
        return Err(OVERLAY_PORTAL);
    }
    if nodes
        .get(old_idx + 1)
        .is_some_and(|next| next.parent() == Some(old_idx))
    {
        return Err(OVERLAY_PORTAL);
    }
    if !taffy.has_cached_layout(n.taffy) {
        return Err(RemountBoundaryBlocker::SizingOrEpoch);
    }
    let Some(st) = taffy.mounted_style(n.id.0, n.taffy) else {
        return Err(OVERLAY_PORTAL);
    };
    let Some(parent_st) = taffy.mounted_style(parent.id.0, parent.taffy) else {
        return Err(OVERLAY_PORTAL);
    };
    if !is_oof_fixed_overlay_target_style(st, parent_st) {
        return Err(OVERLAY_PORTAL);
    }
    let old_box = taffy.box_layout(n.taffy);
    let n_local = geom.local(nodes, old_idx);
    let n_target = geom.target(nodes, old_idx);
    let n_inset = geom.inset(n);
    let geom_finite = old_box.x.is_finite()
        && old_box.y.is_finite()
        && old_box.w.is_finite()
        && old_box.h.is_finite()
        && old_box.inset.iter().all(|v| v.is_finite())
        && n_local.x.is_finite()
        && n_local.y.is_finite()
        && n_local.w.is_finite()
        && n_local.h.is_finite()
        && n_target.iter().all(|v| v.is_finite())
        && n_inset.iter().all(|v| v.is_finite());
    if !geom_finite {
        return Err(RemountBoundaryBlocker::SizingOrEpoch);
    }

    Ok(ExteriorOverlayTarget {
        old_idx,
        new_idx: None,
        id: n.id,
        path: n.path.clone(),
        old_parent_idx,
        parent_id: parent.id,
        taffy: n.taffy,
        target: target.clone(),
        old_box,
        old_local: n_local,
        old_target: n_target,
        old_inset: n_inset,
    })
}

/// Validates old-tree portal membership before `EmitCtx::emit_range` moves any node.
///
/// Permits only empty, unused, target-only exterior leaves strictly outside the scroll subtree
/// and ancestor spine, with out-of-flow fixed placement, unique target names, zero physical
/// children, and no active portal owner/root anywhere in the tree.
#[doc(hidden)] pub fn validate_exterior_overlay_targets(
    taffy: &LayoutEngine,
    nodes: &[Node],
    geom: types::NodeGeom<'_>,
    on_spine: &[bool],
    old_scroll_idx: usize,
    old_scroll_end: usize,
    has_portal_warnings: bool,
) -> Result<Vec<ExteriorOverlayTarget>, RemountBoundaryBlocker> {
    let mut targets: Vec<ExteriorOverlayTarget> = Vec::new();
    let mut seen_target_names: Vec<&str> = Vec::new();
    let mut seen_target_set: Option<std::collections::HashSet<&str>> = None;
    let mut duplicate_target = false;
    let mut any_portal_owner_or_root = false;

    for (idx, n) in nodes.iter().enumerate() {
        if let Some(parent_idx) = n.parent()
            && targets
                .binary_search_by_key(&parent_idx, |t| t.old_idx)
                .is_ok()
        {
            return Err(OVERLAY_PORTAL);
        }

        let Some(portal) = node_portal(n) else {
            continue;
        };
        if portal.owns_portal || portal.meta.is_some() {
            any_portal_owner_or_root = true;
        }
        if let Some(target) = portal.overlay_target.as_ref() {
            let name = target.name();
            if name.is_empty() {
                if !(old_scroll_idx..old_scroll_end).contains(&idx) {
                    return Err(OVERLAY_PORTAL);
                }
            } else if !duplicate_target {
                if let Some(seen) = seen_target_set.as_mut() {
                    if !seen.insert(name) {
                        duplicate_target = true;
                    }
                } else if seen_target_names.contains(&name) {
                    duplicate_target = true;
                } else if seen_target_names.len() == INLINE_TARGET_NAMES {
                    let mut seen =
                        std::collections::HashSet::with_capacity(INLINE_TARGET_NAMES * 2);
                    seen.extend(seen_target_names.drain(..).chain(std::iter::once(name)));
                    seen_target_set = Some(seen);
                } else {
                    seen_target_names.push(name);
                }
            }
        }

        if !n.has_portal_state() {
            continue;
        }
        // Scroll node and interior subtree portal state stay guarded by scroll/interior checks
        // (`InteriorHazard`); spine and strictly exterior nodes are validated here.
        if (old_scroll_idx..old_scroll_end).contains(&idx) {
            continue;
        }
        if idx == 0 || on_spine.get(idx).copied().unwrap_or(true) {
            return Err(OVERLAY_PORTAL);
        }

        let entry = validate_empty_exterior_overlay_target(
            taffy,
            nodes,
            geom,
            old_scroll_idx,
            old_scroll_end,
            idx,
            portal,
        )?;
        debug_assert!(targets.last().is_none_or(|t| t.old_idx < entry.old_idx));
        targets.push(entry);
    }

    if !targets.is_empty() && (any_portal_owner_or_root || duplicate_target || has_portal_warnings)
    {
        return Err(OVERLAY_PORTAL);
    }

    Ok(targets)
}

/// Records the post-move index for a pre-validated empty exterior `OverlayTarget` leaf during
/// `EmitCtx::emit_range`. Returns `false` for any unvalidated, duplicated, or altered node.
#[doc(hidden)] pub fn match_moved_exterior_overlay_target(
    targets: &mut [ExteriorOverlayTarget],
    old_idx: usize,
    new_idx: usize,
    n: &Node,
) -> bool {
    let Some(entry) = targets.iter_mut().find(|t| t.old_idx == old_idx) else {
        return false;
    };
    if entry.new_idx.is_some() {
        return false;
    }
    let Some(portal) = node_portal(n) else {
        return false;
    };
    if portal.owns_portal
        || portal.meta.is_some()
        || portal.overlay_target.as_ref() != Some(&entry.target)
        || n.id != entry.id
        || n.path != entry.path
        || n.taffy != entry.taffy
        || !leaf_flags_clean(n)
    {
        return false;
    }
    entry.new_idx = Some(new_idx);
    true
}

/// Validates post-emit membership, reuse mapping, parent identity, spine exclusion, target
/// uniqueness, and absence of children or active portals before solving the boundary subtree.
#[doc(hidden)] pub fn validate_exterior_overlay_targets_post_emit(
    taffy: &LayoutEngine,
    nodes: &[Node],
    reused: &[memo_reuse::ReusedSpan],
    path_ids: &HashMap<types::NodePath, NodeId>,
    new_scroll_idx: usize,
    new_scroll_end: usize,
    targets: &[ExteriorOverlayTarget],
) -> Result<(), RemountBoundaryBlocker> {
    if targets.is_empty() {
        return Ok(());
    }

    let is_on_new_spine = |candidate: usize| -> bool {
        let mut cur = Some(new_scroll_idx);
        let mut steps = 0usize;
        while let Some(idx) = cur {
            if idx == candidate {
                return true;
            }
            steps += 1;
            if steps > nodes.len() {
                return true;
            }
            cur = nodes.get(idx).and_then(Node::parent);
        }
        false
    };

    for entry in targets {
        let Some(new_idx) = entry.new_idx else {
            return Err(RemountBoundaryBlocker::PostCheck);
        };
        if new_idx == 0
            || (new_scroll_idx..new_scroll_end).contains(&new_idx)
            || is_on_new_spine(new_idx)
        {
            return Err(RemountBoundaryBlocker::PostCheck);
        }
        let Some(n) = nodes.get(new_idx) else {
            return Err(RemountBoundaryBlocker::PostCheck);
        };
        let reused_ok = reused.iter().any(|span| {
            span.same_path
                && (span.new_start..(span.new_start + span.len)).contains(&new_idx)
                && span.old_start + (new_idx - span.new_start) == entry.old_idx
        });
        let Some(portal) = node_portal(n) else {
            return Err(RemountBoundaryBlocker::PostCheck);
        };
        if !reused_ok
            || n.id != entry.id
            || n.path != entry.path
            || n.taffy != entry.taffy
            || path_ids.get(n.path.as_str()).copied() != Some(entry.id)
            || portal.owns_portal
            || portal.meta.is_some()
            || portal.overlay_target.as_ref() != Some(&entry.target)
            || !leaf_flags_clean(n)
        {
            return Err(RemountBoundaryBlocker::PostCheck);
        }
        let Some(new_parent_idx) = n.parent().filter(|&p| p < new_idx) else {
            return Err(RemountBoundaryBlocker::PostCheck);
        };
        if (new_scroll_idx..new_scroll_end).contains(&new_parent_idx) {
            return Err(RemountBoundaryBlocker::PostCheck);
        }
        let Some(new_parent) = nodes.get(new_parent_idx) else {
            return Err(RemountBoundaryBlocker::PostCheck);
        };
        let parent_reused_ok = reused.iter().any(|span| {
            span.same_path
                && (span.new_start..(span.new_start + span.len)).contains(&new_parent_idx)
                && span.old_start + (new_parent_idx - span.new_start) == entry.old_parent_idx
        });
        if new_parent.id != entry.parent_id || !parent_reused_ok {
            return Err(RemountBoundaryBlocker::PostCheck);
        }
        let Some(st) = taffy.mounted_style(n.id.0, n.taffy) else {
            return Err(RemountBoundaryBlocker::PostCheck);
        };
        let Some(parent_st) = taffy.mounted_style(new_parent.id.0, new_parent.taffy) else {
            return Err(RemountBoundaryBlocker::PostCheck);
        };
        if !is_oof_fixed_overlay_target_style(st, parent_st) {
            return Err(RemountBoundaryBlocker::PostCheck);
        }
    }

    let mut seen_target_names: Vec<&str> = Vec::with_capacity(targets.len());
    for (idx, n) in nodes.iter().enumerate() {
        if let Some(parent_idx) = n.parent()
            && targets.iter().any(|t| t.new_idx == Some(parent_idx))
        {
            return Err(RemountBoundaryBlocker::PostCheck);
        }
        if let Some(portal) = node_portal(n) {
            if portal.owns_portal || portal.meta.is_some() {
                return Err(RemountBoundaryBlocker::PostCheck);
            }
            if let Some(target) = portal.overlay_target.as_ref() {
                let name = target.name();
                if name.is_empty()
                    || seen_target_names.contains(&name)
                    || !targets.iter().any(|t| t.new_idx == Some(idx))
                {
                    return Err(RemountBoundaryBlocker::PostCheck);
                }
                seen_target_names.push(name);
            }
        }
    }

    Ok(())
}

/// Pre-publish bit-exact geometry, Taffy cache, and placement verification for admitted empty
/// exterior `OverlayTarget` leaves after subtree solving and exterior geometry carry.
#[doc(hidden)] pub fn validate_exterior_overlay_targets_geometry(
    taffy: &LayoutEngine,
    nodes: &[Node],
    geom: types::NodeGeom<'_>,
    targets: &[ExteriorOverlayTarget],
) -> Result<(), RemountBoundaryBlocker> {
    for entry in targets {
        let Some(new_idx) = entry.new_idx else {
            return Err(RemountBoundaryBlocker::PostCheck);
        };
        let Some(n) = nodes.get(new_idx) else {
            return Err(RemountBoundaryBlocker::PostCheck);
        };
        let Some(parent_idx) = n.parent().filter(|&p| p < new_idx) else {
            return Err(RemountBoundaryBlocker::PostCheck);
        };
        let Some(parent) = nodes.get(parent_idx) else {
            return Err(RemountBoundaryBlocker::PostCheck);
        };
        if !taffy.has_cached_layout(n.taffy) {
            return Err(RemountBoundaryBlocker::PostCheck);
        }
        let Some(st) = taffy.mounted_style(n.id.0, n.taffy) else {
            return Err(RemountBoundaryBlocker::PostCheck);
        };
        let Some(parent_st) = taffy.mounted_style(parent.id.0, parent.taffy) else {
            return Err(RemountBoundaryBlocker::PostCheck);
        };
        if n.id != entry.id
            || n.path != entry.path
            || n.taffy != entry.taffy
            || !is_oof_fixed_overlay_target_style(st, parent_st)
            || !super::solve::box_layout_bit_exact(taffy.box_layout(n.taffy), entry.old_box)
            || !mrect_bit_exact(geom.local(nodes, new_idx), entry.old_local)
            || geom.target(nodes, new_idx).map(f32::to_bits) != entry.old_target.map(f32::to_bits)
            || geom.inset(n).map(f32::to_bits) != entry.old_inset.map(f32::to_bits)
        {
            return Err(RemountBoundaryBlocker::PostCheck);
        }
    }
    Ok(())
}
