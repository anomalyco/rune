//! Cold-path helpers outlined from [`super::RuntimeCore::run_live_size_patches`].

use super::{
    AvailableSpace, CompactStyle, CoreStyle, HashMap, LayoutEngine, LiveSizeScratch, MRect, Node,
    NodeId, RowMargin, RuntimeCore, Size, SlotId, SolveEnv, Stack, Tx, ViewDriver, apply, indices,
    length, set_node_style, types,
};

type ContentSizingSpec = (crate::ContentSizing, crate::overlay::sizing::SizeLimits);
type PlacedBuffers = (HashMap<NodeId, MRect>, Vec<[f32; 2]>);

/// Restores authored unclamped styles on fitted anchored overlays before live-size patching.
#[cold] #[inline(never)]
pub(super) fn restore_above_fit_styles(taffy: &mut LayoutEngine, nodes: &[Node], saved: &[(usize, CompactStyle)]) {
    for (i, orig) in saved { set_node_style(taffy, nodes, *i, orig.clone()); }
}

/// Spills a growth-row virtual list's prior `before` offset past the 8-entry inline array.
#[cold] #[inline(never)]
fn push_prev_before_extra(extra: &mut Vec<(NodeId, f64)>, id: NodeId, before: f64) { extra.push((id, before)); }

/// Resets root width, drained `above_fit_styles`, and `aspect_fit`/text dirty flags on epoch retry.
#[cold] #[inline(never)]
pub(super) fn reset_for_epoch_retry(
    taffy: &mut LayoutEngine, nodes: &[Node], root_id: SlotId, orig_root_style: Option<&CompactStyle>,
    above_fit_styles: &mut Vec<(usize, CompactStyle)>, retry_indices: Option<(&[usize], &[usize])>,
) {
    if let Some(orig) = orig_root_style { taffy.set_style_and_mark_ancestors(root_id, orig.clone(), std::iter::empty()); }
    for (i, orig) in above_fit_styles.drain(..) { set_node_style(taffy, nodes, i, orig); }
    indices::reset_aspect_fit_and_mark_text_dirty(taffy, nodes, retry_indices);
}

fn update_grow_row(
    grows: &mut HashMap<NodeId, crate::growth::GrowTrack>, stack: &mut Stack,
    id: NodeId, h: f32, snap_allowed: bool, multi_stack: bool,
) -> (bool, bool) {
    let Some(g) = grows.get_mut(&id).filter(|g| !g.shut()) else { return (false, false); };
    if (h - g.target).abs() > 1e-4 {
        let snapped = if snap_allowed {
            *g = g.restarted(h);
            stack.pending_heights.remove(&id);
            stack.slides.land(id);
            true
        } else {
            g.retarget(h);
            false
        };
        return (true, snapped);
    }
    (!h.is_finite() || (multi_stack && (h - g.target).abs() > 1e-6), false)
}

impl RuntimeCore {
    /// Captures previous `v.scene_before()` per growth-row virtual list (spilling past 8 entries
    /// via [`push_prev_before_extra`]) and anchors virtual lists before swapping `self.tree.nodes`.
    #[cold] #[inline(never)]
    pub(super) fn capture_growth_virtuals(
        &mut self, app: &dyn ViewDriver, sizing: ContentSizingSpec,
        inline: &mut [(NodeId, f64); 8], len: &mut usize, extra: &mut Vec<(NodeId, f64)>,
    ) -> bool {
        let mut has_growth = false;
        for (p, v) in &self.commit.virtuals {
            if !v.uses_growth_rows() { continue; }
            has_growth = true;
            let Some(&lid) = self.tree.path_ids.get(p.as_str()) else { continue };
            let tb = v.scene_before();
            if *len < inline.len() { inline[*len] = (lid, tb); *len += 1; } else { push_prev_before_extra(extra, lid, tb); }
        }
        // Reuse `Measurement::anchor_virtuals` before swapping `self.tree.nodes` out.
        self.light_measurement(app, sizing.0, sizing.1).anchor_virtuals();
        has_growth
    }

    #[cold] #[inline(never)]
    pub(super) fn retry_text_epoch(&mut self, env: &mut SolveEnv<'_>, room: Size<AvailableSpace>, text_epoch: &mut u64) {
        for _ in 0..2 {
            let now_epoch = self.text.text_epoch();
            if now_epoch == *text_epoch { break; }
            *text_epoch = now_epoch;
            let text_nodes = env.use_indices.then_some(env.scratch.text_nodes.as_slice());
            indices::mark_all_text_dirty(env.taffy, env.nodes, text_nodes);
            self.measure_live_trailing(env);
            self.solve_live_layout(env, room);
        }
    }

