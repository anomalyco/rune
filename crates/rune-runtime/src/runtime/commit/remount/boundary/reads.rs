//! Read dependencies that must be rechecked against the emitted or solved tree.

use std::cmp::Ordering;

use super::*;

#[doc(hidden)] pub const LAYOUT_READ: RemountBoundaryBlocker =
    RemountBoundaryBlocker::CrossBoundary(CrossBoundarySubreason::LayoutRead);
#[doc(hidden)] pub const SHADOW_CHECK: RemountBoundaryBlocker =
    RemountBoundaryBlocker::CrossBoundary(CrossBoundarySubreason::ShadowCheck);

/// Exterior `layout_read` whose pre-emit target was either absent (`None`) or strictly after
/// `scroll_idx`'s subtree in pre-order, so post-emit verification ensures no entering interior node
/// shadows it.
#[derive(Clone, Debug)]
struct DeferredExteriorRead {
    scope: Option<String>,
    selector: String,
    check_highlights: bool,
}

#[derive(Clone, Debug)]
struct ProjectedListReads {
    slot_idx: usize,
    id: NodeId,
    path: types::NodePath,
    slot: SlotId,
    // Indices into the measurement's unchanged read set (including reads replayed by rows).
    #[doc(hidden)] pub reads: Vec<usize>,
}

#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub struct BoundaryReads {
    exterior: Vec<DeferredExteriorRead>,
    lists: Vec<ProjectedListReads>,
}

fn node_matches_highlight(n: &Node, scope: Option<&str>, selector: &str) -> bool {
    if n.is_secure() || !path::in_scope(&n.path, scope) {
        return false;
    }
    n.text().is_some_and(|t| {
        !t.cold.highlights.is_empty()
            && t.cold.highlights.iter().any(|h| {
                h.key
                    .as_deref()
                    .is_some_and(|hkey| crate::flight::selects_under(selector, &n.path, hkey))
            })
    })
}

/// Resolve a selector once per tree, even when several reads project different parts of its rect.
fn selector_lookup<'t, 'a>(
    tree: &'t types::TreeState,
) -> impl FnMut(Option<&'a str>, &'a str) -> Option<usize> + use<'t, 'a> {
    // The usual single selector (with any number of projections) needs no allocation.
    let mut first = None;
    let mut others = HashMap::default();
    move |scope, selector| {
        let key = (scope, selector);
        // `scan_first_in_tree` walks present nodes in pre-order before exiting nodes, so filtering
        // `is_present` ignores exiting-only matches.
        let scan = || key_index::scan_first_in_tree(tree, scope, selector).filter(|&i| tree.is_present(i));
        let (first_key, target) = *first.get_or_insert_with(|| (key, scan()));
        if key == first_key {
            target
        } else {
            *others.entry(key).or_insert_with(scan)
        }
    }
}

#[doc(hidden)] pub fn validate_layout_reads(
    tree: &types::TreeState,
    reads: &layout_read::LayoutReads,
    seen: &layout_read::LayoutRects,
    scroll_idx: usize,
    projected_old_lists: &[usize],
) -> Result<BoundaryReads, RemountBoundaryBlocker> {
    if reads.is_empty() {
        return Ok(BoundaryReads::default());
    }
    let window_prefix = layout_read::window_key("");
    let anchor_prefix = layout_read::anchor_key("");
    let mut deferred = BoundaryReads::default();
    let mut lookup = selector_lookup(tree);
    for (index, r) in reads.iter().enumerate() {
        let key = r.key.as_str();
        if key == layout_read::SELECTION
            || key == layout_read::TOUCH_SELECTION
            || key.starts_with(anchor_prefix.as_str())
            || layout_read::is_field_selection_read_key(key)
            || !seen.contains_key(key)
        {
            return Err(LAYOUT_READ);
        }
        let raw = key.strip_prefix(window_prefix.as_str()).unwrap_or(key);
        let (scope, selector) = layout_read::split_scoped_key(raw);
        if selector.starts_with('\u{1}') {
            return Err(LAYOUT_READ);
        }
        if let Some(target_idx) = lookup(scope, selector) {
            if let Some(slot_idx) = projected_old_lists
                .iter()
                .position(|&old_list_idx| old_list_idx == target_idx)
                && raw == key
                && r.same.is_some()
                && layout_read::seen_rect(seen, key).is_some()
            {
                let list = tree.node(target_idx);
                if let Some(entry) = deferred.lists.iter_mut().find(|e| e.slot_idx == slot_idx) {
                    entry.reads.push(index);
                } else {
                    deferred.lists.push(ProjectedListReads {
                        slot_idx,
                        id: list.id,
                        path: list.path.clone(),
                        slot: list.taffy,
                        reads: vec![index],
                    });
                }
                continue;
            }
            if tree.contains_descendant(scroll_idx, target_idx) {
                return Err(LAYOUT_READ);
            }
            if crate::runtime::commit::remount::cmp_preorder(tree, target_idx, scroll_idx)
                == Ordering::Greater
            {
                deferred.exterior.push(DeferredExteriorRead {
                    scope: scope.map(str::to_owned),
                    selector: selector.to_owned(),
                    check_highlights: false,
                });
            }
        } else {
            if tree
                .walk_present_from(scroll_idx)
                .any(|s| node_matches_highlight(tree.node(s), scope, selector))
            {
                return Err(LAYOUT_READ);
            }
            deferred.exterior.push(DeferredExteriorRead {
                scope: scope.map(str::to_owned),
                selector: selector.to_owned(),
                check_highlights: true,
            });
        }
    }
    Ok(deferred)
}

