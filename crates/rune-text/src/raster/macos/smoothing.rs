//! macOS font smoothing as recovered from CoreGraphics (macOS 15.3, 24D60).
//!
//! CoreText's default grayscale antialiasing dilates each glyph outline before coverage. The
//! radius comes from the ink's linear-sRGB luminance bucket and the ppem ([`radius_for_bucket`]).
//! Every line and every x/y-monotonic cubic piece is translated by the signs of its direction:
//! sides move ±d, tops +2d, bottoms stay, with straight bevel connectors between pieces
//! ([`dilate`]). Integer sizes 7–18 then go through CoreGraphics' metric y autohinter
//! ([`hint`]), and curves are flattened with its tolerances ([`flatten`]) before `rune_svg::aaa` computes
//! coverage. Masks land within 3/255 of CoreGraphics; the rest is its fixed-point scan
//! conversion. Coordinates are device pixels, y up. The mixed f32/f64 arithmetic is
//! CoreGraphics' own and changes branch decisions, so keep it as written.

use rune_core::HashMap;

use skrifa::instance::{LocationRef, NormalizedCoord, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::raw::TableProvider;
use skrifa::{FontRef, GlyphId, MetadataProvider};
use rune_svg::aaa::{Mask, Scratch as MaskScratch};
use rune_svg::{Command, Format, Origin, Placement};

use crate::{Atlas, ColorSpan, Rasterized, Span};
use rune_core::color::Color;

#[path = "flatten.rs"]
mod flatten;
#[path = "hint.rs"]
mod hint;

#[cfg(test)]
pub(crate) use flatten::flatten;
pub(crate) use hint::{HintMetrics, autohint, eligible as hint_eligible, truetype_metrics};

/// Live heap bytes retained by macOS smoothing state (`inks`, cached per-face autohint metrics,
/// and reusable outline scratch buffers).
pub(crate) static SMOOTHING_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.text.smoothing");

/// Which stages of CoreGraphics' glyph pipeline run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ApplePipeline {
    /// The colour-keyed outline dilation: CoreText's font smoothing.
    pub dilate: bool,
    /// CoreGraphics' curve flattening; off, the analytic rasterizer flattens.
    pub flatten: bool,
    /// The y autohinter at integer ppem 7–18 with zero vertical phase.
    pub hint: bool,
}

impl ApplePipeline {
    /// CoreText with font smoothing on, the macOS default.
    pub const SMOOTHED: ApplePipeline = ApplePipeline { dilate: true, flatten: true, hint: true };
    /// CoreText with smoothing off (`CGContextSetShouldSmoothFonts(false)`, a browser's
    /// `-webkit-font-smoothing: antialiased`): it still flattens and autohints.
    pub const UNSMOOTHED: ApplePipeline = ApplePipeline { dilate: false, flatten: true, hint: true };

    /// A glyph key's tag for this pipeline.
    fn bits(self) -> u8 {
        (self.dilate as u8) | (self.flatten as u8) << 1 | (self.hint as u8) << 2
    }
}

/// Hint metrics kept per face (font, index, variation coordinates) before the cache restarts.
const MAX_FACES: usize = 256;
/// Upper bound on retained scratch buffer capacity before releasing back to `0` after an outlier
/// glyph (512 KiB avoids mid-frame thrashing on complex Arabic/Han glyphs).
const MAX_SCRATCH_BYTES: usize = 512 << 10;

pub(crate) type Point = [f64; 2];

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Cmd {
    Move(Point),
    Line(Point),
    Quad(Point, Point),
    Cubic(Point, Point, Point),
    Close,
}

pub(crate) type Path = Vec<Cmd>;

impl Cmd {
    fn map(self, f: impl Fn(Point) -> Point) -> Cmd {
        match self {
            Cmd::Move(a) => Cmd::Move(f(a)),
            Cmd::Line(a) => Cmd::Line(f(a)),
            Cmd::Quad(a, b) => Cmd::Quad(f(a), f(b)),
            Cmd::Cubic(a, b, c) => Cmd::Cubic(f(a), f(b), f(c)),
            Cmd::Close => Cmd::Close,
        }
    }

    fn end(self) -> Option<Point> {
        match self {
            Cmd::Move(p) | Cmd::Line(p) | Cmd::Quad(_, p) | Cmd::Cubic(_, _, p) => Some(p),
            Cmd::Close => None,
        }
    }
}

