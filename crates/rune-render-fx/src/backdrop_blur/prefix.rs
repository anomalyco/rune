//! Fail-closed prefix signature and whole-frame owned-pass pyramid reuse for [`BackdropBlur`].

use super::*;
use crate::hash_bits;
use crate::layers::LayersFxSlotExt as _;

/// How prefix-signature resolution produced its result.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrefixSigHit {
    Miss,
    InstancePrefix,
    Full,
}

/// Cached single-batch root prefix signature and pre-layer instance hash reused across
/// consecutive `Renderer::prepare_inner_impl` calls when `instances[..=last_at]` is unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PrefixSigCache {
    pub(crate) sig: BackdropPrefixSig,
    pub(crate) instance_hash: (u64, u64),
    pub(crate) last_at: usize,
    pub(crate) buffer_gen: u64,
    pub(crate) prepare_seq: u64,
    pub(crate) image_mutation_gen: u64,
    pub(crate) layers_stamp: u64,
    pub(crate) bindings: u64,
    pub(crate) lcd_frame: bool,
    pub(crate) has_glyph: bool,
    pub(crate) has_prefix_layers: bool,
    pub(crate) has_surfaces: bool,
}

impl PrefixSigCache {
    #[inline]
    pub(super) fn matches_instance_prefix(
        self, last_at: usize, cur_buffer_gen: u64, unchanged_len: usize, cur_prepare_seq: u64, image_mutation_gen: u64,
    ) -> bool {
        self.last_at == last_at && self.buffer_gen == cur_buffer_gen && unchanged_len > last_at
            && self.prepare_seq != 0 && self.prepare_seq.wrapping_add(1).max(1) == cur_prepare_seq
            && self.image_mutation_gen == image_mutation_gen
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn matches_full(
        self, has_prefix_layers: bool, has_surfaces: bool, layers_stamp: u64,
        atlas_content_gen: u64, bindings: u64, lcd_frame: bool, header: BackdropPrefixSig,
    ) -> bool {
        !has_prefix_layers && !self.has_prefix_layers && !has_surfaces && !self.has_surfaces
            && self.layers_stamp == layers_stamp
            && (!self.has_glyph || (atlas_content_gen == self.sig.atlas_gen && bindings == self.bindings && lcd_frame == self.lcd_frame))
            && BackdropPrefixSig { atlas_gen: 0, hash: (0, 0), ..self.sig } == header
    }
}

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

/// Single-pass fused scan of `prefix` producing the exact dual 64-bit hash of
/// `hash_bits::hash_instances(prefix)` followed by per-`Kind::Image` version mixing, alongside
/// `has_glyph` (`Kind::Glyph` or unknown kind) and `has_spatial` (any `spatial_id() != 0`).
/// Returns `None` on `Kind::Effect` or non-finite/negative `Kind::Image` page indices.
pub(super) fn scan_instance_prefix(
    prefix: &[Instance],
    page_bindings: &crate::layers_core::page_bindings::PageBindings,
) -> Option<((u64, u64), bool, bool)> {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325 ^ (prefix.len() as u64);
    let mut h2: u64 = 0x9e37_79b9_7f4a_7c15 ^ (prefix.len() as u64).rotate_left(32);
    let mut has_glyph = false;
    let mut has_spatial = false;
    let mut image_refs: rune_alloc::SmallVec<(u32, usize), 8> = rune_alloc::SmallVec::new();
    let words = bytemuck::cast_slice::<Instance, [u32; crate::INSTANCE_WORDS]>(prefix);
    for (idx, (inst, inst_words)) in prefix.iter().zip(words).enumerate() {
        has_spatial |= inst.spatial_id() != 0;
        match inst.kind() {
            Some(Kind::Effect) => return None,
            Some(Kind::Image) => {
                if !inst.params[0].is_finite() || inst.params[0] < 0.0 {
                    return None;
                }
                image_refs.push((idx as u32, inst.params[0] as usize));
            }
            Some(Kind::Glyph) | None => {
                has_glyph = true;
            }
            _ => {}
        }
        hash_bits::mix_words(&mut h1, &mut h2, inst_words);
    }
    h1 ^= h1 >> 30;
    h1 = h1.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h1 ^= h1 >> 27;
    h2 ^= h2 >> 31;
    h2 = h2.wrapping_mul(0x94d0_49bb_1331_11eb);
    h2 ^= h2 >> 29;
    for &(idx, page) in image_refs.iter() {
        let (p, cv, bv) = (page as u64, page_bindings.image_content_version(page), page_bindings.image_bind_version(page));
        hash_bits::mix_words(&mut h1, &mut h2, &[0x494d_4750, idx, p as u32, (p >> 32) as u32, cv as u32, (cv >> 32) as u32, bv as u32, (bv >> 32) as u32]);
    }
    Some(((h1, h2), has_glyph, has_spatial))
}

impl BackdropBlurPrefixFxExt for crate::Renderer {
    /// Computes the fail-closed prefix signature covering everything rendered into the root pass
    /// up to and including the final `KIND_BACKDROP_BLUR` record of a single root-pass batch, or
    /// `None` when multi-batch, layer-hosted, custom-effect, async-pending, or unconfirmed state
    /// requires fresh pyramid encoding.
    fn compute_backdrop_prefix_sig(&self, instances: &[Instance], viewport: (u32, u32), byte_source: bool) -> Option<BackdropPrefixSig> {
        self.resolve_backdrop_prefix_sig_inner(instances, viewport, byte_source, false).0
    }

