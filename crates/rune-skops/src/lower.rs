//! Lowers a recorded [`Picture`] into a [`LoweredFrame`] of Rune 128-byte [`Instance`]s,
//! side tables, [`ImageAtlas`], and [`TextSystem`] glyph atlas.

pub(crate) mod geom;
mod draw;
mod image;

use std::collections::BTreeMap;

use rune_core::BlendMode;
use rune_cpu_boot::{
    CpuPainter, LayerColorFilterDraw, LayerRenderEffectDraw, NeedsGpu, Scene, Target,
};
use rune_image::pixels::{ImageAtlas, Pixels};
use rune_paint::{
    ColorFilter, Instance, LayerDropShadowDraw, LayerMaskDraw, LayerSpec, PaintShader,
    RenderEffectChain, ShaderSampling,
};
use rune_shape::{ClipOp, FillRule, Path};
use rune_text::{GlyphQuad, TextSystem};

use crate::conformance::RgbaBuffer;
use crate::matrix::{
    Matrix, RRect, intersect_ltrb, is_empty_ltrb, ltrb_to_xywh, snap_out_ltrb,
};
use crate::paint::{
    ImageData, ImageLattice, Paint, SaveLayerRec,
};
use crate::record::{CanvasOp, Picture};

/// Configuration for lowering a [`Picture`] into a [`LoweredFrame`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaybackOptions {
    /// Output surface size in device pixels.
    pub size: (u32, u32),
    /// Initial premultiplied RGBA clear colour in the active blend space.
    pub clear: [f32; 4],
    /// Blend in sRGB-encoded gamma space (matches `OFFSCREEN_FORMAT` `Rgba8Unorm` and Skia's
    /// default non-linear 8-bit sRGB surface).
    pub srgb_blend: bool,
    /// Enable TPDF dithering on 8-bit targets (off by default for deterministic conformance).
    pub dither: bool,
    /// Initial canvas-to-device transform matrix.
    pub initial_matrix: Matrix,
    /// Maximum nested `drawPicture` recursion depth.
    pub max_picture_depth: usize,
}

impl PlaybackOptions {
    /// Creates default playback options for a `width × height` transparent sRGB target.
    #[inline]
    pub const fn new(width: u32, height: u32) -> Self {
        Self {
            size: (width, height),
            clear: [0.0; 4],
            srgb_blend: true,
            dither: false,
            initial_matrix: Matrix::IDENTITY,
            max_picture_depth: 32,
        }
    }

    #[inline]
    pub const fn with_clear(mut self, clear: [f32; 4]) -> Self {
        self.clear = clear;
        self
    }

    #[inline]
    pub const fn with_srgb_blend(mut self, srgb_blend: bool) -> Self {
        self.srgb_blend = srgb_blend;
        self
    }

    #[inline]
    pub const fn with_dither(mut self, dither: bool) -> Self {
        self.dither = dither;
        self
    }

    #[inline]
    pub const fn with_initial_matrix(mut self, matrix: Matrix) -> Self {
        self.initial_matrix = matrix;
        self
    }
}

/// Lowered Rune draw stream and side tables ready for CPU or GPU playback.
pub struct LoweredFrame {
    pub width: u32,
    pub height: u32,
    pub clear: [f32; 4],
    pub srgb_blend: bool,
    pub dither: bool,
    pub instances: Vec<Instance>,
    pub layer_color_filters: Vec<LayerColorFilterDraw>,
    pub layer_render_effects: Vec<LayerRenderEffectDraw>,
    pub layer_drop_shadows: Vec<LayerDropShadowDraw>,
    pub layer_masks: Vec<LayerMaskDraw>,
    pub images: ImageAtlas,
    pub text: TextSystem,
    /// Count of each lowered [`CanvasOp::kind_name`] (including nested `drawPicture` ops).
    pub op_counts: BTreeMap<&'static str, usize>,
}