fn map_path_in_place(path: &mut [Cmd], f: impl Fn(Point) -> Point) {
    for c in path {
        *c = c.map(&f);
    }
}

/// Reusable outline and command buffers ping-ponged across stages of [`Smoothing::mask`].
#[derive(Default)]
struct SmoothingScratch {
    path_a: Path,
    path_b: Path,
    segs: Vec<(Point, Cmd)>,
    cmds: Vec<Command>,
    raster: MaskScratch,
    mask_buf: Vec<u8>,
}

impl SmoothingScratch {
    #[inline]
    fn heap_bytes(&self) -> usize {
        self.path_a
            .capacity()
            .saturating_mul(std::mem::size_of::<Cmd>())
            .saturating_add(self.path_b.capacity().saturating_mul(std::mem::size_of::<Cmd>()))
            .saturating_add(self.segs.capacity().saturating_mul(std::mem::size_of::<(Point, Cmd)>()))
            .saturating_add(self.cmds.capacity().saturating_mul(std::mem::size_of::<Command>()))
            .saturating_add(self.raster.heap_bytes())
            .saturating_add(self.mask_buf.capacity())
    }

    fn release(&mut self) {
        self.path_a = Vec::new();
        self.path_b = Vec::new();
        self.segs = Vec::new();
        self.cmds = Vec::new();
        self.raster.reset();
        self.mask_buf = Vec::new();
    }

    fn finish_call(&mut self) {
        self.path_a.clear();
        self.path_b.clear();
        self.segs.clear();
        self.cmds.clear();
        self.raster.clear();
        self.mask_buf.clear();
        if self.heap_bytes() > MAX_SCRATCH_BYTES {
            self.release();
        }
    }
}

/// How the CoreGraphics pipeline is held on [`Smoothing`]: either resolved or deferred until
/// first observation. Deferring `FontSmoothing::On` when `respect_user_smoothing` is true keeps
/// `TextSystem` construction, headless runtimes, and layout-only tests from calling macOS
/// `CFPreferencesCopyAppValue` (which makes CoreFoundation resolve the main bundle and scan
/// the executable's entire directory).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PipelineState {
    /// `FontSmoothing::On` honouring macOS `AppleFontSmoothing`, not yet queried.
    Deferred,
    /// Concrete pipeline (for any mode other than `On`, when `respect_user_smoothing` is
    /// false, after first resolution, or when pinned by `set_apple_pipeline`).
    Resolved(ApplePipeline),
}

impl PipelineState {
    #[inline]
    pub(crate) fn from_mode(mode: crate::FontSmoothing, respect_user_smoothing: bool) -> Self {
        if respect_user_smoothing && mode == crate::FontSmoothing::On {
            Self::Deferred
        } else {
            Self::Resolved(mode.pipeline_with_user_smoothing(true))
        }
    }
}

/// The selected pipeline, per-ink dilation state and the autohinter's per-face metrics.
pub(crate) struct Smoothing {
    pipeline: PipelineState,
    /// Luminance bucket per `Ink`: 0 is the element's colour, n is `spans[n - 1]`'s.
    inks: Vec<u8>,
    metrics: HashMap<(u64, u32, u64), Option<HintMetrics>>,
    scratch: SmoothingScratch,
    gauge: procwatch::Lease,
}

impl Default for Smoothing {
    fn default() -> Self {
        Smoothing {
            pipeline: PipelineState::from_mode(crate::FontSmoothing::default(), true),
            inks: Vec::new(),
            metrics: HashMap::default(),
            scratch: SmoothingScratch::default(),
            gauge: procwatch::Lease::empty(&SMOOTHING_GAUGE),
        }
    }
}

/// One glyph to rasterize: `key` names the face for the metrics cache.
pub(crate) struct Job<'a> {
    pub font: &'a FontRef<'a>,
    pub key: (u64, u32, u64),
    pub coords: &'a [i16],
    pub glyph: u16,
    pub ppem: f32,
    pub phase_x: f32,
    /// Device px the mask is moved down after hinting, so a gliding glyph keeps its shape.
    pub shift_y: f32,
    pub radius: f64,
    pub skew: u8,
}

