//! `SkPaint`-shaped paint model, layer descriptors, images, nine-patch lattices, vertex meshes,
//! shaped glyph runs ([`TextBlob`]), and shadow parameters.

use std::sync::Arc;

use rune_core::{BlendMode, Color};
use rune_paint::{
    BlurStyle, ColorFilter, PaintShader, RenderEffect, RenderEffectChain, ShaderImage,
    ShaderSampling, TileMode, premul_to_straight_rgba,
};
use rune_shape::{DEFAULT_MITER_LIMIT, LineCap, LineJoin, Path, StrokeStyle};
use rune_text::{ExternalGlyph, ExternalGlyphRun, FontBlob};

/// Whether a [`Paint`] fills, strokes, or both fills and strokes geometry (matching `SkPaint::Style`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PaintStyle {
    #[default]
    Fill,
    Stroke,
    StrokeAndFill,
}

/// Colour-space tag for [`Paint::color`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ColorSpace {
    /// Standard sRGB (default; [`Color`] stores linear sRGB components and encodes on demand).
    #[default]
    Srgb,
    /// Linear sRGB.
    LinearSrgb,
}

/// Mask filter attached to a [`Paint`] (matching `SkMaskFilter::MakeBlur`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MaskFilter {
    /// Gaussian blur mask filter in local canvas units.
    Blur { style: BlurStyle, sigma: f32 },
}

impl MaskFilter {
    /// Creates a Gaussian blur mask filter with `style` and standard deviation `sigma`.
    #[inline]
    pub const fn blur(style: BlurStyle, sigma: f32) -> Self {
        Self::Blur { style, sigma }
    }
}

/// Path effect attached to a [`Paint`] (matching `SkDashPathEffect`).
#[derive(Clone, Debug, PartialEq)]
pub enum PathEffect {
    /// Alternating on/off dash intervals and starting phase offset in local units.
    Dash { intervals: Vec<f32>, phase: f32 },
}

impl PathEffect {
    /// Creates a dash path effect.
    #[inline]
    pub fn dash(intervals: impl Into<Vec<f32>>, phase: f32) -> Self {
        Self::Dash { intervals: intervals.into(), phase }
    }
}

/// Paint state matching `SkPaint`.
#[derive(Clone, Debug, PartialEq)]
pub struct Paint {
    pub color: Color,
    pub color_space: ColorSpace,
    pub style: PaintStyle,
    /// Stroke width in local units; `0.0` draws a 1-device-pixel hairline (matching Skia).
    pub stroke_width: f32,
    pub stroke_cap: LineCap,
    pub stroke_join: LineJoin,
    pub stroke_miter: f32,
    pub anti_alias: bool,
    pub dither: bool,
    pub blend_mode: BlendMode,
    pub shader: Option<PaintShader>,
    pub color_filter: Option<ColorFilter>,
    pub mask_filter: Option<MaskFilter>,
    pub path_effect: Option<PathEffect>,
    pub image_filter: Option<RenderEffectChain>,
}

impl Default for Paint {
    fn default() -> Self {
        Self {
            color: Color::BLACK,
            color_space: ColorSpace::Srgb,
            style: PaintStyle::Fill,
            stroke_width: 0.0,
            stroke_cap: LineCap::Butt,
            stroke_join: LineJoin::Miter,
            stroke_miter: DEFAULT_MITER_LIMIT,
            anti_alias: true,
            dither: false,
            blend_mode: BlendMode::Normal,
            shader: None,
            color_filter: None,
            mask_filter: None,
            path_effect: None,
            image_filter: None,
        }
    }
}

impl Paint {
    /// Creates a default fill paint with `color`.
    #[inline]
    pub fn fill(color: Color) -> Self {
        Self { color, ..Self::default() }
    }

    /// Creates a stroke paint with `color` and `width` (`0.0` for hairline).
    #[inline]
    pub fn stroke(color: Color, width: f32) -> Self {
        Self { color, style: PaintStyle::Stroke, stroke_width: width, ..Self::default() }
    }

