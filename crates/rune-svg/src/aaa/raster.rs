//! Exact analytic area anti-aliasing mask rasterizer with zero-allocation scratch reuse.
//!
//! Supports `Fill::{NonZero, EvenOdd}` with exact analytic winding over overlapping edges,
//! `Stroke` (caps, joins, miter limit, conic-safe dashes via `path_stroke`), synthetic
//! `Embolden` (fill + stroke union), `Format::{Alpha, Subpixel}` (1× grayscale or 3× horizontal
//! LCD-filtered RGB subpixel coverage), `Origin::{TopLeft, BottomLeft}`, fractional subpixel
//! offsets, affine transforms, `crispEdges`, checked allocation/segment budgets, and tight
//! integer [`Placement`].
//!
//! All rasterization routines are non-generic over path storage so codegen stays monomorphic in
//! `rune-svg` without cross-crate `.text` duplication.

use crate::geom::{Command, Fill, Format, Origin, Placement, Transform, Vector};
use crate::path_stroke::dash::{DashScratch, EmitDashResult, emit_dashed, measure_contours};
use crate::path_stroke::{
    PathBuf, PathBuilder, PathStroker, Segment, Stroke, compute_resolution_scale,
};

use super::AaaFillScratch;
use super::flatten::{BoundsAcc, flatten_commands, flatten_path_buf};
use super::scan::{RenderPlan, ScanScratch, clear_surface, rasterize_segments};

/// Maximum auto-sized mask dimension (prevents OOM on malicious/corrupt coordinates).
const MAX_AUTO_SIDE: u32 = 16_384;
/// Hard checked byte ceiling for any single mask or auxiliary raster buffer (64 MiB).
pub const MAX_MASK_BYTES: usize = 64 * 1024 * 1024;

#[inline]
fn checked_mask_bytes(width: u32, height: u32, format: Format) -> Option<usize> {
    let bytes = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(format.channels())?;
    (bytes <= MAX_MASK_BYTES).then_some(bytes)
}

/// Painting style for [`Mask`].
#[derive(Copy, Clone, Debug)]
pub enum Style<'a> {
    Fill(Fill),
    Stroke {
        stroke: Stroke,
        dashes: &'a [f32],
        dash_offset: f32,
    },
    /// Synthetic embolden: unions a `Fill::NonZero` pass with a stroked outline.
    Embolden(Stroke),
}

impl Default for Style<'_> {
    #[inline]
    fn default() -> Self {
        Self::Fill(Fill::NonZero)
    }
}

impl From<Fill> for Style<'_> {
    #[inline]
    fn from(fill: Fill) -> Self {
        Self::Fill(fill)
    }
}

impl From<Stroke> for Style<'_> {
    #[inline]
    fn from(stroke: Stroke) -> Self {
        Self::Stroke {
            stroke,
            dashes: &[],
            dash_offset: 0.0,
        }
    }
}

impl From<&Stroke> for Style<'_> {
    #[inline]
    fn from(stroke: &Stroke) -> Self {
        Self::from(*stroke)
    }
}

/// Reusable scratch buffers for zero-allocation steady-state [`Mask`] rasterization.
#[derive(Default, Debug)]
pub struct Scratch {
    segments: Vec<[f32; 4]>,
    aux_segments: Vec<[f32; 4]>,
    scan: ScanScratch,
    pub(super) aaa_fill: AaaFillScratch,
    aux_mask: Vec<u8>,
    builder: PathBuilder,
    path: PathBuf,
    dashed: PathBuf,
    stroked: PathBuf,
    stroker: PathStroker,
    dash_scratch: DashScratch,
    dash_intervals: Vec<f32>,
}

