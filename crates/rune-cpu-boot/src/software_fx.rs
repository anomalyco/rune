//! Opt-in software layer-effect and transform helpers for GPU-less [`Scene`] rendering
//! (headless CI, microVMs, and conformance tests).
//!
//! Disabled by default so CPU-first desktop windows continue escalating blurred, masked,
//! drop-shadowed, and non-quarter-turned layers to the GPU via [`crate::NeedsGpu`].

#![forbid(unsafe_code)]

use rune_paint::{
    ColorFilter, Instance, LAYER_DROP_SHADOW_PARAM, LAYER_MASK_PARAM, LayerDropShadowDraw,
    LayerMaskDraw, LayerTransform, MAX_SPATIAL_NODES, PERSPECTIVE_W_EPS, PaintShader,
    RenderEffectChain, ShaderImage, SpatialNode, TileMode, blur_premul_f32, invert_affine_2x3,
    invert_homography_3x3, layer_blur_sigma,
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
    pub(crate) masks: &'a [LayerMaskDraw],
    pub(crate) drop_shadows: &'a [LayerDropShadowDraw],
    pub(crate) color_filters: &'a [LayerColorFilterDraw],
    pub(crate) render_effects: &'a [LayerRenderEffectDraw],
}

impl<'a> SoftwareFx<'a> {
    #[inline]
    pub(crate) fn mask_at(self, root_idx: u32) -> Option<&'a LayerMaskDraw> {
        self.masks.iter().find(|m| m.layer_instance == root_idx)
    }

    #[inline]
    pub(crate) fn drop_shadow_at(self, root_idx: u32) -> Option<&'a LayerDropShadowDraw> {
        self.drop_shadows.iter().find(|d| d.layer_instance == root_idx)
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

    pub(crate) fn state_hash(self) -> u64 {
        if !self.enabled {
            return 0;
        }
        let mut h = 0xcbf2_9ce4_8422_2325_u64 ^ 1;
        let mix = |h: &mut u64, v: u64| {
            *h ^= v;
            *h = h.wrapping_mul(0x0100_0000_01b3);
        };
        mix(&mut h, self.masks.len() as u64);
        for m in self.masks {
            mix(&mut h, u64::from(m.layer_instance));
            mix(&mut h, m.state_hash);
        }
        mix(&mut h, self.drop_shadows.len() as u64);
        for d in self.drop_shadows {
            mix(&mut h, u64::from(d.layer_instance));
            mix(&mut h, d.state_hash);
        }
        mix(&mut h, self.color_filters.len() as u64);
        let mut steps = Vec::new();
        for f in self.color_filters {
            mix(&mut h, u64::from(f.layer_instance));
            steps.clear();
            f.filter.flatten_into(&mut steps);
            mix(&mut h, steps.len() as u64);
            for st in &steps {
                match st {
                    rune_paint::ColorFilterStep::Matrix(m) => {
                        mix(&mut h, 1);
                        for v in m.as_slice() {
                            mix(&mut h, u64::from(v.to_bits()));
                        }
                    }
                    rune_paint::ColorFilterStep::Blend { color, mode } => {
                        mix(&mut h, 2 | (u64::from(mode.as_u8()) << 8));
                        for v in color {
                            mix(&mut h, u64::from(v.to_bits()));
                        }
                    }
                }
            }
        }
        mix(&mut h, self.render_effects.len() as u64);
        for e in self.render_effects {
            mix(&mut h, u64::from(e.layer_instance));
            mix(&mut h, e.state_hash);
            for v in e.box_rect {
                mix(&mut h, u64::from(v.to_bits()));
            }
        }
        if h == 0 { 1 } else { h }
    }
}

impl<'a> Scene<'a> {
    /// Enables full-fidelity CPU rendering for non-90° rotated, 2×3 affine, and 3×3 perspective
    /// layers, `LayerBlur`, `LayerMask` (with [`Self::layer_masks`]), `LayerDropShadow` (with
    /// [`Self::layer_drop_shadows`]), [`Self::layer_color_filters`], and
    /// [`Self::layer_render_effects`].
    ///
    /// Defaults to `false` so CPU-first desktop startup keeps escalating those layers to the GPU.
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

