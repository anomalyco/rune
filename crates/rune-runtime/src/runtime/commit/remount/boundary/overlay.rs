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

/// Pre-emit snapshot of an eligible empty exterior `OverlayTarget` leaf, verified before
/// `EmitCtx::apply_plans` splices virtual rows and re-validated before publishing.
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct ExteriorOverlayTarget {
    #[doc(hidden)] pub slot: usize,
    #[doc(hidden)] pub matched: bool,
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub path: types::NodePath,
    #[doc(hidden)] pub parent_slot: usize,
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
    !n.hidden()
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
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    scroll_idx: usize,
    slot: usize,
    portal: &crate::el::NodePortalCold,
) -> Result<ExteriorOverlayTarget, RemountBoundaryBlocker> {
    let Some(target) = portal.overlay_target.as_ref() else {
        return Err(OVERLAY_PORTAL);
    };
    if portal.owns_portal || portal.meta.is_some() || target.name().is_empty() {
        return Err(OVERLAY_PORTAL);
    }
    let n = tree.node(slot);
    if n.id == NodeId(0) || n.path.is_empty() || !leaf_flags_clean(n) {
        return Err(OVERLAY_PORTAL);
    }
    if n.cold.get().is_some_and(|c| c.pixel_aspect.is_some()) {
        return Err(RemountBoundaryBlocker::SizingOrEpoch);
    }
    let Some(parent_slot) = n.parent().filter(|&p| p != slot && tree.is_present(p)) else {
        return Err(OVERLAY_PORTAL);
    };
    if tree.contains_descendant(scroll_idx, parent_slot) {
        return Err(OVERLAY_PORTAL);
    }
    let parent = tree.node(parent_slot);
    if parent.id == NodeId(0) {
        return Err(OVERLAY_PORTAL);
    }
    if tree.first_present_child(slot).is_some() {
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
    let n_local = geom.local_tree(tree, slot);
    let n_target = geom.target_tree(tree, slot);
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
        slot,
        matched: false,
        id: n.id,
        path: n.path.clone(),
        parent_slot,
        parent_id: parent.id,
        taffy: n.taffy,
        target: target.clone(),
        old_box,
        old_local: n_local,
        old_target: n_target,
        old_inset: n_inset,
    })
}

