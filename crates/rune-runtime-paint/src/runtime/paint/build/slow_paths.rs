//! Outlined `RuntimeCore` slow-path and cold-branch helpers for `RuntimeCore::build`.
//!
//! Keeping rare frame-build paths (paint-rank recording, sticky first-child fade and reveal,
//! anchored overlays, raised-layer reopening, flight inheritance, 2D/3D turn layer setup,
//! retained-layer opening and fallback retries, focused input caret/IME setup, and marquee
//! registration) out of line shrinks `RuntimeCore::build`'s stack frame, register spills,
//! machine-code footprint, and unwind tables while keeping the steady-state loop dense in I-cache.
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

#[inline]
fn offset_ime_for_spatial(
    spatial: &crate::runtime::paint::spatial::SpatialTree,
    s: f32,
    area: [f32; 4],
) -> [f32; 4] {
    let sid = spatial.cur_sid();
    if sid == 0 || !(s.is_finite() && s > 0.0) {
        return area;
    }
    match spatial.nodes().get(usize::from(sid)) {
        Some(sn) => [area[0] + sn.offset[0] / s, area[1] + sn.offset[1] / s, area[2], area[3]],
        None => area,
    }
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct TurnBuildResult {
    #[doc(hidden)] pub node_turn: Option<Turn>,
    #[doc(hidden)] pub turn_index: u32,
    #[doc(hidden)] pub direct_shape_turn: Option<(f32, [f32; 2])>,
    #[doc(hidden)] pub turned_layer_idx: Option<usize>,
}

impl TurnBuildResult {
    #[doc(hidden)] pub const NONE: Self = Self {
        node_turn: None,
        turn_index: 0,
        direct_shape_turn: None,
        turned_layer_idx: None,
    };
}

impl PaintBuildSlowPathsCoreExt for RuntimeCore {
    #[cold]
    #[inline(never)]
    fn record_paint_rank_cold(&mut self, n_nodes: usize, i: usize, paint_index: usize) {
        if let Some(rank) = self.paint.paint_rank.as_mut() {
            rank.resize(n_nodes, 0);
            rank[i] = paint_index as u32;
        }
    }

    #[cold]
    #[inline(never)]
    fn apply_sticky_first_fade_cold(
        &mut self,
        i: usize,
        node_parent: Option<usize>,
        pinh: &mut Inh,
        pcold_buf: &mut Option<InhCold>,
    ) {
        let mut c = *self.paint.inh_cold_of(pinh);
        if node_parent.is_some_and(|pr| pr + 1 == i) {
            pinh.opacity *= c.first_fade;
            self.paint.update_inh_mod(pinh, |m| m.paint_opacity *= c.first_fade);
        }
        c.first_fade = 1.0;
        *pcold_buf = Some(c);
    }

    #[cold]
    #[inline(never)]
    fn apply_sticky_reveal_cold(&mut self, pr: usize, span: f32, pinh: &mut Inh) {
        let held = if self.tree.has_sticky {
            self.scroll
                .stuck
                .get(pr)
                .map_or(0.0, |&s| sticky::max_stuck(s))
        } else {
            0.0
        };
        let shown = (held / span).clamp(0.0, 1.0);
        pinh.opacity *= shown;
        self.paint.update_inh_mod(pinh, |m| m.paint_opacity *= shown);
    }