impl Scratch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears buffer lengths while retaining heap capacities for reuse.
    pub fn clear(&mut self) {
        self.segments.clear();
        self.aux_segments.clear();
        self.scan.clear();
        self.aaa_fill.clear();
        self.aux_mask.clear();
        self.builder.clear();
        self.path.clear();
        self.dashed.clear();
        self.stroked.clear();
        self.stroker.clear_scratch();
        self.dash_scratch.clear();
        self.dash_intervals.clear();
    }

    /// Releases all retained heap allocations back to zero capacity.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Total heap bytes currently retained across all scratch buffers.
    pub fn heap_bytes(&self) -> usize {
        self.segments
            .capacity()
            .saturating_mul(std::mem::size_of::<[f32; 4]>())
            .saturating_add(
                self.aux_segments
                    .capacity()
                    .saturating_mul(std::mem::size_of::<[f32; 4]>()),
            )
            .saturating_add(self.scan.heap_bytes())
            .saturating_add(self.aaa_fill.heap_bytes())
            .saturating_add(self.aux_mask.capacity())
            .saturating_add(self.builder.heap_bytes())
            .saturating_add(self.path.heap_bytes())
            .saturating_add(self.dashed.heap_bytes())
            .saturating_add(self.stroked.heap_bytes())
            .saturating_add(self.stroker.heap_bytes())
            .saturating_add(self.dash_scratch.heap_bytes())
            .saturating_add(
                self.dash_intervals
                    .capacity()
                    .saturating_mul(std::mem::size_of::<f32>()),
            )
    }

    /// Releases retained scratch buffers if total capacity exceeds `max_bytes`.
    pub fn shrink_to_cap(&mut self, max_bytes: usize) {
        if self.heap_bytes() > max_bytes {
            self.reset();
        }
    }
}

#[derive(Copy, Clone)]
enum MaskSource<'a> {
    Commands(&'a [Command]),
    Path(&'a PathBuf),
}

/// Builder for analytic anti-aliased path mask rasterization.
pub struct Mask<'a, 's> {
    source: MaskSource<'a>,
    scratch: Option<&'s mut Scratch>,
    style: Style<'a>,
    format: Format,
    origin: Origin,
    size: Option<(u32, u32)>,
    offset: Vector,
    render_offset: Vector,
    transform: Option<Transform>,
    crisp_edges: bool,
    cell_accumulation: bool,
}

impl<'a> Mask<'a, 'static> {
    /// Creates a mask rasterizer over `commands` using an internal temporary scratch buffer.
    #[inline]
    pub fn new(commands: &'a [Command]) -> Self {
        Self {
            source: MaskSource::Commands(commands),
            scratch: None,
            style: Style::default(),
            format: Format::Alpha,
            origin: Origin::TopLeft,
            size: None,
            offset: Vector::ZERO,
            render_offset: Vector::ZERO,
            transform: None,
            crisp_edges: false,
            cell_accumulation: false,
        }
    }
}

impl<'a, 's> Mask<'a, 's> {
    /// Creates a mask rasterizer over `commands` reusing caller-provided `scratch`.
    #[inline]
    pub fn with_scratch(commands: &'a [Command], scratch: &'s mut Scratch) -> Self {
        Self {
            source: MaskSource::Commands(commands),
            scratch: Some(scratch),
            style: Style::default(),
            format: Format::Alpha,
            origin: Origin::TopLeft,
            size: None,
            offset: Vector::ZERO,
            render_offset: Vector::ZERO,
            transform: None,
            crisp_edges: false,
            cell_accumulation: false,
        }
    }

    /// Creates a mask rasterizer directly over a [`PathBuf`] reusing `scratch`.
    #[inline]
    pub fn from_path(path: &'a PathBuf, scratch: &'s mut Scratch) -> Self {
        Self {
            source: MaskSource::Path(path),
            scratch: Some(scratch),
            style: Style::default(),
            format: Format::Alpha,
            origin: Origin::TopLeft,
            size: None,
            offset: Vector::ZERO,
            render_offset: Vector::ZERO,
            transform: None,
            crisp_edges: false,
            cell_accumulation: false,
        }
    }

    #[inline]
    pub fn style(mut self, style: impl Into<Style<'a>>) -> Self {
        self.style = style.into();
        self
    }

    /// Sets a dash pattern and phase offset when using a stroke style.
    #[inline]
    pub fn dashes(mut self, dashes: &'a [f32], offset: f32) -> Self {
        if let Style::Stroke { stroke, .. } = self.style {
            self.style = Style::Stroke {
                stroke,
                dashes,
                dash_offset: offset,
            };
        }
        self
    }

    /// Sets synthetic embolden mode (miter join, miter limit 4.0) with stroke width `width`.
    #[inline]
    pub fn embolden(mut self, width: f32) -> Self {
        self.style = Style::Embolden(Stroke {
            width,
            ..Stroke::default()
        });
        self
    }

    #[inline]
    pub fn format(mut self, format: Format) -> Self {
        self.format = format;
        self
    }

    #[inline]
    pub fn origin(mut self, origin: Origin) -> Self {
        self.origin = origin;
        self
    }

    #[inline]
    pub fn size(mut self, width: u32, height: u32) -> Self {
        self.size = Some((width, height));
        self
    }

