//! Reusable flat outline command buffer used by the light vertical autohinter.

use alloc::vec::Vec;

use crate::be::vec_bytes;
use crate::error::FontError;
use crate::outline::{BboxSink, OutlineSink, Rect};

const CMD_MOVE: u8 = 0;
const CMD_LINE: u8 = 1;
const CMD_QUAD: u8 = 2;
const CMD_CURVE: u8 = 3;
const CMD_CLOSE: u8 = 4;

#[inline]
pub(crate) fn try_push<T>(vec: &mut Vec<T>, item: T) -> Result<(), FontError> {
    vec.try_reserve(1).map_err(|_| FontError::OutOfMemory)?;
    vec.push(item);
    Ok(())
}

/// Recorded command stream and `(x, y)` control points reused across autohinted glyphs.
#[derive(Clone, Debug, Default)]
pub(crate) struct RecordedOutline {
    pub points: Vec<(f32, f32)>,
    pub on_curve: Vec<bool>,
    pub cmds: Vec<u8>,
    pub contours: Vec<(usize, usize)>,
}

impl RecordedOutline {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            points: Vec::new(),
            on_curve: Vec::new(),
            cmds: Vec::new(),
            contours: Vec::new(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.points.clear();
        self.on_curve.clear();
        self.cmds.clear();
        self.contours.clear();
    }

    #[inline]
    pub(crate) fn allocated_bytes(&self) -> usize {
        let Self {
            points,
            on_curve,
            cmds,
            contours,
        } = self;
        vec_bytes(points)
            .saturating_add(vec_bytes(on_curve))
            .saturating_add(vec_bytes(cmds))
            .saturating_add(vec_bytes(contours))
    }
}

pub(crate) struct RecordSink<'a> {
    buf: &'a mut RecordedOutline,
    start: usize,
    pub oom: bool,
}

impl<'a> RecordSink<'a> {
    pub(crate) fn new(buf: &'a mut RecordedOutline) -> Self {
        buf.clear();
        Self {
            buf,
            start: 0,
            oom: false,
        }
    }

    fn pt(&mut self, x: f32, y: f32, on: bool) {
        if self.oom {
            return;
        }
        if try_push(&mut self.buf.points, (x, y)).is_err()
            || try_push(&mut self.buf.on_curve, on).is_err()
        {
            self.oom = true;
        }
    }

    fn cmd(&mut self, c: u8) {
        if !self.oom && try_push(&mut self.buf.cmds, c).is_err() {
            self.oom = true;
        }
    }

    pub(crate) fn flush(&mut self) {
        let len = self.buf.points.len();
        if !self.oom
            && self.start < len
            && try_push(&mut self.buf.contours, (self.start, len)).is_err()
        {
            self.oom = true;
        }
        self.start = len;
    }
}

impl OutlineSink for RecordSink<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.flush();
        self.pt(x, y, true);
        self.cmd(CMD_MOVE);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.pt(x, y, true);
        self.cmd(CMD_LINE);
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.pt(cx, cy, false);
        self.pt(x, y, true);
        self.cmd(CMD_QUAD);
    }

    fn curve_to(&mut self, a: f32, b: f32, c: f32, d: f32, x: f32, y: f32) {
        self.pt(a, b, false);
        self.pt(c, d, false);
        self.pt(x, y, true);
        self.cmd(CMD_CURVE);
    }

    fn close(&mut self) {
        self.flush();
        self.cmd(CMD_CLOSE);
    }
}

/// Re-emits a recorded outline into `sink` and returns its control-polygon bounding box.
pub(crate) fn emit_recorded(buf: &RecordedOutline, sink: &mut dyn OutlineSink) -> Option<Rect> {
    let mut bbox = BboxSink::new(sink);
    let mut pi = 0usize;
    let mut next = || {
        let pt = buf.points.get(pi).copied();
        pi += 1;
        pt
    };
    for &c in &buf.cmds {
        match c {
            CMD_MOVE => {
                if let Some((x, y)) = next() {
                    bbox.move_to(x, y);
                }
            }
            CMD_LINE => {
                if let Some((x, y)) = next() {
                    bbox.line_to(x, y);
                }
            }
            CMD_QUAD => {
                if let (Some((a, b)), Some((x, y))) = (next(), next()) {
                    bbox.quad_to(a, b, x, y);
                }
            }
            CMD_CURVE => {
                if let (Some((a, b)), Some((c, d)), Some((x, y))) = (next(), next(), next()) {
                    bbox.curve_to(a, b, c, d, x, y);
                }
            }
            _ => bbox.close(),
        }
    }
    bbox.bbox
}