impl LoweredFrame {
    /// Rasterizes this frame on the CPU using `rune-cpu-boot` with `software_effects(true)`.
    ///
    /// Returns a tightly packed premultiplied RGBA8 [`RgbaBuffer`].
    pub fn render_cpu(&mut self) -> Result<RgbaBuffer, NeedsGpu> {
        if self.width == 0 || self.height == 0 {
            return Ok(RgbaBuffer { width: self.width, height: self.height, pixels: Vec::new() });
        }
        let mut painter = CpuPainter::new(1);
        let _report = painter.fill_masks(&mut self.text.atlas);
        let scene = Scene::new(
            &self.instances,
            &self.text.atlas,
            &self.images,
            (self.width, self.height),
            self.clear,
        )
        .srgb_blend(self.srgb_blend)
        .dither(self.dither)
        .software_effects(true)
        .layer_masks(&self.layer_masks)
        .layer_drop_shadows(&self.layer_drop_shadows)
        .layer_color_filters(&self.layer_color_filters)
        .layer_render_effects(&self.layer_render_effects);
        let mut bgra = vec![0u8; (self.width as usize) * (self.height as usize) * 4];
        painter.paint(&scene, &mut Target::new(&mut bgra, self.width, self.height))?;
        Ok(RgbaBuffer::from_bgra(self.width, self.height, bgra))
    }
}

/// Lowers `picture` into a [`LoweredFrame`] using `opts`.
pub fn lower(picture: &Picture, opts: &PlaybackOptions) -> LoweredFrame {
    let mut cx = LowerCx::new(opts);
    cx.play_picture(picture, 0);
    cx.restore_to(1);
    cx.frame
}

#[derive(Clone)]
struct ClipMask {
    contours: Vec<Vec<[f32; 2]>>,
    fill_rule: FillRule,
    op: ClipOp,
    anti_alias: bool,
}

#[derive(Clone)]
struct SaveEntry {
    ctm: Matrix,
    clip_rect: [f32; 4],
    clip_radii: Option<[f32; 4]>,
    clip_masks: Vec<ClipMask>,
    layer_close: Option<OpenLayer>,
}

#[derive(Clone)]
struct OpenLayer {
    has_inner_fx: bool,
    outer_ltrb: [f32; 4],
    post_masks: Vec<ClipMask>,
}

struct DrawWrap {
    outer_ltrb: [f32; 4],
    inner_clip: [f32; 4],
    inner_clip_radii: Option<[f32; 4]>,
    has_outer: bool,
    has_inner_fx: bool,
    apply_masks: bool,
}

struct LowerCx {
    frame: LoweredFrame,
    opts: PlaybackOptions,
    stack: Vec<SaveEntry>,
    /// Per-picture-scope cached straight-alpha `Pixels` handles.
    image_cache: Vec<Option<Pixels>>,
    glyph_scratch: Vec<GlyphQuad>,
}

impl LowerCx {
    fn new(opts: &PlaybackOptions) -> Self {
        let (w, h) = opts.size;
        let root = SaveEntry {
            ctm: opts.initial_matrix,
            clip_rect: [0.0, 0.0, w as f32, h as f32],
            clip_radii: None,
            clip_masks: Vec::new(),
            layer_close: None,
        };
        let frame = LoweredFrame {
            width: w,
            height: h,
            clear: opts.clear,
            srgb_blend: opts.srgb_blend,
            dither: opts.dither,
            instances: Vec::new(),
            layer_color_filters: Vec::new(),
            layer_render_effects: Vec::new(),
            layer_drop_shadows: Vec::new(),
            layer_masks: Vec::new(),
            images: ImageAtlas::default(),
            text: TextSystem::default(),
            op_counts: BTreeMap::new(),
        };
        Self {
            frame,
            opts: *opts,
            stack: vec![root],
            image_cache: Vec::new(),
            glyph_scratch: Vec::new(),
        }
    }

    #[inline]
    fn state(&self) -> &SaveEntry {
        &self.stack[self.stack.len() - 1]
    }

