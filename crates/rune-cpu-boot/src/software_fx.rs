//! Opt-in software layer-effect and transform helpers for GPU-less [`Scene`] rendering
//! (headless CI, microVMs, and conformance tests).
//!
//! Disabled by default so CPU-first desktop windows continue escalating blurred, masked,
//! drop-shadowed, and non-quarter-turned layers to the GPU via [`crate::NeedsGpu`].

#![forbid(unsafe_code)]

pub(crate) mod blend;
pub(crate) mod filters;
pub(crate) mod path;
mod transform;

use rune_core::BlendMode;
use rune_paint::{
    ColorFilter, ColorFilterStep, ElementShaderDraw, Instance, LAYER_DROP_SHADOW_PARAM,
    LAYER_MASK_PARAM, LAYER_MOTION_BLUR_PARAM, LAYER_RENDER_EFFECT_PARAM,
    LAYER_SCROLL_FADE_BLUR_PARAM, LAYER_SHADER_PARAM, LayerDropShadowDraw, LayerMaskDraw,
    LayerMotionBlurDraw, LayerScrollFadeBlurDraw, LayerTransform, PaintShader, RenderEffect,
    RenderEffectChain, ShaderImage, TileMode,
    blur_premul_f32, layer_blur_sigma,
};

pub use blend::{skia_blend_bgra_u8, skia_blend_premul_f32, skia_preserves_transparent_source};
pub use filters::{
    CpuShaderEval, CpuShaderSite, InstanceBlendDraw, LayerClipMaskDraw, LayerPaintShaderDraw,
};
pub use path::{PathFillRule, PathVerb, rasterize_hairline_mask, rasterize_path_mask};
pub(crate) use transform::{
    InverseTransform, hash_spatial_nodes, shift_spatial_nodes_clips, spatial_node_at,
};

use crate::Scene;

/// Maximum per-axis dimension for an offscreen software-FX / general-transform layer target.
pub(crate) const MAX_SW_FX_DIM: i32 = 8192;

/// Per-layer [`ColorFilter`] side-table entry attached to a `Kind::Layer` instance index.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerColorFilterDraw {
    /// Index of the `Kind::Layer` marker in the root `Scene::instances` slice.
    pub layer_instance: u32,
    /// Colour filter applied to the completed layer before compositing.
    pub filter: ColorFilter,
}

pub use rune_paint::LayerRenderEffectDraw;

/// Borrowed side-tables and opt-in flag for CPU software layer effects on [`Scene`].
#[derive(Clone, Copy, Default)]
pub(crate) struct SoftwareFx<'a> {
    pub(crate) enabled: bool,
    /// True only while prerendering the root of an offscreen `Blend::PlusLighter` layer.
    pub(crate) root_additive: bool,
    pub(crate) masks: &'a [LayerMaskDraw],
    pub(crate) drop_shadows: &'a [LayerDropShadowDraw],
    pub(crate) motion_blurs: &'a [LayerMotionBlurDraw],
    pub(crate) scroll_fade_blurs: &'a [LayerScrollFadeBlurDraw],
    pub(crate) shaders: &'a [ElementShaderDraw],
    pub(crate) shader_eval: Option<&'a CpuShaderEval<'a>>,
    pub(crate) paint_shaders: &'a [LayerPaintShaderDraw<'a>],
    pub(crate) clip_masks: &'a [LayerClipMaskDraw<'a>],
    pub(crate) color_filters: &'a [LayerColorFilterDraw],
    pub(crate) render_effects: &'a [LayerRenderEffectDraw],
    pub(crate) instance_blends: &'a [InstanceBlendDraw],
}

#[inline]
fn mix_hash(h: &mut u64, v: u64) {
    *h ^= v;
    *h = h.wrapping_mul(0x0100_0000_01b3);
}

