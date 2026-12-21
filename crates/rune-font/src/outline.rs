use crate::gvar::Point;

/// Sink receiving emitted glyph outline commands (y-up font units or scaled units).
pub trait OutlineSink {
    fn move_to(&mut self, x: f32, y: f32);
    fn line_to(&mut self, x: f32, y: f32);
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32);
    fn curve_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32);
    fn close(&mut self);
}

/// Transparent `Sized` forwarder allowing `?Sized` [`OutlineSink`] references to coerce into
/// `&mut dyn OutlineSink` without heap allocation.
#[repr(transparent)]
pub(crate) struct DynSink<'a, S: OutlineSink + ?Sized>(pub(crate) &'a mut S);

impl<S: OutlineSink + ?Sized> OutlineSink for DynSink<'_, S> {
    #[inline]
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }

    #[inline]
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }

    #[inline]
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.0.quad_to(cx, cy, x, y);
    }

    #[inline]
    fn curve_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        self.0.curve_to(c1x, c1y, c2x, c2y, x, y);
    }

    #[inline]
    fn close(&mut self) {
        self.0.close();
    }
}

/// Axis-aligned bounding box in font units (or scaled units for scaled emission).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x_min: f32,
    pub y_min: f32,
    pub x_max: f32,
    pub y_max: f32,
}

/// Horizontal metrics and optional ink bounding box returned after outlining a glyph.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GlyphMetrics {
    pub advance_width: f32,
    pub lsb: f32,
    pub bbox: Option<Rect>,
}

#[inline]
fn include_bbox(bbox: &mut Option<Rect>, x: f32, y: f32) {
    if !x.is_finite() || !y.is_finite() {
        return;
    }
    match bbox {
        Some(r) => {
            if x < r.x_min {
                r.x_min = x;
            }
            if y < r.y_min {
                r.y_min = y;
            }
            if x > r.x_max {
                r.x_max = x;
            }
            if y > r.y_max {
                r.y_max = y;
            }
        }
        None => {
            *bbox = Some(Rect {
                x_min: x,
                y_min: y,
                x_max: x,
                y_max: y,
            });
        }
    }
}

pub(crate) fn points_x_min(points: &[Point]) -> Option<f32> {
    let mut min_x: Option<f32> = None;
    for pt in points {
        if !pt.x.is_finite() || !pt.y.is_finite() {
            continue;
        }
        min_x = Some(match min_x {
            Some(cur) if cur <= pt.x => cur,
            _ => pt.x,
        });
    }
    min_x
}

pub(crate) fn compute_bbox(points: &[Point]) -> Option<Rect> {
    let mut bbox = None;
    for &pt in points {
        include_bbox(&mut bbox, pt.x, pt.y);
    }
    bbox
}

#[inline(never)]
pub(crate) fn emit_contours(
    points: &[Point],
    contour_ends: &[usize],
    sink: &mut dyn OutlineSink,
) {
    let mut start = 0usize;
    for &end in contour_ends {
        if end < start || end >= points.len() {
            return;
        }
        emit_contour(&points[start..=end], sink);
        start = end + 1;
    }
}

fn emit_contour(pts: &[Point], sink: &mut dyn OutlineSink) {
    let n = pts.len();
    if n < 2 {
        return;
    }
    match pts.iter().position(|p| p.on_curve) {
        None => {
            let last = pts[n - 1];
            let first = pts[0];
            sink.move_to(0.5 * (last.x + first.x), 0.5 * (last.y + first.y));
            for i in 0..n {
                let cur = pts[i];
                let next = pts[if i + 1 == n { 0 } else { i + 1 }];
                sink.quad_to(
                    cur.x,
                    cur.y,
                    0.5 * (cur.x + next.x),
                    0.5 * (cur.y + next.y),
                );
            }
            sink.close();
        }
        Some(start_idx) => {
            let origin = pts[start_idx];
            sink.move_to(origin.x, origin.y);
            let mut pending: Option<(f32, f32)> = None;
            for step in 1..n {
                let p = pts[(start_idx + step) % n];
                if p.on_curve {
                    if let Some((cx, cy)) = pending.take() {
                        sink.quad_to(cx, cy, p.x, p.y);
                    } else {
                        sink.line_to(p.x, p.y);
                    }
                } else {
                    if let Some((cx, cy)) = pending {
                        sink.quad_to(cx, cy, 0.5 * (cx + p.x), 0.5 * (cy + p.y));
                    }
                    pending = Some((p.x, p.y));
                }
            }
            if let Some((cx, cy)) = pending {
                sink.quad_to(cx, cy, origin.x, origin.y);
            }
            sink.close();
        }
    }
}