    /// Translates the path before computing tight [`Placement`] bounds and rendering.
    #[inline]
    pub fn offset(mut self, offset: Vector) -> Self {
        self.offset = offset;
        self
    }

    /// Additional render-time offset composed with [`Self::offset`] without moving auto bounds.
    #[inline]
    pub fn render_offset(mut self, offset: Vector) -> Self {
        self.render_offset = offset;
        self
    }

    /// Affine transform applied after stroking (scaling stroke width and dash lengths with it).
    #[inline]
    pub fn transform(mut self, transform: Option<Transform>) -> Self {
        self.transform = transform;
        self
    }

    #[inline]
    pub fn crisp_edges(mut self, crisp_edges: bool) -> Self {
        self.crisp_edges = crisp_edges;
        self
    }

    /// Uses single-pass signed-area cell accumulation matching CoreGraphics / FreeType `ftgrays`
    /// for dilated outlines whose concave bevels intentionally overlap.
    #[inline]
    pub fn cell_accumulation(mut self, cell_accumulation: bool) -> Self {
        self.cell_accumulation = cell_accumulation;
        self
    }

    /// Rasterizes into a newly allocated buffer and returns `(pixels, placement)`.
    pub fn render(self) -> (Vec<u8>, Placement) {
        let mut out = Vec::new();
        let placement = self.render_into_vec(&mut out);
        (out, placement)
    }

    /// Resizes `buffer` to fit the mask (within [`MAX_MASK_BYTES`]), rasterizes, and returns
    /// its [`Placement`].
    pub fn render_into_vec(mut self, buffer: &mut Vec<u8>) -> Placement {
        let mut local = Scratch::new();
        let scratch = self.scratch.take().unwrap_or(&mut local);
        let prepared = prepare_mask(
            self.source,
            self.style,
            self.format,
            self.origin,
            self.size,
            self.offset,
            self.render_offset,
            self.transform,
            self.crisp_edges,
            self.cell_accumulation,
            scratch,
        );
        let Some(plan) = prepared else {
            buffer.clear();
            let empty = self.empty_placement();
            if let Some(len) = checked_mask_bytes(empty.width, empty.height, self.format)
                && len > 0
            {
                buffer.resize(len, 0);
                return empty;
            }
            return Placement::default();
        };
        let Some(len) =
            checked_mask_bytes(plan.placement.width, plan.placement.height, self.format)
        else {
            buffer.clear();
            return Placement::default();
        };
        buffer.resize(len, 0);
        execute_plan(&plan, scratch, buffer, None);
        plan.placement
    }

    /// Rasterizes into a caller-provided slice with optional byte row `pitch`.
    pub fn render_into(mut self, buffer: &mut [u8], pitch: Option<usize>) -> Placement {
        let mut local = Scratch::new();
        let scratch = self.scratch.take().unwrap_or(&mut local);
        let prepared = prepare_mask(
            self.source,
            self.style,
            self.format,
            self.origin,
            self.size,
            self.offset,
            self.render_offset,
            self.transform,
            self.crisp_edges,
            self.cell_accumulation,
            scratch,
        );
        let Some(plan) = prepared else {
            let empty = self.empty_placement();
            if checked_mask_bytes(empty.width, empty.height, self.format).is_some()
                && empty.width > 0
                && empty.height > 0
            {
                clear_surface(buffer, empty.width, empty.height, self.format.channels(), pitch);
                return empty;
            }
            return Placement::default();
        };
        execute_plan(&plan, scratch, buffer, pitch);
        plan.placement
    }