fn hash_color_filter(h: &mut u64, filter: &ColorFilter, steps: &mut Vec<ColorFilterStep>) {
    steps.clear();
    filter.flatten_into(steps);
    mix_hash(h, steps.len() as u64);
    for st in steps.iter() {
        match st {
            ColorFilterStep::Matrix(m) => {
                mix_hash(h, 1);
                for v in m.as_slice() {
                    mix_hash(h, u64::from(v.to_bits()));
                }
            }
            ColorFilterStep::Blend { color, mode } => {
                mix_hash(h, 2 | (u64::from(mode.as_u8()) << 8));
                for v in color {
                    mix_hash(h, u64::from(v.to_bits()));
                }
            }
        }
    }
}

impl<'a> SoftwareFx<'a> {
    /// Returns a copy suitable for a nested `Scene::part_at` (never inherits `root_additive`).
    #[inline]
    pub(crate) fn for_child_part(mut self) -> Self {
        self.root_additive = false;
        self
    }

    #[inline]
    pub(crate) fn mask_at(self, root_idx: u32) -> Option<&'a LayerMaskDraw> {
        self.masks.iter().find(|m| m.layer_instance == root_idx)
    }

    #[inline]
    pub(crate) fn drop_shadow_at(self, root_idx: u32) -> Option<&'a LayerDropShadowDraw> {
        self.drop_shadows.iter().find(|d| d.layer_instance == root_idx)
    }

    #[inline]
    pub(crate) fn motion_blur_at(self, root_idx: u32) -> Option<&'a LayerMotionBlurDraw> {
        self.motion_blurs.iter().find(|m| m.layer_instance == root_idx)
    }

    #[inline]
    pub(crate) fn scroll_fade_blur_at(self, root_idx: u32) -> Option<&'a LayerScrollFadeBlurDraw> {
        self.scroll_fade_blurs.iter().find(|s| s.layer_instance == root_idx)
    }

    #[inline]
    pub(crate) fn shader_at(self, root_idx: u32) -> Option<&'a ElementShaderDraw> {
        self.shaders.iter().find(|s| s.layer_instance == root_idx)
    }

    #[inline]
    pub(crate) fn paint_shader_at(self, root_idx: u32) -> Option<&'a LayerPaintShaderDraw<'a>> {
        self.paint_shaders.iter().find(|s| s.layer_instance == root_idx)
    }

    #[inline]
    pub(crate) fn clip_mask_at(self, root_idx: u32) -> Option<&'a LayerClipMaskDraw<'a>> {
        self.clip_masks.iter().find(|c| c.layer_instance == root_idx)
    }

    #[inline]
    pub(crate) fn color_filter_at(self, root_idx: u32) -> Option<&'a ColorFilter> {
        self.color_filters
            .iter()
            .find(|f| f.layer_instance == root_idx)
            .map(|f| &f.filter)
    }

    #[inline]
    pub(crate) fn render_effect_at(self, root_idx: u32) -> Option<&'a LayerRenderEffectDraw> {
        self.render_effects
            .iter()
            .find(|e| e.layer_instance == root_idx)
    }

    #[inline]
    pub(crate) fn color_filter_render_effect_at(
        self,
        root_idx: u32,
    ) -> Option<&'a LayerRenderEffectDraw> {
        self.render_effect_at(root_idx).filter(|d| is_color_filter_only(&d.effect))
    }

    #[inline]
    pub(crate) fn instance_blend_at(self, root_idx: u32) -> Option<BlendMode> {
        if !self.enabled || self.instance_blends.is_empty() {
            return None;
        }
        let mode = self
            .instance_blends
            .binary_search_by_key(&root_idx, |b| b.instance)
            .ok()
            .map(|i| self.instance_blends[i].mode)
            .or_else(|| self.instance_blends.iter().find(|b| b.instance == root_idx).map(|b| b.mode))?;
        (!mode.is_normal()).then_some(mode)
    }

    pub(crate) fn state_hash(self) -> u64 {
        if !self.enabled {
            if self.render_effects.is_empty() {
                return 0;
            }
            let mut h = 0xcbf2_9ce4_8422_2325_u64 ^ 2;
            mix_hash(&mut h, self.render_effects.len() as u64);
            for e in self.render_effects {
                mix_hash(&mut h, u64::from(e.layer_instance));
                mix_hash(&mut h, e.state_hash);
                for v in e.box_rect {
                    mix_hash(&mut h, u64::from(v.to_bits()));
                }
            }
            return if h == 0 { 2 } else { h };
        }
        let mut h = 0xcbf2_9ce4_8422_2325_u64 ^ 1;
        mix_hash(&mut h, u64::from(self.root_additive));
        mix_hash(&mut h, self.masks.len() as u64);
        for m in self.masks {
            mix_hash(&mut h, u64::from(m.layer_instance));
            mix_hash(&mut h, m.state_hash);
        }
        mix_hash(&mut h, self.drop_shadows.len() as u64);
        for d in self.drop_shadows {
            mix_hash(&mut h, u64::from(d.layer_instance));
            mix_hash(&mut h, d.state_hash);
        }
        mix_hash(&mut h, self.motion_blurs.len() as u64);
        for m in self.motion_blurs {
            mix_hash(&mut h, u64::from(m.layer_instance));
            mix_hash(&mut h, m.state_hash);
        }
        mix_hash(&mut h, self.scroll_fade_blurs.len() as u64);
        for s in self.scroll_fade_blurs {
            mix_hash(&mut h, u64::from(s.layer_instance));
            mix_hash(&mut h, s.state_hash);
        }
        mix_hash(&mut h, self.shaders.len() as u64);
        for s in self.shaders {
            mix_hash(&mut h, u64::from(s.layer_instance));
            mix_hash(&mut h, s.state_hash);
        }
        mix_hash(&mut h, self.shader_eval.map_or(0, |f| std::ptr::from_ref(f).addr() as u64));
        mix_hash(&mut h, self.paint_shaders.len() as u64);
        for p in self.paint_shaders {
            mix_hash(&mut h, u64::from(p.layer_instance) | (u64::from(p.blend.as_u8()) << 32));
            mix_hash(&mut h, p.state_hash);
        }
        mix_hash(&mut h, self.clip_masks.len() as u64);
        for c in self.clip_masks {
            mix_hash(&mut h, u64::from(c.layer_instance) | (u64::from(c.inverse) << 32));
            mix_hash(&mut h, (c.origin[0] as u32 as u64) | ((c.origin[1] as u32 as u64) << 32));
            mix_hash(&mut h, u64::from(c.width) | (u64::from(c.height) << 32));
            mix_hash(&mut h, c.state_hash);
        }
        mix_hash(&mut h, self.instance_blends.len() as u64);
        for b in self.instance_blends {
            mix_hash(&mut h, u64::from(b.instance) | (u64::from(b.mode.as_u8()) << 32));
        }
        let mut steps = Vec::new();
        mix_hash(&mut h, self.color_filters.len() as u64);
        for f in self.color_filters {
            mix_hash(&mut h, u64::from(f.layer_instance));
            hash_color_filter(&mut h, &f.filter, &mut steps);
        }
        mix_hash(&mut h, self.render_effects.len() as u64);
        for e in self.render_effects {
            mix_hash(&mut h, u64::from(e.layer_instance));
            mix_hash(&mut h, e.state_hash);
            for v in e.box_rect {
                mix_hash(&mut h, u64::from(v.to_bits()));
            }
        }
        if h == 0 { 1 } else { h }
    }
}

