//! Per-node isolated paint walk shared by `RuntimeCore::prepare_subtree_capture`,
//! `RuntimeCore::paint_at_scale`, `RuntimeCore::paint_rect_at_scale`, and
//! `RuntimeCore::paint_subtree_at_scale`.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::super::subtree::{SubtreeCrop, WalkOrder, validate_bounded_subtree_dims};
use super::{IsolatedScaleMode, WalkScope};
use super::super::*;

mod cold;
#[doc(hidden)] pub mod node;

/// RAII guard restoring sparse scroll-viewport `drawn` overrides and returning the pooled `layers`
/// stack to `PaintState` on return, error, or unwind.
struct IsolatedPassGuard<'a> {
    core: &'a mut RuntimeCore,
    pass: PaintPass,
}

impl Drop for IsolatedPassGuard<'_> {
    fn drop(&mut self) {
        for &(idx, rect) in self.pass.saved_scroll_drawn.iter().rev() {
            self.core.paint.drawn[idx] = rect;
        }
        let mut layers = std::mem::take(&mut self.pass.layers);
        layers.clear();
        if self.core.paint.isolated_layers_scratch.capacity() < layers.capacity() {
            self.core.paint.isolated_layers_scratch = layers;
        }
    }
}

/// State shared by all nodes of one isolated paint pass.
#[doc(hidden)] pub struct PaintPass {
    mode: IsolatedScaleMode,
    scale: f32,
    n_nodes: usize,
    now: f64,
    video_clock: super::super::finish::VideoClock,
    video_signature: u64,
    glyph_count: usize,
    mark_ranges: paint_state::PooledRanges,
    default_ring: Option<usize>,
    emit_caret: bool,
    track_marks: bool,
    write_drawn: bool,
    tree_order: bool,
    can_cull_subtrees: bool,
    all_resting: bool,
    saved_scroll_drawn: Vec<(usize, [f32; 4])>,
    layers: Vec<(usize, usize, usize)>,
    active_cache: Option<ActiveCache>,
}

struct CaptureTarget {
    origin_px: [f32; 2],
    size: (u32, u32),
    viewport: [f32; 4],
    crop: Option<SubtreeCrop>,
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
                crop: None,
            },
            WalkScope::Subtree { crop, .. } => Self { origin_px: [0.0; 2], size: (0, 0), viewport: NO_CLIP, crop },
        }
    }

    #[cold]
    #[inline(never)]
    fn fit_subtree(&mut self, mode: IsolatedScaleMode, key: &str, screen_r: [f32; 4], eff_scale: f32) -> Result<(), String> {
        let (x0, y0, x1, y1) = (screen_r[0].floor(), screen_r[1].floor(), screen_r[2].ceil(), screen_r[3].ceil());
        let Some(crop) = self.crop else {
            let (w_px, h_px) = mode.validate_subtree_dims((x1 - x0).max(0.0), (y1 - y0).max(0.0), key)?;
            self.origin_px = [x0, y0];
            self.size = (w_px, h_px);
            self.viewport = [x0, y0, x0 + w_px as f32, y0 + h_px as f32];
            return Ok(());
        };
        if !screen_r.iter().all(|v| v.is_finite()) {
            return Err(invalid(format_args!("element {key:?} exceeds finite pixel bounds")));
        }
        let (elem_w, elem_h) = ((x1 - x0).max(0.0), (y1 - y0).max(0.0));
        if !elem_w.is_finite() || !elem_h.is_finite() {
            return Err(invalid(format_args!("element {key:?} exceeds finite pixel bounds")));
        }
        if elem_w < 1.0 || elem_h < 1.0 {
            return Err(invalid(format_args!("element {key:?} has zero size")));
        }
        let (ox, oy, w_px, h_px) = match crop.rect {
            Some([rx, ry, rw, rh]) => {
                if !eff_scale.is_finite() || eff_scale <= 0.0 {
                    return Err(invalid(format_args!("element {key:?} has invalid capture scale {eff_scale}")));
                }
                if !rx.is_finite() || !ry.is_finite() || !rw.is_finite() || !rh.is_finite() {
                    return Err(invalid(format_args!("element {key:?} capture rect must have finite coordinates")));
                }
                if rw <= 0.0 || rh <= 0.0 {
                    return Err(invalid(format_args!("element {key:?} capture rect must have positive width and height")));
                }
                let (elem_w_f, elem_h_f, scale_f) = (f64::from(elem_w), f64::from(elem_h), f64::from(eff_scale));
                let lx0 = (f64::from(rx) * scale_f).round().clamp(0.0, elem_w_f);
                let ly0 = (f64::from(ry) * scale_f).round().clamp(0.0, elem_h_f);
                let lx1 = ((f64::from(rx) + f64::from(rw)) * scale_f).round().clamp(0.0, elem_w_f);
                let ly1 = ((f64::from(ry) + f64::from(rh)) * scale_f).round().clamp(0.0, elem_h_f);
                if lx1 <= lx0 || ly1 <= ly0 {
                    return Err(invalid(format_args!("element {key:?} capture rect does not intersect element bounds")));
                }
                let (w_px, h_px) = validate_bounded_subtree_dims(
                    (lx1 - lx0) as f32,
                    (ly1 - ly0) as f32,
                    crop.max_dim,
                    crop.max_bytes,
                    key,
                )?;
                let ox = if lx0 == 0.0 { x0 } else { x0 + lx0 as f32 };
                let oy = if ly0 == 0.0 { y0 } else { y0 + ly0 as f32 };
                if !ox.is_finite()
                    || !oy.is_finite()
                    || !(ox + w_px as f32).is_finite()
                    || !(oy + h_px as f32).is_finite()
                {
                    return Err(invalid(format_args!("element {key:?} capture rect exceeds finite pixel bounds")));
                }
                (ox, oy, w_px, h_px)
            }
            None => {
                let (w_px, h_px) = validate_bounded_subtree_dims(elem_w, elem_h, crop.max_dim, crop.max_bytes, key)?;
                (x0, y0, w_px, h_px)
            }
        };
        self.origin_px = [ox, oy];
        self.size = (w_px, h_px);
        self.viewport = [ox, oy, ox + w_px as f32, oy + h_px as f32];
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

/// Returns one past the contiguous pre-order DFS subtree rooted at `root` in `O(1)` when
/// `PaintKeep::recs` holds matching records, otherwise via a single `parent() >= root` scan.
#[inline]
#[doc(hidden)] pub fn subtree_end_fast(
    nodes: &[Node],
    recs: &[paint_keep::PaintRec],
    root: usize,
) -> usize {
    if recs.len() == nodes.len()
        && let Some(rec) = recs.get(root)
        && rec.id == nodes[root].id
    {
        let end = rec.end as usize;
        if end > root && end <= nodes.len() {
            return end;
        }
    }
    let mut end = root + 1;
    while end < nodes.len() && nodes[end].parent().is_some_and(|p| p >= root) {
        end += 1;
    }
    end
}

