//! Eligibility planning, depth-ordered packing with guaranteed Reduced-layout fallback/splitting,
//! static content fingerprinting (including global fade stops), and unchanged-layer validation.

use super::super::plan::{Disposition, Layer, Planned, is_scissor_clip, rect_of};
use super::super::*;
use super::pack::{bucket_dim, pack_depth_pages, pack_reduced_layout};
use super::{BlurAtlasPlan, BlurTier, MAX_ATLAS_DIM, PackInput, PackedPage, blur_tier};

#[inline]
fn is_plain_inline_descendant(c: &Layer) -> bool {
    c.planned == Planned::Hidden
        || (c.cache.is_none()
            && c.shader.is_none()
            && c.mask.is_none()
            && c.motion_blur.is_none()
            && c.scroll_fade_blur.is_none()
            && c.drop_shadow.is_none()
            && c.fade_stops.is_none()
            && c.opacity == 1.0
            && c.blend == Blend::SourceOver
            && c.blend_mode.is_normal()
            && c.blur == 0.0
            && c.fade[3] == 0
            && is_scissor_clip(c.clip, c.fade)
            && c.turn.is_none()
            && c.hole[3] == 0.0
            && c.inline_cutout == cutout::InlineCutout::None)
}

impl Renderer {
    #[inline]
    fn effective_atlas_max_dim(&self) -> u32 {
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(ov) = self.layers.blur_atlas.max_atlas_dim_override {
            return ov.min(self.max_texture_dim);
        }
        self.max_texture_dim.min(MAX_ATLAS_DIM)
    }

    /// Finalizes Direct and Reduced scratch layouts for `page`. If Reduced tiles on `page` cannot
    /// fit into a single reduced work layout, splits `page` into smaller pages (or falls back a
    /// single un-packable tile to own-target `Disposition::Render`) so Reduced blur is NEVER
    /// silently dropped.
    fn finalize_depth_page(
        &mut self,
        mut page: PackedPage,
        atlas_max_dim: u32,
        out: &mut Vec<PackedPage>,
    ) {
        let mut direct_max = [0u32; 2];
        let mut red_inputs: Vec<PackInput> = Vec::new();
        for (slot_idx, tile) in page.tiles.iter().enumerate() {
            let sigma = self.layers.plan[tile.layer_index].blur;
            match blur_tier(sigma, tile.size) {
                BlurTier::Small => {}
                BlurTier::Direct => {
                    direct_max[0] = direct_max[0].max(tile.atlas_pos[0] + tile.size[0]);
                    direct_max[1] = direct_max[1].max(tile.atlas_pos[1] + tile.size[1]);
                }
                BlurTier::Reduced => {
                    let fsize = [tile.size[0] as f32, tile.size[1] as f32];
                    let red = layer_blur::reduced_extent(fsize, sigma);
                    red_inputs.push(PackInput {
                        layer_index: slot_idx,
                        width: (red[0].ceil().max(1.0) as u32).min(atlas_max_dim),
                        height: (red[1].ceil().max(1.0) as u32).min(atlas_max_dim),
                    });
                }
            }
        }
        if !red_inputs.is_empty() {
            if let Some((red_packed, red_size)) = pack_reduced_layout(&red_inputs, atlas_max_dim) {
                debug_assert_eq!(red_packed.len(), red_inputs.len());
                page.reduced_tiles = red_packed;
                page.reduced_extent = Some(red_size);
            } else if page.tiles.len() >= 2 {
                // Split into two sub-batches and re-pack so every Reduced tile keeps its blur.
                let mid = page.tiles.len() / 2;
                let left: Vec<PackInput> = page.tiles[..mid]
                    .iter()
                    .map(|t| PackInput { layer_index: t.layer_index, width: t.size[0], height: t.size[1] })
                    .collect();
                let right: Vec<PackInput> = page.tiles[mid..]
                    .iter()
                    .map(|t| PackInput { layer_index: t.layer_index, width: t.size[0], height: t.size[1] })
                    .collect();
                for sub in pack_depth_pages(&left, page.depth, atlas_max_dim)
                    .into_iter()
                    .chain(pack_depth_pages(&right, page.depth, atlas_max_dim))
                {
                    self.finalize_depth_page(sub, atlas_max_dim, out);
                }
                return;
            } else {
                // Single un-packable Reduced tile: leave `blur_atlas = false` for own-target Render.
                return;
            }
        }
        if direct_max[0] > 0 && direct_max[1] > 0 {
            page.direct_extent = Some([
                bucket_dim(direct_max[0], atlas_max_dim),
                bucket_dim(direct_max[1], atlas_max_dim),
            ]);
        }
        for tile in &page.tiles {
            self.layers.plan[tile.layer_index].blur_atlas = true;
        }
        out.push(page);
    }