    #[inline]
    fn state_mut(&mut self) -> &mut SaveEntry {
        let last = self.stack.len() - 1;
        &mut self.stack[last]
    }

    #[inline]
    fn viewport_ltrb(&self) -> [f32; 4] {
        [0.0, 0.0, self.frame.width as f32, self.frame.height as f32]
    }

    fn play_picture(&mut self, pic: &Picture, depth: usize) {
        if depth > self.opts.max_picture_depth {
            return;
        }
        let prev_cache = std::mem::replace(&mut self.image_cache, vec![None; pic.images.len()]);
        let base_depth = self.stack.len();
        for op in &pic.ops {
            *self.frame.op_counts.entry(op.kind_name()).or_insert(0) += 1;
            self.exec_op(op, &pic.images, depth, base_depth);
        }
        self.restore_to(base_depth);
        self.image_cache = prev_cache;
    }

    fn exec_op(&mut self, op: &CanvasOp, imgs: &[ImageData], depth: usize, base_depth: usize) {
        match op {
            CanvasOp::Save => {
                let mut next = self.state().clone();
                next.layer_close = None;
                self.stack.push(next);
            }
            CanvasOp::Restore => {
                if self.stack.len() > base_depth {
                    self.pop_save();
                }
            }
            CanvasOp::RestoreToCount(count) => {
                let target = base_depth + count.saturating_sub(1);
                self.restore_to(target.max(base_depth));
            }
            CanvasOp::SaveLayer(rec) => self.save_layer(rec),
            CanvasOp::Translate(dx, dy) => self.concat(Matrix::translate(*dx, *dy)),
            CanvasOp::Scale(sx, sy) => self.concat(Matrix::scale(*sx, *sy)),
            CanvasOp::Rotate { degrees, pivot } => {
                self.concat(Matrix::rotate_deg_about(*degrees, *pivot));
            }
            CanvasOp::Skew(kx, ky) => self.concat(Matrix::skew(*kx, *ky)),
            CanvasOp::Concat(m) => self.concat(*m),
            CanvasOp::Concat44(m44) => self.concat(Matrix::from_m44_row_major(*m44)),
            CanvasOp::SetMatrix(m) => {
                if m.is_finite() {
                    self.state_mut().ctm = self.opts.initial_matrix.pre_concat(*m);
                }
            }
            CanvasOp::ClipRect { rect, op, anti_alias } => self.clip_rect(*rect, *op, *anti_alias),
            CanvasOp::ClipRRect { rrect, op, anti_alias } => {
                self.clip_rrect(*rrect, *op, *anti_alias);
            }
            CanvasOp::ClipPath { path, fill_rule, op, anti_alias } => {
                self.clip_path(path, *fill_rule, *op, *anti_alias);
            }
            CanvasOp::DrawColor { color, blend_mode } => {
                let paint = Paint::fill(*color).with_blend_mode(*blend_mode);
                self.draw_device_fill(&paint, imgs);
            }
            CanvasOp::DrawPaint(paint) => self.draw_device_fill(paint, imgs),
            CanvasOp::DrawRect { rect, paint } => self.draw_rect(*rect, paint, imgs),
            CanvasOp::DrawRRect { rrect, paint } => self.draw_rrect(*rrect, paint, imgs),
            CanvasOp::DrawDRRect { outer, inner, paint } => {
                let s = self.state().ctm.approx_scale();
                let mut path = outer.to_path(s);
                path.subpaths.extend(inner.to_path(s).subpaths);
                self.draw_path(&path, FillRule::EvenOdd, paint, imgs);
            }
            CanvasOp::DrawOval { rect, paint } => {
                self.draw_rrect(RRect::from_oval(*rect), paint, imgs);
            }
            CanvasOp::DrawCircle { center, radius, paint } => {
                if radius.is_finite() && *radius > 0.0 {
                    let r = [center[0] - radius, center[1] - radius, center[0] + radius, center[1] + radius];
                    self.draw_rrect(RRect::from_rect_xy(r, *radius, *radius), paint, imgs);
                }
            }
            CanvasOp::DrawArc { oval, start_angle_deg, sweep_angle_deg, use_center, paint } => {
                let s = self.state().ctm.approx_scale();
                let path = geom::arc_to_path(*oval, *start_angle_deg, *sweep_angle_deg, *use_center, s);
                self.draw_path(&path, FillRule::NonZero, paint, imgs);
            }
            CanvasOp::DrawLine { p0, p1, paint } => self.draw_line(*p0, *p1, paint, imgs),
            CanvasOp::DrawPoints { mode, points, paint } => {
                self.draw_points(*mode, points, paint, imgs);
            }
            CanvasOp::DrawPath { path, fill_rule, paint } => {
                self.draw_path(path, *fill_rule, paint, imgs);
            }
            CanvasOp::DrawVertices { vertices, blend_mode, paint } => {
                self.draw_vertices(vertices, *blend_mode, paint);
            }
            CanvasOp::DrawImage { image, left, top, sampling, paint } => {
                if let Some(img) = imgs.get(image.0 as usize) {
                    let dst = [*left, *top, *left + img.width as f32, *top + img.height as f32];
                    self.draw_image_rect(*image, None, dst, *sampling, paint.as_deref(), imgs);
                }
            }
            CanvasOp::DrawImageRect { image, src, dst, sampling, paint } => {
                self.draw_image_rect(*image, *src, *dst, *sampling, paint.as_deref(), imgs);
            }
            CanvasOp::DrawImageNine { image, center, dst, sampling, paint } => {
                let lattice = ImageLattice::from_nine_patch(*center);
                self.draw_image_lattice(*image, &lattice, *dst, *sampling, paint.as_deref(), imgs);
            }
            CanvasOp::DrawImageLattice { image, lattice, dst, sampling, paint } => {
                self.draw_image_lattice(*image, lattice, *dst, *sampling, paint.as_deref(), imgs);
            }
            CanvasOp::DrawTextBlob { blob, origin, paint } => {
                self.draw_text_blob(blob, *origin, paint, imgs);
            }
            CanvasOp::DrawPicture { picture, matrix, paint } => {
                let mut saved = self.state().clone();
                saved.layer_close = None;
                self.stack.push(saved);
                if let Some(m) = matrix {
                    self.concat(*m);
                }
                if let Some(p) = paint {
                    let bounds = (!is_empty_ltrb(picture.cull_rect)).then_some(picture.cull_rect);
                    self.save_layer(&SaveLayerRec::from_paint(bounds, p));
                    self.play_picture(picture, depth + 1);
                    self.pop_save();
                } else {
                    self.play_picture(picture, depth + 1);
                }
                self.pop_save();
            }
            CanvasOp::DrawShadow(rec) => self.draw_shadow(rec, imgs),
        }
    }