    #[inline]
    fn empty_placement(&self) -> Placement {
        match self.size {
            Some((width, height))
                if checked_mask_bytes(width, height, self.format).is_some() =>
            {
                Placement {
                    left: 0,
                    top: 0,
                    width,
                    height,
                }
            }
            _ => Placement::default(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_mask(
    source: MaskSource<'_>,
    style: Style<'_>,
    format: Format,
    origin: Origin,
    size: Option<(u32, u32)>,
    offset: Vector,
    render_offset: Vector,
    transform: Option<Transform>,
    crisp_edges: bool,
    cell_accumulation: bool,
    scratch: &mut Scratch,
) -> Option<RenderPlan> {
    if !offset.x.is_finite()
        || !offset.y.is_finite()
        || !render_offset.x.is_finite()
        || !render_offset.y.is_finite()
    {
        return None;
    }
    if let Some((w, h)) = size
        && (w == 0 || h == 0 || checked_mask_bytes(w, h, format).is_none())
    {
        return None;
    }

    scratch.segments.clear();
    scratch.aux_segments.clear();
    let mut bounds = BoundsAcc::new();

    let (fill, embolden_aux) = match style {
        Style::Fill(fill) => {
            if !flatten_source(source, transform, &mut scratch.segments, &mut bounds) {
                return None;
            }
            (fill, false)
        }
        Style::Stroke {
            stroke,
            dashes,
            dash_offset,
        } => {
            if !stroke.width.is_finite() || stroke.width <= 0.0 {
                return None;
            }
            let res_scale = transform
                .as_ref()
                .map(compute_resolution_scale)
                .unwrap_or(1.0);
            if !build_stroked(source, res_scale, &stroke, dashes, dash_offset, scratch) {
                return None;
            }
            if !flatten_path_buf(&scratch.stroked, transform, &mut scratch.segments, &mut bounds) {
                return None;
            }
            (Fill::NonZero, false)
        }
        Style::Embolden(stroke) => {
            if !flatten_source(source, transform, &mut scratch.aux_segments, &mut bounds) {
                return None;
            }
            let res_scale = transform
                .as_ref()
                .map(compute_resolution_scale)
                .unwrap_or(1.0);
            if stroke.width.is_finite()
                && stroke.width > 0.0
                && build_stroked(source, res_scale, &stroke, &[], 0.0, scratch)
            {
                if !flatten_path_buf(&scratch.stroked, transform, &mut scratch.segments, &mut bounds)
                {
                    return None;
                }
                (Fill::NonZero, !scratch.aux_segments.is_empty())
            } else {
                std::mem::swap(&mut scratch.segments, &mut scratch.aux_segments);
                (Fill::NonZero, false)
            }
        }
    };

    if scratch.segments.is_empty() && (!embolden_aux || scratch.aux_segments.is_empty()) {
        return None;
    }

    let total_offset = offset + render_offset;
    let (placement, shift_x, shift_y) = if let Some((w, h)) = size {
        let sy = match origin {
            Origin::TopLeft => total_offset.y,
            Origin::BottomLeft => h as f32 - total_offset.y,
        };
        (
            Placement {
                left: 0,
                top: 0,
                width: w,
                height: h,
            },
            total_offset.x,
            sy,
        )
    } else {
        bounds.include_segments(&scratch.segments);
        if embolden_aux {
            bounds.include_segments(&scratch.aux_segments);
        }
        let (min_x, min_y, max_x, max_y) = bounds.finish()?;
        let min_x = min_x + offset.x;
        let max_x = max_x + offset.x;
        let min_y = min_y + offset.y;
        let max_y = max_y + offset.y;
        if !(min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite()) {
            return None;
        }
        let subpixel_pad = if format == Format::Subpixel { 1 } else { 0 };
        let left = (min_x.floor() as i32).checked_sub(subpixel_pad)?;
        let right = (max_x.ceil() as i32).checked_add(subpixel_pad)?;
        let width = u32::try_from(right.checked_sub(left)?).ok()?;
        let (top, height, shift_y) = match origin {
            Origin::TopLeft => {
                let top = min_y.floor() as i32;
                let bottom = max_y.ceil() as i32;
                let height = u32::try_from(bottom.checked_sub(top)?).ok()?;
                (top, height, total_offset.y - top as f32)
            }
            Origin::BottomLeft => {
                let bottom = min_y.floor() as i32;
                let top = max_y.ceil() as i32;
                let height = u32::try_from(top.checked_sub(bottom)?).ok()?;
                (top, height, top as f32 - total_offset.y)
            }
        };
        if width == 0
            || height == 0
            || width > MAX_AUTO_SIDE
            || height > MAX_AUTO_SIDE
            || checked_mask_bytes(width, height, format).is_none()
        {
            return None;
        }
        (
            Placement {
                left,
                top,
                width,
                height,
            },
            total_offset.x - left as f32,
            shift_y,
        )
    };

    Some(RenderPlan {
        placement,
        format,
        origin,
        fill,
        shift_x,
        shift_y,
        crisp_edges,
        embolden_aux,
        cell_accumulation,
    })
}

fn flatten_source(
    source: MaskSource<'_>,
    transform: Option<Transform>,
    out: &mut Vec<[f32; 4]>,
    bounds: &mut BoundsAcc,
) -> bool {
    match source {
        MaskSource::Commands(cmds) => flatten_commands(cmds, transform, out, bounds),
        MaskSource::Path(path) => flatten_path_buf(path, transform, out, bounds),
    }
}

fn build_stroked(
    source: MaskSource<'_>,
    res_scale: f32,
    stroke: &Stroke,
    dashes: &[f32],
    dash_offset: f32,
    scratch: &mut Scratch,
) -> bool {
    let res_scale = if res_scale.is_finite() && res_scale > 0.0 {
        res_scale
    } else {
        1.0
    };
    scratch.builder.clear();
    scratch.builder.set_keep_conics(false);
    scratch
        .builder
        .set_conic_tolerance((0.25 / res_scale).max(1e-4));

    match source {
        MaskSource::Commands(cmds) => {
            for &cmd in cmds {
                match cmd {
                    Command::MoveTo(p) => scratch.builder.move_to(p.x, p.y),
                    Command::LineTo(p) => scratch.builder.line_to(p.x, p.y),
                    Command::QuadTo(c, p) => scratch.builder.quad_to(c.x, c.y, p.x, p.y),
                    Command::CurveTo(c1, c2, p) => {
                        scratch.builder.cubic_to(c1.x, c1.y, c2.x, c2.y, p.x, p.y)
                    }
                    Command::Close => scratch.builder.close(),
                }
            }
        }
        MaskSource::Path(path) => {
            for seg in path.segments() {
                match seg {
                    Segment::MoveTo(p) => scratch.builder.move_to(p.x, p.y),
                    Segment::LineTo(p) => scratch.builder.line_to(p.x, p.y),
                    Segment::QuadTo(c, p) => scratch.builder.quad_to(c.x, c.y, p.x, p.y),
                    Segment::CubicTo(c1, c2, p) => {
                        scratch.builder.cubic_to(c1.x, c1.y, c2.x, c2.y, p.x, p.y)
                    }
                    Segment::ConicTo(c, p, w) => scratch.builder.conic_to(c.x, c.y, p.x, p.y, w),
                    Segment::Close => scratch.builder.close(),
                }
            }
        }
    }
    if !scratch.builder.finish_into(&mut scratch.path) {
        return false;
    }

    let use_dashed = if !dashes.is_empty() {
        let mut budget = 65_536usize;
        if measure_contours(
            &scratch.path,
            res_scale,
            &mut budget,
            &mut scratch.dash_scratch,
        )
        .is_some()
        {
            let intervals = if dashes.len() % 2 == 0 {
                dashes
            } else {
                scratch.dash_intervals.clear();
                scratch.dash_intervals.extend_from_slice(dashes);
                scratch.dash_intervals.extend_from_within(..);
                &scratch.dash_intervals
            };
            match emit_dashed(
                &mut scratch.dash_scratch,
                intervals,
                dash_offset,
                65_536,
                &mut scratch.dashed,
            ) {
                EmitDashResult::Dashed => true,
                EmitDashResult::Empty | EmitDashResult::BudgetExceeded => return false,
            }
        } else {
            return false;
        }
    } else {
        false
    };

    let src = if use_dashed {
        &scratch.dashed
    } else {
        &scratch.path
    };
    scratch
        .stroker
        .stroke_into(src, stroke, res_scale, &mut scratch.stroked)
}

fn execute_plan(
    plan: &RenderPlan,
    scratch: &mut Scratch,
    buffer: &mut [u8],
    pitch: Option<usize>,
) {
    rasterize_segments(&scratch.segments, plan, &mut scratch.scan, buffer, pitch);
    if plan.embolden_aux && !scratch.aux_segments.is_empty() {
        let Some(aux_len) =
            checked_mask_bytes(plan.placement.width, plan.placement.height, plan.format)
        else {
            return;
        };
        let Some(row_bytes) =
            (plan.placement.width as usize).checked_mul(plan.format.channels())
        else {
            return;
        };
        if scratch.aux_mask.len() < aux_len {
            scratch.aux_mask.resize(aux_len, 0);
        }
        rasterize_segments(
            &scratch.aux_segments,
            plan,
            &mut scratch.scan,
            &mut scratch.aux_mask[..aux_len],
            None,
        );
        let stride = pitch.unwrap_or(row_bytes).max(row_bytes);
        for row in 0..plan.placement.height as usize {
            let Some(start) = row.checked_mul(stride) else {
                break;
            };
            let Some(end) = start.checked_add(row_bytes) else {
                break;
            };
            let Some(dst) = buffer.get_mut(start..end) else {
                break;
            };
            let src = &scratch.aux_mask[row * row_bytes..(row + 1) * row_bytes];
            for (d, &s) in dst.iter_mut().zip(src) {
                if s > *d {
                    *d = s;
                }
            }
        }
    }
}