    #[inline]
    pub(crate) fn can_sw_layer_transform(&self, i: &Instance) -> bool {
        if !self.sw_fx.enabled
            || i.params[3] == 1.0
            || i.layer_blend() == rune_core::Blend::PlusLighter
            || i.layer_mips()
        {
            return false;
        }
        i.layer_transform().is_some_and(LayerTransform::is_finite)
    }

    #[inline]
    pub(crate) fn can_sw_layer_blur(&self, i: &Instance) -> bool {
        self.sw_fx.enabled
            && i.params[3] != 1.0
            && i.layer_blend() != rune_core::Blend::PlusLighter
    }

    #[inline]
    pub(crate) fn can_sw_layer_mask(&self, local_idx: usize, i: &Instance) -> bool {
        self.sw_fx.enabled
            && i.layer_blend() != rune_core::Blend::PlusLighter
            && self
                .root_index_offset
                .checked_add(local_idx as u32)
                .and_then(|r| self.sw_fx.mask_at(r))
                .is_some()
    }

    #[inline]
    pub(crate) fn can_sw_layer_drop_shadow(&self, local_idx: usize, i: &Instance) -> bool {
        self.sw_fx.enabled
            && i.layer_blend() != rune_core::Blend::PlusLighter
            && self
                .root_index_offset
                .checked_add(local_idx as u32)
                .and_then(|r| self.sw_fx.drop_shadow_at(r))
                .is_some()
    }