    #[inline]
    fn concat(&mut self, m: Matrix) {
        if m.is_finite() {
            let cur = self.state().ctm;
            self.state_mut().ctm = cur.pre_concat(m);
        }
    }

    fn restore_to(&mut self, target: usize) {
        while self.stack.len() > target {
            self.pop_save();
        }
    }

    fn pop_save(&mut self) {
        let Some(entry) = self.stack.pop() else { return };
        if let Some(open) = entry.layer_close {
            if open.has_inner_fx {
                self.frame.instances.push(Instance::end_layer());
            }
            self.emit_clip_masks(&open.post_masks, open.outer_ltrb);
            self.frame.instances.push(Instance::end_layer());
        }
    }

    fn save_layer(&mut self, rec: &SaveLayerRec) {
        let cur = self.state().clone();
        let raw_bounds = rec
            .bounds
            .and_then(|b| cur.ctm.map_rect(b))
            .unwrap_or(cur.clip_rect);
        let effect = rec
            .render_effect
            .clone()
            .filter(|c| c.steps.iter().any(|s| !s.is_noop()) || c.clip_rect.is_some() || (c.alpha - 1.0).abs() > 1e-6);
        let cf = rec.color_filter.clone().filter(|f| !f.is_identity());
        let expanded = effect
            .as_ref()
            .map_or(raw_bounds, |e| e.output_bounds(raw_bounds));
        let clipped = intersect_ltrb(expanded, cur.clip_rect);
        let Some(px) = snap_out_ltrb(clipped, self.frame.width, self.frame.height) else {
            let mut next = cur;
            next.clip_rect = [0.0; 4];
            next.clip_radii = None;
            next.layer_close = None;
            self.stack.push(next);
            return;
        };
        let outer_ltrb = [px[0] as f32, px[1] as f32, px[2] as f32, px[3] as f32];
        let outer_xywh = ltrb_to_xywh(outer_ltrb);
        let has_fx = effect.is_some() || cf.is_some();
        let post_masks = if has_fx { cur.clip_masks.clone() } else { Vec::new() };
        let has_inner_fx = has_fx && !post_masks.is_empty();

        let alpha = if rec.alpha.is_finite() { rec.alpha.clamp(0.0, 1.0) } else { 0.0 };
        let mut begin = Instance::begin_layer(
            outer_xywh,
            cur.clip_rect,
            LayerSpec { opacity: alpha, ..LayerSpec::default() },
        )
        .with_blend_mode(rec.blend_mode)
        .isolated();
        geom::apply_clip_radii(&mut begin, cur.clip_radii);
        let outer_idx = self.frame.instances.len() as u32;
        self.frame.instances.push(begin);

        let fx_idx = if has_inner_fx {
            let idx = self.frame.instances.len() as u32;
            self.frame.instances.push(
                Instance::begin_layer(outer_xywh, outer_ltrb, LayerSpec::default()).isolated(),
            );
            idx
        } else {
            outer_idx
        };
        if let Some(chain) = effect
            && let Some(draw) = LayerRenderEffectDraw::new(fx_idx, outer_xywh, chain)
        {
            self.frame.layer_render_effects.push(draw);
        }
        if let Some(filter) = cf {
            self.frame.layer_color_filters.push(LayerColorFilterDraw {
                layer_instance: fx_idx,
                filter,
            });
        }

        let mut next = cur;
        next.clip_rect = if has_fx { outer_ltrb } else { intersect_ltrb(raw_bounds, next.clip_rect) };
        next.clip_radii = None;
        if has_inner_fx {
            next.clip_masks.clear();
        }
        next.layer_close = Some(OpenLayer { has_inner_fx, outer_ltrb, post_masks });
        self.stack.push(next);
    }

