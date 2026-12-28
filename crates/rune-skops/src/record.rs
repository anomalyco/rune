//! Renderer-agnostic canvas command stream ([`CanvasOp`]), immutable [`Picture`], and
//! immediate-mode [`Recorder`].

use std::sync::Arc;

use rune_core::{BlendMode, Color};
use rune_paint::ShaderSampling;
use rune_shape::{ClipOp, FillRule, Path};

use crate::matrix::{Matrix, RRect};
use crate::paint::{
    ImageData, ImageId, ImageLattice, ImageSampling, Paint, PointMode, SaveLayerRec, ShadowRec,
    TextBlob, Vertices,
};

/// Canonical list of every [`CanvasOp`] kind name, used for per-op conformance coverage tables.
pub const ALL_OP_KINDS: &[&str] = &[
    "save",
    "restore",
    "restoreToCount",
    "saveLayer",
    "translate",
    "scale",
    "rotate",
    "skew",
    "concat",
    "concat44",
    "setMatrix",
    "clipRect",
    "clipRRect",
    "clipPath",
    "drawColor",
    "drawPaint",
    "drawRect",
    "drawRRect",
    "drawDRRect",
    "drawOval",
    "drawCircle",
    "drawArc",
    "drawLine",
    "drawPoints",
    "drawPath",
    "drawVertices",
    "drawImage",
    "drawImageRect",
    "drawImageNine",
    "drawImageLattice",
    "drawTextBlob",
    "drawPicture",
    "drawShadow",
];

/// One recorded Skia-shaped canvas command.
#[derive(Clone, Debug)]
pub enum CanvasOp {
    Save,
    Restore,
    RestoreToCount(usize),
    SaveLayer(Box<SaveLayerRec>),
    Translate(f32, f32),
    Scale(f32, f32),
    Rotate {
        degrees: f32,
        pivot: [f32; 2],
    },
    Skew(f32, f32),
    Concat(Matrix),
    /// Row-major 4×4 matrix concatenated after projection onto `z = 0`.
    Concat44([f32; 16]),
    SetMatrix(Matrix),
    ClipRect {
        rect: [f32; 4],
        op: ClipOp,
        anti_alias: bool,
    },
    ClipRRect {
        rrect: RRect,
        op: ClipOp,
        anti_alias: bool,
    },
    ClipPath {
        path: Path,
        fill_rule: FillRule,
        op: ClipOp,
        anti_alias: bool,
    },
    DrawColor {
        color: Color,
        blend_mode: BlendMode,
    },
    DrawPaint(Box<Paint>),
    DrawRect {
        rect: [f32; 4],
        paint: Box<Paint>,
    },
    DrawRRect {
        rrect: RRect,
        paint: Box<Paint>,
    },
    DrawDRRect {
        outer: RRect,
        inner: RRect,
        paint: Box<Paint>,
    },
    DrawOval {
        rect: [f32; 4],
        paint: Box<Paint>,
    },
    DrawCircle {
        center: [f32; 2],
        radius: f32,
        paint: Box<Paint>,
    },
    DrawArc {
        oval: [f32; 4],
        start_angle_deg: f32,
        sweep_angle_deg: f32,
        use_center: bool,
        paint: Box<Paint>,
    },
    DrawLine {
        p0: [f32; 2],
        p1: [f32; 2],
        paint: Box<Paint>,
    },
    DrawPoints {
        mode: PointMode,
        points: Vec<[f32; 2]>,
        paint: Box<Paint>,
    },
    DrawPath {
        path: Path,
        fill_rule: FillRule,
        paint: Box<Paint>,
    },
    DrawVertices {
        vertices: Box<Vertices>,
        blend_mode: BlendMode,
        paint: Box<Paint>,
    },
    DrawImage {
        image: ImageId,
        left: f32,
        top: f32,
        sampling: ImageSampling,
        paint: Option<Box<Paint>>,
    },
    DrawImageRect {
        image: ImageId,
        src: Option<[f32; 4]>,
        dst: [f32; 4],
        sampling: ImageSampling,
        paint: Option<Box<Paint>>,
    },
    DrawImageNine {
        image: ImageId,
        center: [i32; 4],
        dst: [f32; 4],
        sampling: ShaderSampling,
        paint: Option<Box<Paint>>,
    },
    DrawImageLattice {
        image: ImageId,
        lattice: Box<ImageLattice>,
        dst: [f32; 4],
        sampling: ShaderSampling,
        paint: Option<Box<Paint>>,
    },
    DrawTextBlob {
        blob: Box<TextBlob>,
        origin: [f32; 2],
        paint: Box<Paint>,
    },
    DrawPicture {
        picture: Arc<Picture>,
        matrix: Option<Matrix>,
        paint: Option<Box<Paint>>,
    },
    DrawShadow(Box<ShadowRec>),
}