impl<'a> Scene<'a> {
    /// Enables full-fidelity CPU rendering for GPU-less environments:
    /// - linear-light `Bgra8UnormSrgb` blending (`srgb_blend(false)`),
    /// - Skia-exact translucent `Multiply`/`Darken`/`Lighten` and single-draw
    ///   [`Self::instance_blend_modes`],
    /// - non-90° rotated, 2×3 affine, and 3×3 perspective layers (including cached, `PlusLighter`,
    ///   `LayerFilter::{Nearest, Sharp}`, and `layer_mips` trilinear sampling),
    /// - nested `BackdropBlur` inside isolated or flat layers,
    /// - `LayerBlur`, `LayerMask` ([`Self::layer_masks`]), `LayerDropShadow`
    ///   ([`Self::layer_drop_shadows`]), `LayerMotionBlur` ([`Self::layer_motion_blurs`]),
    ///   `ScrollFadeBlur` ([`Self::layer_scroll_fade_blurs`]),
    /// - [`Self::layer_color_filters`], [`Self::layer_render_effects`],
    ///   [`Self::layer_paint_shaders`], [`Self::layer_clip_masks`], and custom `ElementShader`
    ///   layers via [`Self::cpu_shader_eval`],
    /// - `FontSmoothing::Slug` / `OUTLINE_MODE_SLUG` outline glyphs via analytic outline coverage
    ///   when an outline store is present.
    ///
    /// Defaults to `false` so CPU-first desktop startup keeps escalating those frames to the GPU
    /// via [`crate::NeedsGpu`].
    pub fn software_effects(mut self, on: bool) -> Self {
        self.sw_fx.enabled = on;
        self
    }

