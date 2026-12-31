//! Screen-space edge transforms, enclosing-layer signatures, and partial-damage hazard snapshots.

use super::super::plan::Disposition;
use super::super::*;

impl Layers {
    /// Transforms local-space `[x0, y0, x1, y1]` edges through `start` and every active isolated
    /// ancestor's `+3σ` blur growth and rotation into window device-pixel bounds. Returns `None`
    /// if any coordinate, blur sigma, angle, or pivot is non-finite.
    pub fn transform_edges_to_screen(
        &self,
        start: usize,
        mut edges: [f32; 4],
        include_self_blur: bool,
    ) -> Option<[f32; 4]> {
        if !edges.iter().all(|v| v.is_finite()) {
            return None;
        }
        if edges[2] <= edges[0] || edges[3] <= edges[1] {
            return Some(edges);
        }
        let mut cur = Some(start);
        let mut steps = 0usize;
        while let Some(k) = cur {
            steps += 1;
            if steps > self.plan.len() {
                return None;
            }
            let layer = &self.plan[k];
            let isolated = matches!(
                self.planner.dispositions.get(k),
                Some(Disposition::Render { .. } | Disposition::Cached { .. } | Disposition::BlurAtlas { .. })
            );
            if isolated {
                if (k != start || include_self_blur) && layer.blur > 0.0 {
                    if !layer.blur.is_finite() {
                        return None;
                    }
                    let grow = (3.0 * layer.blur).ceil();
                    edges = [edges[0] - grow, edges[1] - grow, edges[2] + grow, edges[3] + grow];
                }
                if layer.motion_blur.is_some() {
                    let [rx, ry] = layer.motion_blur_reach;
                    if !rx.is_finite() || !ry.is_finite() {
                        return None;
                    }
                    edges = [edges[0] - rx, edges[1] - ry, edges[2] + rx, edges[3] + ry];
                }
                if layer.drop_shadow.is_some() {
                    let [dl, dt, dr, db] = layer.drop_shadow_reach;
                    if !dl.is_finite() || !dt.is_finite() || !dr.is_finite() || !db.is_finite() {
                        return None;
                    }
                    edges = [edges[0] - dl, edges[1] - dt, edges[2] + dr, edges[3] + db];
                }
                if (k != start || include_self_blur) && layer.render_effect.is_some() {
                    let [rl, rt, rr, rb] = layer.render_effect_reach;
                    if !rl.is_finite() || !rt.is_finite() || !rr.is_finite() || !rb.is_finite() {
                        return None;
                    }
                    edges = [edges[0] - rl, edges[1] - rt, edges[2] + rr, edges[3] + rb];
                }
                if let Some(lt) = layer.turn {
                    if !lt.is_finite() {
                        return None;
                    }
                    edges = lt.forward_bounds(edges);
                }
                if !edges.iter().all(|v| v.is_finite()) {
                    return None;
                }
            }
            cur = layer.parent;
        }
        Some(edges)
    }

