//! Layer scope scanning and unchanged-plan reuse guards for `Renderer::prepare_layers_inner`.

use super::*;

/// Snapshot of renderer and stream inputs a layer `plan` was built against.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct PlanGuard {
    pub(super) instance_len: usize,
    viewport: (u32, u32),
    format: wgpu::TextureFormat,
    layer_format: wgpu::TextureFormat,
    srgb_blend: bool,
    cache_budget: u64,
    extra_len: usize,
    uber_key: super::super::pipelines::cache::UberKey,
    breaker_mask: u8,
    bindings: u64,
    surface_fences: (u32, u64, u64),
}

impl Renderer {
    pub(super) fn layer_plan_guard(&self, instance_len: usize, viewport: (u32, u32)) -> PlanGuard {
        let bits = |feature| match self.breakers.health(feature) {
            breaker::Health::Untried => 0u8,
            breaker::Health::Checking { .. } => 1,
            breaker::Health::Working => 2,
            breaker::Health::Broken => 3,
        };
        let breaker_mask = bits(breaker::Feature::Isolation)
            | (bits(breaker::Feature::PlusLighter) << 2)
            | (bits(breaker::Feature::LayerBlur) << 4);
        let surface_fences = match &self.surfaces {
            Some(s) => {
                let count = s.len();
                let (mut h1, mut h2) = (0xcbf2_9ce4_8422_2325u64, 0x9e37_79b9_7f4a_7c15u64);
                for idx in 0..count {
                    let b = u64::from(s.before_instance(idx));
                    h1 = (h1 ^ b).wrapping_mul(0x0000_0100_0000_01b3);
                    h2 = h2.wrapping_add(b.wrapping_mul(0xbf58_476d_1ce4_e5b9)).rotate_left(27);
                }
                (count as u32, h1, h2)
            }
            None => (0, 0, 0),
        };
        PlanGuard {
            instance_len,
            viewport,
            format: self.format,
            layer_format: self.layer_format(),
            srgb_blend: self.srgb_blend,
            cache_budget: self.layers.cache_budget,
            extra_len: self.extra.len(),
            uber_key: self.uber_key,
            breaker_mask,
            bindings: self.layers.binding_generation(),
            surface_fences,
        }
    }

    /// Returns `true` when the cached layer plan, targets, and pipelines remain valid for a
    /// same-length frame whose changed instances did not touch any layer scope.
    pub(in crate::render) fn can_keep_unchanged_layers(&self, instance_len: usize, viewport: (u32, u32)) -> bool {
        let layers = &self.layers;
        if layers.plan.is_empty()
            || layers.targets.len() != layers.plan.len()
            || layers.planner.dispositions.len() != layers.plan.len()
            || !layers.tiled.active.is_empty()
            || !layers.pending_shaders.is_empty()
            || !layers.pending_masks.is_empty()
            || !layers.pending_motion_blurs.is_empty()
            || self.breakers.checking()
            || layers.element_shaders.as_ref().is_some_and(element_shader::Cache::checking)
            || layers.has_pending_cache_renders()
            || layers.plan_guard != Some(self.layer_plan_guard(instance_len, viewport))
        {
            return false;
        }
        let mut any_target = false;
        for (i, l) in layers.plan.iter().enumerate() {
            if l.shader.is_some() || l.mask.is_some() || l.motion_blur.is_some() {
                return false;
            }
            let disp = layers.planner.dispositions[i];
            match disp {
                Disposition::Skip | Disposition::Inline => continue,
                Disposition::Render { cache: Some(_), .. }
                | Disposition::Cached { cache: None, .. }
                | Disposition::Tiled { .. } => return false,
                Disposition::Cached { cache: Some(key), .. } => {
                    any_target = true;
                    if !layers.targets[i].as_ref().is_some_and(|t| t.cache == Some(key)) {
                        return false;
                    }
                }
                Disposition::Render { cache: None, .. } => {
                    any_target = true;
                    if !layers.targets[i].as_ref().is_some_and(|t| {
                        t.cache.is_none() && (l.blur == 0.0 || t.blur.is_some()) && t.shader.is_none()
                    }) {
                        return false;
                    }
                }
            }
            if (l.blend == Blend::PlusLighter && layers.additive.is_none())
                || (l.blur > 0.0 && layers.blur.is_none())
                || (matches!(l.turn, Some(LayerTransform::Affine(_) | LayerTransform::Perspective(_)))
                    && layers.affine.is_none())
                || (!l.blend_mode.is_normal() && layers.blend_pipelines.is_empty())
            {
                return false;
            }
        }
        if !any_target {
            return true;
        }
        let has_fmt = |f| layers.pipelines.iter().any(|(pf, _)| *pf == f);
        has_fmt(self.layer_format())
            && has_fmt(self.format)
            && self.extra.iter().all(|(f, _)| has_fmt(*f))
    }