    /// Supplies linear-gradient alpha mask side-table records for [`Self::software_effects`].
    pub fn layer_masks(mut self, masks: &'a [LayerMaskDraw]) -> Self {
        self.sw_fx.masks = masks;
        self
    }

    /// Supplies alpha-cast drop shadow side-table records for [`Self::software_effects`].
    pub fn layer_drop_shadows(mut self, shadows: &'a [LayerDropShadowDraw]) -> Self {
        self.sw_fx.drop_shadows = shadows;
        self
    }

    /// Supplies shutter motion-blur side-table records for [`Self::software_effects`].
    pub fn layer_motion_blurs(mut self, blurs: &'a [LayerMotionBlurDraw]) -> Self {
        self.sw_fx.motion_blurs = blurs;
        self
    }

    /// Supplies progressive scroll-fade edge-blur side-table records for [`Self::software_effects`].
    pub fn layer_scroll_fade_blurs(mut self, blurs: &'a [LayerScrollFadeBlurDraw]) -> Self {
        self.sw_fx.scroll_fade_blurs = blurs;
        self
    }

    /// Supplies resolved `El::shader` descriptors passed to [`Self::cpu_shader_eval`].
    pub fn layer_shaders(mut self, shaders: &'a [ElementShaderDraw]) -> Self {
        self.sw_fx.shaders = shaders;
        self
    }

    /// Supplies a thread-safe CPU evaluator for `El::shader` / runtime-shader layers
    /// (`LAYER_SHADER_PARAM`) under [`Self::software_effects`].
    ///
    /// Without an evaluator (or a matching [`Self::layer_paint_shaders`] entry), `ElementShader`
    /// layers continue returning [`crate::NeedsGpu::ElementShader`] so `rune-cpu-boot` stays free
    /// of a WGSL/SkSL/AGSL compiler dependency.
    pub fn cpu_shader_eval(mut self, eval: &'a CpuShaderEval<'a>) -> Self {
        self.sw_fx.shader_eval = Some(eval);
        self
    }