    /// Folds the exact parameters of `start` and every enclosing inline clip or isolated layer into
    /// a collision-resistant signature, returning `None` if any enclosing field is non-finite.
    pub fn enclosing_layer_sig(
        &self,
        pending: crate::layers_core::PendingEffectSlices<'_>,
        start: usize,
    ) -> Option<crate::hash_bits::EnclosingLayerSig> {
        use crate::hash_bits::{EnclosingLayerSig, f32_bits, mix_words};
        let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
        let mut h2: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut depth = 0u32;
        let mut cur = Some(start);
        let mut steps = 0usize;
        while let Some(k) = cur {
            steps += 1;
            if steps > self.plan.len() {
                return None;
            }
            let l = &self.plan[k];
            let disp = self.planner.dispositions.get(k).copied()?;
            if matches!(disp, Disposition::Render { .. } | Disposition::Cached { .. } | Disposition::Tiled { .. } | Disposition::ScrollFadeBlur { .. } | Disposition::BlurAtlas { .. }) {
                let rect = disp.rect();
                if !rect.iter().all(|v| v.is_finite())
                    || !l.clip.iter().all(|v| v.is_finite())
                    || !l.opacity.is_finite()
                    || !l.blur.is_finite()
                    || !l.hole.iter().all(|v| v.is_finite())
                {
                    return None;
                }
                let turn = match l.turn {
                    Some(lt) if lt.is_finite() => lt.hash_bits(),
                    Some(_) => return None,
                    None => [0; 10],
                };
                let words = [
                    1,
                    u32::from(matches!(disp, Disposition::Cached { .. } | Disposition::Tiled { .. })),
                    f32_bits(rect[0]), f32_bits(rect[1]), f32_bits(rect[2]), f32_bits(rect[3]),
                    f32_bits(l.clip[0]), f32_bits(l.clip[1]), f32_bits(l.clip[2]), f32_bits(l.clip[3]),
                    f32_bits(l.opacity),
                    f32_bits(l.blur),
                    u32::from(l.blend == Blend::PlusLighter) | (u32::from(l.blend_mode.as_u8()) << 1),
                    turn[0], turn[1], turn[2], turn[3], turn[4], turn[5], turn[6], turn[7], turn[8], turn[9],
                    l.fade[0], l.fade[1], l.fade[2], l.fade[3],
                    f32_bits(l.hole[0]), f32_bits(l.hole[1]), f32_bits(l.hole[2]), f32_bits(l.hole[3]),
                    l.shader.and_then(|s| pending.shaders.get(s)).map_or(0, |d| d.state_hash as u32),
                    l.shader.and_then(|s| pending.shaders.get(s)).map_or(0, |d| (d.state_hash >> 32) as u32),
                    l.mask.and_then(|m| pending.masks.get(m)).map_or(0, |d| d.state_hash as u32),
                    l.mask.and_then(|m| pending.masks.get(m)).map_or(0, |d| (d.state_hash >> 32) as u32),
                    l.motion_blur.and_then(|m| pending.motion_blurs.get(m)).map_or(0, |d| d.state_hash as u32),
                    l.motion_blur.and_then(|m| pending.motion_blurs.get(m)).map_or(0, |d| (d.state_hash >> 32) as u32),
                    l.drop_shadow.and_then(|d| pending.drop_shadows.get(d)).map_or(0, |d| d.state_hash as u32),
                    l.drop_shadow.and_then(|d| pending.drop_shadows.get(d)).map_or(0, |d| (d.state_hash >> 32) as u32),
                    l.render_effect.and_then(|d| pending.render_effects.get(d)).map_or(0, |d| d.state_hash as u32),
                    l.render_effect.and_then(|d| pending.render_effects.get(d)).map_or(0, |d| (d.state_hash >> 32) as u32),
                    l.scroll_fade_blur.and_then(|s| pending.scroll_fade_blurs.get(s)).map_or(0, |d| d.state_hash as u32),
                    l.scroll_fade_blur.and_then(|s| pending.scroll_fade_blurs.get(s)).map_or(0, |d| (d.state_hash >> 32) as u32),
                    u32::from(l.fade_stops.is_some()),
                    l.fade_stops.map_or(0, |s| f32_bits(s[0])),
                    l.fade_stops.map_or(0, |s| f32_bits(s[1])),
                ];
                mix_words(&mut h1, &mut h2, &words);
                depth += 1;
            } else if let Disposition::InlineCutout(slot) = disp {
                let draw = self.inline_cutouts.get(slot as usize)?;
                if !draw.layer_clip.iter().all(|v| v.is_finite()) {
                    return None;
                }
                let words = [
                    3,
                    u32::from(draw.hole_count),
                    f32_bits(draw.layer_clip[0]), f32_bits(draw.layer_clip[1]),
                    f32_bits(draw.layer_clip[2]), f32_bits(draw.layer_clip[3]),
                    draw.layer_fade[0], draw.layer_fade[1], draw.layer_fade[2], draw.layer_fade[3],
                ];
                mix_words(&mut h1, &mut h2, &words);
                for h in &draw.holes[..usize::from(draw.hole_count).min(draw.holes.len())] {
                    if !h.iter().all(|v| v.is_finite()) {
                        return None;
                    }
                    mix_words(&mut h1, &mut h2, &[f32_bits(h[0]), f32_bits(h[1]), f32_bits(h[2]), f32_bits(h[3])]);
                }
                depth += 1;
            } else if disp == Disposition::InlineErase {
                if !l.clip.iter().all(|v| v.is_finite()) {
                    return None;
                }
                let words = [
                    4,
                    f32_bits(l.clip[0]), f32_bits(l.clip[1]), f32_bits(l.clip[2]), f32_bits(l.clip[3]),
                ];
                mix_words(&mut h1, &mut h2, &words);
                depth += 1;
            } else if disp == Disposition::Inline && l.clip != NO_CLIP {
                if !l.clip.iter().all(|v| v.is_finite()) {
                    return None;
                }
                let words = [
                    2,
                    f32_bits(l.clip[0]), f32_bits(l.clip[1]), f32_bits(l.clip[2]), f32_bits(l.clip[3]),
                ];
                mix_words(&mut h1, &mut h2, &words);
                depth += 1;
            }
            cur = l.parent;
        }
        Some(EnclosingLayerSig { depth, hash: (h1, h2) })
    }

