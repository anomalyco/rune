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
                Some(Disposition::Render { .. } | Disposition::Cached { .. })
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
    pub fn enclosing_layer_sig(&self, start: usize) -> Option<crate::damaged::EnclosingLayerSig> {
        use crate::damaged::{EnclosingLayerSig, f32_bits, mix_words};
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
            if matches!(disp, Disposition::Render { .. } | Disposition::Cached { .. } | Disposition::Tiled { .. } | Disposition::ScrollFadeBlur { .. }) {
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
                    l.mask.and_then(|m| self.pending_masks.get(m)).map_or(0, |d| d.state_hash as u32),
                    l.mask.and_then(|m| self.pending_masks.get(m)).map_or(0, |d| (d.state_hash >> 32) as u32),
                    l.motion_blur.and_then(|m| self.pending_motion_blurs.get(m)).map_or(0, |d| d.state_hash as u32),
                    l.motion_blur.and_then(|m| self.pending_motion_blurs.get(m)).map_or(0, |d| (d.state_hash >> 32) as u32),
                    l.drop_shadow.and_then(|d| self.pending_drop_shadows.get(d)).map_or(0, |d| d.state_hash as u32),
                    l.drop_shadow.and_then(|d| self.pending_drop_shadows.get(d)).map_or(0, |d| (d.state_hash >> 32) as u32),
                    u32::from(l.fade_stops.is_some()),
                    l.fade_stops.map_or(0, |s| f32_bits(s[0])),
                    l.fade_stops.map_or(0, |s| f32_bits(s[1])),
                ];
                mix_words(&mut h1, &mut h2, &words);
                depth += 1;
            } else if let Disposition::InlineCutout(slot) = disp {
                let Some(draw) = self.inline_cutouts.get(slot as usize) else {
                    return None;
                };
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
        at: u32,
    ) -> Option<Option<crate::damaged::EnclosingLayerSig>> {
        match self.plan.iter().rposition(|l| at > l.begin && at < l.end) {
            Some(idx) => self.enclosing_layer_sig(idx).map(Some),
            None => Some(None),
        }
    }

    /// Snapshots active non-in-place layers (`El::shader`, turned, `free`, or blurred) after
    /// `prepare_layers` settles dispositions so GPU partial damage can allow disjoint dirty rects
    /// while falling back on any overlap, move, parameter edit, or child content change.
    pub fn record_hazards(&mut self, instances: &[Instance], shader_waiting_isolation: bool) {
        use crate::damaged::{LayerContentSig, LayerHazard, f32_bits, f32x4_bits, hash_instances, padded_edges_to_i32};
        self.hazards.clear();
        if shader_waiting_isolation
            || self.element_shaders.as_ref().is_some_and(element_shader::Cache::checking)
        {
            self.hazards.has_shader = true;
        }
        for (i, l) in self.plan.iter().enumerate() {
            let disp = match self.planner.dispositions.get(i).copied() {
                Some(d @ (Disposition::Render { .. } | Disposition::Cached { .. })) => d,
                Some(Disposition::ScrollFadeBlur { .. }) => { self.hazards.has_shader = true; continue; }
                Some(Disposition::Inline | Disposition::InlineCutout(_) | Disposition::Skip | Disposition::Tiled { .. }) | None => continue,
            };
            if l.shader.is_some() || l.mask.is_some() || l.motion_blur.is_some() || l.drop_shadow.is_some() || l.fade_stops.is_some() {
                self.hazards.has_shader = true;
                continue;
            }
            if l.turn.is_none() && !l.free && l.blur == 0.0 {
                continue;
            }
            let rect = disp.rect();
            let local_edges = [rect[0], rect[1], rect[0] + rect[2], rect[1] + rect[3]];
            let Some(local_bounds) = padded_edges_to_i32(local_edges, 1.0, self.viewport) else {
                self.hazards.non_finite = true;
                continue;
            };
            let include_self_blur = l.cache.is_some() && l.blur > 0.0;
            let Some(screen_edges) = self.transform_edges_to_screen(i, local_edges, include_self_blur) else {
                self.hazards.non_finite = true;
                continue;
            };
            let Some(screen_bounds) = padded_edges_to_i32(screen_edges, 1.0, self.viewport) else {
                self.hazards.non_finite = true;
                continue;
            };
            if !l.clip.iter().all(|v| v.is_finite())
                || !l.opacity.is_finite()
                || !l.blur.is_finite()
                || !l.hole.iter().all(|v| v.is_finite())
            {
                self.hazards.non_finite = true;
                continue;
            }
            let enclosing = match l.parent {
                Some(p) => match self.enclosing_layer_sig(p) {
                    Some(sig) => Some(sig),
                    None => {
                        self.hazards.non_finite = true;
                        continue;
                    }
                },
                None => None,
            };
            let content = match disp {
                Disposition::Render { .. } => {
                    let start = l.begin as usize;
                    let end = (l.end as usize).saturating_add(1);
                    let Some(slice) = instances.get(start..end) else {
                        self.hazards.non_finite = true;
                        continue;
                    };
                    LayerContentSig::Rendered {
                        len: slice.len() as u32,
                        hash: hash_instances(slice),
                    }
                }
                Disposition::Cached { cache, .. } => {
                    let Some(t) = self.targets.get(i).and_then(Option::as_ref) else {
                        self.hazards.non_finite = true;
                        continue;
                    };
                    if !t.content_size[0].is_finite() || !t.content_size[1].is_finite() {
                        self.hazards.non_finite = true;
                        continue;
                    }
                    LayerContentSig::Cached {
                        target_identity: t.identity,
                        cache,
                        content_size: [f32_bits(t.content_size[0]), f32_bits(t.content_size[1])],
                    }
                }
                Disposition::Inline | Disposition::InlineCutout(_) | Disposition::Skip | Disposition::Tiled { .. } | Disposition::ScrollFadeBlur { .. } => continue,
            };
            self.hazards.scopes.push((l.begin, l.end));
            self.hazards.entries.push(LayerHazard {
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
                content,
            });
        }
    }
}