    /// Creates a 1-device-pixel hairline stroke paint.
    #[inline]
    pub fn hairline(color: Color) -> Self {
        Self::stroke(color, 0.0)
    }

    #[inline]
    pub fn with_color(mut self, color: Color) -> Self {
        self.color = color;
        self
    }

    #[inline]
    pub fn with_color_space(mut self, color_space: ColorSpace) -> Self {
        self.color_space = color_space;
        self
    }

    #[inline]
    pub fn with_style(mut self, style: PaintStyle) -> Self {
        self.style = style;
        self
    }

    #[inline]
    pub fn with_stroke_width(mut self, width: f32) -> Self {
        self.stroke_width = width;
        self
    }

    #[inline]
    pub fn with_stroke_cap(mut self, cap: LineCap) -> Self {
        self.stroke_cap = cap;
        self
    }

    #[inline]
    pub fn with_stroke_join(mut self, join: LineJoin) -> Self {
        self.stroke_join = join;
        self
    }

    #[inline]
    pub fn with_stroke_miter(mut self, miter: f32) -> Self {
        self.stroke_miter = miter;
        self
    }

    #[inline]
    pub fn with_anti_alias(mut self, aa: bool) -> Self {
        self.anti_alias = aa;
        self
    }

    #[inline]
    pub fn with_dither(mut self, dither: bool) -> Self {
        self.dither = dither;
        self
    }

    #[inline]
    pub fn with_blend_mode(mut self, mode: BlendMode) -> Self {
        self.blend_mode = mode;
        self
    }

    #[inline]
    pub fn with_shader(mut self, shader: PaintShader) -> Self {
        self.shader = Some(shader);
        self
    }

    #[inline]
    pub fn with_color_filter(mut self, filter: ColorFilter) -> Self {
        self.color_filter = Some(filter);
        self
    }

    #[inline]
    pub fn with_mask_filter(mut self, filter: MaskFilter) -> Self {
        self.mask_filter = Some(filter);
        self
    }

    #[inline]
    pub fn with_blur(mut self, style: BlurStyle, sigma: f32) -> Self {
        self.mask_filter = Some(MaskFilter::blur(style, sigma));
        self
    }

    #[inline]
    pub fn with_path_effect(mut self, effect: PathEffect) -> Self {
        self.path_effect = Some(effect);
        self
    }

    #[inline]
    pub fn with_image_filter(mut self, filter: RenderEffectChain) -> Self {
        self.image_filter = Some(filter);
        self
    }

    /// Returns `self.color` alpha sanitized to `0.0..=1.0`.
    #[inline]
    pub fn alpha(&self) -> f32 {
        if self.color.a.is_finite() { self.color.a.clamp(0.0, 1.0) } else { 0.0 }
    }

    /// Returns premultiplied RGBA in the active target blend space, applying `color_filter` when
    /// `apply_cf` is `true`.
    pub fn premul_color(&self, srgb_blend: bool, apply_cf: bool) -> [f32; 4] {
        let mut c = match (srgb_blend, self.color_space) {
            (true, _) => self.color.premul_srgb(1.0),
            (false, _) => self.color.premul(1.0),
        };
        if apply_cf && let Some(cf) = &self.color_filter {
            c = cf.apply_premul(c, srgb_blend);
        }
        c
    }

    /// Builds a [`StrokeStyle`] scaled to device pixels by `scale`.
    pub fn to_stroke_style(&self, scale: f32) -> StrokeStyle {
        let mut st = StrokeStyle::new()
            .with_cap(self.stroke_cap)
            .with_join(self.stroke_join)
            .with_miter_limit(self.stroke_miter)
            .with_hairline(!self.stroke_width.is_finite() || self.stroke_width <= 0.0);
        if let Some(PathEffect::Dash { intervals, phase }) = &self.path_effect
            && !intervals.is_empty()
        {
            let k = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
            let scaled: Vec<f32> = intervals.iter().map(|&v| (v * k).max(0.0)).collect();
            st = st.with_dash_array(scaled).with_dash_offset(phase * k);
        }
        st
    }

