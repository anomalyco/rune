//! On-demand line-geometry resolver for large plain multiline iOS text sessions
//! (`anomalyco/rune#9949`).
//!
//! Avoids materializing all `FieldLine`s on `sample_runtime_for` + `SessionManager::sync` after an
//! edit, instead indexing layout pieces lazily on the first geometry query and building only the
//! piece (or unwrapped waiting-run row slice) needed to answer that query via the same
//! `runs::slice::plain_piece_lines` and `field_line_from_run` helpers as `focused_field_lines`.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fmt;
use std::ops::Range;
#[cfg(test)]
use std::rc::Rc;

use crate::runtime::selection::field_lines::{FieldLine, FieldLinesStamp, field_line_from_run};
use crate::runtime::selection::field_lines_lazy::FocusedFieldLinesSource;
use crate::text::{AsciiLine, TextFlow};

use super::doc::TextDoc;
use super::geometry::{self, SelectionRect};

const MAX_CACHED_SLICES: usize = 32;
type SliceKey = (usize, Option<(usize, usize)>);

#[derive(Clone, Copy)]
struct PieceSpan {
    index: usize,
    start: usize,
    raw_end: usize,
    end: usize,
    y0: f32,
    y1: f32,
    y_base: f64,
    shaped: bool,
    fixed_wrap: bool,
    lines: u32,
}

#[derive(Default)]
struct LazyCache {
    index: Option<(Vec<PieceSpan>, Option<FieldLine>)>,
    slices: VecDeque<(SliceKey, Vec<FieldLine>)>,
}

/// Lazily resolved line geometry backed by an immutable [`FocusedFieldLinesSource`].
///
/// Dropped immediately when the owning `ActiveSession` blurs, switches focus, becomes secure, is
/// closed, or receives a newer layout snapshot.
pub(crate) struct LazyFieldLines {
    src: FocusedFieldLinesSource,
    cache: RefCell<LazyCache>,
    built_lines: Cell<usize>,
}

impl fmt::Debug for LazyFieldLines {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LazyFieldLines")
            .field("src", &self.src)
            .field("built_lines", &self.built_lines.get())
            .finish()
    }
}

impl PartialEq for LazyFieldLines {
    fn eq(&self, other: &Self) -> bool {
        self.src == other.src
    }
}

impl Clone for LazyFieldLines {
    fn clone(&self) -> Self {
        Self {
            src: self.src.clone(),
            cache: RefCell::new(LazyCache::default()),
            built_lines: Cell::new(0),
        }
    }
}

#[inline]
fn br_at(bytes: &[u8], end: usize) -> usize {
    if bytes.get(end..end + 2) == Some(b"\r\n") {
        2
    } else if bytes.get(end) == Some(&b'\n') {
        1
    } else {
        0
    }
}

#[inline]
fn count_lf(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| b == b'\n').count()
}

fn row_range_for_bytes(bytes: &[u8], sp: PieceSpan, a: usize, b: usize) -> Range<usize> {
    let n = sp.lines as usize;
    if n == 0 || sp.raw_end <= sp.start {
        return 0..n;
    }
    let slice = &bytes[sp.start..sp.raw_end];
    let rel_a = a.saturating_sub(sp.start).min(slice.len());
    let rel_b = b.saturating_sub(sp.start).min(slice.len());
    let r0 = count_lf(&slice[..rel_a]).min(n.saturating_sub(1));
    let r1 = count_lf(&slice[..rel_b]).min(n.saturating_sub(1));
    r0..(r1 + 1).min(n)
}

fn row_range_for_y(
    ascii: &AsciiLine,
    sp: PieceSpan,
    py_win: f32,
    oy: f32,
    s_eff: f32,
    zoom: f32,
) -> Range<usize> {
    let n = sp.lines as usize;
    if n == 0 || !zoom.is_finite() || zoom <= 0.0 {
        return 0..n;
    }
    let h = f64::from(ascii.height);
    if !h.is_finite() || h <= 0.0 {
        return 0..n;
    }
    let [min_y, _] = ascii.box_bounds();
    let min_y = if min_y.is_finite() { min_y } else { 0.0 };
    let py_px = f64::from(py_win / zoom - oy) * f64::from(s_eff);
    let est = ((py_px - sp.y_base - f64::from(min_y)) / h).floor();
    let center = est.clamp(0.0, n.saturating_sub(1) as f64) as usize;
    center.saturating_sub(2)..(center + 3).min(n)
}

impl LazyFieldLines {
    pub(crate) fn new(src: FocusedFieldLinesSource) -> Self {
        Self { src, cache: RefCell::new(LazyCache::default()), built_lines: Cell::new(0) }
    }

    #[inline]
    pub(crate) fn stamp(&self) -> FieldLinesStamp {
        self.src.stamp
    }

