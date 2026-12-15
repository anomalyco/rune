//! Per-node isolated paint walk shared by `RuntimeCore::prepare_subtree_capture`,
//! `RuntimeCore::paint_at_scale`, `RuntimeCore::paint_rect_at_scale`, and
//! `RuntimeCore::paint_subtree_at_scale`.

use super::super::subtree::WalkOrder;
use super::{IsolatedScaleMode, WalkScope};
use super::super::*;

mod node;

/// RAII guard returning the pooled `layers` stack to `PaintState` on return, error, or unwind.
struct IsolatedPassGuard<'a> {
    core: &'a mut RuntimeCore,
    pass: PaintPass,
}

impl Drop for IsolatedPassGuard<'_> {
    fn drop(&mut self) {
        let mut layers = std::mem::take(&mut self.pass.layers);
        layers.clear();
        if self.core.paint.isolated_layers_scratch.capacity() < layers.capacity() {
            self.core.paint.isolated_layers_scratch = layers;
        }
    }
}

/// State shared by all nodes of one isolated paint pass.
struct PaintPass {
    mode: IsolatedScaleMode,
    scale: f32,
    n_nodes: usize,
    now: f64,
    video_clock: super::super::finish::VideoClock,
    video_signature: u64,
    glyph_count: usize,
    sel_ranges: paint_state::PooledRanges,
    mark_ranges: paint_state::PooledRanges,
    default_ring: Option<usize>,
    emit_caret: bool,
    track_marks: bool,
    layers: Vec<(usize, usize, usize)>,
    active_cache: Option<ActiveCache>,
}

struct CaptureTarget {
    origin_px: [f32; 2],
    size: (u32, u32),
    viewport: [f32; 4],
}

impl CaptureTarget {
    fn new(scope: &WalkScope<'_>) -> Self {
        match *scope {
            WalkScope::Window { origin_px, size, cull_pad_px } => Self {
                origin_px,
                size,
                viewport: [
                    origin_px[0] - cull_pad_px[0] as f32,
                    origin_px[1] - cull_pad_px[1] as f32,
                    origin_px[0] + size.0 as f32 + cull_pad_px[2] as f32,
                    origin_px[1] + size.1 as f32 + cull_pad_px[3] as f32,
                ],
            },
            WalkScope::Subtree { .. } => Self { origin_px: [0.0; 2], size: (0, 0), viewport: NO_CLIP },
        }
    }

    fn fit_subtree(&mut self, mode: IsolatedScaleMode, key: &str, screen_r: [f32; 4]) -> Result<(), String> {
        let (x0, y0, x1, y1) = (screen_r[0].floor(), screen_r[1].floor(), screen_r[2].ceil(), screen_r[3].ceil());
        let (w_px, h_px) = mode.validate_subtree_dims((x1 - x0).max(0.0), (y1 - y0).max(0.0), key)?;
        self.origin_px = [x0, y0];
        self.size = (w_px, h_px);
        self.viewport = [x0, y0, x0 + w_px as f32, y0 + h_px as f32];
        Ok(())
    }

    fn visible(&self, rect: [f32; 4], clip: [f32; 4], margin: f32) -> bool {
        overlaps(clip, self.viewport, margin)
            && overlaps(rect, clip, margin)
            && overlaps(rect, self.viewport, margin)
    }
}

fn overlaps(rect: [f32; 4], clip: [f32; 4], margin: f32) -> bool {
    rect[2] >= clip[0] - margin
        && rect[0] <= clip[2] + margin
        && rect[3] >= clip[1] - margin
        && rect[1] <= clip[3] + margin
}

/// A presented node with its parent, sticky, anchor and flight transforms applied.
struct IsolatedNode<'a> {
    index: usize,
    subtree_key: Option<&'a str>,
    p: rune_motion::Presented,
    pinh: Inh,
    pinh_clips: ([f32; 4], [f32; 4]),
    pcold: InhCold,
    parent_cold: u32,
    parent_clip_id: u16,
    kids_fade: f32,
    snap_disabled: bool,
    is_flight: bool,
    flight_dest: Option<pose::FlightDest>,
}