    /// Combines `mask_filter` and `image_filter` into a single device-space [`RenderEffectChain`].
    pub(crate) fn combined_effect_chain(&self, scale: f32) -> Option<RenderEffectChain> {
        let mut chain = RenderEffectChain::new();
        let mut any = false;
        if let Some(MaskFilter::Blur { style, sigma }) = self.mask_filter {
            let s = sigma * if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
            let eff = RenderEffect::blur_mask(style, s);
            if !eff.is_noop() {
                chain = chain.then(eff);
                any = true;
            }
        }
        if let Some(img_fx) = &self.image_filter {
            for step in &img_fx.steps {
                if !step.is_noop() {
                    chain = chain.then(step.clone());
                    any = true;
                }
            }
            if let Some(clip) = img_fx.clip_rect {
                chain = chain.clip(clip);
                any = true;
            }
            if (img_fx.alpha - 1.0).abs() > 1e-6 {
                chain = chain.alpha(img_fx.alpha);
                any = true;
            }
        }
        any.then_some(chain)
    }
}

/// Parameters for [`crate::Recorder::save_layer`] (matching `SkCanvas::SaveLayerRec`).
#[derive(Clone, Debug, PartialEq)]
pub struct SaveLayerRec {
    /// Optional local-space LTRB content bounds hint.
    pub bounds: Option<[f32; 4]>,
    /// Layer opacity in `0.0..=1.0`.
    pub alpha: f32,
    /// Composite blend mode when restoring onto the parent surface.
    pub blend_mode: BlendMode,
    /// Optional colour filter applied to the completed layer.
    pub color_filter: Option<ColorFilter>,
    /// Optional composable image/render effect chain applied to the completed layer.
    pub render_effect: Option<RenderEffectChain>,
}

impl Default for SaveLayerRec {
    fn default() -> Self {
        Self {
            bounds: None,
            alpha: 1.0,
            blend_mode: BlendMode::Normal,
            color_filter: None,
            render_effect: None,
        }
    }
}

impl SaveLayerRec {
    /// Creates a layer descriptor with optional local-space LTRB `bounds`.
    #[inline]
    pub fn new(bounds: Option<[f32; 4]>) -> Self {
        Self { bounds, ..Self::default() }
    }

    /// Creates a layer descriptor from optional `bounds` and a [`Paint`].
    pub fn from_paint(bounds: Option<[f32; 4]>, paint: &Paint) -> Self {
        Self {
            bounds,
            alpha: paint.alpha(),
            blend_mode: paint.blend_mode,
            color_filter: paint.color_filter.clone(),
            render_effect: paint.combined_effect_chain(1.0),
        }
    }

    #[inline]
    pub fn with_alpha(mut self, alpha: f32) -> Self {
        self.alpha = alpha;
        self
    }

    #[inline]
    pub fn with_blend_mode(mut self, mode: BlendMode) -> Self {
        self.blend_mode = mode;
        self
    }

    #[inline]
    pub fn with_color_filter(mut self, filter: ColorFilter) -> Self {
        self.color_filter = Some(filter);
        self
    }

    #[inline]
    pub fn with_render_effect(mut self, effect: RenderEffectChain) -> Self {
        self.render_effect = Some(effect);
        self
    }

    #[inline]
    pub fn with_effect(mut self, effect: RenderEffect) -> Self {
        let chain = self.render_effect.take().unwrap_or_default().then(effect);
        self.render_effect = Some(chain);
        self
    }
}

/// Interpretation of the point slice passed to `draw_points` (matching `SkCanvas::PointMode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PointMode {
    #[default]
    Points,
    Lines,
    Polygon,
}

/// Triangle topology for [`Vertices`] (matching `SkVertices::VertexMode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum VertexMode {
    #[default]
    Triangles,
    TriangleStrip,
    TriangleFan,
}