    fn promote_clip_radii(&mut self) {
        let Some(radii) = self.state_mut().clip_radii.take() else { return };
        let rect = self.state().clip_rect;
        if is_empty_ltrb(rect) {
            return;
        }
        let path = RRect::from_rect_circular(rect, radii).to_path(1.0);
        let contours = geom::fill_contours(&geom::transform_subpaths(&path, Matrix::IDENTITY));
        if !contours.is_empty() {
            self.state_mut().clip_masks.push(ClipMask {
                contours,
                fill_rule: FillRule::NonZero,
                op: ClipOp::Intersect,
                anti_alias: true,
            });
        }
    }

    fn clip_rect(&mut self, rect: [f32; 4], op: ClipOp, anti_alias: bool) {
        let ctm = self.state().ctm;
        if op == ClipOp::Intersect && ctm.is_scale_translate() {
            let Some(mapped) = ctm.map_rect(rect) else {
                self.state_mut().clip_rect = [0.0; 4];
                return;
            };
            self.promote_clip_radii();
            let cur = self.state().clip_rect;
            self.state_mut().clip_rect = intersect_ltrb(cur, mapped);
            return;
        }
        let path = geom::rect_to_path(rect);
        self.clip_path(&path, FillRule::NonZero, op, anti_alias);
    }