impl CanvasOp {
    /// Returns the canonical Skia-style command name (an entry of [`ALL_OP_KINDS`]).
    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::Save => "save",
            Self::Restore => "restore",
            Self::RestoreToCount(_) => "restoreToCount",
            Self::SaveLayer(_) => "saveLayer",
            Self::Translate(..) => "translate",
            Self::Scale(..) => "scale",
            Self::Rotate { .. } => "rotate",
            Self::Skew(..) => "skew",
            Self::Concat(_) => "concat",
            Self::Concat44(_) => "concat44",
            Self::SetMatrix(_) => "setMatrix",
            Self::ClipRect { .. } => "clipRect",
            Self::ClipRRect { .. } => "clipRRect",
            Self::ClipPath { .. } => "clipPath",
            Self::DrawColor { .. } => "drawColor",
            Self::DrawPaint(_) => "drawPaint",
            Self::DrawRect { .. } => "drawRect",
            Self::DrawRRect { .. } => "drawRRect",
            Self::DrawDRRect { .. } => "drawDRRect",
            Self::DrawOval { .. } => "drawOval",
            Self::DrawCircle { .. } => "drawCircle",
            Self::DrawArc { .. } => "drawArc",
            Self::DrawLine { .. } => "drawLine",
            Self::DrawPoints { .. } => "drawPoints",
            Self::DrawPath { .. } => "drawPath",
            Self::DrawVertices { .. } => "drawVertices",
            Self::DrawImage { .. } => "drawImage",
            Self::DrawImageRect { .. } => "drawImageRect",
            Self::DrawImageNine { .. } => "drawImageNine",
            Self::DrawImageLattice { .. } => "drawImageLattice",
            Self::DrawTextBlob { .. } => "drawTextBlob",
            Self::DrawPicture { .. } => "drawPicture",
            Self::DrawShadow(_) => "drawShadow",
        }
    }
}

/// Immutable recorded canvas command list and its referenced images (matching `SkPicture`).
#[derive(Clone, Debug, Default)]
pub struct Picture {
    /// Declared LTRB cull rectangle.
    pub cull_rect: [f32; 4],
    /// Recorded commands in draw order.
    pub ops: Vec<CanvasOp>,
    /// Images referenced by [`ImageId`] and [`rune_paint::PaintShader::Image`].
    pub images: Vec<ImageData>,
}

impl Picture {
    /// Returns `true` when no operations were recorded.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// Returns the number of top-level recorded operations.
    #[inline]
    pub fn len(&self) -> usize {
        self.ops.len()
    }
}

/// Immediate-mode builder producing a [`Picture`] (matching `SkPictureRecorder` + `SkCanvas`).
#[derive(Clone, Debug)]
pub struct Recorder {
    cull_rect: [f32; 4],
    ops: Vec<CanvasOp>,
    images: Vec<ImageData>,
    save_count: usize,
}

impl Recorder {
    /// Starts recording into a `[0, 0, width, height]` cull rectangle.
    #[inline]
    pub fn new(width: f32, height: f32) -> Self {
        Self::with_cull_rect([0.0, 0.0, width, height])
    }

    /// Starts recording with an explicit LTRB `cull_rect`.
    #[inline]
    pub fn with_cull_rect(cull_rect: [f32; 4]) -> Self {
        Self { cull_rect, ops: Vec::new(), images: Vec::new(), save_count: 1 }
    }

    /// Registers an image and returns its [`ImageId`] (also valid as `PaintShader::Image::image`).
    pub fn add_image(&mut self, image: ImageData) -> ImageId {
        let id = ImageId(self.images.len() as u32);
        self.images.push(image);
        id
    }

    /// Current save-stack depth (`1` initially, matching `SkCanvas::getSaveCount`).
    #[inline]
    pub const fn save_count(&self) -> usize {
        self.save_count
    }