    /// Supplies per-layer [`PaintShader`] passes for [`Self::software_effects`].
    pub fn layer_paint_shaders(mut self, shaders: &'a [LayerPaintShaderDraw<'a>]) -> Self {
        self.sw_fx.paint_shaders = shaders;
        self
    }

    /// Supplies per-layer alpha coverage clip masks (including inverse clip paths) for
    /// [`Self::software_effects`].
    pub fn layer_clip_masks(mut self, masks: &'a [LayerClipMaskDraw<'a>]) -> Self {
        self.sw_fx.clip_masks = masks;
        self
    }

    /// Supplies per-layer [`ColorFilter`] records for [`Self::software_effects`].
    pub fn layer_color_filters(mut self, filters: &'a [LayerColorFilterDraw]) -> Self {
        self.sw_fx.color_filters = filters;
        self
    }

    /// Supplies per-layer [`RenderEffectChain`] records for [`Self::software_effects`].
    pub fn layer_render_effects(mut self, effects: &'a [LayerRenderEffectDraw]) -> Self {
        self.sw_fx.render_effects = effects;
        self
    }

    /// Supplies per-instance [`BlendMode`] overrides for single draws under
    /// [`Self::software_effects`].
    pub fn instance_blend_modes(mut self, blends: &'a [InstanceBlendDraw]) -> Self {
        self.sw_fx.instance_blends = blends;
        self
    }

    /// Whether the target encodes `Bgra8UnormSrgb` with linear-light blending.
    #[inline]
    pub(crate) fn linear_target(&self) -> bool {
        !self.srgb_blend && self.sw_fx.enabled
    }

    /// Whether `mode` leaves destination pixels untouched for `[0, 0, 0, 0]` in this scene.
    #[inline]
    pub(crate) fn preserves_zero_src(&self, mode: BlendMode) -> bool {
        if self.sw_fx.enabled {
            skia_preserves_transparent_source(mode)
        } else {
            mode.preserves_transparent_source()
        }
    }

    #[inline]
    pub(crate) fn instance_blend_at(&self, local_idx: u32) -> Option<BlendMode> {
        if !self.sw_fx.enabled || self.sw_fx.instance_blends.is_empty() {
            return None;
        }
        let root_idx = self.root_index_offset.checked_add(local_idx)?;
        self.sw_fx.instance_blend_at(root_idx)
    }

    #[inline]
    fn root_idx_of(&self, local_idx: usize) -> Option<u32> {
        self.root_index_offset.checked_add(u32::try_from(local_idx).ok()?)
    }

    #[inline]
    pub(crate) fn can_sw_layer_transform(&self, i: &Instance) -> bool {
        self.sw_fx.enabled && i.layer_transform().is_some_and(LayerTransform::is_finite)
    }

    #[inline]
    pub(crate) fn can_sw_layer_blur(&self, _i: &Instance) -> bool {
        self.sw_fx.enabled
    }

    #[inline]
    pub(crate) fn can_sw_layer_mask(&self, local_idx: usize) -> bool {
        self.sw_fx.enabled
            && self.root_idx_of(local_idx).and_then(|r| self.sw_fx.mask_at(r)).is_some()
    }

    #[inline]
    pub(crate) fn can_sw_layer_drop_shadow(&self, local_idx: usize) -> bool {
        self.sw_fx.enabled
            && self.root_idx_of(local_idx).and_then(|r| self.sw_fx.drop_shadow_at(r)).is_some()
    }

    #[inline]
    pub(crate) fn can_sw_layer_motion_blur(&self, local_idx: usize) -> bool {
        self.sw_fx.enabled
            && self.root_idx_of(local_idx).and_then(|r| self.sw_fx.motion_blur_at(r)).is_some()
    }

    #[inline]
    pub(crate) fn can_sw_layer_scroll_fade_blur(&self, local_idx: usize) -> bool {
        self.sw_fx.enabled
            && self
                .root_idx_of(local_idx)
                .and_then(|r| self.sw_fx.scroll_fade_blur_at(r))
                .is_some()
    }

    #[inline]
    pub(crate) fn can_sw_layer_shader(&self, local_idx: usize) -> bool {
        if !self.sw_fx.enabled {
            return false;
        }
        self.sw_fx.shader_eval.is_some()
            || self.root_idx_of(local_idx).and_then(|r| self.sw_fx.paint_shader_at(r)).is_some()
    }

    #[inline]
    pub(crate) fn can_sw_layer_render_effect(&self, local_idx: usize) -> bool {
        let Some(draw) = self.root_idx_of(local_idx).and_then(|r| self.sw_fx.render_effect_at(r))
        else {
            return false;
        };
        self.sw_fx.enabled
            || (is_color_filter_only(&draw.effect)
                && self
                    .instances
                    .get(local_idx)
                    .is_some_and(|i| i.layer_blend() != rune_core::Blend::PlusLighter))
    }
}

