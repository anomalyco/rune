use crate::gvar::Point;

/// Sink receiving emitted glyph outline commands (y-up font units or scaled units).
pub trait OutlineSink {
    fn move_to(&mut self, x: f32, y: f32);
    fn line_to(&mut self, x: f32, y: f32);
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32);
    fn curve_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32);
    fn close(&mut self);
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

pub(crate) fn points_x_min(points: &[Point]) -> Option<f32> {
    let mut iter = points.iter();
    let mut min_x = iter.next()?.x;
    for pt in iter {
        if pt.x < min_x {
            min_x = pt.x;
        }
    }
    Some(min_x)
}

pub(crate) fn compute_bbox(points: &[Point]) -> Option<Rect> {
    let first = *points.first()?;
    let mut rect = Rect {
        x_min: first.x,
        y_min: first.y,
        x_max: first.x,
        y_max: first.y,
    };
    for &pt in &points[1..] {
        if pt.x < rect.x_min {
            rect.x_min = pt.x;
        }
        if pt.y < rect.y_min {
            rect.y_min = pt.y;
        }
        if pt.x > rect.x_max {
            rect.x_max = pt.x;
        }
        if pt.y > rect.y_max {
            rect.y_max = pt.y;
        }
    }
    Some(rect)
}

pub(crate) fn emit_contours<S: OutlineSink + ?Sized>(
    points: &[Point],
    contour_ends: &[usize],
    sink: &mut S,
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

fn emit_contour<S: OutlineSink + ?Sized>(pts: &[Point], sink: &mut S) {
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
}

impl<S: OutlineSink + ?Sized> OutlineSink for ScaledSink<'_, S> {
    #[inline]
    fn move_to(&mut self, x: f32, y: f32) {
        self.inner.move_to(x * self.scale, y * self.scale);
    }

    #[inline]
    fn line_to(&mut self, x: f32, y: f32) {
        self.inner.line_to(x * self.scale, y * self.scale);
    }

    #[inline]
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.inner.quad_to(
            cx * self.scale,
            cy * self.scale,
            x * self.scale,
            y * self.scale,
        );
    }

    #[inline]
    fn curve_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        self.inner.curve_to(
            c1x * self.scale,
            c1y * self.scale,
            c2x * self.scale,
            c2y * self.scale,
            x * self.scale,
            y * self.scale,
        );
    }

    #[inline]
    fn close(&mut self) {
        self.inner.close();
    }
}