    /// Identifies all eligible blurred layers (`N >= 1`, explicit `El::blur`, `Transition::blur`,
    /// and nested blurred layers) and packs them depth-by-depth (inner first) before
    /// `Planner::decide_with_target_cap` runs.
    pub fn plan_blur_atlas(&mut self, isolate: bool) -> BlurAtlasPlan {
        if !isolate || self.layers.plan.is_empty() {
            return BlurAtlasPlan::default();
        }
        let atlas_max_dim = self.effective_atlas_max_dim();
        if atlas_max_dim == 0 {
            return BlurAtlasPlan::default();
        }
        let plan = &self.layers.plan;
        let n = plan.len();
        let mut eligible = vec![false; n];
        let mut dims = vec![[0u32; 2]; n];

        for index in (0..n).rev() {
            let l = plan[index];
            if l.planned != Planned::Inline
                || !(l.blur > 0.0 && l.blur.is_finite())
                || l.cache.is_some()
                || l.shader.is_some()
                || l.mask.is_some()
                || l.motion_blur.is_some()
                || l.scroll_fade_blur.is_some()
                || l.drop_shadow.is_some()
                || l.fade_stops.is_some()
                || l.blend != Blend::SourceOver
                || !l.blend_mode.is_normal()
                || l.turn.is_some()
                || l.inline_cutout != cutout::InlineCutout::None
            {
                continue;
            }
            let rect = rect_of(l.edges);
            let width = rect[2] as u32;
            let height = rect[3] as u32;
            if width == 0 || height == 0 || width > atlas_max_dim || height > atlas_max_dim {
                continue;
            }
            let mut ancestor_ok = true;
            let mut p = l.parent;
            while let Some(pi) = p {
                let pl = &plan[pi];
                if pl.planned != Planned::Inline
                    || pl.scroll_fade_blur.is_some()
                    || pl.blend == Blend::PlusLighter
                {
                    ancestor_ok = false;
                    break;
                }
                p = pl.parent;
            }
            if !ancestor_ok {
                continue;
            }
            let mut children_ok = true;
            let mut child = index + 1;
            while child < n && plan[child].begin < l.end {
                if eligible[child] {
                    let c_end = plan[child].end;
                    child += 1;
                    while child < n && plan[child].begin < c_end {
                        child += 1;
                    }
                    continue;
                }
                if !is_plain_inline_descendant(&plan[child]) {
                    children_ok = false;
                    break;
                }
                child += 1;
            }
            if !children_ok {
                continue;
            }
            let eff_at = self.effects.partition_point(|(at, _)| *at <= l.begin);
            if self.effects.get(eff_at).is_some_and(|(at, _)| *at < l.end) {
                continue;
            }
            #[cfg(feature = "media")]
            if let Some(s) = &self.surfaces {
                let has_surface = (0..s.len()).any(|si| {
                    let b = s.before_instance(si);
                    b > l.begin && b <= l.end
                });
                if has_surface {
                    continue;
                }
            }
            eligible[index] = true;
            dims[index] = [width, height];
        }

        let mut by_depth: Vec<Vec<PackInput>> = Vec::new();
        for index in 0..n {
            if !eligible[index] {
                continue;
            }
            let mut depth = 0usize;
            let mut p = plan[index].parent;
            while let Some(pi) = p {
                if eligible[pi] {
                    depth += 1;
                }
                p = plan[pi].parent;
            }
            if by_depth.len() <= depth {
                by_depth.resize_with(depth + 1, Vec::new);
            }
            by_depth[depth].push(PackInput {
                layer_index: index,
                width: dims[index][0],
                height: dims[index][1],
            });
        }
        if by_depth.is_empty() {
            return BlurAtlasPlan::default();
        }

        let mut pages = Vec::new();
        for depth in (0..by_depth.len()).rev() {
            for page in pack_depth_pages(&by_depth[depth], depth as u16, atlas_max_dim) {
                self.finalize_depth_page(page, atlas_max_dim, &mut pages);
            }
        }
        BlurAtlasPlan { pages }
    }