pub(crate) struct ScaledSink<'a, S: OutlineSink + ?Sized> {
    pub inner: &'a mut S,
    pub scale: f32,
    pub overflowed: bool,
}

impl<S: OutlineSink + ?Sized> ScaledSink<'_, S> {
    #[inline]
    fn map(&mut self, v: f32) -> Option<f32> {
        let scaled = v * self.scale;
        if scaled.is_finite() {
            Some(scaled)
        } else {
            self.overflowed = true;
            None
        }
    }
}

impl<S: OutlineSink + ?Sized> OutlineSink for ScaledSink<'_, S> {
    #[inline]
    fn move_to(&mut self, x: f32, y: f32) {
        if self.overflowed {
            return;
        }
        if let (Some(x), Some(y)) = (self.map(x), self.map(y)) {
            self.inner.move_to(x, y);
        }
    }

    #[inline]
    fn line_to(&mut self, x: f32, y: f32) {
        if self.overflowed {
            return;
        }
        if let (Some(x), Some(y)) = (self.map(x), self.map(y)) {
            self.inner.line_to(x, y);
        }
    }

    #[inline]
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        if self.overflowed {
            return;
        }
        if let (Some(cx), Some(cy), Some(x), Some(y)) =
            (self.map(cx), self.map(cy), self.map(x), self.map(y))
        {
            self.inner.quad_to(cx, cy, x, y);
        }
    }

    #[inline]
    fn curve_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        if self.overflowed {
            return;
        }
        if let (Some(c1x), Some(c1y), Some(c2x), Some(c2y), Some(x), Some(y)) = (
            self.map(c1x),
            self.map(c1y),
            self.map(c2x),
            self.map(c2y),
            self.map(x),
            self.map(y),
        ) {
            self.inner.curve_to(c1x, c1y, c2x, c2y, x, y);
        }
    }

    #[inline]
    fn close(&mut self) {
        if !self.overflowed {
            self.inner.close();
        }
    }
}

/// Wrapper sink that tracks the control-polygon bounding box while forwarding all commands.
pub(crate) struct BboxSink<'a, S: OutlineSink + ?Sized> {
    pub inner: &'a mut S,
    pub bbox: Option<Rect>,
}

impl<'a, S: OutlineSink + ?Sized> BboxSink<'a, S> {
    #[inline]
    pub fn new(inner: &'a mut S) -> Self {
        Self { inner, bbox: None }
    }

    #[inline]
    fn include(&mut self, x: f32, y: f32) {
        include_bbox(&mut self.bbox, x, y);
    }
}

impl<S: OutlineSink + ?Sized> OutlineSink for BboxSink<'_, S> {
    #[inline]
    fn move_to(&mut self, x: f32, y: f32) {
        self.include(x, y);
        self.inner.move_to(x, y);
    }

    #[inline]
    fn line_to(&mut self, x: f32, y: f32) {
        self.include(x, y);
        self.inner.line_to(x, y);
    }

    #[inline]
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.include(cx, cy);
        self.include(x, y);
        self.inner.quad_to(cx, cy, x, y);
    }

    #[inline]
    fn curve_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        self.include(c1x, c1y);
        self.include(c2x, c2y);
        self.include(x, y);
        self.inner.curve_to(c1x, c1y, c2x, c2y, x, y);
    }

    #[inline]
    fn close(&mut self) {
        self.inner.close();
    }
}

