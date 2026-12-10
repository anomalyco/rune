//! Narrow admission and pre-publish validation for empty, reused, out-of-flow exterior
//! `OverlayTarget` leaves during `CommitKind::Remount` `LayoutBoundary` passes.

use taffy::style::{CoreStyle, OofItemStyle};

use super::*;
use super::{
    RemountBoundaryBlocker, fixed_box_edges_ok, is_auto_or_fixed_lpa, is_fixed_lpa,
    node_has_boundary_hazard,
};

/// Pre-move snapshot of an eligible reused empty exterior `OverlayTarget` leaf, verified before
/// `EmitCtx::emit_range` replaces moved `self.nodes` entries with `moved_stub`s and re-validated
/// against the new tree before publishing.
#[derive(Clone, Debug)]
pub(in crate::runtime::commit::remount) struct ExteriorOverlayTarget {
    pub(super) old_idx: usize,
    pub(super) new_idx: Option<usize>,
    pub(super) id: NodeId,
    pub(super) path: types::NodePath,
    pub(super) old_parent_idx: usize,
    pub(super) parent_id: NodeId,
    pub(super) taffy: SlotId,
    pub(super) target: crate::el::OverlayTarget,
    pub(super) old_box: BoxLayout,
    pub(super) old_local: MRect,
    pub(super) old_target: [f32; 4],
    pub(super) old_inset: [f32; 4],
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
    tables: &types::NodeTables,
    old_scroll_idx: usize,
    old_scroll_end: usize,
    old_idx: usize,
    portal: &crate::el::NodePortalCold,
) -> Result<ExteriorOverlayTarget, RemountBoundaryBlocker> {
    let Some(target) = portal.overlay_target.as_ref() else {
        return Err(RemountBoundaryBlocker::CrossBoundary);
    };
    if portal.owns_portal || portal.meta.is_some() || target.name().is_empty() {
        return Err(RemountBoundaryBlocker::CrossBoundary);
    }
    let n = &nodes[old_idx];
    if n.id == NodeId(0) || n.path.is_empty() || !leaf_flags_clean(n) {
        return Err(RemountBoundaryBlocker::CrossBoundary);
    }
    if n.cold.get().is_some_and(|c| c.pixel_aspect.is_some()) {
        return Err(RemountBoundaryBlocker::SizingOrEpoch);
    }
    let Some(old_parent_idx) = n.parent().filter(|&p| p < old_idx) else {
        return Err(RemountBoundaryBlocker::CrossBoundary);
    };
    if (old_scroll_idx..old_scroll_end).contains(&old_parent_idx) {
        return Err(RemountBoundaryBlocker::CrossBoundary);
    }
    let parent = &nodes[old_parent_idx];
    if parent.id == NodeId(0) || parent.is_moved_stub() {
        return Err(RemountBoundaryBlocker::CrossBoundary);
    }
    if nodes
        .get(old_idx + 1)
        .is_some_and(|next| next.parent() == Some(old_idx))
    {
        return Err(RemountBoundaryBlocker::CrossBoundary);
    }
    #[cfg(not(feature = "baseline-taffy"))]
    if !taffy.has_cached_layout(n.taffy) {
        return Err(RemountBoundaryBlocker::SizingOrEpoch);
    }
    let Some(st) = taffy.mounted_style(n.id.0, n.taffy) else {
        return Err(RemountBoundaryBlocker::CrossBoundary);
    };
    let Some(parent_st) = taffy.mounted_style(parent.id.0, parent.taffy) else {
        return Err(RemountBoundaryBlocker::CrossBoundary);
    };
    if !is_oof_fixed_overlay_target_style(st, parent_st) {
        return Err(RemountBoundaryBlocker::CrossBoundary);
    }
    let old_box = taffy.box_layout(n.taffy);
    let n_inset = tables.node_inset(n);
    let geom_finite = old_box.x.is_finite()
        && old_box.y.is_finite()
        && old_box.w.is_finite()
        && old_box.h.is_finite()
        && old_box.inset.iter().all(|v| v.is_finite())
        && n.local.x.is_finite()
        && n.local.y.is_finite()
        && n.local.w.is_finite()
        && n.local.h.is_finite()
        && n.target.iter().all(|v| v.is_finite())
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
        old_local: n.local,
        old_target: n.target,
        old_inset: n_inset,
    })
}

/// Validates old-tree portal membership before `EmitCtx::emit_range` moves any node.
///
/// Permits only empty, unused, target-only exterior leaves strictly outside the scroll subtree
/// and ancestor spine, with out-of-flow fixed placement, unique target names, zero physical
/// children, and no active portal owner/root anywhere in the tree.
pub(super) fn validate_exterior_overlay_targets(
    taffy: &LayoutEngine,
    nodes: &[Node],
    tables: &types::NodeTables,
    on_spine: &[bool],
    old_scroll_idx: usize,
    old_scroll_end: usize,
    has_portal_warnings: bool,
) -> Result<Vec<ExteriorOverlayTarget>, RemountBoundaryBlocker> {
    let mut targets: Vec<ExteriorOverlayTarget> = Vec::new();
    let mut seen_target_names: Vec<&str> = Vec::new();
    let mut duplicate_target = false;
    let mut any_portal_owner_or_root = false;

    for (idx, n) in nodes.iter().enumerate() {
        if let Some(parent_idx) = n.parent()
            && targets.iter().any(|t| t.old_idx == parent_idx)
        {
            return Err(RemountBoundaryBlocker::CrossBoundary);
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
                    return Err(RemountBoundaryBlocker::CrossBoundary);
                }
            } else if seen_target_names.contains(&name) {
                duplicate_target = true;
            } else {
                seen_target_names.push(name);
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
            return Err(RemountBoundaryBlocker::CrossBoundary);
        }

        let entry = validate_empty_exterior_overlay_target(
            taffy,
            nodes,
            tables,
            old_scroll_idx,
            old_scroll_end,
            idx,
            portal,
        )?;
        targets.push(entry);
    }

    if !targets.is_empty() && (any_portal_owner_or_root || duplicate_target || has_portal_warnings)
    {
        return Err(RemountBoundaryBlocker::CrossBoundary);
    }

    Ok(targets)
}

/// Records the post-move index for a pre-validated empty exterior `OverlayTarget` leaf during
/// `EmitCtx::emit_range`. Returns `false` for any unvalidated, duplicated, or altered node.
pub(super) fn match_moved_exterior_overlay_target(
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
pub(super) fn validate_exterior_overlay_targets_post_emit(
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
pub(super) fn validate_exterior_overlay_targets_geometry(
    taffy: &LayoutEngine,
    nodes: &[Node],
    tables: &types::NodeTables,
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
        #[cfg(not(feature = "baseline-taffy"))]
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
            || !mrect_bit_exact(n.local, entry.old_local)
            || n.target.map(f32::to_bits) != entry.old_target.map(f32::to_bits)
            || tables.node_inset(n).map(f32::to_bits) != entry.old_inset.map(f32::to_bits)
        {
            return Err(RemountBoundaryBlocker::PostCheck);
        }
    }
    Ok(())
}