impl Smoothing {
    /// Live heap bytes retained by ink buckets, cached per-face autohint metrics, and reusable
    /// outline scratch buffers.
    pub(crate) fn heap_bytes(&self) -> usize {
        self.inks
            .capacity()
            .saturating_add(crate::layout::cache::hashbrown_map_bytes(
                self.metrics.capacity(),
                std::mem::size_of::<((u64, u32, u64), Option<HintMetrics>)>(),
            ))
            .saturating_add(self.scratch.heap_bytes())
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.gauge.set(self.heap_bytes());
        }
    }

    #[inline]
    pub(crate) fn pipeline(&self) -> ApplePipeline {
        match self.pipeline {
            PipelineState::Resolved(p) => p,
            PipelineState::Deferred => crate::FontSmoothing::On.pipeline(),
        }
    }

    #[inline]
    pub(crate) fn resolve(&mut self) -> ApplePipeline {
        match self.pipeline {
            PipelineState::Resolved(p) => p,
            PipelineState::Deferred => {
                let p = crate::FontSmoothing::On.pipeline();
                self.pipeline = PipelineState::Resolved(p);
                p
            }
        }
    }

    #[inline]
    pub(crate) fn state(&self) -> PipelineState {
        self.pipeline
    }

    #[inline]
    pub(crate) fn set_state(&mut self, state: PipelineState) {
        self.pipeline = state;
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: ApplePipeline) {
        self.pipeline = PipelineState::Resolved(pipeline);
    }

    /// The glyph key's pipeline tag: glyphs from different pipelines never share masks.
    pub(crate) fn key(&mut self) -> u8 {
        self.resolve().bits()
    }

    /// The colours the next glyphs draw in, which choose their dilation.
    pub(crate) fn set_inks(&mut self, element: Color, spans: &[Span]) {
        let base = color_bucket(element);
        self.inks.clear();
        self.inks.push(base);
        self.inks.extend(spans.iter().map(|s| s.color.map_or(base, color_bucket)));
        self.sync_gauge();
    }

    /// Like [`Self::set_inks`], reading compact 24-byte [`ColorSpan`]s directly.
    pub(crate) fn set_color_inks(&mut self, element: Color, spans: &[ColorSpan]) {
        let base = color_bucket(element);
        self.inks.clear();
        self.inks.push(base);
        self.inks.extend(spans.iter().map(|s| color_bucket(s.color)));
        self.sync_gauge();
    }

    /// Each `Ink`'s luminance bucket, as [`Self::set_inks`] last chose them.
    pub(crate) fn inks(&self) -> &[u8] { &self.inks }

    pub(crate) fn trim(&mut self) {
        let cap = self.inks.len().saturating_mul(2).max(16);
        if self.inks.capacity() > cap {
            self.inks.shrink_to(cap);
        }
        self.scratch.release();
        self.sync_gauge();
    }

    /// Frees per-ink luminance buckets, cached per-face autohint metrics, and reusable outline
    /// scratch buffers while preserving the resolved smoothing pipeline (`TextSystem::release_hidden`).
    pub(crate) fn release(&mut self) {
        self.inks = Vec::new();
        self.metrics = HashMap::default();
        self.scratch.release();
        self.sync_gauge();
    }

    /// The dilation radius of a glyph in `ink` at `ppem` device px (0 without the dilation
    /// stage). The radius, not the bucket, keys the atlas: buckets that reach the cap share
    /// masks.
    pub(crate) fn radius(&mut self, ink: u32, ppem: f32) -> f64 {
        if !self.resolve().dilate { return 0.0; }
        let bucket = self.inks.get(ink as usize).or(self.inks.first()).copied().unwrap_or(0);
        radius_for_bucket(ppem as f64, bucket)
    }

    fn face_metrics(&mut self, font: &FontRef<'_>, key: (u64, u32, u64), coords: &[i16]) -> Option<HintMetrics> {
        let at_cap = self.metrics.len() >= MAX_FACES;
        let out = match self.metrics.entry(key) {
            std::collections::hash_map::Entry::Occupied(occ) => return *occ.get(),
            std::collections::hash_map::Entry::Vacant(vac) => {
                let m = truetype_metrics(font, coords);
                if !at_cap {
                    *vac.insert(m)
                } else {
                    self.metrics.clear();
                    self.metrics.insert(key, m);
                    m
                }
            }
        };
        self.sync_gauge();
        out
    }

    /// The y autohint `mask` applies to an upright glyph of face `key` at `ppem` dilated by
    /// `radius`, for a glyph drawn from its outline instead.
    pub(crate) fn hint(&mut self, font: &FontRef<'_>, key: (u64, u32, u64), coords: &[i16], ppem: f64, radius: f64) -> Option<hint::HintTransform> {
        let pipeline = self.resolve();
        if !pipeline.hint || !hint::eligible(ppem) {
            return None;
        }
        let metrics = self.face_metrics(font, key, coords)?;
        autohint(metrics, ppem, if pipeline.dilate { radius } else { 0.0 })
    }

    /// Read-only counterpart to [`Self::hint`] for on-demand `Residency::GpuMask` reconstruction
    /// from `&TextSystem` (`copy_glyph_mask` / `reconstruct_gpu_mask`), evaluating with the exact
    /// `pipeline` that originally rasterized the mask.
    pub(crate) fn hint_readonly(&self, pipeline: ApplePipeline, font: &FontRef<'_>, key: (u64, u32, u64), coords: &[i16], ppem: f64, radius: f64) -> Option<hint::HintTransform> {
        if !pipeline.hint || !hint::eligible(ppem) {
            return None;
        }
        let metrics = self.metrics.get(&key).copied().unwrap_or_else(|| truetype_metrics(font, coords))?;
        autohint(metrics, ppem, if pipeline.dilate { radius } else { 0.0 })
    }

    pub(crate) fn rasterize(&mut self, atlas: &mut Atlas, job: Job<'_>) -> Rasterized {
        let placed = match self.rasterize_into_scratch(&job) {
            Some(at) if at.width > 0 && at.height > 0 && self.scratch.mask_buf.iter().any(|&c| c != 0) => {
                match atlas.put(at.width, at.height, &self.scratch.mask_buf, at.left, at.top) {
                    Some(g) => Rasterized::Placed(g),
                    None => Rasterized::Unplaced,
                }
            }
            _ => Rasterized::Empty,
        };
        self.scratch.finish_call();
        self.sync_gauge();
        placed
    }

    /// The glyph's coverage and placement (`top` is rows above the baseline).
    #[cfg(test)]
    pub(crate) fn mask(&mut self, job: &Job<'_>) -> Option<(Vec<u8>, Placement)> {
        let out = self.rasterize_into_scratch(job).map(|at| (self.scratch.mask_buf.clone(), at));
        self.scratch.finish_call();
        self.sync_gauge();
        out
    }

    fn rasterize_into_scratch(&mut self, job: &Job<'_>) -> Option<Placement> {
        let pipeline = self.resolve();
        if !design_outline_into(job.font, job.coords, job.glyph, job.ppem as f64, &mut self.scratch.path_a) {
            return None;
        }
        if job.skew != 0 {
            let t = (job.skew as f64).to_radians().tan();
            map_path_in_place(&mut self.scratch.path_a, |p| [p[1].mul_add(t, p[0]), p[1]]);
        }
        // The autohinter needs an axis-aligned em matrix, which an oblique isn't.
        let metrics = if pipeline.hint && job.skew == 0 && hint::eligible(job.ppem as f64) {
            self.face_metrics(job.font, job.key, job.coords)
        } else {
            None
        };
        prepare_outline_into(
            &mut self.scratch,
            pipeline,
            job.ppem as f64,
            job.radius,
            [job.phase_x as f64, 0.0],
            metrics,
        );
        if job.shift_y != 0.0 {
            let dy = -job.shift_y as f64;
            map_path_in_place(&mut self.scratch.path_a, |v| [v[0], v[1] + dy]);
        }
        (!self.scratch.path_a.is_empty()).then(|| {
            mask_with_cmds_into(
                &self.scratch.path_a,
                &mut self.scratch.cmds,
                &mut self.scratch.raster,
                &mut self.scratch.mask_buf,
            )
        })
    }
}