    fn clip_rrect(&mut self, rrect: RRect, op: ClipOp, anti_alias: bool) {
        let ctm = self.state().ctm;
        if op == ClipOp::Intersect && ctm.is_scale_translate() && anti_alias {
            let sx = ctm.0[0].abs();
            let sy = ctm.0[4].abs();
            if (sx - sy).abs() <= 1e-4
                && let Some(cr) = rrect.circular_radii()
                && let Some(mapped) = ctm.map_rect(rrect.rect)
            {
                let cur = self.state().clip_rect;
                let inside = mapped[0] >= cur[0]
                    && mapped[1] >= cur[1]
                    && mapped[2] <= cur[2]
                    && mapped[3] <= cur[3];
                if inside && self.state().clip_radii.is_none() {
                    let st = self.state_mut();
                    st.clip_rect = mapped;
                    st.clip_radii = Some(cr.map(|v| v * sx));
                    return;
                }
            }
        }
        let path = rrect.to_path(ctm.approx_scale());
        self.clip_path(&path, FillRule::NonZero, op, anti_alias);
    }

    fn clip_path(&mut self, path: &Path, fill_rule: FillRule, op: ClipOp, anti_alias: bool) {
        let ctm = self.state().ctm;
        let subpaths = geom::transform_subpaths(path, ctm);
        let contours = geom::fill_contours(&subpaths);
        if contours.is_empty() {
            if (op == ClipOp::Intersect && !fill_rule.is_inverse())
                || (op == ClipOp::Difference && fill_rule.is_inverse())
            {
                self.state_mut().clip_rect = [0.0; 4];
                self.state_mut().clip_radii = None;
            }
            return;
        }
        if op == ClipOp::Intersect
            && !fill_rule.is_inverse()
            && let Some(b) = geom::points_bounds(contours.iter().map(Vec::as_slice))
        {
            self.promote_clip_radii();
            let cur = self.state().clip_rect;
            self.state_mut().clip_rect = intersect_ltrb(cur, b);
        }
        self.state_mut().clip_masks.push(ClipMask { contours, fill_rule, op, anti_alias });
    }

    fn emit_clip_masks(&mut self, masks: &[ClipMask], outer_ltrb: [f32; 4]) {
        if masks.is_empty() || is_empty_ltrb(outer_ltrb) {
            return;
        }
        let xywh = ltrb_to_xywh(outer_ltrb);
        let inv_bounds = [
            outer_ltrb[0] - 2.0,
            outer_ltrb[1] - 2.0,
            outer_ltrb[2] + 2.0,
            outer_ltrb[3] + 2.0,
        ];
        for mask in masks {
            let rule = match mask.op {
                ClipOp::Difference => mask.fill_rule,
                ClipOp::Intersect => mask.fill_rule.inverted(),
            };
            self.frame.instances.push(
                Instance::begin_layer(xywh, outer_ltrb, LayerSpec::default())
                    .with_blend_mode(BlendMode::DstOut)
                    .isolated(),
            );
            geom::emit_filled_contours(
                &mut self.frame.instances,
                &mask.contours,
                rule,
                inv_bounds,
                mask.anti_alias,
                [1.0, 1.0, 1.0, 1.0],
                outer_ltrb,
                None,
            );
            self.frame.instances.push(Instance::end_layer());
        }
    }

