//! Outlined empty-plan remount path and full-root fallback helpers for
//! `Measurement::apply_remount_plan`.

use super::*;

const EMPTY_ROLE_IN_SCOPE: u8 = 1 << 0;
const EMPTY_ROLE_ANCESTOR: u8 = 1 << 1;
const EMPTY_ROLE_PORTAL: u8 = 1 << 2;

/// Inputs for falling back from bounded or empty remount handling to a full-root `solve`.
pub(super) struct FullSolveFallback<'a> {
    pub(super) root_id: SlotId,
    pub(super) above_fit_styles: &'a [(usize, CompactStyle)],
    pub(super) dirty_boundary: Option<usize>,
    pub(super) dirty_text: bool,
}

/// Restores authored unclamped styles for previously clamped `anchored_fit` overlays before a
/// full-root remount `solve()` so `fit_anchored` re-evaluates them against current anchor positions
/// and re-records `above_fit_styles` for future `Relayout`s.
#[cold] #[inline(never)]
fn restore_above_fit_for_full_solve(
    taffy: &mut LayoutEngine,
    tree: &types::TreeState,
    above_fit_styles: &[(usize, CompactStyle)],
) {
    for &(slot, ref orig_style) in above_fit_styles {
        if !tree.is_present(slot) { continue; }
        let n = tree.node(slot);
        taffy.set_style_and_mark_ancestors(
            n.taffy,
            orig_style.clone(),
            std::iter::successors(n.parent(), |&p| tree.parent_of(p)).map(|p| tree.node(p).taffy),
        );
    }
}

/// Marks nodes that belong to a protected role during `finish_empty_remount`: any scrollport or
/// virtual container, every interior descendant inside one, every ancestor on their spine to the
/// root, and any portal/overlay node (plus its descendants). Only unmarked nodes are proven
/// exterior and eligible for resting `live_width` / `live_height` admission.
#[cold] #[inline(never)]
fn empty_remount_protected_roles(tree: &types::TreeState, roles: &mut Vec<u8>) {
    roles.clear();
    roles.resize(tree.slot_cap(), 0);
    for i in tree.walk_present() {
        let n = tree.node(i);
        let is_scope_root = n.scroll.is_some() || n.virtual_list() || n.virtual_items();
        if is_scope_root || n.parent().is_some_and(|p| (roles[p] & EMPTY_ROLE_IN_SCOPE) != 0) {
            roles[i] |= EMPTY_ROLE_IN_SCOPE;
        }
        if n.has_portal_state() || n.parent().is_some_and(|p| (roles[p] & EMPTY_ROLE_PORTAL) != 0) {
            roles[i] |= EMPTY_ROLE_PORTAL;
        }
        if is_scope_root {
            let mut cur = n.parent();
            while let Some(p) = cur {
                if (roles[p] & EMPTY_ROLE_ANCESTOR) != 0 {
                    break;
                }
                roles[p] |= EMPTY_ROLE_ANCESTOR;
                cur = tree.parent_of(p);
            }
        }
    }
}