struct DesignPen<'a> {
    scale: f64,
    path: &'a mut Path,
}

impl DesignPen<'_> {
    fn p(&self, x: f32, y: f32) -> Point { [x as f64 * self.scale, y as f64 * self.scale] }
}

impl OutlinePen for DesignPen<'_> {
    fn move_to(&mut self, x: f32, y: f32) { let a = self.p(x, y); self.path.push(Cmd::Move(a)); }
    fn line_to(&mut self, x: f32, y: f32) { let a = self.p(x, y); self.path.push(Cmd::Line(a)); }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let (a, b) = (self.p(cx0, cy0), self.p(x, y));
        self.path.push(Cmd::Quad(a, b));
    }
    fn curve_to(&mut self, c0x: f32, c0y: f32, c1x: f32, c1y: f32, x: f32, y: f32) {
        let (a, b, c) = (self.p(c0x, c0y), self.p(c1x, c1y), self.p(x, y));
        self.path.push(Cmd::Cubic(a, b, c));
    }
    fn close(&mut self) { self.path.push(Cmd::Close); }
}

/// Writes `glyph`'s unhinted outline at `ppem` into `out` after clearing it, returning `false`
/// (with `out` cleared) if the face or glyph cannot be drawn.
fn design_outline_into(font: &FontRef<'_>, coords: &[i16], glyph: u16, ppem: f64, out: &mut Path) -> bool {
    out.clear();
    let Ok(head) = font.head() else { return false };
    let upem = head.units_per_em();
    let Some(g) = font.outline_glyphs().get(GlyphId::new(glyph as u32)) else { return false };
    let mut stack_loc = [NormalizedCoord::default(); 16];
    let heap_loc: Vec<NormalizedCoord>;
    let location: &[NormalizedCoord] = if coords.len() <= stack_loc.len() {
        for (dst, &src) in stack_loc.iter_mut().zip(coords) {
            *dst = NormalizedCoord::from_bits(src);
        }
        &stack_loc[..coords.len()]
    } else {
        heap_loc = coords.iter().map(|&c| NormalizedCoord::from_bits(c)).collect();
        &heap_loc
    };
    let mut pen = DesignPen { scale: ppem / upem as f64, path: out };
    if g.draw(DrawSettings::unhinted(Size::new(upem as f32), LocationRef::new(location)), &mut pen).is_err() {
        pen.path.clear();
        return false;
    }
    true
}

