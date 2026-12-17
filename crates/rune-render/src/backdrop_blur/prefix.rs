//! Fail-closed prefix signature and whole-frame owned-pass pyramid reuse for [`BackdropBlur`].

use super::*;
use crate::hash_bits;
use crate::layers::LayersFxSlotExt as _;

/// Canonicalizes `LoadOp::Clear` color channels (`-0.0 -> 0u64`, rejecting non-finite values),
/// returning `None` for `LoadOp::Load` (`draw_over`).
#[inline]
pub(crate) fn clear_color_bits(load: &rune_gpu::LoadOp<rune_gpu::Color>) -> Option<[u64; 4]> {
    let rune_gpu::LoadOp::Clear(c) = *load else { return None };
    let canon = |v: f64| -> Option<u64> {
        if !v.is_finite() {
            return None;
        }
        Some(if v == 0.0 { 0u64 } else { v.to_bits() })
    };
    Some([canon(c.r)?, canon(c.g)?, canon(c.b)?, canon(c.a)?])
}

#[inline]
fn record_visible_in_root(inst: &Instance, viewport: [u32; 2]) -> bool {
    let (r, c) = (inst.rect, inst.clip);
    let (rx0, ry0) = (r[0].max(c[0]), r[1].max(c[1]));
    let (rx1, ry1) = ((r[0] + r[2]).min(c[2]), (r[1] + r[3]).min(c[3]));
    if !(rx1 > rx0 && ry1 > ry0) {
        return false;
    }
    let edge = |v: f32, max: u32| v.clamp(0.0, max as f32) as u32;
    let (x0, y0) = (edge(rx0.floor(), viewport[0]), edge(ry0.floor(), viewport[1]));
    let (x1, y1) = (edge(rx1.ceil(), viewport[0]), edge(ry1.ceil(), viewport[1]));
    x1 > x0 && y1 > y0
}

#[inline]
fn mix_u64(h1: &mut u64, h2: &mut u64, v: u64) {
    hash_bits::mix_words(h1, h2, &[v as u32, (v >> 32) as u32]);
}

#[inline]
fn mix_opt_cache(h1: &mut u64, h2: &mut u64, cache: Option<(u64, u64)>) {
    match cache {
        Some((node, sig)) => {
            hash_bits::mix_words(
                h1,
                h2,
                &[
                    1,
                    node as u32,
                    (node >> 32) as u32,
                    sig as u32,
                    (sig >> 32) as u32,
                ],
            );
        }
        None => hash_bits::mix_words(h1, h2, &[0]),
    }
}