    fn begin_draw_wrap(
        &mut self,
        dev_bounds: [f32; 4],
        blend_mode: BlendMode,
        opacity: f32,
        effect: Option<RenderEffectChain>,
        color_filter: Option<ColorFilter>,
        force_isolate: bool,
    ) -> Option<DrawWrap> {
        let clip_rect = self.state().clip_rect;
        let clip_radii = self.state().clip_radii;
        if is_empty_ltrb(clip_rect) {
            return None;
        }
        let has_fx = effect.is_some() || color_filter.is_some();
        let has_masks = !self.state().clip_masks.is_empty();
        let expanded = effect.as_ref().map_or(dev_bounds, |e| e.output_bounds(dev_bounds));
        let vis = intersect_ltrb(expanded, clip_rect);
        let px = snap_out_ltrb(vis, self.frame.width, self.frame.height)?;
        let outer_ltrb = [px[0] as f32, px[1] as f32, px[2] as f32, px[3] as f32];

        let needs_outer = force_isolate
            || has_fx
            || has_masks
            || blend_mode != BlendMode::Normal
            || opacity < 1.0 - 1e-5;
        if !needs_outer {
            return Some(DrawWrap {
                outer_ltrb,
                inner_clip: clip_rect,
                inner_clip_radii: clip_radii,
                has_outer: false,
                has_inner_fx: false,
                apply_masks: false,
            });
        }
        let outer_xywh = ltrb_to_xywh(outer_ltrb);
        let mut begin = Instance::begin_layer(
            outer_xywh,
            clip_rect,
            LayerSpec { opacity, ..LayerSpec::default() },
        )
        .with_blend_mode(blend_mode)
        .isolated();
        geom::apply_clip_radii(&mut begin, clip_radii);
        let outer_idx = self.frame.instances.len() as u32;
        self.frame.instances.push(begin);

        let has_inner_fx = has_fx && has_masks;
        let fx_idx = if has_inner_fx {
            let idx = self.frame.instances.len() as u32;
            self.frame.instances.push(
                Instance::begin_layer(outer_xywh, outer_ltrb, LayerSpec::default()).isolated(),
            );
            idx
        } else {
            outer_idx
        };
        if let Some(chain) = effect
            && let Some(draw) = LayerRenderEffectDraw::new(fx_idx, outer_xywh, chain)
        {
            self.frame.layer_render_effects.push(draw);
        }
        if let Some(filter) = color_filter {
            self.frame.layer_color_filters.push(LayerColorFilterDraw {
                layer_instance: fx_idx,
                filter,
            });
        }
        Some(DrawWrap {
            outer_ltrb,
            inner_clip: if has_fx { self.viewport_ltrb() } else { outer_ltrb },
            inner_clip_radii: None,
            has_outer: true,
            has_inner_fx,
            apply_masks: has_masks,
        })
    }

    fn end_draw_wrap(&mut self, wrap: DrawWrap) {
        if !wrap.has_outer {
            return;
        }
        if wrap.has_inner_fx {
            self.frame.instances.push(Instance::end_layer());
        }
        if wrap.apply_masks {
            let masks = self.state().clip_masks.clone();
            self.emit_clip_masks(&masks, wrap.outer_ltrb);
        }
        self.frame.instances.push(Instance::end_layer());
    }

    fn emit_shader_src_in(
        &mut self,
        shader: &PaintShader,
        paint: &Paint,
        bounds_ltrb: [f32; 4],
        imgs: &[ImageData],
    ) {
        let Some(px) = snap_out_ltrb(bounds_ltrb, self.frame.width, self.frame.height) else {
            return;
        };
        let ctm = self.state().ctm;
        let Some(pixels) = image::rasterize_shader_pixels(
            shader,
            ctm,
            paint.alpha(),
            paint.color_filter.as_ref(),
            px,
            imgs,
            self.frame.srgb_blend,
        ) else {
            return;
        };
        let dst = [px[0] as f32, px[1] as f32, px[2] as f32, px[3] as f32];
        self.frame.instances.push(
            Instance::begin_layer(ltrb_to_xywh(dst), dst, LayerSpec::default())
                .with_blend_mode(BlendMode::SrcIn)
                .isolated(),
        );
        image::emit_placed_pixels(
            &mut self.frame.instances,
            &mut self.frame.images,
            &pixels,
            None,
            dst,
            [0.0; 4],
            1.0,
            ShaderSampling::Nearest,
            dst,
            None,
        );
        self.frame.instances.push(Instance::end_layer());
    }

}