    fn resolve_backdrop_prefix_sig(&self, instances: &[Instance], viewport: (u32, u32), byte_source: bool) -> (Option<BackdropPrefixSig>, Option<PrefixSigCache>) {
        let (sig, cache, _) = self.resolve_backdrop_prefix_sig_inner(instances, viewport, byte_source, true);
        (sig, cache)
    }

    fn resolve_backdrop_prefix_sig_inner(
        &self, instances: &[Instance], viewport: (u32, u32), byte_source: bool, allow_cache: bool,
    ) -> (Option<BackdropPrefixSig>, Option<PrefixSigCache>, PrefixSigHit) {
        let miss = (None, None, PrefixSigHit::Miss);
        let Some(blur) = self.backdrop_blur.blur_ref() else { return miss };
        if blur.batches.len() != 1 || blur.inputs.is_empty() || blur.records.len() != blur.inputs.len()
            || blur.inputs.iter().any(|inp| inp.target.is_some())
        {
            return miss;
        }
        let Some(pyr) = blur.pyramid.as_ref() else { return miss };
        let Some(last_at_u32) = blur.records.iter().map(|r| r.at).max() else { return miss };
        let last_at = last_at_u32 as usize;
        if last_at >= instances.len() { return miss; }
        let Some(prefix_len) = last_at.checked_add(1).and_then(|n| u32::try_from(n).ok()) else { return miss };
        if self.layers.viewport != viewport || self.layers.hazards.has_shader || self.layers.hazards.non_finite
            || self.async_pipelines_pending() || !self.fade_stops[0].is_finite() || !self.fade_stops[1].is_finite()
        {
            return miss;
        }
        let layers_fx = self.layers.fx.layers_ref();
        if !self.layers.plan.is_empty() && layers_fx.is_none_or(|fx| fx.plan_guard.is_none()) { return miss; }
        if self.effects.iter().any(|(at, inst)| (*at as usize) <= last_at && inst.kind() != Some(Kind::BackdropBlur)) {
            return miss;
        }
        let header = BackdropPrefixSig {
            viewport, pyramid_size: pyr.size, pyramid_gen: pyr.generation,
            srgb_blend: self.srgb_blend, byte_source,
            fade_stops: [hash_bits::f32_bits(self.fade_stops[0]), hash_bits::f32_bits(self.fade_stops[1])],
            uber_key: self.uber_key, atlas_gen: 0, prefix_len, hash: (0, 0),
        };
        let image_mutation_gen = self.layers.page_bindings.image_mutation_gen();
        let layers_stamp = layers_fx.map_or(0, |fx| fx.frame_stamp.wrapping_add(1).max(1));
        let has_prefix_layers = layers_fx.is_some_and(|fx| fx.plan.first().is_some_and(|l| (l.begin as usize) < last_at));
        #[cfg(feature = "media")]
        let has_surfaces = self.surfaces.as_ref().is_some_and(|s| s.len() > 0);
        #[cfg(not(feature = "media"))]
        let has_surfaces = false;
        let (unchanged_gen, unchanged_len) = self.layers.unchanged_prefix;
        let (cur_buffer_gen, cur_prepare_seq) = (self.uploads.buffer_gen, self.uploads.prepare_seq);
        let can_store = allow_cache && cur_buffer_gen != 0 && unchanged_gen == cur_buffer_gen
            && cur_prepare_seq != 0 && cur_prepare_seq != blur.prefix_sig_prepare_seq;
        let reusable = if can_store {
            blur.prefix_sig_cache.filter(|c| c.matches_instance_prefix(last_at, cur_buffer_gen, unchanged_len, cur_prepare_seq, image_mutation_gen))
        } else {
            None
        };
        if let Some(cache) = reusable
            && cache.matches_full(has_prefix_layers, has_surfaces, layers_stamp, self.layers.atlas_content_gen, self.layers.bindings, self.lcd_frame, header)
        {
            return (Some(cache.sig), Some(PrefixSigCache { prepare_seq: cur_prepare_seq, ..cache }), PrefixSigHit::Full);
        }
        let (instance_hash, has_glyph, has_spatial, hit) = match reusable {
            Some(cache) => (cache.instance_hash, cache.has_glyph, false, PrefixSigHit::InstancePrefix),
            None => match scan_instance_prefix(&instances[..=last_at], &self.layers.page_bindings) {
                Some((hash, has_glyph, has_spatial)) => (hash, has_glyph, has_spatial, PrefixSigHit::Miss),
                None => return miss,
            },
        };
        let Some(sig) = self.finish_backdrop_prefix_sig(last_at, header, layers_fx, instance_hash, has_glyph) else {
            return (None, None, hit);
        };
        // Fail closed on caching when any prefix instance references a spatial node whose table
        // entry can change independently of the uploaded instance buffer.
        let next_cache = (can_store && !has_spatial).then_some(PrefixSigCache {
            sig, instance_hash, last_at, buffer_gen: cur_buffer_gen, prepare_seq: cur_prepare_seq,
            image_mutation_gen, layers_stamp, bindings: self.layers.bindings, lcd_frame: self.lcd_frame,
            has_glyph, has_prefix_layers, has_surfaces,
        });
        (Some(sig), next_cache, hit)
    }