impl RuntimeCore {
    pub(in crate::runtime::paint::build) fn paint_isolated_nodes(
        &mut self,
        order: WalkOrder<'_>,
        mode: IsolatedScaleMode,
        scope: WalkScope<'_>,
    ) -> Result<([f32; 2], (u32, u32)), String> {
        let _blend = crate::theme::scope(self.paint.srgb_blend);
        let s = self.env.scale;
        let mut sel_ranges = paint_state::PooledRanges::take();
        self.painted_selection_ranges_into(sel_ranges.as_mut_vec());
        let mut mark_ranges = paint_state::PooledRanges::take();
        self.mark_ranges_into(mark_ranges.as_mut_vec());
        let mut layers = std::mem::take(&mut self.paint.isolated_layers_scratch);
        layers.clear();
        let pass = PaintPass {
            mode,
            scale: s,
            n_nodes: self.tree.nodes.len(),
            now: self.t,
            #[cfg(feature = "media")]
            video_clock: crate::video::Clock::Virtual(self.clock),
            #[cfg(not(feature = "media"))]
            video_clock: super::super::finish::VideoClock,
            video_signature: 0,
            glyph_count: 0,
            sel_ranges,
            mark_ranges,
            default_ring: self.default_ring_owner(),
            emit_caret: !mode.is_live() && self.caret_window_focused(),
            track_marks: self.track_marks,
            layers,
            active_cache: None,
        };
        let mut guard = IsolatedPassGuard { core: self, pass };
        guard.core.paint_isolated_nodes_inner(&mut guard.pass, order, scope)
    }