/// Emits the outline of `gid` in unscaled font units (y-up) at `coords`.
///
/// Dispatches automatically to `CFF2` or `CFF ` when present (or for `OTTO` fonts), and
/// otherwise decodes TrueType `loca`/`glyf` outlines (with optional `gvar` deltas).
#[inline]
pub fn outline_glyph<S: OutlineSink + ?Sized>(
    font: &crate::sfnt::FontRef<'_>,
    gid: crate::be::GlyphId,
    coords: &[crate::be::F2Dot14],
    scratch: &mut crate::glyf::GlyphScratch,
    sink: &mut S,
) -> Result<GlyphMetrics, crate::error::FontError> {
    outline_glyph_dyn(font, gid, coords, scratch, &mut DynSink(sink))
}

#[inline(never)]
pub(crate) fn outline_glyph_dyn(
    font: &crate::sfnt::FontRef<'_>,
    gid: crate::be::GlyphId,
    coords: &[crate::be::F2Dot14],
    scratch: &mut crate::glyf::GlyphScratch,
    sink: &mut dyn OutlineSink,
) -> Result<GlyphMetrics, crate::error::FontError> {
    if font.table_record(crate::be::tags::CFF2).is_some() {
        return crate::cff::outline_cff2_from_font(font, gid, coords, &mut scratch.cff, sink);
    }
    if font.table_record(crate::be::tags::CFF).is_some() {
        return crate::cff::outline_cff_from_font(font, gid, coords, &mut scratch.cff, sink);
    }
    if font.sfnt_version() == crate::sfnt::SFNT_OPENTYPE {
        return Err(crate::error::FontError::MissingTable(crate::be::tags::CFF));
    }
    crate::glyf::outline_glyf_glyph(font, gid, coords, scratch, sink)
}

/// Emits the outline of `gid` scaled by `scale` (typically `px_size / units_per_em`).
#[inline]
pub fn outline_glyph_scaled<S: OutlineSink + ?Sized>(
    font: &crate::sfnt::FontRef<'_>,
    gid: crate::be::GlyphId,
    coords: &[crate::be::F2Dot14],
    scale: f32,
    scratch: &mut crate::glyf::GlyphScratch,
    sink: &mut S,
) -> Result<GlyphMetrics, crate::error::FontError> {
    outline_glyph_scaled_dyn(font, gid, coords, scale, scratch, &mut DynSink(sink))
}

#[inline(never)]
pub(crate) fn outline_glyph_scaled_dyn(
    font: &crate::sfnt::FontRef<'_>,
    gid: crate::be::GlyphId,
    coords: &[crate::be::F2Dot14],
    scale: f32,
    scratch: &mut crate::glyf::GlyphScratch,
    sink: &mut dyn OutlineSink,
) -> Result<GlyphMetrics, crate::error::FontError> {
    if !scale.is_finite() {
        return Err(crate::error::FontError::Overflow);
    }
    let mut scaled = ScaledSink {
        inner: sink,
        scale,
        overflowed: false,
    };
    let mut metrics = outline_glyph_dyn(font, gid, coords, scratch, &mut scaled)?;
    if scaled.overflowed {
        return Err(crate::error::FontError::Overflow);
    }
    metrics.advance_width *= scale;
    metrics.lsb *= scale;
    if !metrics.advance_width.is_finite() || !metrics.lsb.is_finite() {
        return Err(crate::error::FontError::Overflow);
    }
    metrics.bbox = metrics.bbox.and_then(|rect| {
        let x0 = rect.x_min * scale;
        let x1 = rect.x_max * scale;
        let y0 = rect.y_min * scale;
        let y1 = rect.y_max * scale;
        (x0.is_finite() && x1.is_finite() && y0.is_finite() && y1.is_finite()).then_some(Rect {
            x_min: x0.min(x1),
            y_min: y0.min(y1),
            x_max: x0.max(x1),
            y_max: y0.max(y1),
        })
    });
    Ok(metrics)
}