    /// Clamps a `content_sizing.fits_width()` root against `max_limit` when natural layout reaches
    /// it, re-solving layout under the definite width.
    #[cold] #[inline(never)]
    pub(super) fn clamp_content_width(&mut self, env: &mut SolveEnv<'_>, room: Size<AvailableSpace>, max_limit: Option<(f32, f32)>) -> Size<AvailableSpace> {
        if let Some((max_w, _)) = max_limit && max_w.is_finite() && max_w > 0.0 && env.taffy.box_layout(env.root_id).size().width >= max_w - 0.5 {
            let mut style = env.taffy.style(env.root_id).clone();
            style.set_width(length(max_w));
            env.taffy.set_style_and_mark_ancestors(env.root_id, style, std::iter::empty());
            let solve_room = Size { width: AvailableSpace::Definite(max_w), ..room };
            self.solve_live_layout(env, solve_room);
            return solve_room;
        }
        room
    }

    #[cold] #[inline(never)]
    pub(super) fn run_auto_line_widgets(&mut self, env: &mut SolveEnv<'_>, room: Size<AvailableSpace>) {
        for _ in 0..3 {
            if !indices::measure_auto_line_widgets(
                env.taffy, env.nodes, &self.tree.tables, &self.tree.local_overrides,
                &mut self.text, self.env.scale, &env.scratch.trailing_sizes, &mut env.scratch.released_text, env.reuse_text,
            ) { break; }
            self.solve_live_layout(env, room);
        }
    }

    #[cold] #[inline(never)]
    pub(super) fn refit_anchored_above(
        &mut self, app: &dyn ViewDriver, env: &mut SolveEnv<'_>, room: Size<AvailableSpace>,
        sizing: ContentSizingSpec, preserve_node_index: bool, placed: &mut PlacedBuffers,
    ) {
        self.solve_live_layout(env, room);
        if !env.use_indices || env.scratch.has_auto_line_widgets { self.run_auto_line_widgets(env, room); }
        let mut m = self.light_measurement(app, sizing.0, sizing.1);
        m.next_overrides = std::mem::take(&mut placed.0);
        m.next_origins = std::mem::take(&mut placed.1);
        m.place_in_place(env.taffy, env.nodes, preserve_node_index, &mut env.scratch.place);
        placed.0 = m.next_overrides;
        placed.1 = m.next_origins;
    }

    #[cold] #[inline(never)]
    pub(super) fn sync_virtual_windows(
        &mut self, app: &dyn ViewDriver, present: &[Node], taffy: &LayoutEngine,
        sizing: ContentSizingSpec, has_virtual_lists: bool,
    ) -> bool {
        self.tree.node_index.clear_solve_meta();
        let (cur_ov, cur_orig) = (std::mem::take(&mut self.tree.local_overrides), std::mem::take(&mut self.tree.root_origins));
        let (retry, moved, cur_ov, cur_orig) = {
            let mut m = self.light_measurement(app, sizing.0, sizing.1);
            m.next_overrides = cur_ov; m.next_origins = cur_orig;
            (has_virtual_lists && m.measure_virtuals(present, taffy, false, None), m.windows_move(present, taffy), m.next_overrides, m.next_origins)
        };
        self.tree.local_overrides = cur_ov; self.tree.root_origins = cur_orig;
        retry || moved
    }

    /// Applies `content_sizing.fits_any()` post-solve clamping off the steady-state live-size path.
    #[cold] #[inline(never)]
    pub(super) fn fit_window_content(&mut self, root_size: (f32, f32)) { self.fit_window(root_size, &Tx::default(), false); }