    /// Pushes a raw [`CanvasOp`].
    pub fn push(&mut self, op: CanvasOp) -> &mut Self {
        match &op {
            CanvasOp::Save | CanvasOp::SaveLayer(_) => self.save_count += 1,
            CanvasOp::Restore => {
                if self.save_count > 1 {
                    self.save_count -= 1;
                }
            }
            CanvasOp::RestoreToCount(target) => {
                let clamped = (*target).max(1);
                if clamped < self.save_count {
                    self.save_count = clamped;
                }
            }
            _ => {}
        }
        self.ops.push(op);
        self
    }

    /// Saves matrix and clip state, returning the prior save count (matching `SkCanvas::save`).
    pub fn save(&mut self) -> usize {
        let prev = self.save_count;
        self.push(CanvasOp::Save);
        prev
    }

    /// Saves an isolated offscreen layer, returning the prior save count.
    pub fn save_layer(&mut self, rec: SaveLayerRec) -> usize {
        let prev = self.save_count;
        self.push(CanvasOp::SaveLayer(Box::new(rec)));
        prev
    }

    /// Convenience wrapper for `save_layer` with optional bounds and opacity `alpha` (`0.0..=1.0`).
    pub fn save_layer_alpha(&mut self, bounds: Option<[f32; 4]>, alpha: f32) -> usize {
        self.save_layer(SaveLayerRec::new(bounds).with_alpha(alpha))
    }

    /// Restores the most recent `save` or `save_layer` (no-op at depth `1`).
    pub fn restore(&mut self) -> &mut Self {
        self.push(CanvasOp::Restore)
    }

    /// Restores back to `count` (clamped to `>= 1`; no-op when `count >= save_count()`).
    pub fn restore_to_count(&mut self, count: usize) -> &mut Self {
        self.push(CanvasOp::RestoreToCount(count))
    }

    pub fn translate(&mut self, dx: f32, dy: f32) -> &mut Self {
        self.push(CanvasOp::Translate(dx, dy))
    }

    pub fn scale(&mut self, sx: f32, sy: f32) -> &mut Self {
        self.push(CanvasOp::Scale(sx, sy))
    }

    pub fn rotate(&mut self, degrees: f32) -> &mut Self {
        self.push(CanvasOp::Rotate { degrees, pivot: [0.0, 0.0] })
    }

    pub fn rotate_about(&mut self, degrees: f32, pivot: [f32; 2]) -> &mut Self {
        self.push(CanvasOp::Rotate { degrees, pivot })
    }

    pub fn skew(&mut self, kx: f32, ky: f32) -> &mut Self {
        self.push(CanvasOp::Skew(kx, ky))
    }

    pub fn concat(&mut self, matrix: Matrix) -> &mut Self {
        self.push(CanvasOp::Concat(matrix))
    }

    /// Pre-concatenates a row-major 4×4 matrix (projected onto `z = 0`).
    pub fn concat_44(&mut self, m44_row_major: [f32; 16]) -> &mut Self {
        self.push(CanvasOp::Concat44(m44_row_major))
    }

    pub fn set_matrix(&mut self, matrix: Matrix) -> &mut Self {
        self.push(CanvasOp::SetMatrix(matrix))
    }

    pub fn clip_rect(&mut self, rect: [f32; 4], op: ClipOp, anti_alias: bool) -> &mut Self {
        self.push(CanvasOp::ClipRect { rect, op, anti_alias })
    }

    pub fn clip_rrect(&mut self, rrect: RRect, op: ClipOp, anti_alias: bool) -> &mut Self {
        self.push(CanvasOp::ClipRRect { rrect, op, anti_alias })
    }

    pub fn clip_path(
        &mut self,
        path: Path,
        fill_rule: FillRule,
        op: ClipOp,
        anti_alias: bool,
    ) -> &mut Self {
        self.push(CanvasOp::ClipPath { path, fill_rule, op, anti_alias })
    }

    pub fn draw_color(&mut self, color: Color, blend_mode: BlendMode) -> &mut Self {
        self.push(CanvasOp::DrawColor { color, blend_mode })
    }

    pub fn draw_paint(&mut self, paint: Paint) -> &mut Self {
        self.push(CanvasOp::DrawPaint(Box::new(paint)))
    }

    pub fn draw_rect(&mut self, rect: [f32; 4], paint: Paint) -> &mut Self {
        self.push(CanvasOp::DrawRect { rect, paint: Box::new(paint) })
    }

    pub fn draw_rrect(&mut self, rrect: RRect, paint: Paint) -> &mut Self {
        self.push(CanvasOp::DrawRRect { rrect, paint: Box::new(paint) })
    }