    /// Resolves `enclosing_layer_sig` for instance index `at` (`Ok`/`Some(None)` at root, `None`
    /// if any enclosing layer carries non-finite parameters).
    pub fn enclosing_layer_sig_for_instance(
        &self,
        pending: crate::layers_core::PendingEffectSlices<'_>,
        at: u32,
    ) -> Option<Option<crate::hash_bits::EnclosingLayerSig>> {
        match self.plan.iter().rposition(|l| at > l.begin && at < l.end) {
            Some(idx) => self.enclosing_layer_sig(pending, idx).map(Some),
            None => Some(None),
        }
    }

    fn has_non_pointwise_ancestor(&self, parent: Option<usize>) -> bool {
        let mut cur = parent;
        let mut steps = 0usize;
        while let Some(k) = cur {
            steps += 1;
            if steps > self.plan.len() {
                return true;
            }
            let p = &self.plan[k];
            let disp = self.planner.dispositions.get(k).copied();
            if matches!(disp, Some(Disposition::ScrollFadeBlur { .. } | Disposition::BlurAtlas { .. })) {
                return true;
            }
            if p.free
                || (matches!(disp, Some(Disposition::Render { .. } | Disposition::Cached { .. }))
                    && (p.turn.is_some()
                        || p.blur > 0.0
                        || p.shader.is_some()
                        || p.motion_blur.is_some()
                        || p.drop_shadow.is_some()
                        || p.render_effect.is_some()
                        || p.scroll_fade_blur.is_some()))
            {
                return true;
            }
            cur = p.parent;
        }
        false
    }

