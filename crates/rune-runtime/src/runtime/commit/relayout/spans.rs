//! Subtree reuse span partitioning and decoded image-aspect verification for `CommitKind::Relayout`.

use super::*;

/// Whether every picture sizing a side from its pixels still has the ratio its Taffy style or
/// measure key was built with, so a viewport resize can relayout without flattening again.
#[doc(hidden)] pub fn pixel_aspects_unchanged(tree: &types::TreeState) -> bool {
    if !tree.aspect_snap.is_empty() {
        return false;
    }
    if !tree.has_pixel_aspect {
        return true;
    }
    tree.nodes.iter().all(|n| {
        n.cold.get().and_then(|c| c.pixel_aspect).is_none_or(|r| {
            n.vis
                .pixels
                .as_ref()
                .is_some_and(|p| flatten::pixel_ratio(p) == r)
        })
    })
}

/// Partitions the moved nodes of a `relayout` pass into disjoint subtree [`ReusedSpan`]s so
/// `clear_old_nodes` skips dropping every `moved_stub` and `clean_apply_spans` skips unchanged
/// subtrees (such as fixed-width sidebars or blocks that did not rewrap).
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn build_relayout_spans(
    old_nodes: &[Node],
    nodes: &[Node],
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    path_ids: &HashMap<types::NodePath, NodeId>,
    node_index: &NodeIndex,
    prev_eager_culls: &[eager_scroll_cull::EagerCullViewport],
    split: &mut Vec<bool>,
    out: &mut Vec<memo_reuse::ReusedSpan>,
) {
    let len = nodes.len();
    out.clear();
    split.clear();
    split.resize(len, false);
    let mark_up = |mut cur: Option<usize>, split: &mut [bool]| {
        while let Some(p) = cur {
            if split[p] {
                break;
            }
            split[p] = true;
            cur = nodes[p].parent();
        }
    };
    for path in virtuals.keys() {
        if let Some(&list) = path_ids
            .get(path.as_str())
            .and_then(|id| node_index.get(id))
            && list < len
        {
            mark_up(Some(list), split);
        }
    }
    for i in 0..len {
        if !old_nodes[i].is_moved_stub() {
            mark_up(Some(i), split);
            continue;
        }
        let has_children = nodes.get(i + 1).is_some_and(|c| c.parent() == Some(i));
        let shallow = i == 0
            || nodes[i]
                .parent()
                .is_some_and(|p| p == 0 || nodes[p].parent() == Some(0));
        if has_children && shallow {
            split[i] = true;
        }
    }
    let has_culls = !prev_eager_culls.is_empty();
    let mut i = 0usize;
    while i < len {
        if !old_nodes[i].is_moved_stub() {
            i += 1;
            continue;
        }
        if has_culls
            && !split[i]
            && let Some((list_idx, run_start, run_end)) = prev_eager_culls.iter().find_map(|c| {
                c.unpinned_offscreen_run_at(nodes, i)
                    .map(|(rs, re)| (c.list_idx(), rs, re))
            })
            && run_start == i
            && run_end <= len
        {
            // Coalesce the maximal split-free prefix of complete rows in O(prefix) so a single
            // split row near the tail never triggers O(N^2) re-scans across earlier rows.
            let prefix_end = match split[run_start..run_end].iter().position(|&b| b) {
                None => run_end,
                Some(off) => {
                    let mut back = run_start + off;
                    while back > run_start && nodes[back].parent() != Some(list_idx) {
                        back -= 1;
                    }
                    back
                }
            };
            if prefix_end > run_start {
                out.push(memo_reuse::ReusedSpan {
                    new_start: run_start,
                    old_start: run_start,
                    len: prefix_end - run_start,
                    same_path: true,
                    moved: true,
                });
                i = prefix_end;
                continue;
            }
        }
        let span_len = if split[i] {
            1
        } else {
            let mut sub_end = i + 1;
            while sub_end < len && nodes[sub_end].parent().is_some_and(|p| p >= i) {
                sub_end += 1;
            }
            sub_end - i
        };
        out.push(memo_reuse::ReusedSpan {
            new_start: i,
            old_start: i,
            len: span_len,
            same_path: true,
            moved: true,
        });
        i += span_len;
    }
}

fn cull_viewports_unchanged(
    prev: &[eager_scroll_cull::EagerCullViewport],
    next: &[eager_scroll_cull::EagerCullViewport],
) -> bool {
    prev.len() == next.len()
        && prev.iter().zip(next).all(|(a, b)| {
            a.vp_id == b.vp_id
                && a.list_id == b.list_id
                && a.list_top.to_bits() == b.list_top.to_bits()
                && a.viewport_h.to_bits() == b.viewport_h.to_bits()
                && a.content_h.to_bits() == b.content_h.to_bits()
                && a.active_start == b.active_start
                && a.active_end == b.active_end
                && a.pinned_bottom == b.pinned_bottom
                && a.has_deferred == b.has_deferred
                && a.overscan_incomplete == b.overscan_incomplete
                && a.pinned_children == b.pinned_children
                && a.revealed_rows == b.revealed_rows
        })
}

/// Re-places only clamped `anchored_fit` subtrees when `!force_full` (no auto line widgets or
/// width-clamped `content_sizing` root), no `span_y_of` nodes exist, and eager scroll culls did
/// not change during the refit pass; otherwise falls back to full `place`.
#[allow(clippy::too_many_arguments)]
pub(super) fn remount_boundary_env(
    this: &mut RuntimeCore,
    selection: &[layout_read::SelectedRange],
    inject_bump: bool,
) -> commit::remount::RemountBoundaryEnv {
    let _ = inject_bump;
    commit::remount::RemountBoundaryEnv {
        selection_paths: this.remount_selection_paths(selection),
        has_focus_or_ime_pending: this.kbd.focus_request.is_some()
            || this.kbd.pending_virtual_focus.is_some()
            || this.edit.caret_follow
            || this.edit.caret_follow_check.is_some()
            || this.edit.app_ime_owner.is_some(),
        has_active_flights: !this.motion.flying.is_empty() || this.motion.launches().pending(),
        above_fit_styles: this.commit.reuse.above_fit_styles.clone(),
        has_active_live_sizes: this.frame.live_size_springs
            || !this.frame.live_size_patches.is_empty(),
        spine_motion_scrolls: this.remount_spine_motion_scrolls(),
        #[cfg(any(test, feature = "test-helpers"))]
        force_full_solve: this.commit.reuse.force_full_remount_solve,
        #[cfg(any(test, feature = "test-helpers"))]
        inject_mid_pass_epoch_bump: if inject_bump {
            std::mem::take(&mut this.commit.reuse.inject_mid_pass_epoch_bump)
        } else {
            false
        },
    }
}

pub(super) fn replace_after_fit(
    m: &mut Measurement<'_>,
    taffy: &LayoutEngine,
    nodes: &mut [Node],
    fitted: &[(usize, CompactStyle)],
    summary: &anchor::layout::PlaceSummary,
    force_full: bool,
    prev_culls: &[eager_scroll_cull::EagerCullViewport],
    next_culls: &[eager_scroll_cull::EagerCullViewport],
) -> usize {
    if !force_full
        && !summary.has_span_y
        && cull_viewports_unchanged(prev_culls, next_culls)
        && let Some(count) = m.place_fitted_overlays(taffy, nodes, fitted, summary.above_count)
    {
        return count;
    }
    m.place(taffy, nodes);
    nodes.len()
}