/// `glyph`'s unhinted outline at `ppem`, extracted at units-per-em and scaled in f64: f32
/// final-size extraction rounds early enough to move CoreGraphics' branch decisions.
#[cfg(test)]
pub(crate) fn design_outline(font: &FontRef<'_>, coords: &[i16], glyph: u16, ppem: f64) -> Option<Path> {
    let mut path = Path::new();
    design_outline_into(font, coords, glyph, ppem, &mut path).then_some(path)
}

fn prepare_outline_into(
    scratch: &mut SmoothingScratch,
    pipeline: ApplePipeline,
    ppem: f64,
    radius: f64,
    phase: Point,
    metrics: Option<HintMetrics>,
) {
    // Always add `phase` even when zero: IEEE-754 `-0.0 + 0.0` normalizes to `+0.0`.
    map_path_in_place(&mut scratch.path_a, |v| [v[0] + phase[0], v[1] + phase[1]]);
    let radius = if pipeline.dilate {
        dilate_into(scratch, radius, radius);
        radius
    } else {
        0.0
    };
    if pipeline.hint && phase[1] == 0.0 && let Some(t) = metrics.and_then(|m| autohint(m, ppem, radius)) {
        map_path_in_place(&mut scratch.path_a, |v| [v[0], t.apply(v[1])]);
    }
    if pipeline.flatten {
        flatten::flatten_into(&scratch.path_a, &mut scratch.path_b);
        std::mem::swap(&mut scratch.path_a, &mut scratch.path_b);
    }
}

/// Steps 2–5 of the recipe, each stage as `pipeline` selects: fractional origin first, then
/// dilation by `radius`, the autohinter (with the same radius, 0 undilated) when `metrics` is
/// given and the vertical phase is zero, and CoreGraphics' flattening into lines.
#[cfg(test)]
pub(crate) fn prepare_outline(path: &[Cmd], pipeline: ApplePipeline, ppem: f64, radius: f64, phase: Point, metrics: Option<HintMetrics>) -> Path {
    let mut scratch = SmoothingScratch::default();
    scratch.path_a.extend_from_slice(path);
    prepare_outline_into(&mut scratch, pipeline, ppem, radius, phase, metrics);
    scratch.path_a
}