    pub(crate) fn layer_effect_sig(
        &self,
        pending: crate::layers_core::PendingEffectSlices<'_>,
        page_bindings: &super::super::bindings::PageBindings,
        image_content_gen: u64,
        index: usize,
        l: &Layer,
        is_sfb: bool,
    ) -> Option<(u64, u64)> {
        use crate::hash_bits::{f32_bits, f32x4_bits, mix_words};
        let has_any = l.shader.is_some()
            || l.mask.is_some()
            || l.fade_stops.is_some()
            || l.motion_blur.is_some()
            || l.drop_shadow.is_some()
            || l.render_effect.is_some()
            || !l.filter.is_linear()
            || l.mips
            || is_sfb;
        if !has_any {
            return Some((0, 0));
        }
        let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
        let mut h2: u64 = 0x9e37_79b9_7f4a_7c15;
        if !l.filter.is_linear() || l.mips {
            mix_words(&mut h1, &mut h2, &[7, u32::from(l.filter.as_u8()), u32::from(l.mips)]);
        }
        if let Some(shader_idx) = l.shader {
            let draw = pending.shaders.get(shader_idx)?;
            if !draw.logical_size.iter().all(|v| v.is_finite())
                || !draw.element_rect.iter().all(|v| v.is_finite())
                || !draw.scale.is_finite()
                || !draw.time.is_finite()
            {
                return None;
            }
            let spec_hash = draw.spec.content_hash();
            let target = self.targets.get(index).and_then(Option::as_ref)?;
            let (pipe_present, pipe_lo, pipe_hi, bound_pages) = match target.shader.as_ref() {
                Some(s) => {
                    let (p, lo, hi) = match s.pipeline_hash {
                        Some(h) => (1u32, h as u32, (h >> 32) as u32),
                        None => (0u32, 0u32, 0u32),
                    };
                    (p, lo, hi, s.bound_pages)
                }
                None => (0u32, 0u32, 0u32, [None; element_shader::MAX_SHADER_TEXTURES]),
            };
            let mut tex_mask = 0u64;
            for tex in &draw.textures {
                if let Some(page) = tex.page {
                    tex_mask |= 1u64 << (page as usize).min(63);
                }
            }
            let img_hash = if tex_mask != 0 {
                page_bindings.image_content_hash(tex_mask, image_content_gen)
            } else {
                0
            };
            let words = [
                1,
                draw.state_hash as u32,
                (draw.state_hash >> 32) as u32,
                spec_hash as u32,
                (spec_hash >> 32) as u32,
                pipe_present,
                pipe_lo,
                pipe_hi,
                img_hash as u32,
                (img_hash >> 32) as u32,
            ];
            mix_words(&mut h1, &mut h2, &words);
            for slot in bound_pages {
                let (present, page, ver_lo, ver_hi) = match slot {
                    Some((p, v)) => (1u32, p as u32, v as u32, (v >> 32) as u32),
                    None => (0u32, 0u32, 0u32, 0u32),
                };
                mix_words(&mut h1, &mut h2, &[present, page, ver_lo, ver_hi]);
            }
        }
        if let Some(mask_idx) = l.mask {
            let draw = pending.masks.get(mask_idx)?;
            let count = usize::from(draw.stop_count).min(mask::MAX_MASK_STOPS);
            if !draw.box_rect.iter().all(|v| v.is_finite())
                || !draw.angle.is_finite()
                || !draw.stops[..count].iter().all(|s| s[0].is_finite() && s[1].is_finite())
            {
                return None;
            }
            let br = f32x4_bits(draw.box_rect);
            let words = [
                2,
                draw.state_hash as u32,
                (draw.state_hash >> 32) as u32,
                br[0],
                br[1],
                br[2],
                br[3],
                f32_bits(draw.angle),
                u32::from(draw.stop_count),
            ];
            mix_words(&mut h1, &mut h2, &words);
        }
        if let Some(stops) = l.fade_stops {
            if !stops[0].is_finite() || !stops[1].is_finite() {
                return None;
            }
            mix_words(&mut h1, &mut h2, &[3, f32_bits(stops[0]), f32_bits(stops[1])]);
        }
        if let Some(mb_idx) = l.motion_blur {
            let draw = pending.motion_blurs.get(mb_idx)?;
            if !l.motion_blur_reach.iter().all(|v| v.is_finite())
                || !draw.box_rect.iter().all(|v| v.is_finite())
                || !draw.pivot.iter().all(|v| v.is_finite())
                || !draw.offset.iter().all(|v| v.is_finite())
                || !draw.linear.iter().all(|v| v.is_finite())
                || !draw.max_radius.is_finite()
            {
                return None;
            }
            let words = [
                4,
                draw.state_hash as u32,
                (draw.state_hash >> 32) as u32,
                f32_bits(l.motion_blur_reach[0]),
                f32_bits(l.motion_blur_reach[1]),
            ];
            mix_words(&mut h1, &mut h2, &words);
        }
        if let Some(re_idx) = l.render_effect {
            let draw = pending.render_effects.get(re_idx)?;
            if !l.render_effect_reach.iter().all(|v| v.is_finite())
                || !draw.box_rect.iter().all(|v| v.is_finite())
            {
                return None;
            }
            let br = f32x4_bits(draw.box_rect);
            let reach = f32x4_bits(l.render_effect_reach);
            let words = [
                9,
                draw.state_hash as u32,
                (draw.state_hash >> 32) as u32,
                br[0], br[1], br[2], br[3],
                reach[0], reach[1], reach[2], reach[3],
            ];
            mix_words(&mut h1, &mut h2, &words);
        }
        if let Some(ds_idx) = l.drop_shadow {
            let draw = pending.drop_shadows.get(ds_idx)?;
            if !l.drop_shadow_reach.iter().all(|v| v.is_finite())
                || !draw.box_rect.iter().all(|v| v.is_finite())
            {
                return None;
            }
            let br = f32x4_bits(draw.box_rect);
            let reach = f32x4_bits(l.drop_shadow_reach);
            let words = [
                5,
                draw.state_hash as u32,
                (draw.state_hash >> 32) as u32,
                br[0],
                br[1],
                br[2],
                br[3],
                reach[0],
                reach[1],
                reach[2],
                reach[3],
            ];
            mix_words(&mut h1, &mut h2, &words);
        }
        if is_sfb {
            let sfb_idx = l.scroll_fade_blur?;
            let draw = pending.scroll_fade_blurs.get(sfb_idx)?;
            if !draw.clip_rect.iter().all(|v| v.is_finite())
                || !draw
                    .edges
                    .iter()
                    .all(|e| e.strip_width_px.is_finite() && e.sigma_edge_px.is_finite())
            {
                return None;
            }
            let cr = f32x4_bits(draw.clip_rect);
            let words = [
                6,
                draw.state_hash as u32,
                (draw.state_hash >> 32) as u32,
                cr[0],
                cr[1],
                cr[2],
                cr[3],
                draw.exempt_ranges.len() as u32,
            ];
            mix_words(&mut h1, &mut h2, &words);
        }
        Some((h1, h2))
    }