/// A presented node with its parent, sticky, anchor and flight transforms applied.
struct IsolatedNode<'a> {
    index: usize,
    subtree_key: Option<&'a str>,
    p: rune_motion::Presented,
    pinh: Inh,
    pinh_clips: ([f32; 4], [f32; 4]),
    parent_cold: u32,
    parent_clip_id: u16,
    kids_fade: f32,
    snap_disabled: bool,
    is_flight: bool,
    flight_dest: Option<pose::FlightDest>,
    has_children: bool,
}

impl PaintBuildScaledWalkCoreExt for RuntimeCore {
    fn paint_isolated_nodes(
        &mut self,
        order: WalkOrder<'_>,
        mode: IsolatedScaleMode,
        scope: WalkScope<'_>,
        write_drawn: bool,
    ) -> Result<([f32; 2], (u32, u32)), String> {
        let _blend = crate::theme::scope(self.paint.srgb_blend);
        let s = self.env.scale;
        let mut sel_buf = paint_state::PooledRanges::take();
        let sel_ranges = self.painted_selection_ranges_sorted_into(sel_buf.as_mut_vec());
        let mut mark_ranges = paint_state::PooledRanges::take();
        self.mark_ranges_into(mark_ranges.as_mut_vec());
        let mut layers = std::mem::take(&mut self.paint.isolated_layers_scratch);
        layers.clear();
        let tree_order = !self.paint.layer_paint_order.is_empty();
        let flying = !self.motion.flying.is_empty();
        let can_cull_subtrees = matches!(scope, WalkScope::Window { .. })
            && matches!(order, WalkOrder::Sequential(_))
            && !tree_order
            && !flying
            && !self.tree.has_above
            && !self.tree.has_raise
            && !self.tree.has_portal
            && !write_drawn;
        let pass = PaintPass {
            mode,
            scale: s,
            n_nodes: self.tree.nodes.len(),
            now: self.t,
            #[cfg(feature = "media")]
            video_clock: crate::native_surface::Clock::Virtual(self.clock),
            #[cfg(not(feature = "media"))]
            video_clock: super::super::finish::VideoClock,
            video_signature: 0,
            glyph_count: 0,
            mark_ranges,
            default_ring: self.default_ring_owner(),
            emit_caret: !mode.is_live() && self.caret_window_focused(),
            track_marks: self.track_marks,
            write_drawn,
            tree_order,
            can_cull_subtrees,
            all_resting: self.scene.is_all_resting(),
            saved_scroll_drawn: Vec::new(),
            layers,
            active_cache: None,
        };
        let mut guard = IsolatedPassGuard { core: self, pass };
        guard.core.paint_isolated_nodes_with(&mut guard.pass, sel_ranges, order, scope)
    }