fn mask_with_cmds_into(path: &[Cmd], cmds: &mut Vec<Command>, raster: &mut MaskScratch, out: &mut Vec<u8>) -> Placement {
    let p = |v: Point| rune_svg::Point::new(v[0] as f32, v[1] as f32);
    cmds.clear();
    cmds.reserve(path.len());
    cmds.extend(path.iter().map(|c| match *c {
        Cmd::Move(a) => Command::MoveTo(p(a)),
        Cmd::Line(a) => Command::LineTo(p(a)),
        Cmd::Quad(a, b) => Command::QuadTo(p(a), p(b)),
        Cmd::Cubic(a, b, c) => Command::CurveTo(p(a), p(b), p(c)),
        Cmd::Close => Command::Close,
    }));
    // CoreGraphics accumulates signed edge coverage per pixel (like FreeType ftgrays), so
    // dilated concave bevel self-overlaps add ~3/255 at inner corners.
    Mask::with_scratch(&cmds[..], raster)
        .format(Format::Alpha)
        .origin(Origin::BottomLeft)
        .cell_accumulation(true)
        .render_into_vec(out)
}

/// Analytic area coverage of a prepared (y-up) outline, flattened if it still has curves.
#[cfg(test)]
pub(crate) fn mask(path: &[Cmd]) -> (Vec<u8>, Placement) {
    let mut scratch = SmoothingScratch::default();
    let at = mask_with_cmds_into(path, &mut scratch.cmds, &mut scratch.raster, &mut scratch.mask_buf);
    (scratch.mask_buf, at)
}

/// Encoded sRGB to linear; Rune's colours are already linear, so only the captures need it.
#[cfg(test)]
pub(crate) fn srgb_to_linear(v: f64) -> f64 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

/// The bucket (q × 4) of a linear-sRGB colour: Rec. 709 luminance rounded to quarters, half
/// away from zero. Alpha and the background play no part.
pub(crate) fn luminance_bucket([r, g, b]: [f64; 3]) -> u8 {
    let y = b.mul_add(0.0722, r.mul_add(0.2126, g * 0.7152));
    (y * 4.0).round().clamp(0.0, 4.0) as u8
}

pub(crate) fn color_bucket(c: Color) -> u8 {
    luminance_bucket([c.r, c.g, c.b].map(f64::from))
}

/// `min(ppem · (0.0058 + 0.01 q), 0.3f)`: a radius, not total growth. The cap is the f32
/// literal 0.3 widened to f64, and there is no ppem cutoff.
pub(crate) fn radius_for_bucket(ppem: f64, bucket: u8) -> f64 {
    ((bucket.min(4) as f64 * 0.25).mul_add(0.010000000000000002, 0.0058) * ppem).min(0.3f32 as f64)
}

fn f32p(p: Point) -> Point {
    p.map(|v| v as f32 as f64)
}

fn lerp(a: Point, b: Point, t: f64) -> Point {
    [(b[0] - a[0]).mul_add(t, a[0]), (b[1] - a[1]).mul_add(t, a[1])]
}

fn split(p: [Point; 4], t: f64) -> ([Point; 4], [Point; 4]) {
    let a = lerp(p[0], p[1], t);
    let b = lerp(p[1], p[2], t);
    let c = lerp(p[2], p[3], t);
    let d = lerp(a, b, t);
    let e = lerp(b, c, t);
    let f = lerp(d, e, t);
    ([p[0], a, d, f], [f, e, c, p[3]])
}