impl BackdropBlurPrefixFxExt for crate::Renderer {
    /// Computes the fail-closed prefix signature covering everything rendered into the root pass
    /// up to and including the final `KIND_BACKDROP_BLUR` record of a single root-pass batch, or
    /// `None` when multi-batch, layer-hosted, custom-effect, async-pending, or unconfirmed state
    /// requires fresh pyramid encoding.
    fn compute_backdrop_prefix_sig(
        &self,
        instances: &[Instance],
        viewport: (u32, u32),
        byte_source: bool,
    ) -> Option<BackdropPrefixSig> {
        let blur = self.backdrop_blur.blur_ref()?;
        if blur.batches.len() != 1
            || blur.inputs.is_empty()
            || blur.records.len() != blur.inputs.len()
            || blur.inputs.iter().any(|inp| inp.target.is_some())
        {
            return None;
        }
        let pyr = blur.pyramid.as_ref()?;
        let last_at = blur.records.iter().map(|r| r.at).max()? as usize;
        if last_at >= instances.len() {
            return None;
        }
        let prefix_len = u32::try_from(last_at + 1).ok()?;
        if self.layers.viewport != viewport
            || self.layers.hazards.has_shader
            || self.layers.hazards.non_finite
            || self.async_pipelines_pending()
            || !self.fade_stops[0].is_finite()
            || !self.fade_stops[1].is_finite()
        {
            return None;
        }
        let layers_fx = self.layers.fx.layers_ref();
        if !self.layers.plan.is_empty() && layers_fx.is_none_or(|fx| fx.plan_guard.is_none()) {
            return None;
        }
        if self
            .effects
            .iter()
            .any(|(at, inst)| (*at as usize) <= last_at && inst.kind() != Some(Kind::BackdropBlur))
        {
            return None;
        }

        let prefix = &instances[..=last_at];
        let (mut h1, mut h2) = hash_bits::hash_instances(prefix);
        let mut has_glyph = false;
        for (idx, inst) in prefix.iter().enumerate() {
            match inst.kind() {
                Some(Kind::Effect) => return None,
                Some(Kind::Image) => {
                    if !inst.params[0].is_finite() || inst.params[0] < 0.0 {
                        return None;
                    }
                    let page = inst.params[0] as usize;
                    let page_u64 = page as u64;
                    let content_ver = self.layers.page_bindings.image_content_version(page);
                    let bind_ver = self.layers.page_bindings.image_bind_version(page);
                    hash_bits::mix_words(
                        &mut h1,
                        &mut h2,
                        &[
                            0x494d_4750,
                            idx as u32,
                            page_u64 as u32,
                            (page_u64 >> 32) as u32,
                            content_ver as u32,
                            (content_ver >> 32) as u32,
                            bind_ver as u32,
                            (bind_ver >> 32) as u32,
                        ],
                    );
                }
                Some(Kind::Glyph) | None => {
                    has_glyph = true;
                }
                _ => {}
            }
        }
        let atlas_gen = if has_glyph {
            let bindings = self.layers.bindings;
            hash_bits::mix_words(
                &mut h1,
                &mut h2,
                &[
                    0x4154_4c53,
                    bindings as u32,
                    (bindings >> 32) as u32,
                    u32::from(self.lcd_frame),
                ],
            );
            self.layers.atlas_content_gen
        } else {
            0
        };

        if let Some(fx) = layers_fx {
        let pending = self.layers.pending_effect_slices();
        for (index, l) in fx.plan.iter().enumerate() {
            if (l.begin as usize) >= last_at {
                break;
            }
            let disp = fx.planner.dispositions.get(index).copied()?;
            if !l.opacity.is_finite()
                || !l.blur.is_finite()
                || !l.clip.iter().all(|v| v.is_finite())
                || !l.hole.iter().all(|v| v.is_finite())
            {
                return None;
            }
            if let Some(lt) = l.turn {
                if !lt.is_finite() {
                    return None;
                }
                match lt {
                    LayerTransform::Rotate { angle, pivot } => {
                        hash_bits::mix_words(
                            &mut h1,
                            &mut h2,
                            &[
                                0x5452_4e31,
                                hash_bits::f32_bits(angle),
                                hash_bits::f32_bits(pivot[0]),
                                hash_bits::f32_bits(pivot[1]),
                            ],
                        );
                    }
                    LayerTransform::Affine(m) => {
                        hash_bits::mix_words(
                            &mut h1,
                            &mut h2,
                            &[
                                0x5452_4e32,
                                hash_bits::f32_bits(m[0]),
                                hash_bits::f32_bits(m[1]),
                                hash_bits::f32_bits(m[2]),
                                hash_bits::f32_bits(m[3]),
                                hash_bits::f32_bits(m[4]),
                                hash_bits::f32_bits(m[5]),
                            ],
                        );
                    }
                    LayerTransform::Perspective(h) => {
                        hash_bits::mix_words(
                            &mut h1,
                            &mut h2,
                            &[
                                0x5452_4e33,
                                hash_bits::f32_bits(h[0]),
                                hash_bits::f32_bits(h[1]),
                                hash_bits::f32_bits(h[2]),
                                hash_bits::f32_bits(h[3]),
                                hash_bits::f32_bits(h[4]),
                                hash_bits::f32_bits(h[5]),
                                hash_bits::f32_bits(h[6]),
                                hash_bits::f32_bits(h[7]),
                                hash_bits::f32_bits(h[8]),
                            ],
                        );
                    }
                }
            }
            let disp_tag: u32 = match disp {
                layers::Disposition::Skip => 0,
                layers::Disposition::Inline => 1,
                layers::Disposition::InlineCutout(slot) => {
                    let draw = fx.inline_cutouts.get(slot as usize)?;
                    if !draw.layer_clip.iter().all(|v| v.is_finite()) {
                        return None;
                    }
                    let lc = hash_bits::f32x4_bits(draw.layer_clip);
                    hash_bits::mix_words(
                        &mut h1,
                        &mut h2,
                        &[
                            0x4943_5554,
                            draw.layer_instance,
                            draw.leaf_instance,
                            u32::from(draw.leaf_is_image),
                            draw.image_page,
                            u32::from(draw.hole_count),
                            lc[0],
                            lc[1],
                            lc[2],
                            lc[3],
                            draw.layer_fade[0],
                            draw.layer_fade[1],
                            draw.layer_fade[2],
                            draw.layer_fade[3],
                        ],
                    );
                    let hc = usize::from(draw.hole_count).min(draw.holes.len());
                    for hole in &draw.holes[..hc] {
                        if !hole.iter().all(|v| v.is_finite()) {
                            return None;
                        }
                        hash_bits::mix_words(&mut h1, &mut h2, &hash_bits::f32x4_bits(*hole));
                    }
                    if draw.leaf_is_image {
                        let page = draw.image_page as usize;
                        mix_u64(&mut h1, &mut h2, self.layers.page_bindings.image_content_version(page));
                        mix_u64(&mut h1, &mut h2, self.layers.page_bindings.image_bind_version(page));
                    }
                    2
                }
                layers::Disposition::Render { rect, cache } => {
                    if (l.end as usize) >= last_at || !rect.iter().all(|v| v.is_finite()) {
                        return None;
                    }
                    let _target = fx.targets.get(index).and_then(Option::as_ref)?;
                    mix_opt_cache(&mut h1, &mut h2, cache);
                    if let Some(sh_idx) = l.shader {
                        let draw = self.layers.pending_shaders.get(sh_idx)?;
                        for tex in &draw.textures {
                            if let Some(page) = tex.page {
                                let p = page as usize;
                                mix_u64(&mut h1, &mut h2, p as u64);
                                mix_u64(&mut h1, &mut h2, self.layers.page_bindings.image_content_version(p));
                                mix_u64(&mut h1, &mut h2, self.layers.page_bindings.image_bind_version(p));
                            }
                        }
                    }
                    3
                }
                layers::Disposition::Cached { rect, cache } => {
                    if (l.end as usize) >= last_at || !rect.iter().all(|v| v.is_finite()) {
                        return None;
                    }
                    let t = fx.targets.get(index).and_then(Option::as_ref)?;
                    if !t.encode_sync.is_confirmed()
                        || !t.content_size[0].is_finite()
                        || !t.content_size[1].is_finite()
                    {
                        return None;
                    }
                    mix_u64(&mut h1, &mut h2, t.identity);
                    mix_opt_cache(&mut h1, &mut h2, t.cache);
                    mix_opt_cache(&mut h1, &mut h2, cache);
                    hash_bits::mix_words(
                        &mut h1,
                        &mut h2,
                        &[
                            hash_bits::f32_bits(t.content_size[0]),
                            hash_bits::f32_bits(t.content_size[1]),
                        ],
                    );
                    4
                }
                layers::Disposition::Tiled { rect } => {
                    if (l.end as usize) >= last_at || !rect.iter().all(|v| v.is_finite()) {
                        return None;
                    }
                    let al = fx.tiled.get(index)?;
                    if al.tiles.is_empty() {
                        return None;
                    }
                    hash_bits::mix_words(&mut h1, &mut h2, &[0x5449_4c45, al.tiles.len() as u32]);
                    for tile in &al.tiles {
                        if tile.needs_render
                            || !tile.target.encode_sync.is_confirmed()
                            || !tile.rect.iter().all(|v| v.is_finite())
                            || !tile.target.content_size[0].is_finite()
                            || !tile.target.content_size[1].is_finite()
                        {
                            return None;
                        }
                        let tr = hash_bits::f32x4_bits(tile.rect);
                        hash_bits::mix_words(
                            &mut h1,
                            &mut h2,
                            &[
                                tr[0],
                                tr[1],
                                tr[2],
                                tr[3],
                                hash_bits::f32_bits(tile.target.content_size[0]),
                                hash_bits::f32_bits(tile.target.content_size[1]),
                            ],
                        );
                        mix_u64(&mut h1, &mut h2, tile.target.identity);
                    }
                    5
                }
                layers::Disposition::ScrollFadeBlur { rect } => {
                    if (l.end as usize) >= last_at || !rect.iter().all(|v| v.is_finite()) {
                        return None;
                    }
                    6
                }
                layers::Disposition::BlurAtlas { rect } => {
                    if (l.end as usize) >= last_at || !rect.iter().all(|v| v.is_finite()) {
                        return None;
                    }
                    let (page_idx, slot) = fx.blur_atlas.lookup(index)?;
                    let page = fx.blur_atlas.active_pages().get(page_idx)?;
                    if page.skip_blur && !page.encode_sync.is_confirmed() {
                        return None;
                    }
                    hash_bits::mix_words(&mut h1, &mut h2, &[0x4241_544c, page_idx as u32, slot as u32]);
                    7
                }
            };
            let is_sfb = matches!(disp, layers::Disposition::ScrollFadeBlur { .. });
            let (ef1, ef2) = fx.layer_effect_sig(pending, &self.layers.page_bindings, self.layers.image_content_gen, index, l, is_sfb)?;
            let clip_bits = hash_bits::f32x4_bits(l.clip);
            let hole_bits = hash_bits::f32x4_bits(l.hole);
            let rect_bits = hash_bits::f32x4_bits(disp.rect());
            let flags = u32::from(l.blend == Blend::PlusLighter)
                | (u32::from(l.blend_mode.as_u8()) << 1)
                | (u32::from(l.isolated) << 9)
                | (u32::from(l.hw_bilinear) << 10)
                | (u32::from(l.free) << 11);
            hash_bits::mix_words(
                &mut h1,
                &mut h2,
                &[
                    0x4c41_5952,
                    index as u32,
                    disp_tag,
                    l.begin,
                    l.end,
                    flags,
                    hash_bits::f32_bits(l.opacity),
                    hash_bits::f32_bits(l.blur),
                    rect_bits[0],
                    rect_bits[1],
                    rect_bits[2],
                    rect_bits[3],
                    clip_bits[0],
                    clip_bits[1],
                    clip_bits[2],
                    clip_bits[3],
                    l.fade[0],
                    l.fade[1],
                    l.fade[2],
                    l.fade[3],
                    hole_bits[0],
                    hole_bits[1],
                    hole_bits[2],
                    hole_bits[3],
                    ef1 as u32,
                    (ef1 >> 32) as u32,
                    ef2 as u32,
                    (ef2 >> 32) as u32,
                ],
            );
        }
        }

        #[cfg(feature = "media")]
        if let Some(s) = &self.surfaces {
            let mut prefix_surfaces: u32 = 0;
            for i in 0..s.len() {
                let before = s.before_instance(i);
                if (before as usize) <= last_at {
                    prefix_surfaces = prefix_surfaces.saturating_add(1);
                    hash_bits::mix_words(&mut h1, &mut h2, &[0x5355_5246, before]);
                }
            }
            if prefix_surfaces > 0 {
                let surface_gen = self.surface_content_gen;
                hash_bits::mix_words(
                    &mut h1,
                    &mut h2,
                    &[0x5347_454e, prefix_surfaces, surface_gen as u32, (surface_gen >> 32) as u32],
                );
            }
        }

        h1 ^= h1 >> 30;
        h1 = h1.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h1 ^= h1 >> 27;
        h2 ^= h2 >> 31;
        h2 = h2.wrapping_mul(0x94d0_49bb_1331_11eb);
        h2 ^= h2 >> 29;
        Some(BackdropPrefixSig {
            viewport,
            pyramid_size: pyr.size,
            pyramid_gen: pyr.generation,
            srgb_blend: self.srgb_blend,
            byte_source,
            fade_stops: [
                hash_bits::f32_bits(self.fade_stops[0]),
                hash_bits::f32_bits(self.fade_stops[1]),
            ],
            uber_key: self.uber_key,
            atlas_gen,
            prefix_len,
            hash: (h1, h2),
        })
    }