impl BoundaryReads {
    #[doc(hidden)] pub fn interior_shadows_deferred_reads(
        &self,
        tree: &types::TreeState,
        scroll_idx: usize,
    ) -> bool {
        if self.exterior.is_empty() {
            return false;
        }
        for i in tree.walk_present_from(scroll_idx).skip(1) {
            let n = tree.node(i);
            let has_key = n.key.is_some();
            for read in &self.exterior {
                let scope = read.scope.as_deref();
                if has_key
                    && crate::flight::selects(&read.selector, &n.path, n.key.as_deref())
                    && key_index::node_in_scope_tree(tree, i, scope)
                {
                    return true;
                }
                if read.check_highlights && node_matches_highlight(n, scope, &read.selector) {
                    return true;
                }
            }
        }
        false
    }

    #[doc(hidden)] pub fn check_list_projections(
        &self,
        tree: &types::TreeState,
        geom: types::NodeGeom<'_>,
        projected_new_lists: &[usize],
        reads: &layout_read::LayoutReads,
        seen: &layout_read::LayoutRects,
    ) -> Result<(), RemountBoundaryBlocker> {
        if self.lists.is_empty() {
            return Ok(());
        }
        let mut lookup = selector_lookup(tree);
        for proof in &self.lists {
            let Some(&new_list_idx) = projected_new_lists.get(proof.slot_idx) else {
                return Err(SHADOW_CHECK);
            };
            if !tree.is_present(new_list_idx) {
                return Err(SHADOW_CHECK);
            }
            let list = tree.node(new_list_idx);
            if list.id != proof.id || list.path != proof.path || list.taffy != proof.slot {
                return Err(SHADOW_CHECK);
            }
            // RuntimeCore::placed(scrolled = false): no ancestor of this non-nested list
            // is anchored or contributes a virtual origin. Use local size, not rounded edge differences.
            let (lw, lh) = geom.size(list);
            let lt = geom.target_tree(tree, new_list_idx);
            let rect = [
                lt[0] + 0.0,
                lt[1] + 0.0,
                lw,
                lh,
            ];
            // Inline text placement can still reposition descendants after this check.
            if std::iter::successors(list.parent(), |&i| tree.parent_of(i)).any(|i| {
                tree.is_present(i)
                    && tree
                        .node(i)
                        .text_spec()
                        .is_some_and(text_layout::needs_inline_placement)
            }) {
                return Err(LAYOUT_READ);
            }
            for &idx in &proof.reads {
                let read = &reads[idx];
                let (scope, selector) = layout_read::split_scoped_key(&read.key);
                if lookup(scope, selector) != Some(new_list_idx) {
                    return Err(SHADOW_CHECK);
                }
                let recorded = layout_read::seen_rect(seen, &read.key);
                if read
                    .same
                    .as_ref()
                    .is_none_or(|same| same.moved(recorded, Some(rect)))
                {
                    return Err(LAYOUT_READ);
                }
            }
        }
        Ok(())
    }
}