/// Derivative roots of a cubic along `axis` inside 1e-10..=0.9999999999, sorted ascending and
/// deduplicated without heap allocation.
fn roots(p: [Point; 4], axis: usize) -> (Option<f64>, Option<f64>) {
    let valid = |t: f64| (t.is_finite() && t >= 1e-10 && t <= 0.9999999999).then_some(t);
    let [p0, p1, p2, p3] = p.map(|v| v[axis]);
    let a = (p1 - p2).mul_add(3.0, p3 - p0);
    let b = p1.mul_add(-2.0, p0 + p2);
    let disc = (p0 - p1).mul_add(p3, p2.mul_add(p2 - p0, (p1 - p2) * p1));
    if disc < 0.0 {
        return (None, None);
    }
    if a == 0.0 {
        return if b == 0.0 { (None, None) } else { (valid((p0 - p1) * 0.5 / b), None) };
    }
    if b == 0.0 && disc == 0.0 {
        return (None, None);
    }
    let q = -(if b < 0.0 { -1.0f64 } else { 1.0f64 }).mul_add(disc.sqrt(), b);
    // CoreGraphics' second root divides the y delta p1.y - p0.y for both axes; the
    // x-split stage inherits that quirk, which the reference reproduces.
    match (valid(q / a), valid((p[1][1] - p[0][1]) / q)) {
        (None, None) => (None, None),
        (Some(t), None) | (None, Some(t)) => (Some(t), None),
        (Some(t0), Some(t1)) => {
            let (lo, hi) = if t0.total_cmp(&t1).is_gt() { (t1, t0) } else { (t0, t1) };
            if (hi - lo).abs() < 1e-12 { (Some(lo), None) } else { (Some(lo), Some(hi)) }
        }
    }
}

fn for_each_monotonic_part(p: [Point; 4], axis: usize, mut emit: impl FnMut([Point; 4])) {
    let mut prev = 0.0;
    let mut rem = p;
    let (r0, r1) = roots(p, axis);
    for t in r0.into_iter().chain(r1) {
        let (a, b) = split(rem, (t - prev) / (1.0 - prev));
        emit(a);
        rem = b;
        prev = t;
    }
    emit(rem);
}

fn signed_area(path: &[Cmd]) -> f64 {
    let mut area = 0.0;
    let mut prev = [0.0; 2];
    let mut first = prev;
    for c in path {
        match *c {
            Cmd::Move(p) => {
                prev = p;
                first = p;
            }
            Cmd::Line(p) => {
                area += prev[0] * p[1] - p[0] * prev[1];
                prev = p;
            }
            Cmd::Quad(q, p) => {
                area += curve_area([prev, lerp(prev, q, 2.0 / 3.0), lerp(p, q, 2.0 / 3.0), p]);
                prev = p;
            }
            Cmd::Cubic(a, b, p) => {
                area += curve_area([prev, a, b, p]);
                prev = p;
            }
            Cmd::Close => {
                area += prev[0] * first[1] - first[0] * prev[1];
                prev = first;
            }
        }
    }
    area
}

fn reverse_contours_into(path: &[Cmd], segs: &mut Vec<(Point, Cmd)>, out: &mut Path) {
    fn flush(segs: &mut Vec<(Point, Cmd)>, out: &mut Path, cur: Point) {
        if segs.is_empty() {
            return;
        }
        out.push(Cmd::Move(cur));
        for (p, c) in segs.drain(..).rev() {
            out.push(match c {
                Cmd::Quad(a, _) => Cmd::Quad(a, p),
                Cmd::Cubic(a, b, _) => Cmd::Cubic(b, a, p),
                _ => Cmd::Line(p),
            });
        }
        out.push(Cmd::Close);
    }
    out.clear();
    segs.clear();
    let mut start = [0.0; 2];
    let mut cur = start;
    for c in path {
        match *c {
            Cmd::Move(p) => {
                flush(segs, out, cur);
                start = p;
                cur = p;
            }
            Cmd::Close => {
                flush(segs, out, cur);
                cur = start;
            }
            _ => {
                segs.push((cur, *c));
                cur = c.end().unwrap_or(cur);
            }
        }
    }
    flush(segs, out, cur);
}

fn normalize_into(scratch: &mut SmoothingScratch) {
    if signed_area(&scratch.path_a) >= 0.0 {
        return;
    }
    reverse_contours_into(&scratch.path_a, &mut scratch.segs, &mut scratch.path_b);
    std::mem::swap(&mut scratch.path_a, &mut scratch.path_b);
}

/// The whole glyph turned to positive signed area: all contours reverse together, so holes
/// keep winding against the outer contours.
#[cfg(test)]
pub(crate) fn normalize(path: &[Cmd]) -> Path {
    let mut scratch = SmoothingScratch::default();
    scratch.path_a.extend_from_slice(path);
    normalize_into(&mut scratch);
    scratch.path_a
}