    /// Returns canonicalized `LoadOp::Clear` color bits iff this root pass draws the complete
    /// frame `0..self.count` into an unscaled 1-mip, 1-sample 2D target matching the viewport.
    #[inline]
    fn root_pass_clear_bits(
        &self,
        view: &rune_gpu::TextureView,
        load: &rune_gpu::LoadOp<rune_gpu::Color>,
        raw_range: &std::ops::Range<u32>,
        unscaled_viewport: bool,
    ) -> Option<[u64; 4]> {
        if !unscaled_viewport || *raw_range != (0..self.count) {
            return None;
        }
        let tex = view.texture();
        let [vw, vh] = self.target_frame(None).1;
        if vw == 0
            || vh == 0
            || tex.dimension() != rune_gpu::TextureDimension::D2
            || tex.depth_or_array_layers() != 1
            || tex.sample_count() != 1
            || tex.mip_level_count() != 1
            || tex.width() != vw
            || tex.height() != vh
        {
            return None;
        }
        clear_color_bits(load)
    }

    /// Returns `Some(epoch)` when an unsplit whole-frame `ActivePass::Owned` root pass may
    /// composite every visible `KIND_BACKDROP_BLUR` record directly from the confirmed resident
    /// pyramid without splitting the render pass or running blur downsample/upsample passes.
    fn whole_pass_cached_blur_epoch(
        &self,
        view: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat,
        load: &rune_gpu::LoadOp<rune_gpu::Color>,
        raw_range: &std::ops::Range<u32>,
        unscaled_viewport: bool,
    ) -> Option<u64> {
        let clear_bits = self.root_pass_clear_bits(view, load, raw_range, unscaled_viewport)?;
        let blur = self.backdrop_blur.blur_ref()?;
        if blur.batches.len() != 1
            || blur.prev_unsubmitted_flush
            || blur.prepared_image_gen != self.layers.page_bindings.image_mutation_gen()
            || !blur.has_backdrop_binding(format)
        {
            return None;
        }
        let prefix_sig = blur.prepared_prefix_sig?;
        let pyr = blur.pyramid.as_ref()?;
        if !pyr.encode_sync.is_confirmed() {
            return None;
        }
        let ctx = self.live_descriptor_ctx();
        if ctx.device_lost {
            return None;
        }
        let guard = pyr.encoded.lock().unwrap_or_else(|e| e.into_inner());
        let enc = guard.as_ref()?;
        if enc.in_layer
            || enc.format != format
            || enc.clear_bits != Some(clear_bits)
            || enc.prefix_sig != Some(prefix_sig)
            || enc.lost_gen != ctx.lost_gen
            || enc.error_gen != ctx.error_gen
        {
            return None;
        }
        let viewport = self.target_frame(None).1;
        let mut visible = 0usize;
        for record in &blur.records {
            let Ok(ei) = self.effects.binary_search_by_key(&record.at, |(at, _)| *at) else {
                return None;
            };
            if !record_visible_in_root(&self.effects[ei].1, viewport) {
                continue;
            }
            visible += 1;
            let key = record.cache_key();
            let matched = enc
                .records
                .binary_search_by_key(&key.at, |r| r.at)
                .ok()
                .is_some_and(|i| enc.records[i] == key);
            if !matched {
                return None;
            }
        }
        (visible > 0).then_some(enc.epoch)
    }