/// Validates pre-emit portal membership before `EmitCtx::apply_plans` modifies any slot.
///
/// Permits only empty, unused, target-only exterior leaves strictly outside the scroll subtree
/// and ancestor spine, with out-of-flow fixed placement, unique target names, zero physical
/// children, and no active portal owner/root anywhere in the tree.
#[doc(hidden)] pub fn validate_exterior_overlay_targets(
    taffy: &LayoutEngine,
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    on_spine: &[bool],
    scroll_idx: usize,
    has_portal_warnings: bool,
) -> Result<Vec<ExteriorOverlayTarget>, RemountBoundaryBlocker> {
    let root_slot = tree.root_slot().filter(|&r| tree.is_present(r));
    let mut targets: Vec<ExteriorOverlayTarget> = Vec::new();
    let mut seen_target_names: Vec<&str> = Vec::new();
    let mut seen_target_set: Option<std::collections::HashSet<&str>> = None;
    let mut duplicate_target = false;
    let mut any_portal_owner_or_root = false;

    for (idx, n) in tree.iter_present_slot_nodes() {
        let Some(portal) = node_portal(n) else {
            continue;
        };
        if portal.owns_portal || portal.meta.is_some() {
            any_portal_owner_or_root = true;
        }
        let in_scroll = tree.contains_descendant(scroll_idx, idx);
        if let Some(target) = portal.overlay_target.as_ref() {
            let name = target.name();
            if name.is_empty() {
                if !in_scroll {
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
        if in_scroll {
            continue;
        }
        if Some(idx) == root_slot || on_spine.get(idx).copied().unwrap_or(true) {
            return Err(OVERLAY_PORTAL);
        }

        let entry = validate_empty_exterior_overlay_target(
            taffy,
            tree,
            geom,
            scroll_idx,
            idx,
            portal,
        )?;
        targets.push(entry);
    }

    if !targets.is_empty() && (any_portal_owner_or_root || duplicate_target || has_portal_warnings)
    {
        return Err(OVERLAY_PORTAL);
    }

    Ok(targets)
}

/// Marks a pre-validated empty exterior `OverlayTarget` leaf matched during
/// `EmitBoundary::scan_exterior`. Returns `false` for any unvalidated, duplicated, or altered node.
#[doc(hidden)] pub fn match_exterior_overlay_target(
    targets: &mut [ExteriorOverlayTarget],
    slot: usize,
    n: &Node,
) -> bool {
    let Some(entry) = targets.iter_mut().find(|t| t.slot == slot) else {
        return false;
    };
    if entry.matched {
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
    entry.matched = true;
    true
}

/// Validates post-emit membership, untouched-slot identity, parent identity, spine exclusion,
/// target uniqueness, and absence of children or active portals before solving the boundary subtree.
#[doc(hidden)] pub fn validate_exterior_overlay_targets_post_emit(
    taffy: &LayoutEngine,
    tree: &types::TreeState,
    delta: &types::CommitDelta,
    scroll_idx: usize,
    targets: &[ExteriorOverlayTarget],
) -> Result<(), RemountBoundaryBlocker> {
    if targets.is_empty() {
        return Ok(());
    }

    let root_slot = tree.root_slot().filter(|&r| tree.is_present(r));
    let limit = tree.slot_cap();
    let is_on_spine = |candidate: usize| -> bool {
        let mut cur = Some(scroll_idx);
        let mut steps = 0usize;
        while let Some(idx) = cur {
            if idx == candidate {
                return true;
            }
            steps += 1;
            if steps > limit {
                return true;
            }
            cur = tree.parent_of(idx);
        }
        false
    };
    let slot_untouched = |slot: usize| -> bool {
        !delta.inserted.contains(&slot)
            && !delta.updated.contains(&slot)
            && !delta.unparked.contains(&slot)
    };

    for entry in targets {
        let slot = entry.slot;
        if !entry.matched
            || Some(slot) == root_slot
            || !tree.is_present(slot)
            || tree.contains_descendant(scroll_idx, slot)
            || is_on_spine(slot)
            || !slot_untouched(slot)
            || tree.first_present_child(slot).is_some()
        {
            return Err(RemountBoundaryBlocker::PostCheck);
        }
        let n = tree.node(slot);
        let Some(portal) = node_portal(n) else {
            return Err(RemountBoundaryBlocker::PostCheck);
        };
        if n.id != entry.id
            || n.path != entry.path
            || n.taffy != entry.taffy
            || tree.id_of_path(n.path.as_str()) != Some(entry.id)
            || portal.owns_portal
            || portal.meta.is_some()
            || portal.overlay_target.as_ref() != Some(&entry.target)
            || !leaf_flags_clean(n)
        {
            return Err(RemountBoundaryBlocker::PostCheck);
        }
        let Some(parent_slot) = n.parent().filter(|&p| p == entry.parent_slot && tree.is_present(p)) else {
            return Err(RemountBoundaryBlocker::PostCheck);
        };
        if tree.contains_descendant(scroll_idx, parent_slot) || !slot_untouched(parent_slot) {
            return Err(RemountBoundaryBlocker::PostCheck);
        }
        let parent = tree.node(parent_slot);
        if parent.id != entry.parent_id {
            return Err(RemountBoundaryBlocker::PostCheck);
        }
        let Some(st) = taffy.mounted_style(n.id.0, n.taffy) else {
            return Err(RemountBoundaryBlocker::PostCheck);
        };
        let Some(parent_st) = taffy.mounted_style(parent.id.0, parent.taffy) else {
            return Err(RemountBoundaryBlocker::PostCheck);
        };
        if !is_oof_fixed_overlay_target_style(st, parent_st) {
            return Err(RemountBoundaryBlocker::PostCheck);
        }
    }

    let mut seen_target_names: Vec<&str> = Vec::with_capacity(targets.len());
    for (idx, n) in tree.iter_present_slot_nodes() {
        if let Some(portal) = node_portal(n) {
            if portal.owns_portal || portal.meta.is_some() {
                return Err(RemountBoundaryBlocker::PostCheck);
            }
            if let Some(target) = portal.overlay_target.as_ref() {
                let name = target.name();
                if name.is_empty()
                    || seen_target_names.contains(&name)
                    || !targets.iter().any(|t| t.slot == idx)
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
/// exterior `OverlayTarget` leaves after subtree solving.
#[doc(hidden)] pub fn validate_exterior_overlay_targets_geometry(
    taffy: &LayoutEngine,
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    targets: &[ExteriorOverlayTarget],
) -> Result<(), RemountBoundaryBlocker> {
    for entry in targets {
        let slot = entry.slot;
        if !entry.matched || !tree.is_present(slot) {
            return Err(RemountBoundaryBlocker::PostCheck);
        }
        let n = tree.node(slot);
        let Some(parent_slot) = n.parent().filter(|&p| p == entry.parent_slot && tree.is_present(p)) else {
            return Err(RemountBoundaryBlocker::PostCheck);
        };
        let parent = tree.node(parent_slot);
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
            || !mrect_bit_exact(geom.local_tree(tree, slot), entry.old_local)
            || geom.target_tree(tree, slot).map(f32::to_bits) != entry.old_target.map(f32::to_bits)
            || geom.inset(n).map(f32::to_bits) != entry.old_inset.map(f32::to_bits)
        {
            return Err(RemountBoundaryBlocker::PostCheck);
        }
    }
    Ok(())
}