    #[inline(never)]
    fn paint_isolated_nodes_inner(
        &mut self,
        pass: &mut PaintPass,
        order: WalkOrder<'_>,
        scope: WalkScope<'_>,
    ) -> Result<([f32; 2], (u32, u32)), String> {
        self.paint_isolated_nodes_with(pass, crate::runtime::selectable::SortedSelectionRanges::EMPTY, order, scope)
    }
}

trait PaintIsolatedNodesWith {
    fn paint_isolated_nodes_with(&mut self, pass: &mut PaintPass, sel_ranges: crate::runtime::selectable::SortedSelectionRanges<'_>, order: WalkOrder<'_>, scope: WalkScope<'_>) -> Result<([f32; 2], (u32, u32)), String>;
}

impl PaintIsolatedNodesWith for RuntimeCore {
    #[inline(never)]
    fn paint_isolated_nodes_with(
        &mut self,
        pass: &mut PaintPass,
        sel_ranges: crate::runtime::selectable::SortedSelectionRanges<'_>,
        order: WalkOrder<'_>,
        scope: WalkScope<'_>,
    ) -> Result<([f32; 2], (u32, u32)), String> {
        let mode = pass.mode;
        let s = pass.scale;
        let tree_order = pass.tree_order;
        let root_inh = self.root_inh();
        let base_root_inh = mode.base_root_inh(&mut self.paint.inh_mods, root_inh);
        let has_exiting = !self.scene.exiting().is_empty();
        let use_origin_stack =
            matches!(order, WalkOrder::Sequential(_)) && !tree_order && !has_exiting;
        let mut origin_stack = pose::PresentedOriginStack::new();

        let mut target = CaptureTarget::new(&scope);
        let (subtree_root, subtree_key, subtree_inh) = match scope {
            WalkScope::Window { .. } => (None, "", None),
            WalkScope::Subtree { key, root_idx, mut root_pinh, root_pmod, root_pcold, .. } => {
                root_pinh.mod_id = self.paint.store_inh_mod(0, root_pmod);
                (Some(root_idx), key, Some((root_pinh, root_pcold)))
            }
        };

        let mut pcold_buf: Option<InhCold>;
        let mut pos = 0usize;
        let (order_len, blur_allowed) = (order.len(), self.host.blur_allowed());
        let flying_set = if order_len > 0 {
            crate::runtime::paint::cache_layer::FlyingSet::from_flying(&self.motion.flying)
        } else {
            crate::runtime::paint::cache_layer::FlyingSet::Empty
        };
        while pos < order_len {
            let i = order.at(pos, &self.paint.layer_paint_order);
            let is_sub_root = subtree_root == Some(i);
            let node_id = self.tree.node(i).id;
            let node_parent = self.tree.node(i).parent();
            let next = order.get(pos + 1, &self.paint.layer_paint_order);
            let has_children = tree_order
                || has_exiting
                || self.tree.has_portal
                || next.is_some_and(|j| self.tree.node(j).parent() == Some(i));
            let is_flight = flying_set.contains(node_id);
            let flight_in_place = is_flight
                && self.tree.node(i).vis.flight_in_place
                && !self.motion.launches().launched(node_id);
            let lift = !is_sub_root && is_flight && !flight_in_place;
            let raised = !is_sub_root
                && (self.tree.node(i).vis_flags.raise()
                    || (tree_order && self.paint.is_lifted_anchor(i)))
                && !lift;
            if lift || raised {
                self.close_layers(None, &mut pass.layers, &mut pass.active_cache, &mut pass.glyph_count);
            }
            if !is_sub_root {
                self.close_layers_for_node(i, node_parent, &mut pass.layers, &mut pass.active_cache, &mut pass.glyph_count);
            }

            let presented_opt = if use_origin_stack {
                origin_stack.get(&self.scene, i, node_id, node_parent, has_children)
            } else {
                self.scene.presented(node_id)
            };

            let Some(mut p) = presented_opt else {
                if is_sub_root {
                    return Err(invalid(format_args!("element {subtree_key:?} has no presented layout")));
                }
                pos += 1;
                continue;
            };
            if !blur_allowed { p.blur = 0.0; }
            let presented_y = p.rect.y;
            let mut pinh;
            (pinh, pcold_buf) = if let (true, Some((r_inh, r_cold))) = (is_sub_root, subtree_inh) {
                (r_inh, Some(r_cold))
            } else {
                let h = node_parent.map_or(base_root_inh, |pr| self.paint.inh_scratch[pr]);
                (h, None)
            };
            let n = self.tree.node(i);
            let snap_disabled = pinh.snap_off() || n.vis_flags.no_pixel_snap();
            if snap_disabled && let Some(exact) = self.scene.exact_rect(n.id) {
                p.rect = exact;
            }
            let parent_cold = pinh.cold;
            let parent_clip_id = pinh.clip_id;
            if n.hidden() || pinh.anchor_hidden() || crate::runtime::commit::inline::is_elided_inline_child(&self.tree.nodes, self.tree.geom(&self.commit.layout), i) {
                pos = cold::skip_hidden_isolated_node_cold(self, pass, is_sub_root.then_some(subtree_key), (i, pos, has_children), pinh)?;
                continue;
            }
            let mut pinh_clips = if is_sub_root { (NO_CLIP, NO_CLIP) } else { self.paint.inh_clips_of(&pinh) };

            if !is_sub_root
                && ((parent_cold != 0 && self.paint.inh_cold_of(&pinh).first_fade < 1.0)
                    || n.sticky.as_ref().is_some_and(|st| st.reveal.is_some()))
            {
                cold::apply_isolated_sticky_fade_and_reveal_cold(self, i, parent_cold, &mut pinh, &mut pcold_buf);
            }
            let row_dy = (f64::from(self.paint.row_dy.get(i).copied().unwrap_or(0.0)) + self.virtual_growth_origin(i)) as f32;
            pinh.dy += row_dy;
            pinh.grow_rigid(row_dy);

            if !is_sub_root && self.tree.has_above && self.tree.node(i).above.is_some()
                && !cold::apply_isolated_anchored_overlay_cold(
                    self, (i, node_id, mode, has_children), &p, &mut pinh, &mut pcold_buf,
                )
            {
                pos += 1;
                continue;
            }

            let kids_fade = if !is_sub_root && self.tree.has_sticky {
                cold::apply_isolated_sticky_inh_cold(
                    self, (i, node_parent, s, mode.ratio()),
                    &p, &mut pinh, &mut pinh_clips, &mut pcold_buf, &pass.layers,
                )
            } else {
                1.0
            };

            if raised {
                cold::reopen_isolated_raised_layers_cold(
                    self, (node_parent, subtree_root, s), &mut pinh, &mut pinh_clips, &mut pcold_buf, &mut pass.layers,
                );
            }

            let flight_dest = if is_flight {
                cold::apply_isolated_flight_inh_cold(
                    self,
                    cold::FlightInhCtx { i, node_id, node_parent, lifted: !is_sub_root && !flight_in_place, presented_y, s, target_scale: mode.target_scale(s) },
                    &mut pinh, &mut pinh_clips, &mut pcold_buf,
                )
            } else {
                None
            };

            let node = IsolatedNode {
                index: i,
                subtree_key: is_sub_root.then_some(subtree_key),
                p, pinh, pinh_clips, parent_cold, parent_clip_id, kids_fade, snap_disabled, is_flight, flight_dest, has_children,
            };
            if let Some(skip_end) = self::node::paint_isolated_node_sorted(self, pass, &mut target, node, &mut pcold_buf, next, sel_ranges)? {
                pos = skip_end;
                continue;
            }
            pos += 1;
        }

        self.close_layers(None, &mut pass.layers, &mut pass.active_cache, &mut pass.glyph_count);
        if pass.track_marks {
            self.marks.resize(self.instances.len(), 0);
        }
        Ok((target.origin_px, target.size))
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildScaledWalkCoreExt {
    fn paint_isolated_nodes(&mut self, order: WalkOrder<'_>, mode: IsolatedScaleMode, scope: WalkScope<'_>, write_drawn: bool) -> Result<([f32; 2], (u32, u32)), String>;
    fn paint_isolated_nodes_inner(&mut self, pass: &mut PaintPass, order: WalkOrder<'_>, scope: WalkScope<'_>) -> Result<([f32; 2], (u32, u32)), String>;
}

/// Builds an error message off the validation fast path.
#[cold]
#[inline(never)]
fn invalid(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}