    fn paint_isolated_nodes_inner(
        &mut self,
        pass: &mut PaintPass,
        order: WalkOrder<'_>,
        scope: WalkScope<'_>,
    ) -> Result<([f32; 2], (u32, u32)), String> {
        let mode = pass.mode;
        let s = pass.scale;
        let flying = !self.motion.flying.is_empty();
        let tree_order = !self.paint.layer_paint_order.is_empty();
        let root_inh = self.root_inh();
        let base_root_inh = mode.base_root_inh(&mut self.paint.inh_mods, root_inh);

        let mut target = CaptureTarget::new(&scope);
        let (subtree_root, subtree_key, subtree_inh) = match scope {
            WalkScope::Window { .. } => (None, "", None),
            WalkScope::Subtree { key, root_idx, mut root_pinh, root_pmod, root_pcold } => {
                root_pinh.mod_id = self.paint.store_inh_mod(0, root_pmod);
                (Some(root_idx), key, Some((root_pinh, root_pcold)))
            }
        };

        for pos in 0..order.len() {
            let i = order.at(pos, &self.paint.layer_paint_order);
            let is_sub_root = subtree_root == Some(i);
            let node_id = self.tree.nodes[i].id;
            let node_parent = self.tree.nodes[i].parent();
            let is_flight = flying && self.motion.flying.iter().any(|f| f.0 == node_id);
            let flight_in_place = is_flight
                && self.tree.nodes[i].vis.flight_in_place
                && !self.motion.launches().launched(node_id);
            let lift = !is_sub_root && is_flight && !flight_in_place;
            let raised = !is_sub_root
                && (self.tree.nodes[i].vis_flags.raise()
                    || (tree_order && self.paint.is_lifted_anchor(i)))
                && !lift;
            if lift || raised {
                self.close_layers(None, &mut pass.layers, &mut pass.active_cache, &mut pass.glyph_count);
            }
            if !is_sub_root {
                self.close_layers_for_node(i, node_parent, &mut pass.layers, &mut pass.active_cache, &mut pass.glyph_count);
            }

            let Some(mut p) = self.scene.presented(node_id) else {
                if is_sub_root {
                    return Err(invalid(format_args!("element {subtree_key:?} has no presented layout")));
                }
                continue;
            };
            let presented_y = p.rect.y;
            let (mut pinh, mut pcold_buf) = if let (true, Some((r_inh, r_cold))) = (is_sub_root, subtree_inh) {
                (r_inh, Some(r_cold))
            } else {
                let h = node_parent.map_or(base_root_inh, |pr| self.paint.inh_scratch[pr]);
                (h, None)
            };
            let n = &self.tree.nodes[i];
            let snap_disabled = pinh.snap_off() || n.vis_flags.no_pixel_snap();
            if snap_disabled && let Some(exact) = self.scene.exact_rect(n.id) {
                p.rect = exact;
            }
            let parent_cold = pinh.cold;
            let parent_clip_id = pinh.clip_id;
            if self.tree.nodes[i].hidden() || pinh.anchor_hidden() || crate::runtime::commit::inline::is_elided_inline_child(&self.tree.nodes, i) {
                if is_sub_root {
                    return Err(invalid(format_args!("element {subtree_key:?} is hidden")));
                }
                pinh.set_anchor_hidden(true);
                self.paint.inh_scratch[i] = pinh;
                self.paint.drawn[i] = [0.0; 4];
                self.paint.seen.set(i, false);
                continue;
            }
            let mut pinh_clips = if is_sub_root { (NO_CLIP, NO_CLIP) } else { self.paint.inh_clips_of(&pinh) };

            if !is_sub_root && parent_cold != 0 {
                let first_fade = self.paint.inh_cold_of(&pinh).first_fade;
                if first_fade < 1.0 {
                    if n.parent().is_some_and(|pr| pr + 1 == i) {
                        pinh.opacity *= first_fade;
                        self.paint.update_inh_mod(&mut pinh, |m| m.paint_opacity *= first_fade);
                    }
                    let mut c = *self.paint.inh_cold_of(&pinh);
                    c.first_fade = 1.0;
                    pcold_buf = Some(c);
                }
            }
            if !is_sub_root
                && let Some(span) = n.sticky.as_ref().and_then(|st| st.reveal)
                && let Some(pr) = n.parent()
            {
                let held = if self.tree.has_sticky {
                    self.scroll.stuck.get(pr).map_or(0.0, |&st| sticky::max_stuck(st))
                } else {
                    0.0
                };
                let shown = (held / span).clamp(0.0, 1.0);
                pinh.opacity *= shown;
                self.paint.update_inh_mod(&mut pinh, |m| m.paint_opacity *= shown);
            }
            let row_dy = (f64::from(self.paint.row_dy.get(i).copied().unwrap_or(0.0)) + self.virtual_growth_origin(i)) as f32;
            pinh.dy += row_dy;
            pinh.grow_rigid(row_dy);

            if !is_sub_root && let Some(a) = self.tree.nodes[i].above.as_ref() {
                if a.rect.is_some() {
                    if let Some(raw_target) = a.explicit_target() {
                        let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(&pinh));
                        let resolved_scale = if let Some(ratio) = mode.ratio() {
                            self.anchored_inh_rect_scaled(i, a, raw_target, &p, ratio, &mut pinh, &mut pc)
                        } else {
                            let saved = self.anchored_inh_rect(i, a, raw_target, &p, &mut pinh, &mut pc);
                            self.paint.last_anchor_targets.insert(node_id, saved);
                            Some(saved.1)
                        };
                        if let Some(new_scale) = resolved_scale {
                            self.paint.update_inh_mod(&mut pinh, |m| m.scale = new_scale);
                            pcold_buf = Some(pc);
                        } else {
                            pinh.set_anchor_hidden(true);
                            pinh.opacity = 0.0;
                            self.paint.update_inh_mod(&mut pinh, |m| { m.paint_opacity = 0.0; m.hit_opacity = 0.0; });
                            self.paint.inh_scratch[i] = pinh;
                            continue;
                        }
                    } else if self.subtree_exiting(i)
                        && let Some((mut target, mut k, mut bounds)) = self.paint.last_anchor_targets.get(&node_id).copied()
                    {
                        if let Some(r) = mode.ratio() {
                            (target, k, bounds) = (target.map(|v| v * r), k * r, bounds.map(|v| v * r));
                        }
                        let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(&pinh));
                        self.anchored_inh_at(i, a, target, k, bounds, ScaleMotion::Still, &p, &mut pinh, &mut pc);
                        self.paint.update_inh_mod(&mut pinh, |m| m.scale = k);
                        pcold_buf = Some(pc);
                    } else {
                        pinh.set_anchor_hidden(true);
                        pinh.opacity = 0.0;
                        self.paint.update_inh_mod(&mut pinh, |m| { m.paint_opacity = 0.0; m.hit_opacity = 0.0; });
                        self.paint.inh_scratch[i] = pinh;
                        continue;
                    }
                } else if let Some(j) = anchor_index_live_in(
                    &self.tree.nodes,
                    self.tree.key_index_for(&self.tree.nodes, self.commit.commit_gen()),
                    i,
                    a,
                    |idx| self.subtree_exiting(idx),
                ) {
                    let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(&pinh));
                    let new_scale = if let Some(ratio) = mode.ratio() {
                        self.anchored_inh_scaled(i, j, a, &p, ratio, &mut pinh, &mut pc)
                    } else {
                        let saved = self.anchored_inh(i, j, a, &p, &mut pinh, &mut pc);
                        self.paint.last_anchor_targets.insert(node_id, saved);
                        saved.1
                    };
                    self.paint.update_inh_mod(&mut pinh, |m| m.scale = new_scale);
                    pcold_buf = Some(pc);
                } else if self.subtree_exiting(i)
                    && let Some((mut target, mut k, mut bounds)) = self.paint.last_anchor_targets.get(&node_id).copied()
                {
                    if let Some(r) = mode.ratio() {
                        (target, k, bounds) = (target.map(|v| v * r), k * r, bounds.map(|v| v * r));
                    }
                    let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(&pinh));
                    self.anchored_inh_at(i, a, target, k, bounds, ScaleMotion::Still, &p, &mut pinh, &mut pc);
                    self.paint.update_inh_mod(&mut pinh, |m| m.scale = k);
                    pcold_buf = Some(pc);
                } else {
                    pinh.set_anchor_hidden(true);
                    pinh.opacity = 0.0;
                    self.paint.update_inh_mod(&mut pinh, |m| { m.paint_opacity = 0.0; m.hit_opacity = 0.0; });
                    self.paint.inh_scratch[i] = pinh;
                    continue;
                }
            }

            let kids_fade = if !is_sub_root && self.tree.has_sticky {
                let kf = self.apply_sticky_inh(i, node_parent, &p, &mut pinh, &mut pinh_clips, &mut pcold_buf, &pass.layers);
                if let Some(ratio) = mode.ratio().filter(|&r| r != 1.0)
                    && let Some(&(_, top)) = self.scroll.sticky_bands.iter().find(|b| Some(b.0) == node_parent)
                {
                    pinh_clips.1[1] = top * ratio;
                }
                kf
            } else {
                1.0
            };

            if raised {
                let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(&pinh));
                self.reopen_raised_layers(node_parent, subtree_root, &mut pinh, &mut pinh_clips, &mut pc, &mut pass.layers, s);
                pcold_buf = Some(pc);
            }

            let flight_dest = if is_flight {
                let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(&pinh));
                let (root_dy, target_y) = (self.root_y_offset(), self.tree.nodes[i].target[1]);
                let dest = self.motion.flight_inh(
                    &self.tree.nodes, &mut self.paint, &self.scene, self.commit.commit_gen(), node_id,
                    node_parent, !is_sub_root && !flight_in_place, presented_y, target_y, root_dy, s, mode.target_scale(s), self.viewport, false, &mut pinh, &mut pinh_clips, &mut pc,
                );
                pcold_buf = Some(pc);
                dest
            } else {
                None
            };

            let pcold = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(&pinh));
            let node = IsolatedNode {
                index: i,
                subtree_key: is_sub_root.then_some(subtree_key),
                p, pinh, pinh_clips, pcold, parent_cold, parent_clip_id, kids_fade, snap_disabled, is_flight, flight_dest,
            };
            let next = order.get(pos + 1, &self.paint.layer_paint_order);
            self.paint_isolated_node(pass, &mut target, node, next)?;
        }

        self.close_layers(None, &mut pass.layers, &mut pass.active_cache, &mut pass.glyph_count);
        if pass.track_marks {
            self.marks.resize(self.instances.len(), 0);
        }
        Ok((target.origin_px, target.size))
    }
}

/// Builds an error message off the validation fast path.
#[cold]
#[inline(never)]
fn invalid(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}