/// Indexed or unindexed 2D vertex mesh for `draw_vertices`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Vertices {
    pub mode: VertexMode,
    pub positions: Vec<[f32; 2]>,
    /// Optional per-vertex colours (empty or same length as `positions`).
    pub colors: Vec<Color>,
    /// Optional triangle indices (empty uses `0..positions.len()`).
    pub indices: Vec<u16>,
}

/// Handle to an [`ImageData`] stored in a [`crate::Picture`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageId(pub u32);

/// Immutable premultiplied sRGB RGBA8 image stored inside a [`crate::Picture`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageData {
    pub width: u32,
    pub height: u32,
    pub rgba_premul: Arc<[u8]>,
}

impl ImageData {
    /// Creates an image from tightly packed premultiplied sRGB RGBA8 bytes.
    pub fn from_rgba_premul(width: u32, height: u32, rgba: impl Into<Arc<[u8]>>) -> Option<Self> {
        let data: Arc<[u8]> = rgba.into();
        let need = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if width == 0 || height == 0 || data.len() != need {
            return None;
        }
        Some(Self { width, height, rgba_premul: data })
    }

    /// Creates an image from tightly packed straight-alpha sRGB RGBA8 bytes.
    pub fn from_rgba_straight(width: u32, height: u32, rgba: &[u8]) -> Option<Self> {
        let need = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if width == 0 || height == 0 || rgba.len() != need {
            return None;
        }
        let mut out = vec![0u8; need];
        for (src, dst) in rgba.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
            let a = u16::from(src[3]);
            dst[0] = ((u16::from(src[0]) * a + 127) / 255) as u8;
            dst[1] = ((u16::from(src[1]) * a + 127) / 255) as u8;
            dst[2] = ((u16::from(src[2]) * a + 127) / 255) as u8;
            dst[3] = src[3];
        }
        Some(Self { width, height, rgba_premul: Arc::from(out) })
    }

    /// Converts this image to tightly packed straight-alpha sRGB RGBA8 bytes.
    pub fn to_straight_rgba(&self) -> Vec<u8> {
        let mut out = self.rgba_premul.to_vec();
        premul_to_straight_rgba(&mut out, false, false);
        out
    }

    /// Borrows this image as a [`ShaderImage`] for [`PaintShader`] evaluation.
    #[inline]
    pub fn as_shader_image(&self) -> Option<ShaderImage<'_>> {
        ShaderImage::new(self.width, self.height, &self.rgba_premul)
    }
}

/// Sampling and per-axis edge tiling options for `draw_image` and `draw_image_rect`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ImageSampling {
    pub filter: ShaderSampling,
    pub tile_x: TileMode,
    pub tile_y: TileMode,
}

impl ImageSampling {
    pub const LINEAR: Self =
        Self { filter: ShaderSampling::Linear, tile_x: TileMode::Clamp, tile_y: TileMode::Clamp };
    pub const NEAREST: Self =
        Self { filter: ShaderSampling::Nearest, tile_x: TileMode::Clamp, tile_y: TileMode::Clamp };

    #[inline]
    pub const fn with_tile_mode(mut self, tile_x: TileMode, tile_y: TileMode) -> Self {
        self.tile_x = tile_x;
        self.tile_y = tile_y;
        self
    }
}

/// Per-cell fill mode for [`ImageLattice`] (matching `SkCanvas::Lattice::RectType`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LatticeRectType {
    #[default]
    Default,
    Transparent,
    FixedColor,
}

/// Generalized nine-patch / lattice subdivision (matching `SkCanvas::Lattice`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImageLattice {
    pub x_divs: Vec<i32>,
    pub y_divs: Vec<i32>,
    pub bounds: Option<[i32; 4]>,
    pub rect_types: Vec<LatticeRectType>,
    pub colors: Vec<Color>,
}