    #[inline]
    pub(crate) fn can_sw_layer_render_effect(&self, local_idx: usize, i: &Instance) -> bool {
        self.sw_fx.enabled
            && i.layer_blend() != rune_core::Blend::PlusLighter
            && self
                .root_index_offset
                .checked_add(local_idx as u32)
                .and_then(|r| self.sw_fx.render_effect_at(r))
                .is_some()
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
    if !fx.enabled {
        return None;
    }
    let root_idx = root_offset.saturating_add(local_idx);
    let mut active = false;
    let mut pad = [0.0f32; 4];
    let sigma = layer_blur_sigma(i.params[2]);
    if sigma > 0.0 {
        let p = (3.0 * sigma).ceil();
        pad = [p, p, p, p];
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
    active.then_some(pad)
}

/// Pre-inverted [`LayerTransform`] for fast per-pixel inverse mapping in `raster::turn`.
#[derive(Clone, Copy)]
pub(crate) enum InverseTransform {
    Rotate { cos: f32, sin: f32, pivot: [f32; 2] },
    Affine([f32; 6]),
    Perspective([f64; 9]),
}

impl InverseTransform {
    pub(crate) fn from_layer(xf: LayerTransform) -> Option<Self> {
        match xf {
            LayerTransform::Rotate { angle, pivot } => {
                if !angle.is_finite() || !pivot[0].is_finite() || !pivot[1].is_finite() {
                    return None;
                }
                let (sin, cos) = angle.sin_cos();
                Some(Self::Rotate { cos, sin, pivot })
            }
            LayerTransform::Affine(m) => invert_affine_2x3(m).map(Self::Affine),
            LayerTransform::Perspective(h) => invert_homography_3x3(h).map(Self::Perspective),
        }
    }

    #[inline]
    pub(crate) fn map(self, [qx, qy]: [f32; 2]) -> Option<[f32; 2]> {
        match self {
            Self::Rotate { cos, sin, pivot } => {
                let dx = qx - pivot[0];
                let dy = qy - pivot[1];
                let x = pivot[0] + cos * dx + sin * dy;
                let y = pivot[1] + cos * dy - sin * dx;
                (x.is_finite() && y.is_finite()).then_some([x, y])
            }
            Self::Affine([a, b, c, d, tx, ty]) => {
                let x = a * qx + b * qy + tx;
                let y = c * qx + d * qy + ty;
                (x.is_finite() && y.is_finite()).then_some([x, y])
            }
            Self::Perspective(inv) => {
                let (x, y) = (f64::from(qx), f64::from(qy));
                let inv_w = inv[6] * x + inv[7] * y + inv[8];
                if !inv_w.is_finite() || inv_w <= PERSPECTIVE_W_EPS {
                    return None;
                }
                let ux = ((inv[0] * x + inv[1] * y + inv[2]) / inv_w) as f32;
                let uy = ((inv[3] * x + inv[4] * y + inv[5]) / inv_w) as f32;
                (ux.is_finite() && uy.is_finite()).then_some([ux, uy])
            }
        }
    }
}

fn bgra_to_rgba_f32(px: &[u8], count: usize) -> Vec<[f32; 4]> {
    let inv = 1.0 / 255.0;
    px[..count * 4]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| [p[2] as f32 * inv, p[1] as f32 * inv, p[0] as f32 * inv, p[3] as f32 * inv])
        .collect()
}

fn write_rgba_f32_to_bgra(src: &[[f32; 4]], dst: &mut [u8]) {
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
    let src = bgra_to_rgba_f32(px, count);
    let out = blur_premul_f32(&src, [width, height], sigma_x, sigma_y, tile);
    write_rgba_f32_to_bgra(&out, &mut px[..count * 4]);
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
    let mut buf = bgra_to_rgba_f32(px, count);
    chain.apply_premul_f32(&mut buf, width, height, true);
    write_rgba_f32_to_bgra(&buf, &mut px[..count * 4]);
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

fn sample_alpha_decal(buf: &[[f32; 4]], w: u32, h: u32, x: f32, y: f32) -> f32 {
    let lx = x - 0.5;
    let ly = y - 0.5;
    let bx = lx.floor();
    let by = ly.floor();
    let (fx, fy) = (lx - bx, ly - by);
    let (x0, y0) = (bx as i32, by as i32);
    let at = |ix: i32, iy: i32| -> f32 {
        if ix < 0 || iy < 0 || ix >= w as i32 || iy >= h as i32 {
            0.0
        } else {
            buf[iy as usize * w as usize + ix as usize][3]
        }
    };
    let top = at(x0, y0) * (1.0 - fx) + at(x0.saturating_add(1), y0) * fx;
    let bot = at(x0, y0.saturating_add(1)) * (1.0 - fx) + at(x0.saturating_add(1), y0.saturating_add(1)) * fx;
    (top * (1.0 - fy) + bot * fy).clamp(0.0, 1.0)
}

fn apply_drop_shadows_bgra(px: &mut [u8], w: u32, h: u32, ds: &LayerDropShadowDraw) {
    let Some(count) = (w as usize).checked_mul(h as usize) else { return };
    if w == 0 || h == 0 || px.len() < count.saturating_mul(4) {
        return;
    }
    let src = bgra_to_rgba_f32(px, count);
    let mut acc = vec![[0.0f32; 4]; count];
    for entry in ds.entries() {
        let blurred = if entry.sigma_px > 1e-4 {
            blur_premul_f32(&src, [w, h], entry.sigma_px, entry.sigma_px, TileMode::Decal)
        } else {
            src.clone()
        };
        let col = entry.color.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
        for y in 0..h {
            let sy = y as f32 + 0.5 - entry.offset_px[1];
            let row = y as usize * w as usize;
            for x in 0..w {
                let sx = x as f32 + 0.5 - entry.offset_px[0];
                let a = sample_alpha_decal(&blurred, w, h, sx, sy);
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
    for (d, s) in acc.iter_mut().zip(src.iter()) {
        let inv = 1.0 - s[3].clamp(0.0, 1.0);
        *d = std::array::from_fn(|k| (s[k] + d[k] * inv).clamp(0.0, 1.0));
    }
    write_rgba_f32_to_bgra(&acc, &mut px[..count * 4]);
}

/// Applies all active software layer effects to a prerendered upright `BGRA8` layer buffer.
pub(crate) fn apply_layer_fx(scene: &Scene<'_>, begin_idx: u32, target: [i32; 4], px: &mut [u8]) {
    let w = (target[2] - target[0]).max(0) as u32;
    let h = (target[3] - target[1]).max(0) as u32;
    if w == 0 || h == 0 {
        return;
    }
    let begin = &scene.instances[begin_idx as usize];
    let root_idx = scene.root_index_offset.saturating_add(begin_idx);
    let sigma = layer_blur_sigma(begin.params[2]);
    if sigma > 0.0 {
        blur_bgra_premul(px, w, h, sigma, sigma, TileMode::Decal);
    }
    if begin.params[3] == LAYER_DROP_SHADOW_PARAM
        && let Some(ds) = scene.sw_fx.drop_shadow_at(root_idx)
    {
        apply_drop_shadows_bgra(px, w, h, ds);
    }
    if let Some(draw) = scene.sw_fx.render_effect_at(root_idx) {
        let ox = scene.origin[0] + target[0] as f32;
        let oy = scene.origin[1] + target[1] as f32;
        let chain = draw.effect_for_target([ox, oy]);
        apply_render_effect_bgra(px, w, h, &chain);
    }
    if let Some(cf) = scene.sw_fx.color_filter_at(root_idx) {
        cf.apply_bgra_premul_u8(px);
    }
    if begin.params[3] == LAYER_MASK_PARAM
        && let Some(mask) = scene.sw_fx.mask_at(root_idx)
    {
        let ox = scene.origin[0] + target[0] as f32;
        let oy = scene.origin[1] + target[1] as f32;
        for y in 0..h {
            let py = oy + y as f32 + 0.5;
            let row = y as usize * w as usize * 4;
            for x in 0..w {
                let at = row + x as usize * 4;
                let a = mask.eval_alpha([ox + x as f32 + 0.5, py]);
                if a >= 1.0 {
                    continue;
                }
                for ch in &mut px[at..at + 4] {
                    *ch = (*ch as f32 * a).round() as u8;
                }
            }
        }
    }
}

#[inline]
pub(crate) fn spatial_node_at(nodes: &[SpatialNode], sid: u16) -> SpatialNode {
    let idx = usize::from(sid);
    if idx == 0 || idx >= MAX_SPATIAL_NODES {
        SpatialNode::IDENTITY
    } else {
        nodes.get(idx).copied().unwrap_or(SpatialNode::IDENTITY)
    }
}

/// Clones `nodes` (up to [`MAX_SPATIAL_NODES`]) with each finite closed `clip` edge
/// (`|edge| < 1e6`, matching `Instance::translate`) shifted by `d` for target-local prerenders
/// (`Scene::part_at`). Slot `0` stays unchanged (`NO_CLIP`).
pub(crate) fn shift_spatial_nodes_clips(nodes: &[SpatialNode], d: [f32; 2]) -> Vec<SpatialNode> {
    const OPEN_EDGE: f32 = 1e6;
    let len = nodes.len().min(MAX_SPATIAL_NODES);
    let mut out = nodes[..len].to_vec();
    for node in out.iter_mut().skip(1) {
        for (k, edge) in node.clip.iter_mut().enumerate() {
            let delta = d[k & 1];
            if delta != 0.0 && edge.is_finite() && edge.abs() < OPEN_EDGE {
                *edge += delta;
            }
        }
    }
    out
}

#[inline]
pub(crate) fn hash_spatial_nodes(nodes: &[SpatialNode]) -> u64 {
    let len = nodes.len().min(MAX_SPATIAL_NODES);
    if len <= 1 {
        return 0;
    }
    let mut h = 0xcbf2_9ce4_8422_2325_u64 ^ (len as u64);
    let mix = |h: &mut u64, w: u32| {
        *h ^= u64::from(w);
        *h = h.wrapping_mul(0x0100_0000_01b3);
    };
    for node in &nodes[1..len] {
        mix(&mut h, node.offset[0].to_bits());
        mix(&mut h, node.offset[1].to_bits());
        mix(&mut h, node.opacity.to_bits());
        mix(&mut h, node.meta);
        for c in node.clip {
            mix(&mut h, c.to_bits());
        }
        for f in node.fade {
            mix(&mut h, f);
        }
    }
    if h == 0 { 1 } else { h }
}
