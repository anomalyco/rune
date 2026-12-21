//! Outlined empty-plan remount path and full-root fallback helpers for
//! `Measurement::apply_remount_plan`.

use super::*;

const EMPTY_ROLE_IN_SCOPE: u8 = 1 << 0;
const EMPTY_ROLE_ANCESTOR: u8 = 1 << 1;
const EMPTY_ROLE_PORTAL: u8 = 1 << 2;

/// Inputs for falling back from bounded or empty remount handling to a full-root `solve`.
pub(super) struct FullSolveFallback<'a> {
    pub(super) root_id: SlotId,
    pub(super) old_to_new: &'a [u32],
    pub(super) above_fit_styles: &'a [(usize, CompactStyle)],
    pub(super) dirty_boundary: Option<usize>,
    pub(super) dirty_text: bool,
}

/// Restores authored unclamped styles for previously clamped `anchored_fit` overlays (reindexed
/// through `old_to_new`) before a full-root remount `solve()` so `fit_anchored` re-evaluates them
/// against current anchor positions and re-records `above_fit_styles` for future `Relayout`s.
#[cold] #[inline(never)]
fn restore_above_fit_for_full_solve(
    taffy: &mut LayoutEngine,
    nodes: &[Node],
    old_to_new: &[u32],
    above_fit_styles: &[(usize, CompactStyle)],
) {
    for &(old_idx, ref orig_style) in above_fit_styles {
        let Some(&new_idx_u32) = old_to_new.get(old_idx) else { continue };
        if new_idx_u32 == u32::MAX { continue; }
        let Some(n) = nodes.get(new_idx_u32 as usize) else { continue };
        taffy.set_style_and_mark_ancestors(
            n.taffy,
            orig_style.clone(),
            std::iter::successors(n.parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
        );
    }
}

/// Marks nodes that belong to a protected role during `finish_empty_remount`: any scrollport or
/// virtual container, every interior descendant inside one, every ancestor on their spine to the
/// root, and any portal/overlay node (plus its descendants). Only unmarked nodes are proven
/// exterior and eligible for resting `live_width` / `live_height` admission.
#[cold] #[inline(never)]
fn empty_remount_protected_roles(nodes: &[Node], roles: &mut Vec<u8>) {
    roles.clear();
    roles.resize(nodes.len(), 0);
    for (i, n) in nodes.iter().enumerate() {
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
                cur = nodes[p].parent();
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
        nodes: Vec<Node>,
        reused: &[memo_reuse::ReusedSpan],
        ctx: FullSolveFallback<'_>,
    ) -> (LayoutEngine, Vec<Node>, Vec<(usize, CompactStyle)>, bool) {
        if let Some(b_idx) = ctx.dirty_boundary {
            boundary::dirty_boundary_ancestors_to_root(&mut taffy, &nodes, b_idx);
        }
        if ctx.dirty_text {
            for n in nodes.iter().filter(|n| n.text().is_some()) {
                taffy.mark_dirty_and_ancestors(
                    n.taffy,
                    std::iter::successors(n.parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
                );
            }
        }
        restore_above_fit_for_full_solve(&mut taffy, &nodes, ctx.old_to_new, ctx.above_fit_styles);
        self.solve(text, taffy, ctx.root_id, nodes, reused)
    }

    /// Fast path when `had_eligible == true && plans.is_empty()`: every virtual window stayed
    /// unchanged, so carry node geometry verbatim with zero Taffy solve and zero `MultiOrItems`
    /// blocker count (falling back to full-root `solve` without recording `MultiOrItems` if
    /// text/font epoch or secure/inline/aspect invariants require relayout).
    #[cold] #[inline(never)]
    pub(super) fn finish_empty_remount(
        mut self,
        text: &mut TextSystem,
        boundary_env: &RemountBoundaryEnv,
    ) -> RemountOutcome {
        text.sync_external_fonts();
        let start_text_epoch = text.text_epoch();
        let old_len = self.nodes.len();
        let scale = self.env.scale;
        let scale_bits = scale.to_bits();

        let mut can_skip_solve = old_len > 0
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
            for (i, n) in self.nodes.iter().enumerate() {
                if n.is_secure()
                    || boundary::node_has_blocking_pixel_aspect(n, Some(self.layout.style(n.taffy)))
                {
                    can_skip_solve = false;
                    break;
                }
                if boundary::node_has_boundary_hazard(n) {
                    if !roles_built {
                        empty_remount_protected_roles(self.nodes, protected_roles);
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
                        .is_some_and(|r| r.live || r.width != self.prev_geom(self.layout).w(n));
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

        let mut taffy = std::mem::replace(self.layout, LayoutEngine::with_capacity(0));
        taffy.begin_commit();
        let mut nodes = std::mem::take(self.spare_nodes);
        nodes.clear();
        types::reserve_quarter_octave(&mut nodes, old_len.max(32));
        let mut pending = std::mem::take(&mut self.memo_reuse.pending_scratch);
        pending.clear();
        let mut reused = std::mem::take(&mut self.memo_reuse.reused_scratch);
        reused.clear();
        let mut old_to_new = std::mem::take(&mut self.memo_reuse.remount_old_to_new);
        old_to_new.clear();
        old_to_new.resize(old_len, u32::MAX);

        emit::move_slice(self.nodes, 0..old_len, &mut nodes, &mut old_to_new, &mut taffy, &mut reused, None, None);
        taffy.finish_flatten();

        let root_id = nodes[0].taffy;
        let mut skipped_solve = false;
        let (layout, nodes, above_fit_styles, carried_non_reused) = if can_skip_solve {
            self.next_overrides.clear(); self.next_origins.clear();
            self.next_origins.extend_from_slice(&self.prev_origins[..nodes.len().min(self.prev_origins.len())]);
            self.next_origins.resize(nodes.len(), [0.0; 2]);
            for (old, n) in self.nodes.iter().zip(nodes.iter_mut()) {
                types::copy_geom_from(&mut self.next_overrides, self.prev_overrides, n, old);
            }
            let (mut any_kept, mut text_visited, mut span_idx) = (false, 0usize, 0usize);
            for &i in relayout_text.iter() {
                if self.layout_remount_text_at(&mut taffy, text, &mut nodes, &reused, &mut span_idx, i, scale, &mut any_kept) {
                    text_visited += 1;
                }
            }
            if text.text_epoch() == start_text_epoch {
                self.stats.layout_nodes = nodes.len();
                if self.committing {
                    self.stats.layout_total_nodes = nodes.len();
                    self.stats.layout_text_visited_nodes =
                        self.stats.layout_text_visited_nodes.saturating_add(text_visited);
                }
                skipped_solve = true;
                (taffy, nodes, Vec::new(), false)
            } else {
                self.solve_remount_full_fallback(text, taffy, nodes, &reused, FullSolveFallback {
                    root_id, old_to_new: &old_to_new, above_fit_styles: &boundary_env.above_fit_styles,
                    dirty_boundary: None, dirty_text: true,
                })
            }
        } else {
            self.solve_remount_full_fallback(text, taffy, nodes, &reused, FullSolveFallback {
                root_id, old_to_new: &old_to_new, above_fit_styles: &boundary_env.above_fit_styles,
                dirty_boundary: None, dirty_text: false,
            })
        };
        old_to_new.clear();
        self.memo_reuse.remount_old_to_new = old_to_new;

        if self.measure_virtuals(&nodes, &layout, false, None) {
            return self.abort_remount_retry(layout, nodes, pending, reused, None);
        }
        if self.committing {
            self.memo_reuse.remount_clean_scrollport = None;
            self.stats.layout_commit_kind = Some(if skipped_solve { "remount_empty" } else { "remount_full" });
        }
        self.finish_remount_measured(layout, nodes, pending, reused, above_fit_styles, carried_non_reused)
    }
}