/// Returns `true` when `chain` holds only per-pixel [`RenderEffect::ColorFilter`] steps (zero
/// outward reach), so default CPU-first scenes can evaluate it without escalating to the GPU or
/// enabling [`Scene::software_effects`].
#[inline]
pub(crate) fn is_color_filter_only(chain: &RenderEffectChain) -> bool {
    chain.steps.iter().all(step_is_color_filter_only)
}

fn step_is_color_filter_only(step: &RenderEffect) -> bool {
    match step {
        RenderEffect::ColorFilter(_) => true,
        RenderEffect::Compose { outer, inner } => {
            step_is_color_filter_only(outer) && step_is_color_filter_only(inner)
        }
        _ => false,
    }
}

/// Returns `Some([left, top, right, bottom])` padding when layer `i` requires offscreen
/// software-FX prerendering under `fx`.
pub(crate) fn layer_fx_pad(
    fx: SoftwareFx<'_>,
    root_offset: u32,
    local_idx: u32,
    i: &Instance,
) -> Option<[f32; 4]> {
    let root_idx = root_offset.saturating_add(local_idx);
    if !fx.enabled {
        return (i.params[3] == LAYER_RENDER_EFFECT_PARAM
            && fx.color_filter_render_effect_at(root_idx).is_some())
        .then_some([0.0; 4]);
    }
    let mut active = false;
    let mut pad = [0.0f32; 4];
    let sigma = layer_blur_sigma(i.params[2]);
    if sigma > 0.0 {
        let p = (3.0 * sigma).ceil();
        pad = [p, p, p, p];
        active = true;
    }
    if i.params[3] == LAYER_MOTION_BLUR_PARAM
        && let Some(mb) = fx.motion_blur_at(root_idx)
    {
        let (rx, ry) = (mb.reach_px[0].max(0.0).ceil(), mb.reach_px[1].max(0.0).ceil());
        pad[0] += rx;
        pad[1] += ry;
        pad[2] += rx;
        pad[3] += ry;
        active = true;
    }
    if i.params[3] == LAYER_SCROLL_FADE_BLUR_PARAM && fx.scroll_fade_blur_at(root_idx).is_some() {
        active = true;
    }
    if i.params[3] == LAYER_DROP_SHADOW_PARAM
        && let Some(ds) = fx.drop_shadow_at(root_idx)
    {
        for k in 0..4 {
            pad[k] += ds.reach_px[k].max(0.0);
        }
        active = true;
    }
    if let Some(draw) = fx.render_effect_at(root_idx) {
        for k in 0..4 {
            pad[k] += draw.reach_px[k].max(0.0);
        }
        active = true;
    }
    if fx.color_filter_at(root_idx).is_some_and(|f| !f.is_identity()) {
        active = true;
    }
    if i.params[3] == LAYER_MASK_PARAM && fx.mask_at(root_idx).is_some() {
        active = true;
    }
    if i.params[3] == LAYER_SHADER_PARAM && fx.shader_eval.is_some() {
        active = true;
    }
    if fx.paint_shader_at(root_idx).is_some() || fx.clip_mask_at(root_idx).is_some() {
        active = true;
    }
    active.then_some(pad)
}

fn bgra_to_rgba_f32(px: &[u8], count: usize, linear: bool) -> Vec<[f32; 4]> {
    if linear {
        return px[..count * 4]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&p| blend::decode_bgra_linear(p))
            .collect();
    }
    let inv = 1.0 / 255.0;
    px[..count * 4]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| [p[2] as f32 * inv, p[1] as f32 * inv, p[0] as f32 * inv, p[3] as f32 * inv])
        .collect()
}

fn write_rgba_f32_to_bgra(src: &[[f32; 4]], dst: &mut [u8], linear: bool) {
    if linear {
        for (d, &c) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.iter()) {
            *d = blend::encode_bgra_linear(c);
        }
        return;
    }
    let q = |v: f32| {
        let c = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
        (c * 255.0).round() as u8
    };
    for (d, c) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.iter()) {
        *d = [q(c[2]), q(c[1]), q(c[0]), q(c[3])];
    }
}