    /// Computes a collision-resistant content fingerprint (including global `fade_stops`) and
    /// sampled-image-page bitmask for one packed blur-atlas page so static `El::blur` layers
    /// skip re-encoding across unchanged frames while invalidating on any visual/fade mutation.
    pub(super) fn compute_page_sig(
        &self,
        packed: &PackedPage,
        instances: &[Instance],
        layer_sigs: &[Option<(u64, u64)>],
    ) -> ((u64, u64), u64, [u32; 2]) {
        use crate::damaged::{f32_bits, f32x4_bits, hash_instances, mix_words};
        let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
        let mut h2: u64 = 0x9e37_79b9_7f4a_7c15;
        let fmt_tag = u32::from(super::super::policy::layer_format_tag(self.layer_format()));
        let fade_stops = [f32_bits(self.fade_stops[0]), f32_bits(self.fade_stops[1])];
        let base_words = [
            packed.size[0],
            packed.size[1],
            u32::from(packed.depth),
            fmt_tag | (u32::from(self.srgb_blend) << 8),
            fade_stops[0],
            fade_stops[1],
            self.layers.bindings as u32,
            (self.layers.bindings >> 32) as u32,
            self.layers.atlas_content_gen as u32,
            (self.layers.atlas_content_gen >> 32) as u32,
            packed.tiles.len() as u32,
        ];
        mix_words(&mut h1, &mut h2, &base_words);
        let mut image_mask = 0u64;
        for tile in &packed.tiles {
            let l = self.layers.plan[tile.layer_index];
            let rect = match self.layers.planner.dispositions[tile.layer_index] {
                Disposition::BlurAtlas { rect } => rect,
                _ => rect_of(l.edges),
            };
            let tier = blur_tier(l.blur, tile.size);
            let baked_sigma = if tier == BlurTier::Small { 0.0 } else { l.blur };
            let rbits = f32x4_bits(rect);
            mix_words(
                &mut h1,
                &mut h2,
                &[
                    tile.atlas_pos[0],
                    tile.atlas_pos[1],
                    tile.size[0],
                    tile.size[1],
                    rbits[0],
                    rbits[1],
                    rbits[2],
                    rbits[3],
                    f32_bits(baked_sigma),
                ],
            );
            let start = (l.begin as usize + 1).min(instances.len());
            let end = (l.end as usize).min(instances.len());
            if start < end {
                let slice = &instances[start..end];
                let (ih1, ih2) = hash_instances(slice);
                mix_words(
                    &mut h1,
                    &mut h2,
                    &[
                        slice.len() as u32,
                        ih1 as u32,
                        (ih1 >> 32) as u32,
                        ih2 as u32,
                        (ih2 >> 32) as u32,
                    ],
                );
                for inst in slice {
                    if inst.kind() == Some(Kind::Image) {
                        image_mask |= 1u64 << (inst.params[0] as usize).min(63);
                    }
                }
            }
            let mut c = tile.layer_index + 1;
            while c < self.layers.plan.len() && self.layers.plan[c].begin < l.end {
                if let Some((ch1, ch2)) = layer_sigs[c] {
                    let cl = self.layers.plan[c];
                    mix_words(
                        &mut h1,
                        &mut h2,
                        &[
                            ch1 as u32,
                            (ch1 >> 32) as u32,
                            ch2 as u32,
                            (ch2 >> 32) as u32,
                            f32_bits(cl.blur),
                            f32_bits(cl.opacity),
                        ],
                    );
                }
                c += 1;
            }
        }
        let img_hash = self
            .layers
            .page_bindings
            .image_content_hash(image_mask, self.layers.image_content_gen);
        mix_words(&mut h1, &mut h2, &[img_hash as u32, (img_hash >> 32) as u32]);
        ((h1, h2), image_mask, fade_stops)
    }

    /// Validates that `Disposition::BlurAtlas` layer `index` has valid, format/fade-matched atlas,
    /// scratch-pool, and pipeline state on the `can_keep_unchanged_layers` fast path.
    pub(crate) fn can_keep_blur_atlas_layer(&self, index: usize) -> bool {
        let layers = &self.layers;
        let Some(pipelines) = layers.blur_atlas.pipelines.as_ref() else {
            return false;
        };
        let Some((page_idx, _)) = layers.blur_atlas.lookup(index) else {
            return false;
        };
        let Some(page) = layers.blur_atlas.active_pages().get(page_idx) else {
            return false;
        };
        let layer_fmt = self.layer_format();
        let fade_stops = [
            crate::damaged::f32_bits(self.fade_stops[0]),
            crate::damaged::f32_bits(self.fade_stops[1]),
        ];
        if page.format != layer_fmt
            || page.rendered_sig.is_none()
            || page.rendered_fade_stops != fade_stops
            || page.composite_binding != layers.bindings
            || pipelines.get_blur(layer_fmt).is_none()
            || pipelines.get_composite(self.format).is_none()
            || pipelines.get_composite(layer_fmt).is_none()
            || !self.extra.iter().all(|&(fmt, _)| pipelines.get_composite(fmt).is_some())
        {
            return false;
        }
        if page.direct_count > 0
            && (layers.blur_pool.primary_view().is_none()
                || page.primary_binds.is_none()
                || page.primary_gen != layers.blur_pool.primary_gen())
        {
            return false;
        }
        if page.reduced_count > 0
            && (layers.blur_pool.primary_view().is_none()
                || layers.blur_pool.work_view().is_none()
                || page.primary_binds.is_none()
                || page.work_bind.is_none()
                || page.primary_gen != layers.blur_pool.primary_gen()
                || page.work_gen != layers.blur_pool.work_gen())
        {
            return false;
        }
        true
    }
}