impl ImageLattice {
    /// Builds a classic 3×3 nine-patch lattice from the stretchable `center` `[l, t, r, b]` rect.
    pub fn from_nine_patch(center: [i32; 4]) -> Self {
        Self {
            x_divs: vec![center[0], center[2]],
            y_divs: vec![center[1], center[3]],
            bounds: None,
            rect_types: Vec::new(),
            colors: Vec::new(),
        }
    }
}

/// Owned, externally shaped glyph run mirroring [`ExternalGlyphRun`].
#[derive(Clone, Debug)]
pub struct GlyphRun {
    pub font: FontBlob,
    pub face_index: u32,
    pub size: f32,
    pub normalized_coords: Vec<i16>,
    pub glyphs: Vec<ExternalGlyph>,
    pub fake_bold: bool,
    pub skew_degrees: u8,
    pub skew_x: Option<f32>,
    pub unhinted: bool,
    pub subpixel_y: bool,
}

impl GlyphRun {
    /// Creates an owned glyph run for face `0` of `font` at `size` local units.
    pub fn new(font: FontBlob, size: f32, glyphs: Vec<ExternalGlyph>) -> Self {
        Self {
            font,
            face_index: 0,
            size,
            normalized_coords: Vec::new(),
            glyphs,
            fake_bold: false,
            skew_degrees: 0,
            skew_x: None,
            unhinted: false,
            subpixel_y: false,
        }
    }

    /// Copies a borrowed [`ExternalGlyphRun`] into an owned [`GlyphRun`].
    pub fn from_external(run: &ExternalGlyphRun<'_>) -> Self {
        Self {
            font: run.font.clone(),
            face_index: run.face_index,
            size: run.size_px,
            normalized_coords: run.normalized_coords.to_vec(),
            glyphs: run.glyphs.to_vec(),
            fake_bold: run.fake_bold,
            skew_degrees: run.skew_degrees,
            skew_x: run.skew_x,
            unhinted: run.unhinted,
            subpixel_y: run.subpixel_y,
        }
    }

    /// Borrows this run as an [`ExternalGlyphRun`] with caller-scaled `size_px` and `glyphs`.
    pub fn as_external<'a>(
        &'a self,
        size_px: f32,
        glyphs: &'a [ExternalGlyph],
    ) -> ExternalGlyphRun<'a> {
        let mut out = ExternalGlyphRun::new(&self.font, size_px, glyphs)
            .face_index(self.face_index)
            .normalized_coords(&self.normalized_coords)
            .fake_bold(self.fake_bold)
            .skew_degrees(self.skew_degrees)
            .unhinted(self.unhinted)
            .subpixel_y(self.subpixel_y);
        if let Some(sx) = self.skew_x {
            out = out.skew_x(sx);
        }
        out
    }
}

/// Collection of positioned, externally shaped [`GlyphRun`]s (matching `SkTextBlob`).
#[derive(Clone, Debug, Default)]
pub struct TextBlob {
    pub runs: Vec<GlyphRun>,
    pub bounds: Option<[f32; 4]>,
}

impl TextBlob {
    /// Creates a [`TextBlob`] from a single [`GlyphRun`].
    pub fn from_run(run: GlyphRun) -> Self {
        Self { runs: vec![run], bounds: None }
    }

    /// Creates a [`TextBlob`] from multiple [`GlyphRun`]s.
    pub fn from_runs(runs: Vec<GlyphRun>) -> Self {
        Self { runs, bounds: None }
    }
}

/// Ambient and spot shadow descriptor matching `SkShadowUtils::DrawShadow`.
#[derive(Clone, Debug, PartialEq)]
pub struct ShadowRec {
    pub path: Path,
    /// Plane equation `[a, b, c]` giving occluder elevation `z = a*x + b*y + c`.
    pub z_plane: [f32; 3],
    /// Light position `[x, y, z]` in device/canvas units.
    pub light_pos: [f32; 3],
    pub light_radius: f32,
    pub ambient_color: Color,
    pub spot_color: Color,
    pub transparent_occluder: bool,
}