/// Applies an anisotropic premultiplied Gaussian blur in place on a `BGRA8` buffer.
pub fn blur_bgra_premul(
    px: &mut [u8],
    width: u32,
    height: u32,
    sigma_x: f32,
    sigma_y: f32,
    tile: TileMode,
) {
    let Some(count) = (width as usize).checked_mul(height as usize) else { return };
    if width == 0 || height == 0 || px.len() < count.saturating_mul(4) {
        return;
    }
    let src = bgra_to_rgba_f32(px, count, false);
    let out = blur_premul_f32(&src, [width, height], sigma_x, sigma_y, tile);
    write_rgba_f32_to_bgra(&out, &mut px[..count * 4], false);
}

/// Applies a [`ColorFilter`] in place on a premultiplied sRGB `BGRA8` buffer.
#[inline]
pub fn apply_color_filter_bgra(px: &mut [u8], filter: &ColorFilter) {
    filter.apply_bgra_premul_u8(px);
}

/// Applies a composable [`RenderEffectChain`] in place on a premultiplied sRGB `BGRA8` buffer.
pub fn apply_render_effect_bgra(
    px: &mut [u8],
    width: u32,
    height: u32,
    chain: &RenderEffectChain,
) {
    let Some(count) = (width as usize).checked_mul(height as usize) else { return };
    if width == 0 || height == 0 || px.len() < count.saturating_mul(4) {
        return;
    }
    let mut buf = bgra_to_rgba_f32(px, count, false);
    chain.apply_premul_f32(&mut buf, width, height, true);
    write_rgba_f32_to_bgra(&buf, &mut px[..count * 4], false);
}

/// Rasterizes a [`PaintShader`] into a tightly packed premultiplied sRGB `BGRA8` buffer.
pub fn rasterize_paint_shader_bgra(
    shader: &PaintShader,
    width: u32,
    height: u32,
    origin: [f32; 2],
    images: &[ShaderImage<'_>],
    out: &mut [u8],
) {
    let Some(need) = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4))
    else {
        return;
    };
    if out.len() < need {
        return;
    }
    shader.rasterize_rgba_premul(width, height, origin, images, true, &mut out[..need]);
    for p in out[..need].as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
}

fn apply_drop_shadows_f32(buf: &mut Vec<[f32; 4]>, w: u32, h: u32, ds: &LayerDropShadowDraw) {
    let count = w as usize * h as usize;
    let mut acc = vec![[0.0f32; 4]; count];
    for entry in ds.entries() {
        let blurred = if entry.sigma_px > 1e-4 {
            blur_premul_f32(buf, [w, h], entry.sigma_px, entry.sigma_px, TileMode::Decal)
        } else {
            buf.clone()
        };
        let col = entry.color.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
        for y in 0..h {
            let sy = y as f32 + 0.5 - entry.offset_px[1];
            let row = y as usize * w as usize;
            for x in 0..w {
                let sx = x as f32 + 0.5 - entry.offset_px[0];
                let a = filters::sample_rgba_decal(&blurred, w, h, [sx, sy])[3].clamp(0.0, 1.0);
                if a <= 0.0 {
                    continue;
                }
                let sh = col.map(|v| v * a);
                let d = &mut acc[row + x as usize];
                let inv = 1.0 - sh[3];
                *d = std::array::from_fn(|k| (sh[k] + d[k] * inv).clamp(0.0, 1.0));
            }
        }
    }
    for (d, s) in acc.iter_mut().zip(buf.iter()) {
        let inv = 1.0 - s[3].clamp(0.0, 1.0);
        *d = std::array::from_fn(|k| (s[k] + d[k] * inv).clamp(0.0, 1.0));
    }
    *buf = acc;
}