/// Signed area integral of a cubic Bezier, exact in its polynomial form.
fn curve_area(p: [Point; 4]) -> f64 {
    let mut a = [[0.0; 2]; 4];
    for k in 0..2 {
        a[0][k] = p[0][k];
        a[1][k] = 3.0 * (p[1][k] - p[0][k]);
        a[2][k] = 3.0 * (p[0][k] - 2.0 * p[1][k] + p[2][k]);
        a[3][k] = -p[0][k] + 3.0 * p[1][k] - 3.0 * p[2][k] + p[3][k];
    }
    let mut area = 0.0;
    for (i, ai) in a.iter().enumerate() {
        for (j, aj) in a.iter().enumerate().skip(1) {
            area += (ai[0] * aj[1] - ai[1] * aj[0]) * j as f64 / (i + j) as f64;
        }
    }
    area
}

struct Dilator {
    out: Path,
    cur: Point,
    first: Point,
    started: bool,
    dx: f32,
    dy: f32,
}

impl Dilator {
    /// One translated piece from `cur` to `to`, joined to the previous one by a line.
    fn emit(&mut self, to: Point, controls: Option<(Point, Point)>) {
        let sign = |v: f32| if v > 0.0 { 1.0 } else if v < 0.0 { -1.0 } else { 0.0 };
        let delta = [(to[0] - self.cur[0]) as f32, (to[1] - self.cur[1]) as f32];
        let (sx, sy, dy) = (sign(delta[1]) * self.dx, -sign(delta[0]) * self.dy, self.dy);
        let start = [((self.cur[0] as f32 + sx) + 0.0) as f64, ((self.cur[1] as f32 + sy) + dy) as f64];
        self.out.push(if self.started { Cmd::Line(start) } else { Cmd::Move(start) });
        self.started = true;
        let shift = |p: Point| [(sx as f64 + p[0]) + 0.0, (sy as f64 + p[1]) + dy as f64];
        self.out.push(match controls {
            Some((a, b)) => Cmd::Cubic(shift(a), shift(b), shift(to)),
            None => Cmd::Line(shift(to)),
        });
        self.cur = f32p(to);
    }

    fn close(&mut self) {
        if self.started {
            self.emit(self.first, None);
            self.out.push(Cmd::Close);
            self.started = false;
        }
    }

    fn cubic(&mut self, p: [Point; 4]) {
        for_each_monotonic_part(p, 0, |xpart| {
            for_each_monotonic_part(xpart, 1, |part| {
                self.emit(part[3], Some((part[1], part[2])));
            });
        });
    }
}

fn dilate_into(scratch: &mut SmoothingScratch, dx: f64, dy: f64) {
    normalize_into(scratch);
    let mut out = std::mem::take(&mut scratch.path_b);
    out.clear();
    let mut d = Dilator { out, cur: [0.0; 2], first: [0.0; 2], started: false, dx: dx as f32, dy: dy as f32 };
    for &c in &scratch.path_a {
        match c {
            Cmd::Move(p) => {
                d.close();
                d.cur = f32p(p);
                d.first = d.cur;
            }
            Cmd::Line(p) => d.emit(p, None),
            Cmd::Quad(q, p) => {
                let qc = q.map(|x| (2.0 * x / 3.0) as f32);
                let a = [(d.cur[0] as f32 / 3.0 + qc[0]) as f64, (d.cur[1] as f32 / 3.0 + qc[1]) as f64];
                let b = [p[0] / 3.0 + qc[0] as f64, p[1] / 3.0 + qc[1] as f64];
                d.cubic([d.cur, a, b, p]);
            }
            Cmd::Cubic(a, b, p) => d.cubic([d.cur, a, b, p]),
            Cmd::Close => d.close(),
        }
    }
    d.close();
    scratch.path_b = d.out;
    std::mem::swap(&mut scratch.path_a, &mut scratch.path_b);
}

/// CoreGraphics' direction-sign dilation by radii `dx`, `dy` (y also gains +dy). Quadratics
/// become cubics; cubics split at x then y extrema; pieces join with bevel lines.
#[cfg(test)]
pub(crate) fn dilate(path: &[Cmd], dx: f64, dy: f64) -> Path {
    let mut scratch = SmoothingScratch::default();
    scratch.path_a.extend_from_slice(path);
    dilate_into(&mut scratch, dx, dy);
    scratch.path_a
}

#[cfg(test)]
#[path = "smoothing_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "smoothing_scratch_tests.rs"]
mod scratch_tests;