impl Measurement<'_> {
    #[cold] #[inline(never)]
    pub(super) fn solve_remount_full_fallback(
        &mut self,
        text: &mut TextSystem,
        mut taffy: LayoutEngine,
        ctx: FullSolveFallback<'_>,
    ) -> (LayoutEngine, Vec<(usize, CompactStyle)>, bool) {
        if let Some(b_idx) = ctx.dirty_boundary {
            boundary::dirty_boundary_ancestors_to_root(&mut taffy, &*self.tree, b_idx);
        }
        if ctx.dirty_text {
            let tree = &*self.tree;
            for (_, n) in tree.iter_present_slot_nodes() {
                if n.text().is_some() {
                    taffy.mark_dirty_and_ancestors(
                        n.taffy,
                        std::iter::successors(n.parent(), |&p| tree.parent_of(p))
                            .map(|p| tree.node(p).taffy),
                    );
                }
            }
        }
        restore_above_fit_for_full_solve(&mut taffy, &*self.tree, ctx.above_fit_styles);
        self.solve(text, taffy, ctx.root_id)
    }

    /// Fast path when `had_eligible == true && plans.is_empty()`: every virtual window stayed
    /// unchanged, so keep node geometry in place with zero Taffy solve, no `begin_partial_commit`,
    /// and zero `MultiOrItems` blocker count (falling back to full-root `solve` without recording
    /// `MultiOrItems` if text/font epoch or secure/inline/aspect invariants require relayout).
    #[cold] #[inline(never)]
    pub(super) fn finish_empty_remount(
        mut self,
        text: &mut TextSystem,
        boundary_env: &RemountBoundaryEnv,
    ) -> RemountOutcome {
        text.sync_external_fonts();
        let start_text_epoch = text.text_epoch();
        let root_slot = self.tree.root_slot().filter(|&r| self.tree.is_present(r));
        let Some(root_slot) = root_slot else {
            return self.remount_fallback();
        };
        let scale = self.env.scale;
        let scale_bits = scale.to_bits();

        let mut can_skip_solve = self.tree.present_count() > 0
            && start_text_epoch == self.text_epoch
            && !self.content_sizing.fits_any()
            && boundary_env.above_fit_styles.is_empty()
            && self.viewport.0.is_finite() && self.viewport.0 > 0.0
            && self.viewport.1.is_finite() && self.viewport.1 > 0.0
            && scale.is_finite() && scale > 0.0;
        #[cfg(any(test, feature = "test-helpers"))]
        if boundary_env.force_full_solve {
            can_skip_solve = false;
        }

        let mut apply_scratch = super::super::take_remount_apply_scratch();
        let super::super::RemountApplyScratch { relayout_text, protected_roles, .. } = &mut *apply_scratch;
        let mut roles_built = false;
        if can_skip_solve {
            let tree = &*self.tree;
            let prev_geom = tree.prev_geom(self.layout);
            for (i, n) in tree.iter_present_slot_nodes() {
                if n.is_secure()
                    || boundary::node_has_blocking_pixel_aspect(n, Some(self.layout.style(n.taffy)))
                {
                    can_skip_solve = false;
                    break;
                }
                if boundary::node_has_boundary_hazard(n) {
                    if !roles_built {
                        empty_remount_protected_roles(tree, protected_roles);
                        roles_built = true;
                    }
                    if protected_roles[i] != 0
                        || boundary::node_has_exterior_hazard(
                            n, true, boundary_env.has_active_live_sizes, self.live_clock, self.clock,
                        )
                    {
                        can_skip_solve = false;
                        break;
                    }
                }
                if n.deferred_offscreen() { continue; }
                if let Some(spec) = n.text_spec() {
                    if text_layout::needs_inline_placement(spec) || n.text_epoch() != start_text_epoch {
                        can_skip_solve = false;
                        break;
                    }
                    let mid_reflow = self.reflow_widths
                        .filter(|m| !m.is_empty())
                        .and_then(|m| m.get(&n.id))
                        .is_some_and(|r| r.live || r.width != prev_geom.w(n));
                    if n.input.is_some() || spec.cold.advance_in.is_some() || mid_reflow {
                        if spec.redacted { can_skip_solve = false; break; }
                        relayout_text.push(i);
                    } else {
                        let can_keep = if spec.cold.live.is_some() {
                            n.text_layout().is_some()
                        } else {
                            (n.text_layout().is_some() || n.layout_released())
                                && !spec.redacted
                                && spec.cold.advance_in.is_none()
                                && spec.shape().is_some_and(|(sb, _)| sb == scale_bits)
                        };
                        if !can_keep { can_skip_solve = false; break; }
                    }
                }
            }
        }

        self.delta.clear();
        self.undo.clear();
        self.tree.save_commit_scalars(&mut self.undo);
        self.tree.ensure_origins();
        let mut taffy = std::mem::replace(self.layout, LayoutEngine::with_capacity(0));
        let boxes_were_clean = taffy.boxes_clean_since_apply() && !taffy.has_any_box_written();
        let mut pending = std::mem::take(&mut self.memo_reuse.pending_scratch);
        pending.clear();

        let root_id = self.tree.node(root_slot).taffy;
        let commit_phase = measurement::LayoutCommitPhase::None;
        let mut skipped_solve = false;
        let (layout, above_fit_styles, carried_non_reused) = if can_skip_solve {
            let (mut any_kept, mut text_visited) = (false, 0usize);
            for &i in relayout_text.iter() {
                if self.layout_remount_text_at(&mut taffy, text, None, i, scale, &mut any_kept) {
                    text_visited += 1;
                }
            }
            if text.text_epoch() == start_text_epoch {
                let count = self.tree.present_count();
                self.stats.layout_nodes = count;
                if self.committing {
                    self.stats.layout_total_nodes = count;
                    self.stats.layout_text_visited_nodes =
                        self.stats.layout_text_visited_nodes.saturating_add(text_visited);
                }
                skipped_solve = true;
                (taffy, Vec::new(), false)
            } else {
                self.solve_remount_full_fallback(text, taffy, FullSolveFallback {
                    root_id,
                    above_fit_styles: &boundary_env.above_fit_styles,
                    dirty_boundary: None,
                    dirty_text: true,
                })
            }
        } else {
            self.solve_remount_full_fallback(text, taffy, FullSolveFallback {
                root_id,
                above_fit_styles: &boundary_env.above_fit_styles,
                dirty_boundary: None,
                dirty_text: false,
            })
        };

        if self.measure_virtuals(&layout, false, None) {
            return self.abort_remount_retry(layout, pending, commit_phase, boxes_were_clean, None);
        }
        if self.committing {
            self.memo_reuse.remount_clean_scrollport = None;
            self.stats.layout_commit_kind = Some(if skipped_solve { "remount_empty" } else { "remount_full" });
        }
        self.finish_remount_measured(layout, pending, commit_phase, above_fit_styles, carried_non_reused)
    }
}