/// Applies all active software layer effects to a prerendered upright `BGRA8` layer buffer.
pub(crate) fn apply_layer_fx(scene: &Scene<'_>, begin_idx: u32, target: [i32; 4], px: &mut [u8]) {
    let w = (target[2] - target[0]).max(0) as u32;
    let h = (target[3] - target[1]).max(0) as u32;
    let Some(count) = (w as usize).checked_mul(h as usize) else { return };
    if count == 0 || px.len() < count.saturating_mul(4) {
        return;
    }
    let begin = &scene.instances[begin_idx as usize];
    let root_idx = scene.root_index_offset.saturating_add(begin_idx);
    let origin = [scene.origin[0] + target[0] as f32, scene.origin[1] + target[1] as f32];
    let linear = scene.linear_target();

    if begin.params[3] == LAYER_SHADER_PARAM
        && let Some(eval) = scene.sw_fx.shader_eval
    {
        let src = px[..count * 4].to_vec();
        let site = CpuShaderSite {
            layer_instance: root_idx,
            draw: scene.sw_fx.shader_at(root_idx),
            origin,
            width: w,
            height: h,
            srgb_blend: !linear,
            src_bgra: &src,
        };
        eval(&site, &mut px[..count * 4]);
    }

    let sigma = layer_blur_sigma(begin.params[2]);
    let ps = scene.sw_fx.paint_shader_at(root_idx);
    let mb = (begin.params[3] == LAYER_MOTION_BLUR_PARAM)
        .then(|| scene.sw_fx.motion_blur_at(root_idx))
        .flatten();
    let sfb = (begin.params[3] == LAYER_SCROLL_FADE_BLUR_PARAM)
        .then(|| scene.sw_fx.scroll_fade_blur_at(root_idx))
        .flatten();
    let ds = (begin.params[3] == LAYER_DROP_SHADOW_PARAM)
        .then(|| scene.sw_fx.drop_shadow_at(root_idx))
        .flatten();
    let chain = scene.sw_fx.render_effect_at(root_idx);
    let cf = scene.sw_fx.color_filter_at(root_idx).filter(|f| !f.is_identity());
    let mask = (begin.params[3] == LAYER_MASK_PARAM)
        .then(|| scene.sw_fx.mask_at(root_idx))
        .flatten();
    let clip_mask = scene.sw_fx.clip_mask_at(root_idx);

    if sigma <= 0.0
        && ps.is_none()
        && mb.is_none()
        && sfb.is_none()
        && ds.is_none()
        && chain.is_none()
        && cf.is_none()
        && mask.is_none()
        && clip_mask.is_none()
    {
        return;
    }

    let mut buf = bgra_to_rgba_f32(px, count, linear);
    if let Some(ps) = ps {
        filters::apply_paint_shader_f32(&mut buf, w, h, origin, !linear, ps);
    }
    if sigma > 0.0 {
        buf = blur_premul_f32(&buf, [w, h], sigma, sigma, TileMode::Decal);
    }
    if let Some(mb) = mb {
        filters::apply_motion_blur_f32(&mut buf, w, h, origin, mb);
    }
    if let Some(sfb) = sfb {
        filters::apply_scroll_fade_blur_f32(&mut buf, w, h, origin, sfb);
    }
    if let Some(ds) = ds {
        apply_drop_shadows_f32(&mut buf, w, h, ds);
    }
    if let Some(draw) = chain {
        let shifted = draw.effect_for_target(origin);
        shifted.apply_premul_f32(&mut buf, w, h, !linear);
    }
    if let Some(cf) = cf {
        for p in &mut buf {
            *p = cf.apply_premul(*p, !linear);
        }
    }
    if let Some(mask) = mask {
        for y in 0..h {
            let py = origin[1] + y as f32 + 0.5;
            let row = y as usize * w as usize;
            for x in 0..w {
                let a = mask.eval_alpha([origin[0] + x as f32 + 0.5, py]);
                if a < 1.0 {
                    buf[row + x as usize] = buf[row + x as usize].map(|v| v * a.max(0.0));
                }
            }
        }
    }
    if let Some(cm) = clip_mask {
        filters::apply_clip_mask_f32(&mut buf, w, h, origin, cm);
    }
    write_rgba_f32_to_bgra(&buf, &mut px[..count * 4], linear);
}