    fn finish_backdrop_prefix_sig(
        &self, last_at: usize, header: BackdropPrefixSig, layers_fx: Option<&crate::layers::Layers>,
        (mut h1, mut h2): (u64, u64), has_glyph: bool,
    ) -> Option<BackdropPrefixSig> {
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
        Some(BackdropPrefixSig { atlas_gen, hash: (h1, h2), ..header })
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
    fn resolve_backdrop_prefix_sig(&self, p0: &[Instance], p1: (u32, u32), p2: bool) -> (Option<BackdropPrefixSig>, Option<PrefixSigCache>);
    fn resolve_backdrop_prefix_sig_inner(&self, p0: &[Instance], p1: (u32, u32), p2: bool, p3: bool) -> (Option<BackdropPrefixSig>, Option<PrefixSigCache>, PrefixSigHit);
    fn finish_backdrop_prefix_sig(&self, p0: usize, p1: BackdropPrefixSig, p2: Option<&crate::layers::Layers>, p3: (u64, u64), p4: bool) -> Option<BackdropPrefixSig>;
    fn root_pass_clear_bits(&self, p0: &rune_gpu::TextureView, p1: &rune_gpu::LoadOp<rune_gpu::Color>, p2: &std::ops::Range<u32>, p3: bool) -> Option<[u64; 4]>;
    fn whole_pass_cached_blur_epoch(&self, p0: &rune_gpu::TextureView, p1: rune_gpu::TextureFormat, p2: &rune_gpu::LoadOp<rune_gpu::Color>, p3: &std::ops::Range<u32>, p4: bool) -> Option<u64>;
    fn record_backdrop_blur_read(&self, p0: &mut rune_gpu::CommandEncoder);
}

#[cfg(test)]
#[path = "prefix_tests.rs"]
mod prefix_tests;