    pub fn draw_drrect(&mut self, outer: RRect, inner: RRect, paint: Paint) -> &mut Self {
        self.push(CanvasOp::DrawDRRect { outer, inner, paint: Box::new(paint) })
    }

    pub fn draw_oval(&mut self, rect: [f32; 4], paint: Paint) -> &mut Self {
        self.push(CanvasOp::DrawOval { rect, paint: Box::new(paint) })
    }

    pub fn draw_circle(&mut self, center: [f32; 2], radius: f32, paint: Paint) -> &mut Self {
        self.push(CanvasOp::DrawCircle { center, radius, paint: Box::new(paint) })
    }

    pub fn draw_arc(
        &mut self,
        oval: [f32; 4],
        start_angle_deg: f32,
        sweep_angle_deg: f32,
        use_center: bool,
        paint: Paint,
    ) -> &mut Self {
        self.push(CanvasOp::DrawArc {
            oval,
            start_angle_deg,
            sweep_angle_deg,
            use_center,
            paint: Box::new(paint),
        })
    }

    pub fn draw_line(&mut self, p0: [f32; 2], p1: [f32; 2], paint: Paint) -> &mut Self {
        self.push(CanvasOp::DrawLine { p0, p1, paint: Box::new(paint) })
    }

    pub fn draw_points(
        &mut self,
        mode: PointMode,
        points: Vec<[f32; 2]>,
        paint: Paint,
    ) -> &mut Self {
        self.push(CanvasOp::DrawPoints { mode, points, paint: Box::new(paint) })
    }

    pub fn draw_path(&mut self, path: Path, fill_rule: FillRule, paint: Paint) -> &mut Self {
        self.push(CanvasOp::DrawPath { path, fill_rule, paint: Box::new(paint) })
    }

    pub fn draw_vertices(
        &mut self,
        vertices: Vertices,
        blend_mode: BlendMode,
        paint: Paint,
    ) -> &mut Self {
        self.push(CanvasOp::DrawVertices {
            vertices: Box::new(vertices),
            blend_mode,
            paint: Box::new(paint),
        })
    }

    pub fn draw_image(
        &mut self,
        image: ImageId,
        left: f32,
        top: f32,
        sampling: ImageSampling,
        paint: Option<Paint>,
    ) -> &mut Self {
        self.push(CanvasOp::DrawImage {
            image,
            left,
            top,
            sampling,
            paint: paint.map(Box::new),
        })
    }

    pub fn draw_image_rect(
        &mut self,
        image: ImageId,
        src: Option<[f32; 4]>,
        dst: [f32; 4],
        sampling: ImageSampling,
        paint: Option<Paint>,
    ) -> &mut Self {
        self.push(CanvasOp::DrawImageRect {
            image,
            src,
            dst,
            sampling,
            paint: paint.map(Box::new),
        })
    }

    pub fn draw_image_nine(
        &mut self,
        image: ImageId,
        center: [i32; 4],
        dst: [f32; 4],
        sampling: ShaderSampling,
        paint: Option<Paint>,
    ) -> &mut Self {
        self.push(CanvasOp::DrawImageNine {
            image,
            center,
            dst,
            sampling,
            paint: paint.map(Box::new),
        })
    }

    pub fn draw_image_lattice(
        &mut self,
        image: ImageId,
        lattice: ImageLattice,
        dst: [f32; 4],
        sampling: ShaderSampling,
        paint: Option<Paint>,
    ) -> &mut Self {
        self.push(CanvasOp::DrawImageLattice {
            image,
            lattice: Box::new(lattice),
            dst,
            sampling,
            paint: paint.map(Box::new),
        })
    }

    pub fn draw_text_blob(&mut self, blob: TextBlob, origin: [f32; 2], paint: Paint) -> &mut Self {
        self.push(CanvasOp::DrawTextBlob { blob: Box::new(blob), origin, paint: Box::new(paint) })
    }

    pub fn draw_picture(
        &mut self,
        picture: Arc<Picture>,
        matrix: Option<Matrix>,
        paint: Option<Paint>,
    ) -> &mut Self {
        self.push(CanvasOp::DrawPicture { picture, matrix, paint: paint.map(Box::new) })
    }

    pub fn draw_shadow(&mut self, shadow: ShadowRec) -> &mut Self {
        self.push(CanvasOp::DrawShadow(Box::new(shadow)))
    }

    /// Finalizes the recording, returning an immutable [`Picture`].
    pub fn finish(self) -> Picture {
        Picture { cull_rect: self.cull_rect, ops: self.ops, images: self.images }
    }
}