    /// Resolves an anchored overlay (`El::above`), returning `false` when unresolved and suppressed.
    #[cold]
    #[inline(never)]
    fn apply_anchored_overlay_cold(
        &mut self,
        i: usize,
        node_id: NodeId,
        parent_cold: u32,
        p: &rune_motion::Presented,
        pinh: &mut Inh,
        pcold_buf: &mut Option<InhCold>,
    ) -> bool {
        if let Some(a) = self.tree.nodes[i].above.as_ref() {
            if a.rect.is_some() {
                if let Some(raw_target) = a.explicit_target() {
                    let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(pinh));
                    let saved = self.anchored_inh_rect(i, a, raw_target, p, pinh, &mut pc);
                    *pcold_buf = Some(pc);
                    self.paint.update_inh_mod(pinh, |m| m.scale = saved.1);
                    self.paint.last_anchor_targets.insert(node_id, saved);
                } else if self.subtree_exiting(i)
                    && let Some((target, k, bounds)) =
                        self.paint.last_anchor_targets.get(&node_id).copied()
                {
                    let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(pinh));
                    self.anchored_inh_at(i, a, target, k, bounds, ScaleMotion::Still, p, pinh, &mut pc);
                    *pcold_buf = Some(pc);
                    self.paint.update_inh_mod(pinh, |m| m.scale = k);
                } else {
                    self.suppress_unresolved_anchor_cold(i, parent_cold, *pinh, *pcold_buf);
                    return false;
                }
            } else if let Some(j) = anchor_index_live_in(
                &self.tree.nodes,
                self.tree
                    .key_index_for(&self.tree.nodes, self.commit.commit_gen()),
                i,
                a,
                |idx| self.subtree_exiting(idx),
            ) {
                let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(pinh));
                let saved = self.anchored_inh(i, j, a, p, pinh, &mut pc);
                let new_scale = saved.1;
                *pcold_buf = Some(pc);
                self.paint.update_inh_mod(pinh, |m| m.scale = new_scale);
                self.paint.last_anchor_targets.insert(node_id, saved);
            } else if self.subtree_exiting(i)
                && let Some((target, k, bounds)) =
                    self.paint.last_anchor_targets.get(&node_id).copied()
            {
                let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(pinh));
                self.anchored_inh_at(
                    i,
                    a,
                    target,
                    k,
                    bounds,
                    ScaleMotion::Still,
                    p,
                    pinh,
                    &mut pc,
                );
                *pcold_buf = Some(pc);
                self.paint.update_inh_mod(pinh, |m| m.scale = k);
            } else {
                // Never draw an anchored overlay at (0, 0) when its anchor cannot be resolved.
                self.suppress_unresolved_anchor_cold(i, parent_cold, *pinh, *pcold_buf);
                return false;
            }
        }
        true
    }

    #[cold]
    #[inline(never)]
    fn reopen_raised_for_build_cold(
        &mut self,
        node_parent: Option<usize>,
        pinh: &mut Inh,
        pinh_clips: &mut ([f32; 4], [f32; 4]),
        pcold_buf: &mut Option<InhCold>,
        layers: &mut Vec<(usize, usize, usize)>,
        s: f32,
    ) {
        let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(pinh));
        self.reopen_raised_layers(node_parent, None, pinh, pinh_clips, &mut pc, layers, s);
        *pcold_buf = Some(pc);
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn resolve_flight_inh_cold(
        &mut self,
        i: usize,
        node_id: NodeId,
        node_parent: Option<usize>,
        flight_in_place: bool,
        presented_y: f32,
        s: f32,
        pinh: &mut Inh,
        pinh_clips: &mut ([f32; 4], [f32; 4]),
        pcold_buf: &mut Option<InhCold>,
    ) -> Option<pose::FlightDest> {
        let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(pinh));
        let root_dy = self.root_y_offset();
        let target_y = self.commit.flight_target_y(&self.tree.nodes, self.tree.geom(&self.commit.layout), i);
        let dest = self.motion.flight_inh(
            &self.tree.nodes,
            &mut self.paint,
            &self.scene,
            self.commit.commit_gen(),
            &self.scroll,
            node_id,
            node_parent,
            !flight_in_place,
            presented_y,
            target_y,
            root_dy,
            s,
            s,
            self.viewport,
            true,
            pinh,
            pinh_clips,
            &mut pc,
        );
        *pcold_buf = Some(pc);
        dest
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn apply_node_turn_cold(
        &mut self,
        i: usize,
        next: Option<usize>,
        p: &rune_motion::Presented,
        pinh: &Inh,
        pinh_clips: &mut ([f32; 4], [f32; 4]),
        pcold: &mut InhCold,
        (r, w, h, s): ([f32; 4], f32, f32, f32),
        own_turn: Option<crate::render::LayerTransform>,
        gpu_presence_k: Option<f32>,
        row_mask: f32,
        hairline_alpha: f32,
        default_ring: Option<usize>,
        effective_opacity: f32,
        paint_own: f32,
        is_flight: bool,
        (clip, fade, fade_origin, rounded, isolate): (
            &mut [f32; 4],
            &mut [f32; 4],
            &mut [f32; 4],
            &mut Option<([f32; 4], [f32; 4])>,
            &mut bool,
        ),
        layers: &mut Vec<(usize, usize, usize)>,
    ) -> TurnBuildResult {
        let mut outer_clip = intersect(pinh_clips.0, *clip);
        if let Some((mask, _)) = *rounded {
            outer_clip = intersect(outer_clip, mask);
        }
        let pmod = *self.paint.inh_mod_of(pinh);
        let (node_turn, turn_index) = compose_turn_scaled(
            &mut self.paint.turn_scratch,
            pmod.turn,
            own_turn,
            ([r[0], r[1], w, h], outer_clip),
            gpu_presence_k.unwrap_or(1.0),
        );
        let node_id = self.tree.nodes[i].id;
        let own_layer_filter = self.tree.nodes[i].vis.layer_filter();
        let own_layer_mips = self.tree.nodes[i].vis.layer_mips();
        let has_layer_sampling = !own_layer_filter.is_linear() || own_layer_mips;
        let direct_turn = match own_turn {
            Some(crate::render::LayerTransform::Rotate { angle, pivot })
                if !has_layer_sampling && !self.motion.has_retreating_shadows(node_id) =>
            {
                can_direct_rotate_leaf(
                    &self.tree.nodes,
                    i,
                    next,
                    p,
                    *rounded,
                    row_mask,
                    hairline_alpha,
                    &self.scene,
                    &self.tree.node_index,
                    default_ring == Some(i) || self.forced_default_ring(i),
                )
                .map(|kind| (angle, pivot, kind))
            }
            _ => None,
        };
        let direct_shape_turn = direct_turn.map(|(a, pv, _)| (a, pv));
        if matches!(direct_turn, Some((_, _, DirectTurn::Box { overlap: true })))
            && effective_opacity > 0.001
            && (paint_own * pmod.paint_opacity < 0.999 || rounded.is_some() || *fade != [0.0; 4])
        {
            *isolate = true;
        }
        let mut turned_layer_idx = None;
        if let Some(lt) = own_turn {
            let empty_clip = !(clip[2] > clip[0] && clip[3] > clip[1])
                || (!pinh.in_cache()
                    && node_turn.is_some_and(|t| {
                        !(t.outer_clip[2] > t.outer_clip[0] && t.outer_clip[3] > t.outer_clip[1])
                    }));
            if direct_shape_turn.is_none()
                && !pinh.skip_paint()
                && !node_turn.is_some_and(Turn::is_singular)
                && !empty_clip
            {
                if is_flight {
                    let fs = self.fade_stops();
                    layers::maybe_isolate_flight_fade_stops(
                        i,
                        node_id,
                        true,
                        false,
                        self.paint.is_snapshot(),
                        self.motion.flight_clips(),
                        fs,
                        [r[0], r[1], w, h],
                        (clip, fade, fade_origin),
                        &mut self.instances,
                        layers,
                        self.surfaces.len(),
                    );
                }
                turned_layer_idx = snapshot::open_turned_or_snapshot(
                    &mut self.paint,
                    &mut self.instances,
                    layers,
                    (i, self.tree.nodes[i].key.as_deref(), self.surfaces.len()),
                    [r[0], r[1], w, h],
                    lt,
                    (clip, fade, fade_origin, rounded),
                    s,
                );
                if has_layer_sampling && let Some(t_idx) = turned_layer_idx {
                    self.instances[t_idx] = self.instances[t_idx].with_layer_filter(own_layer_filter).with_layer_mips(own_layer_mips);
                }
                if gpu_presence_k.is_some()
                    && let Some(t_idx) = turned_layer_idx
                {
                    self.instances[t_idx].fill[0] = 1.0;
                }
            } else if direct_shape_turn.is_none() {
                let next_clip = if node_turn.is_some_and(Turn::is_singular) || empty_clip {
                    [0.0; 4]
                } else {
                    NO_CLIP
                };
                (*clip, *fade, *fade_origin, *rounded) = (next_clip, [0.0; 4], NO_CLIP, None);
            }
            pinh_clips.0 = NO_CLIP;
            pcold.fade = [0.0; 4];
            pcold.fade_origin = NO_CLIP;
        }
        TurnBuildResult {
            node_turn,
            turn_index,
            direct_shape_turn,
            turned_layer_idx,
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn maybe_open_retained_for_build_cold(
        &mut self,
        i: usize,
        s: f32,
        r: [f32; 4],
        r_exact: [f32; 4],
        parent_rigid: [f32; 2],
        blur: f32,
        is_turned: bool,
        in_cache: bool,
        lifted: bool,
        isolate: bool,
        layer_depth: usize,
        fallback_baked: Option<super::super::retained::BakedRetainedFallback>,
        (clip, pinh_clip, fade, fade_origin, rounded, visible, mixed_mask_fade): (
            &mut [f32; 4],
            &mut [f32; 4],
            [f32; 4],
            [f32; 4],
            &mut Option<([f32; 4], [f32; 4])>,
            &mut bool,
            &mut Option<layers::MixedMaskFade>,
        ),
    ) {
        self.maybe_open_retained_layer(
            super::super::retained::RetainedOpenArgs {
                node_index: i,
                scale: s,
                r_px: r,
                r_exact,
                clip_px: *clip,
                fade,
                fade_origin,
                parent_rigid,
                has_rounded_clip: rounded.is_some(),
                is_turned,
                in_cache,
                blur,
                lifted,
                isolate,
                layer_depth,
            },
            fallback_baked,
            clip,
            pinh_clip,
            rounded,
            visible,
        );
        if self.retained_capture_is_node(i) && *clip == NO_CLIP {
            *mixed_mask_fade = None;
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn resolve_node_ime_caret_cold(
        &mut self,
        i: usize,
        r: [f32; 4],
        sc: f32,
        s: f32,
        now: f64,
        gliding: bool,
        node_turn: Option<Turn>,
    ) -> Option<([f32; 4], [f32; 4])> {
        let redacted = self.tree.node_is_secure(i);
        let n = &self.tree.nodes[i];
        let caret = n
            .input
            .as_ref()
            .filter(|input| input.edit.focused && self.can_focus(i) && !self.node_disabled(i))
            .filter(|_| {
                !self.motion.flights().iter().any(|f| {
                    n.key.as_deref() == Some(&f.source_key)
                        && f.alphas(f.destination, now, self.reduced_motion).0 > 0.0
                })
            })
            .and_then(|_| {
                input_caret(
                    n,
                    self.tree.geom(&self.commit.layout).inset(n),
                    r,
                    sc,
                    s,
                    gliding,
                    redacted,
                    &self.text,
                    &mut self.edit,
                )
            });
        if let Some((_, area)) = caret {
            if n.input
                .as_ref()
                .is_some_and(|input| !input.edit.is_secure())
                && !self.is_node_read_only(i)
            {
                let out = transform_ime_area(area, node_turn, s);
                self.ime_area = Some(if node_turn.is_none() && area.iter().all(|v| v.is_finite()) {
                    offset_ime_for_spatial(&self.paint.spatial, s, out)
                } else {
                    out
                });
                self.edit.ime_option_as_alt = crate::OptionAsAlt::None;
                self.edit.ime_purpose = crate::ImePurpose::Normal;
            }
        } else if n.ime_cursor()
            && self.ime_area.is_none()
            && self.allowed(i)
            && !self.subtree_exiting(i)
        {
            let ime_rect = if let Some(g) = n.vis.grid.as_deref() {
                if g.cols == 0 || g.rows.is_empty() {
                    None
                } else if let Some((col, row)) = g.caret {
                    if col < g.cols
                        && usize::from(row) < g.rows.len()
                        && g.cell[0].is_finite()
                        && g.cell[1].is_finite()
                        && g.cell[0] > 0.0
                        && g.cell[1] > 0.0
                    {
                        let cw_px = g.cell[0] * sc * s;
                        let ch_px = g.cell[1] * sc * s;
                        let x0 = r[0] + f32::from(col) * cw_px;
                        let y0 = r[1] + f32::from(row) * ch_px;
                        Some([x0, y0, x0 + cw_px, y0 + ch_px])
                    } else {
                        None
                    }
                } else {
                    Some(r)
                }
            } else {
                Some(r)
            };
            if let Some(ime_rect) = ime_rect {
                let out = transform_ime_px(ime_rect, node_turn, s);
                self.ime_area = Some(if node_turn.is_none() && ime_rect.iter().all(|v| v.is_finite()) {
                    offset_ime_for_spatial(&self.paint.spatial, s, out)
                } else {
                    out
                });
                self.edit.ime_option_as_alt = n.ime_option_as_alt();
                self.edit.ime_purpose = n.ime_purpose();
            }
        }
        caret
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn note_marquee_for_build_cold(
        &mut self,
        i: usize,
        s: f32,
        pinh: &Inh,
        pcold_buf: Option<&InhCold>,
        mq_ok: bool,
        clips: [[f32; 4]; 3],
    ) {
        let pcold = pcold_buf.copied().unwrap_or_else(|| *self.paint.inh_cold_of(pinh));
        let key_ix = self
            .tree
            .has_above
            .then(|| {
                self.tree
                    .key_index_for(&self.tree.nodes, self.commit.commit_gen())
            })
            .flatten();
        self.paint.note_marquee(
            &self.tree.nodes,
            (self.tree.has_above, key_ix),
            &self.motion,
            &self.scene,
            self.instances.len(),
            s,
            self.viewport,
            pinh,
            &pcold,
            i,
            mq_ok,
            clips,
        );
    }

    #[cold]
    #[inline(never)]
    fn maybe_retry_retained_fallback_cold(
        &mut self,
        layers: &mut Vec<(usize, usize, usize)>,
        active_cache: &mut Option<ActiveCache>,
        glyph_count: &mut usize,
    ) -> bool {
        self.keep_close(None, layers, active_cache, glyph_count);
        self.close_layers(None, layers, active_cache, glyph_count);
        self.take_retained_fallback_retry(layers)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildSlowPathsCoreExt {
    fn record_paint_rank_cold(&mut self, n_nodes: usize, i: usize, paint_index: usize);
    fn apply_sticky_first_fade_cold(&mut self, i: usize, node_parent: Option<usize>, pinh: &mut Inh, pcold_buf: &mut Option<InhCold>);
    fn apply_sticky_reveal_cold(&mut self, pr: usize, span: f32, pinh: &mut Inh);
    fn apply_anchored_overlay_cold(&mut self, i: usize, node_id: NodeId, parent_cold: u32, p: &rune_motion::Presented, pinh: &mut Inh, pcold_buf: &mut Option<InhCold>) -> bool;
    fn reopen_raised_for_build_cold(&mut self, node_parent: Option<usize>, pinh: &mut Inh, pinh_clips: &mut ([f32; 4], [f32; 4]), pcold_buf: &mut Option<InhCold>, layers: &mut Vec<(usize, usize, usize)>, s: f32);
    fn resolve_flight_inh_cold(&mut self, i: usize, node_id: NodeId, node_parent: Option<usize>, flight_in_place: bool, presented_y: f32, s: f32, pinh: &mut Inh, pinh_clips: &mut ([f32; 4], [f32; 4]), pcold_buf: &mut Option<InhCold>) -> Option<pose::FlightDest>;
    fn apply_node_turn_cold(&mut self, i: usize, next: Option<usize>, p: &rune_motion::Presented, pinh: &Inh, pinh_clips: &mut ([f32; 4], [f32; 4]), pcold: &mut InhCold, arg0: ([f32; 4], f32, f32, f32), own_turn: Option<crate::render::LayerTransform>, gpu_presence_k: Option<f32>, row_mask: f32, hairline_alpha: f32, default_ring: Option<usize>, effective_opacity: f32, paint_own: f32, is_flight: bool, arg1: ( &mut [f32; 4], &mut [f32; 4], &mut [f32; 4], &mut Option<([f32; 4], [f32; 4])>, &mut bool, ), layers: &mut Vec<(usize, usize, usize)>) -> TurnBuildResult;
    fn maybe_open_retained_for_build_cold(&mut self, i: usize, s: f32, r: [f32; 4], r_exact: [f32; 4], parent_rigid: [f32; 2], blur: f32, is_turned: bool, in_cache: bool, lifted: bool, isolate: bool, layer_depth: usize, fallback_baked: Option<super::super::retained::BakedRetainedFallback>, arg0: ( &mut [f32; 4], &mut [f32; 4], [f32; 4], [f32; 4], &mut Option<([f32; 4], [f32; 4])>, &mut bool, &mut Option<layers::MixedMaskFade>, ));
    fn resolve_node_ime_caret_cold(&mut self, i: usize, r: [f32; 4], sc: f32, s: f32, now: f64, gliding: bool, node_turn: Option<Turn>) -> Option<([f32; 4], [f32; 4])>;
    fn note_marquee_for_build_cold(&mut self, i: usize, s: f32, pinh: &Inh, pcold_buf: Option<&InhCold>, mq_ok: bool, clips: [[f32; 4]; 3]);
    fn maybe_retry_retained_fallback_cold(&mut self, layers: &mut Vec<(usize, usize, usize)>, active_cache: &mut Option<ActiveCache>, glyph_count: &mut usize) -> bool;
}