    /// Registers a read dependency on the active backdrop-blur pyramid for `encoder` so later
    /// frames allocate a fresh pyramid while `encoder` remains unsubmitted, preventing out-of-order
    /// submission overwrites.
    #[inline]
    fn record_backdrop_blur_read(&self, encoder: &mut rune_gpu::CommandEncoder) {
        if let Some(pyr) = self.backdrop_blur.blur_ref().and_then(|b| b.pyramid.as_ref()) {
            self.layers
                .encode_tracker
                .record_reader(encoder, std::sync::Arc::clone(&pyr.encode_sync));
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait BackdropBlurPrefixFxExt {
    fn compute_backdrop_prefix_sig(&self, p0: &[Instance], p1: (u32, u32), p2: bool) -> Option<BackdropPrefixSig>;
    fn root_pass_clear_bits(&self, p0: &rune_gpu::TextureView, p1: &rune_gpu::LoadOp<rune_gpu::Color>, p2: &std::ops::Range<u32>, p3: bool) -> Option<[u64; 4]>;
    fn whole_pass_cached_blur_epoch(&self, p0: &rune_gpu::TextureView, p1: rune_gpu::TextureFormat, p2: &rune_gpu::LoadOp<rune_gpu::Color>, p3: &std::ops::Range<u32>, p4: bool) -> Option<u64>;
    fn record_backdrop_blur_read(&self, p0: &mut rune_gpu::CommandEncoder);
}