    /// Snapshots active non-in-place layers (turned, `free`, blurred, element-shaded, masked,
    /// motion-blurred, drop-shadowed, scroll-fade-blurred, per-layer `fade_stops`, or tiled
    /// `Disposition::Tiled` backing) after `prepare_layers` settles dispositions so GPU partial
    /// damage allows disjoint dirty rects and covered self-contained/pointwise updates while
    /// requiring full-rect coverage on `Tiled <-> Inline` backing transitions (preventing mixed
    /// LCD inline vs. grayscale offscreen rasterization) and failing closed on unsafe overlaps.
    pub(crate) fn record_hazards(
        &self,
        hazards: &mut crate::hash_bits::LayerHazards,
        viewport: (u32, u32),
        element_shaders: Option<&element_shader::Cache>,
        page_bindings: &super::super::bindings::PageBindings,
        image_content_gen: u64,
        pending: crate::layers_core::PendingEffectSlices<'_>,
        instances: &[Instance],
        shader_waiting_isolation: bool,
    ) {
        use crate::hash_bits::{
            LayerContentSig, LayerHazard, LayerPartialMode, f32_bits, f32x4_bits, hash_instances,
            padded_edges_to_i32,
        };
        hazards.clear();
        if shader_waiting_isolation
            || element_shaders.is_some_and(element_shader::Cache::checking)
        {
            hazards.has_shader = true;
        }
        for (i, l) in self.plan.iter().enumerate() {
            let disp = match self.planner.dispositions.get(i).copied() {
                Some(
                    d @ (Disposition::Render { .. }
                    | Disposition::Cached { .. }
                    | Disposition::Tiled { .. }
                    | Disposition::ScrollFadeBlur { .. }
                    | Disposition::BlurAtlas { .. }),
                ) => d,
                Some(Disposition::Inline | Disposition::InlineCutout(_) | Disposition::InlineErase | Disposition::Skip)
                | None => continue,
            };
            let is_tiled = matches!(disp, Disposition::Tiled { .. });
            let is_sfb = matches!(disp, Disposition::ScrollFadeBlur { .. });
            let has_effect = is_sfb
                || l.shader.is_some()
                || l.mask.is_some()
                || l.motion_blur.is_some()
                || l.drop_shadow.is_some()
                || l.render_effect.is_some()
                || l.fade_stops.is_some()
                || !l.filter.is_linear()
                || l.mips;
            if !is_tiled && !has_effect && l.turn.is_none() && !l.free && l.blur == 0.0 {
                continue;
            }
            let Some(effect_sig) = self.layer_effect_sig(pending, page_bindings, image_content_gen, i, l, is_sfb) else {
                hazards.non_finite = true;
                continue;
            };
            let rect = disp.rect();
            let local_edges = [rect[0], rect[1], rect[0] + rect[2], rect[1] + rect[3]];
            let Some(local_bounds) = padded_edges_to_i32(local_edges, 1.0, viewport) else {
                hazards.non_finite = true;
                continue;
            };
            let include_self_blur = l.cache.is_some() && l.blur > 0.0;
            let Some(screen_edges) = self.transform_edges_to_screen(i, local_edges, include_self_blur) else {
                hazards.non_finite = true;
                continue;
            };
            let Some(screen_bounds) = padded_edges_to_i32(screen_edges, 1.0, viewport) else {
                hazards.non_finite = true;
                continue;
            };
            if !l.clip.iter().all(|v| v.is_finite())
                || !l.opacity.is_finite()
                || !l.blur.is_finite()
                || !l.hole.iter().all(|v| v.is_finite())
            {
                hazards.non_finite = true;
                continue;
            }
            let enclosing = match l.parent {
                Some(p) => match self.enclosing_layer_sig(pending, p) {
                    Some(sig) => Some(sig),
                    None => {
                        hazards.non_finite = true;
                        continue;
                    }
                },
                None => None,
            };
            let content = match disp {
                Disposition::Render { .. }
                | Disposition::ScrollFadeBlur { .. }
                | Disposition::BlurAtlas { .. } => {
                    let start = l.begin as usize;
                    let end = (l.end as usize).saturating_add(1);
                    let Some(slice) = instances.get(start..end) else {
                        hazards.non_finite = true;
                        continue;
                    };
                    LayerContentSig::Rendered {
                        len: slice.len() as u32,
                        hash: hash_instances(slice),
                    }
                }
                Disposition::Cached { cache, .. } => {
                    let Some(t) = self.targets.get(i).and_then(Option::as_ref) else {
                        hazards.non_finite = true;
                        continue;
                    };
                    if !t.content_size[0].is_finite() || !t.content_size[1].is_finite() {
                        hazards.non_finite = true;
                        continue;
                    }
                    LayerContentSig::Cached {
                        target_identity: t.identity,
                        cache,
                        content_size: [f32_bits(t.content_size[0]), f32_bits(t.content_size[1])],
                    }
                }
                // Dedicated `Tiled` variant keyed by `ActiveTiledLayer::node` so unchanged-envelope
                // tiled frames stay equal without hashing child instances, overlapping layers
                // swapping `Tiled <-> Inline` never alias, and `Tiled` never collides with
                // `LayerContentSig::Cached` for any `u64` node ID or `Target::identity`.
                Disposition::Tiled { .. } => {
                    let Some(t) = self.tiled.get(i) else {
                        hazards.non_finite = true;
                        continue;
                    };
                    LayerContentSig::Tiled { node: t.node }
                }
                Disposition::Inline | Disposition::InlineCutout(_) | Disposition::InlineErase | Disposition::Skip => continue,
            };
            let partial_mode = if is_sfb
                || l.turn.is_some()
                || l.free
                || l.blur > 0.0
                || l.motion_blur.is_some()
                || l.drop_shadow.is_some()
                || l.render_effect.is_some()
                || self.has_non_pointwise_ancestor(l.parent)
            {
                LayerPartialMode::DisjointOnly
            } else if l.shader.is_some() {
                LayerPartialMode::SelfContained
            } else {
                LayerPartialMode::Pointwise
            };
            hazards.scopes.push((l.begin, l.end));
            hazards.entries.push(LayerHazard {
                local_bounds,
                screen_bounds,
                rect_bits: f32x4_bits(rect),
                clip_bits: f32x4_bits(l.clip),
                enclosing,
                opacity_bits: f32_bits(l.opacity),
                blur_bits: f32_bits(l.blur),
                blend: u8::from(l.blend == Blend::PlusLighter) | (l.blend_mode.as_u8() << 1),
                turn_bits: l.turn.map(LayerTransform::hash_bits),
                free: l.free,
                fade: l.fade,
                hole_bits: f32x4_bits(l.hole),
                effect_sig,
                partial_mode,
                content,
            });
        }
    }
}

#[cfg(test)]
#[path = "hazards_tests.rs"]
mod tests;