    /// Syncs growth-stack row heights, margins, and top offsets when rows rewrap during live
    /// resize, marking `growth_active` only when vertical/stack state actually changes.
    #[cold] #[inline(never)]
    pub(super) fn sync_growth_stacks(&mut self, taffy: &LayoutEngine, all_nodes: &[Node], present_len: usize, scratch: &mut LiveSizeScratch) {
        let (multi_stack, mut growth_changed) = (self.motion.stacks.len() > 1, false);
        for (&cid, stack) in &mut self.motion.stacks {
            let Some(&ci) = self.tree.node_index.get(&cid) else { continue };
            if ci >= present_len { continue; }
            let sg = types::NodeGeom::with_overrides(taffy, &self.tree.local_overrides).with_origins(&self.tree.root_origins);
            let (ct, width) = (sg.target(all_nodes, ci), sg.w(&all_nodes[ci]));
            let (ctop, resized) = (ct[1], (width - stack.width).abs() > 0.01);
            stack.width = width;
            let gap = crate::el::virtual_list::gap_y(taffy.style(all_nodes[ci].taffy));
            if gap != stack.gap { stack.gap = gap; growth_changed = true; }
            if all_nodes[ci].virtual_list() && let Some(v) = self.commit.virtuals.get(all_nodes[ci].path.as_str()) && v.viewport != stack.viewport_height {
                stack.viewport_height = v.viewport; growth_changed = true;
            }
            let c_inset = types::NodeGeom::with_overrides(taffy, &self.tree.local_overrides).inset(&all_nodes[ci]);
            let margin_basis = (width - c_inset[0] - c_inset[2]).max(0.0);
            let mut needs_margins = !stack.margins.is_empty();
            if !needs_margins {
                let mut prev_y1: Option<f32> = None;
                for j in ci + 1..present_len {
                    let Some(p) = all_nodes[j].parent() else { break };
                    if p < ci { break; }
                    if p != ci || !all_nodes[j].in_flow() { continue; }
                    let m = CoreStyle::margin(taffy.style(all_nodes[j].taffy));
                    let ((mt, mt_auto), (mb, mb_auto)) = (apply::resolve_margin_len(m.top.into_raw(), margin_basis), apply::resolve_margin_len(m.bottom.into_raw(), margin_basis));
                    if mt != 0.0 || mb != 0.0 || mt_auto || mb_auto { needs_margins = true; break; }
                    let jt = sg.target(all_nodes, j);
                    if let Some(y1) = prev_y1 && ((jt[1] - y1) - stack.gap).abs() > 1e-4_f32 { needs_margins = true; break; }
                    prev_y1 = Some(jt[3]);
                }
            }
            if !needs_margins {
                let (mut first_row, mut last_row) = (None, None);
                for j in ci + 1..present_len {
                    let Some(p) = all_nodes[j].parent() else { break };
                    if p < ci { break; }
                    if p != ci || !all_nodes[j].in_flow() { continue; }
                    if first_row.is_none() { first_row = Some(j); }
                    last_row = Some(j);
                    let (id, jt) = (all_nodes[j].id, sg.target(all_nodes, j));
                    let (top, h) = (jt[1] - ctop, jt[3] - jt[1]);
                    if stack.tops.insert(id, top).is_none_or(|old| old != top) { growth_changed = true; }
                    growth_changed |= update_grow_row(&mut self.motion.grows, stack, id, h, resized || !all_nodes[j].streaming(), multi_stack).0;
                }
                let pad_top = first_row.map_or(stack.pad_top, |j| sg.target(all_nodes, j)[1] - ctop);
                let pad_bottom = last_row.map_or(ct[3] - ctop - pad_top, |j| ct[3] - sg.target(all_nodes, j)[3]);
                if pad_top != stack.pad_top || pad_bottom != stack.pad_bottom { stack.pad_top = pad_top; stack.pad_bottom = pad_bottom; growth_changed = true; }
                continue;
            }
            scratch.rows.clear();
            for j in ci + 1..present_len {
                let Some(p) = all_nodes[j].parent() else { break };
                if p < ci { break; }
                if p == ci && all_nodes[j].in_flow() { scratch.rows.push(j); }
            }
            let (pad_top, pad_bottom) = apply::resolve_stack_margins(ci, &scratch.rows, &all_nodes[..present_len], taffy, sg, stack.gap, stack.pad_top, true, &mut scratch.resolved);
            if pad_top != stack.pad_top || pad_bottom != stack.pad_bottom { stack.pad_top = pad_top; stack.pad_bottom = pad_bottom; growth_changed = true; }
            for (k, &j) in scratch.rows.iter().enumerate() {
                let (id, jt) = (all_nodes[j].id, sg.target(all_nodes, j));
                let (top, h) = (jt[1] - ctop, jt[3] - jt[1]);
                if stack.tops.insert(id, top).is_none_or(|old| old != top) { growth_changed = true; }
                let (changed, snapped) = update_grow_row(&mut self.motion.grows, stack, id, h, resized || !all_nodes[j].streaming(), multi_stack);
                growth_changed |= changed;
                let (mt, mb) = scratch.resolved.get(k).copied().unwrap_or((0.0, 0.0));
                if mt == 0.0 && mb == 0.0 {
                    if !stack.margins.is_empty() && stack.margins.remove(&id).is_some() { growth_changed = true; }
                } else {
                    let row_margin = if !snapped && !stack.margins.is_empty()
                        && let Some(prev) = stack.margins.get(&id).copied() && prev.scale_ref_h > 1e-4
                        && let Some(g) = self.motion.grows.get(&id) && g.h < prev.scale_ref_h - 1e-4
                        && (g.moving() || stack.pending_heights.contains_key(&id))
                    { RowMargin::scaling(mt, mb, prev.start_top, prev.start_bottom, prev.start_h, prev.scale_ref_h) }
                    else { RowMargin::settled(mt, mb) };
                    if stack.margins.insert(id, row_margin) != Some(row_margin) { growth_changed = true; }
                }
            }
        }
        if growth_changed { self.motion.mark_growth_active(); }
    }
}