    #[inline]
    pub(crate) fn content_bytes(&self) -> &[u8] {
        self.src.content.as_bytes()
    }

    #[cfg(test)]
    pub(crate) fn identity_ptr(&self) -> usize {
        Rc::as_ptr(&self.src.layout) as usize
    }

    #[cfg(test)]
    pub(crate) fn materialized_line_count(&self) -> usize {
        self.built_lines.get()
    }

    #[inline]
    fn eff_scale(&self) -> f32 {
        self.src.scale / self.src.drawn_scale
    }

    fn build_piece_uncached(&self, piece_idx: usize, rr: Option<Range<usize>>) -> (Vec<FieldLine>, bool) {
        let pl = &self.src.layout;
        let p = pl.piece_of(piece_idx);
        let (runs, ok) = crate::runtime::semantic::hooks::text_piece_lines(
            pl,
            p,
            &self.src.content,
            self.eff_scale(),
            self.src.origin,
            rr,
        );
        let zoom = self.src.zoom;
        let out: Vec<FieldLine> = runs.into_iter().map(|r| field_line_from_run(r, zoom)).collect();
        self.built_lines.set(self.built_lines.get().saturating_add(out.len()));
        (out, ok)
    }

    fn append_piece(&self, piece_idx: usize, rr: Option<Range<usize>>, dst: &mut Vec<FieldLine>) {
        let key: SliceKey = (piece_idx, rr.as_ref().map(|r| (r.start, r.end)));
        if let Some(cached) = self.cache.borrow().slices.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone()) {
            dst.extend(cached);
            return;
        }
        let (built, _ok) = self.build_piece_uncached(piece_idx, rr);
        dst.extend(built.iter().cloned());
        let mut cache = self.cache.borrow_mut();
        if cache.slices.len() >= MAX_CACHED_SLICES {
            cache.slices.pop_front();
        }
        cache.slices.push_back((key, built));
    }

    fn ensure_index(&self) {
        if self.cache.borrow().index.is_some() {
            return;
        }
        let pl = &self.src.layout;
        let content: &str = &self.src.content;
        let cb = content.as_bytes();
        let s_eff = self.eff_scale();
        let oy = self.src.origin[1];
        let zoom = self.src.zoom;
        let to_win_y = |py_px: f32| (oy + py_px / s_eff) * zoom;
        let waiting_ascii = pl.waiting_ascii();
        let mut spans = Vec::with_capacity(pl.paragraphs.len());

        for (idx, p) in TextFlow::Paragraphs(pl).pieces().enumerate() {
            let br = br_at(cb, p.end);
            let end = (p.end + br).min(content.len());
            let lines = pl.paragraphs.get(idx).map_or(1, |q| q.lines.max(1));
            let (wy0, wy1, y_base, fixed_wrap) = if !p.shaped {
                let Some(ascii) = waiting_ascii else { break };
                let [raw_min, raw_max] = ascii.box_bounds();
                let (min_y, max_y) = if raw_min.is_finite() && raw_max.is_finite() && raw_max >= raw_min {
                    (raw_min, raw_max)
                } else {
                    (0.0, ascii.height)
                };
                let yb = pl.waiting_piece_base_y(&p);
                let py0 = yb.round() as f32;
                let mut yl = yb;
                for _ in 0..lines.saturating_sub(1) {
                    yl += f64::from(ascii.height);
                }
                let py1 = yl.round() as f32;
                let y0 = to_win_y(py0 + min_y);
                let y1_top = to_win_y(py1 + min_y);
                let y1 = to_win_y(py1 + max_y).max(y1_top + 1.0);
                (y0, y1, yb, pl.is_piece_fixed_wrap(idx))
            } else {
                let (mut bmin, mut bmax) = (f32::INFINITY, f32::NEG_INFINITY);
                for ln in p.layout.lines() {
                    let m = ln.metrics();
                    if m.block_min_coord.is_finite()
                        && m.block_max_coord.is_finite()
                        && m.block_max_coord >= m.block_min_coord
                    {
                        bmin = bmin.min(m.block_min_coord);
                        bmax = bmax.max(m.block_max_coord);
                    }
                }
                if !bmin.is_finite() {
                    (bmin, bmax) = (0.0, p.height);
                }
                let y0 = to_win_y(p.y + bmin);
                let y1 = to_win_y(p.y + bmax).max(y0 + 1.0);
                (y0, y1, f64::from(p.y), false)
            };
            spans.push(PieceSpan {
                index: idx,
                start: p.start,
                raw_end: p.end,
                end,
                y0: wy0,
                y1: wy1,
                y_base,
                shaped: p.shaped,
                fixed_wrap,
                lines,
            });
        }

        let trailing = if content.ends_with('\n') {
            let last_nonempty = if let Some(&last) = spans.last() {
                let rr = (!last.shaped && !last.fixed_wrap)
                    .then(|| last.lines.saturating_sub(1) as usize..last.lines as usize);
                let (fls, _) = self.build_piece_uncached(last.index, rr);
                fls.last().is_none_or(|l| !l.range.is_empty())
            } else {
                true
            };
            if last_nonempty {
                let end = content.len();
                let bb = TextFlow::Paragraphs(pl).caret(end, crate::text::Affinity::Downstream, 0.0);
                let x = (self.src.origin[0] + (bb.x0 / self.src.scale) * self.src.drawn_scale) * zoom;
                let y = (oy + (bb.y0 / self.src.scale) * self.src.drawn_scale) * zoom;
                let h = if bb.y1 > bb.y0 {
                    ((bb.y1 - bb.y0) / self.src.scale) * self.src.drawn_scale * zoom
                } else {
                    self.src.line_px * self.src.drawn_scale * zoom
                };
                Some(FieldLine {
                    range: end..end,
                    rect: [x, y, 0.0, h],
                    lengths: Vec::new(),
                    positions: Vec::new(),
                    widths: Vec::new(),
                    rtl: false,
                    continues_line: false,
                })
            } else {
                None
            }
        } else {
            None
        };

        self.cache.borrow_mut().index = Some((spans, trailing));
    }

    fn row_slice_for_span(&self, sp: PieceSpan, a: usize, b: usize) -> Option<Range<usize>> {
        (!sp.shaped && !sp.fixed_wrap).then(|| row_range_for_bytes(self.src.content.as_bytes(), sp, a, b))
    }

    fn candidates_for_y(&self, py: f32) -> Vec<FieldLine> {
        self.ensure_index();
        let (span_slice, trailing) = {
            let guard = self.cache.borrow();
            let Some((spans, trailing)) = guard.index.as_ref() else {
                return Vec::new();
            };
            if spans.is_empty() {
                return trailing.clone().into_iter().collect();
            }
            let span_dy = |sp: &PieceSpan| -> f32 {
                if py < sp.y0 { sp.y0 - py } else if py > sp.y1 { py - sp.y1 } else { 0.0 }
            };
            let mid = spans.partition_point(|sp| sp.y0 <= py);
            let mut lo = mid.saturating_sub(1);
            let mut hi = mid.min(spans.len());
            let mut best_dy = f32::INFINITY;
            if lo < spans.len() {
                best_dy = best_dy.min(span_dy(&spans[lo]));
            }
            if hi < spans.len() {
                best_dy = best_dy.min(span_dy(&spans[hi]));
                hi += 1;
            }
            if let Some(tr) = trailing {
                let ty0 = tr.rect[1];
                let ty1 = ty0 + tr.rect[3].max(1.0);
                let tdy = if py < ty0 { ty0 - py } else if py > ty1 { py - ty1 } else { 0.0 };
                best_dy = best_dy.min(tdy);
            }
            let pad = 2.0 * self.src.zoom.abs().max(1.0);
            while lo > 0 && span_dy(&spans[lo - 1]) <= best_dy + pad {
                lo -= 1;
                best_dy = best_dy.min(span_dy(&spans[lo]));
            }
            while hi < spans.len() && span_dy(&spans[hi]) <= best_dy + pad {
                best_dy = best_dy.min(span_dy(&spans[hi]));
                hi += 1;
            }
            let include_trailing = hi == spans.len();
            (spans[lo..hi].to_vec(), if include_trailing { trailing.clone() } else { None })
        };

        let ascii = self.src.layout.waiting_ascii();
        let s_eff = self.eff_scale();
        let mut out = Vec::with_capacity(8);
        for sp in span_slice {
            let rr = if !sp.shaped && !sp.fixed_wrap {
                ascii.map(|a| row_range_for_y(a, sp, py, self.src.origin[1], s_eff, self.src.zoom))
            } else {
                None
            };
            self.append_piece(sp.index, rr, &mut out);
        }
        if let Some(tr) = trailing {
            out.push(tr);
        }
        out
    }

    pub(crate) fn caret_rect_for_position(&self, doc: &TextDoc, fallback: [f32; 4], pos_u16: usize) -> [f32; 4] {
        let Some(target) = doc.field_byte(pos_u16) else {
            return geometry::sanitize_caret_rect(fallback);
        };
        self.ensure_index();
        let (prev_sp, cur_sp, trailing) = {
            let guard = self.cache.borrow();
            let Some((spans, trailing)) = guard.index.as_ref() else {
                return geometry::sanitize_caret_rect(fallback);
            };
            let idx = spans.partition_point(|sp| sp.end <= target);
            let prev = (idx > 0 && (idx == spans.len() || spans[idx - 1].end == target)).then(|| spans[idx - 1]);
            let cur = spans.get(idx).copied();
            let tr = (idx >= spans.len() || target >= self.src.content.len()).then(|| trailing.clone()).flatten();
            (prev, cur, tr)
        };
        let mut out = Vec::with_capacity(3);
        if let Some(sp) = prev_sp {
            let rr = (!sp.shaped && !sp.fixed_wrap)
                .then(|| sp.lines.saturating_sub(1) as usize..sp.lines as usize);
            self.append_piece(sp.index, rr, &mut out);
        }
        if let Some(sp) = cur_sp {
            let rr = self.row_slice_for_span(sp, target, target);
            self.append_piece(sp.index, rr, &mut out);
        }
        if let Some(tr) = trailing {
            out.push(tr);
        }
        geometry::caret_rect_for_position(doc, &out, fallback, pos_u16)
    }

    pub(crate) fn selection_rects_for_range(&self, doc: &TextDoc, start_u16: usize, end_u16: usize) -> Vec<SelectionRect> {
        let (s, e) = if start_u16 <= end_u16 { (start_u16, end_u16) } else { (end_u16, start_u16) };
        if s == e {
            return Vec::new();
        }
        let (Some(a), Some(b)) = (doc.field_byte(s), doc.field_byte_ceil(e)) else {
            return Vec::new();
        };
        if a >= b {
            return Vec::new();
        }
        self.ensure_index();
        let chosen: Vec<PieceSpan> = {
            let guard = self.cache.borrow();
            let Some((spans, _)) = guard.index.as_ref() else {
                return Vec::new();
            };
            let lo = spans.partition_point(|sp| sp.end <= a);
            let hi = spans.partition_point(|sp| sp.start < b);
            spans[lo..hi].to_vec()
        };
        let mut out = Vec::with_capacity(chosen.len().min(32));
        let last_byte = b.saturating_sub(1);
        for sp in chosen {
            let rr = self.row_slice_for_span(sp, a.max(sp.start), last_byte.min(sp.raw_end));
            self.append_piece(sp.index, rr, &mut out);
        }
        geometry::selection_rects_for_range(doc, &out, start_u16, end_u16)
    }

    pub(crate) fn first_rect_for_range(
        &self,
        doc: &TextDoc,
        fallback: [f32; 4],
        start_u16: usize,
        end_u16: usize,
    ) -> [f32; 4] {
        let (s, e) = if start_u16 <= end_u16 { (start_u16, end_u16) } else { (end_u16, start_u16) };
        if s == e {
            return self.caret_rect_for_position(doc, fallback, s);
        }
        if let (Some(a), Some(b)) = (doc.field_byte(s), doc.field_byte_ceil(e))
            && a < b
        {
            self.ensure_index();
            let first_sp = {
                let guard = self.cache.borrow();
                guard.index.as_ref().and_then(|(spans, _)| {
                    let lo = spans.partition_point(|sp| sp.end <= a);
                    spans.get(lo).filter(|sp| sp.start < b).copied()
                })
            };
            if let Some(sp) = first_sp {
                let mut out = Vec::with_capacity(2);
                let rr = self.row_slice_for_span(sp, a, a);
                self.append_piece(sp.index, rr, &mut out);
                let rects = geometry::selection_rects_for_range(doc, &out, start_u16, end_u16);
                if let Some(first) = rects.first() {
                    return first.rect;
                }
            }
        }
        self.caret_rect_for_position(doc, fallback, s)
    }

    pub(crate) fn closest_position_to_point(
        &self,
        doc: &TextDoc,
        point: (f32, f32),
        clamp_range: Option<(usize, usize)>,
    ) -> usize {
        if !point.0.is_finite() || !point.1.is_finite() {
            return geometry::closest_position_to_point(doc, &[], point, clamp_range);
        }
        let candidates = self.candidates_for_y(point.1);
        geometry::closest_position_to_point(doc, &candidates, point, clamp_range)
    }

    pub(crate) fn character_range_at_point(&self, doc: &TextDoc, point: (f32, f32)) -> Option<(usize, usize)> {
        if !point.0.is_finite() || !point.1.is_finite() {
            return None;
        }
        let candidates = self.candidates_for_y(point.1);
        geometry::character_range_at_point(doc, &candidates, point)
    }

    #[cfg(test)]
    pub(crate) fn materialize_all(&self) -> Vec<FieldLine> {
        self.ensure_index();
        let (spans, trailing) = {
            let guard = self.cache.borrow();
            match guard.index.as_ref() {
                Some((s, t)) => (s.clone(), t.clone()),
                None => return Vec::new(),
            }
        };
        let mut out = Vec::new();
        for sp in spans {
            let (fls, ok) = self.build_piece_uncached(sp.index, None);
            out.extend(fls);
            if !ok {
                break;
            }
        }
        if let Some(tr) = trailing {
            out.push(tr);
        }
        out
    }
}