    pub(super) fn scan_layer_instance(
        &mut self,
        index: usize,
        i: &Instance,
        viewport: (u32, u32),
        record_top_scopes: bool,
    ) {
        if i.kind() == Some(Kind::Layer) {
            let parent = self.layers.stack.last().copied();
            let parent_cached_hit = parent.is_some_and(|p| self.layers.plan[p].cached_hit);
            let opacity = i.fill[3].clamp(0.0, 1.0);
            let planned = match parent.map(|p| self.layers.plan[p].planned) {
                _ if opacity == 0.0 => Planned::Hidden,
                Some(Planned::Hidden) => Planned::Hidden,
                Some(Planned::Covered) => Planned::Covered,
                _ if parent_cached_hit => Planned::Covered,
                _ => Planned::Inline,
            };
            // Bound storage by the ancestor's required input, including filter support.
            // Keep the actual clip separate so rounded corners never move.
            let limit = parent.map_or(NO_CLIP, |p| {
                let p = &self.layers.plan[p];
                let grow = (3.0 * p.blur).ceil() + p.motion_blur_reach[0].max(p.motion_blur_reach[1]).ceil();
                [
                    p.clip[0].max(p.limit[0]) - grow,
                    p.clip[1].max(p.limit[1]) - grow,
                    p.clip[2].min(p.limit[2]) + grow,
                    p.clip[3].min(p.limit[3]) + grow,
                ]
            });
            let blur = layer_blur::sigma(i.params[2]);
            let cache = (i.params[3] == 1.0).then(|| (unpack_u64_f32(i.radii), unpack_u64_f32(i.uv)));
            let cached_hit = cache.is_some_and(|key| self.layers.retained.iter().any(|t| t.cache == Some(key)));
            let shader = (i.params[3] == LAYER_SHADER_PARAM)
                .then(|| self.layers.pending_shaders.binary_search_by_key(&(index as u32), |s| s.layer_instance).ok())
                .flatten();
            let mask = (i.params[3] == LAYER_MASK_PARAM)
                .then(|| self.layers.pending_masks.binary_search_by_key(&(index as u32), |m| m.layer_instance).ok())
                .flatten();
            let motion_blur = (i.params[3] == LAYER_MOTION_BLUR_PARAM)
                .then(|| self.layers.pending_motion_blurs.binary_search_by_key(&(index as u32), |m| m.layer_instance).ok())
                .flatten();
            let motion_blur_reach = motion_blur
                .and_then(|idx| self.layers.pending_motion_blurs.get(idx))
                .map_or([0.0; 2], |d| d.reach_px);
            let turn = i.layer_transform();
            let planned = if turn.is_some_and(LayerTransform::is_singular) { Planned::Hidden } else { planned };
            let parent_free = parent.is_some_and(|p| self.layers.plan[p].free);
            let free = turn.is_some() || parent_free;
            let frame = if free {
                let outer = match parent {
                    Some(p) if parent_free => self.layers.plan[p].frame,
                    _ => {
                        let support = parent.map_or(0.0, |p| self.layers.plan[p].support);
                        [-support, -support, viewport.0 as f32 + support, viewport.1 as f32 + support]
                    }
                };
                let shown = [
                    outer[0].max(i.clip[0]),
                    outer[1].max(i.clip[1]),
                    outer[2].min(i.clip[2]),
                    outer[3].min(i.clip[3]),
                ];
                match turn {
                    Some(lt) if shown[2] > shown[0] && shown[3] > shown[1] => lt.inverse_bounds(shown).unwrap_or([0.0; 4]),
                    _ => shown,
                }
            } else {
                [0.0; 4]
            };
            let limit = if parent_free { NO_CLIP } else { limit };
            self.layers.stack.push(self.layers.plan.len());
            self.layers.plan.push(Layer {
                begin: index as u32,
                end: 0,
                parent,
                edges: [i.rect[0], i.rect[1], i.rect[0] + i.rect[2], i.rect[1] + i.rect[3]],
                vis: [0.0; 4],
                clip: i.clip,
                limit,
                fade: i.fade,
                opacity,
                blend: i.layer_blend(),
                blend_mode: i.layer_blend_mode(),
                blur,
                shader,
                mask,
                motion_blur,
                motion_blur_reach,
                support: parent.map_or(0.0, |p| self.layers.plan[p].support)
                    + (3.0 * blur).ceil()
                    + motion_blur_reach[0].max(motion_blur_reach[1]).ceil(),
                cache,
                cached_hit,
                planned,
                turn,
                free,
                frame,
                // A cached scope's `radii` name its node instead.
                hole: if cache.is_some() { [0.0; 4] } else { i.radii },
            });
        } else if i.kind() == Some(Kind::LayerEnd) {
            let Some(at) = self.layers.stack.pop() else { return }; // A stray end closes nothing.
            let l = &mut self.layers.plan[at];
            l.end = index as u32;
            if record_top_scopes && l.parent.is_none() {
                self.layers.top_scopes.push((l.begin, l.end));
            }
            let grow = (3.0 * l.blur).ceil();
            let rx = l.motion_blur_reach[0].ceil();
            let ry = l.motion_blur_reach[1].ceil();
            // Retain off-viewport sources that can contribute through this or an ancestor's
            // filter. Clipping to the destination viewport before filtering loses those taps.
            let e = l.edges;
            let vis = if l.free {
                [
                    (e[0] - grow).max(l.frame[0] - grow - rx).floor(),
                    (e[1] - grow).max(l.frame[1] - grow - ry).floor(),
                    (e[2] + grow).min(l.frame[2] + grow + rx).ceil(),
                    (e[3] + grow).min(l.frame[3] + grow + ry).ceil(),
                ]
            } else {
                [
                    (e[0] - grow).max(l.clip[0].max(l.limit[0]) - grow - rx).max(-l.support).floor(),
                    (e[1] - grow).max(l.clip[1].max(l.limit[1]) - grow - ry).max(-l.support).floor(),
                    (e[2] + grow).min(l.clip[2].min(l.limit[2]) + grow + rx).min(viewport.0 as f32 + l.support).ceil(),
                    (e[3] + grow).min(l.clip[3].min(l.limit[3]) + grow + ry).min(viewport.1 as f32 + l.support).ceil(),
                ]
            };
            l.vis = vis;
            if l.cache.is_some() {
                if vis[2] <= vis[0] || vis[3] <= vis[1] {
                    l.planned = Planned::Hidden;
                }
                l.edges = [e[0].floor(), e[1].floor(), e[2].ceil(), e[3].ceil()];
            } else {
                l.edges = vis;
            }
            let mut edges = match l.turn {
                Some(lt) if l.edges[2] > l.edges[0] && l.edges[3] > l.edges[1] => lt.forward_bounds(l.edges),
                _ => l.edges,
            };
            if edges[2] > edges[0] && edges[3] > edges[1] && (rx > 0.0 || ry > 0.0) {
                edges = [edges[0] - rx, edges[1] - ry, edges[2] + rx, edges[3] + ry];
            }
            if let Some(parent) = l.parent.filter(|&p| self.layers.plan[p].cache.is_none()) {
                union(&mut self.layers.plan[parent].edges, edges);
            }
        } else if let Some(&at) = self.layers.stack.last() {
            if self.layers.plan[at].cache.is_some() {
                return;
            }
            let (x0, y0, x1, y1) = i.layer_bounds_non_scope();
            union(&mut self.layers.plan[at].edges, [x0, y0, x1, y1]);
        }
    }
}
