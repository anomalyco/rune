//! Direct line, caret, hit-test, and range-box queries over unshaped waiting ASCII paragraphs and
//! packed waiting runs (`!p.shaped && !p.is_blank()`).

use super::super::{
    Alignment, AsciiLine, BoundingBox, Flow, Hit, ParagraphLayout, Piece, count_newlines, lazy,
};

/// One visual line resolved inside a waiting paragraph or packed waiting run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::paragraphs) struct WaitingLine {
    pub line: usize,
    pub start: usize,
    pub end: usize,
    pub y: f32,
    pub height: f32,
}

#[inline]
fn char_advance(ascii: &AsciiLine, b: u8) -> f32 {
    if (0x20..0x7f).contains(&b) {
        ascii.advance[(b - 0x20) as usize]
    } else {
        0.0
    }
}

#[inline]
fn advance_sum(ascii: &AsciiLine, bytes: &[u8]) -> f32 {
    let mut sum = 0.0f32;
    for &b in bytes {
        sum += char_advance(ascii, b);
    }
    sum
}

#[inline]
fn line_top(base_y: f32, line: usize, h: f32) -> f32 {
    lazy::advance_waiting_y(f64::from(base_y), line as u32, h).round() as f32
}

/// Resolves the waiting line holding document byte `at` inside unshaped piece `p`.
pub(in crate::paragraphs) fn line_at(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    at: usize,
) -> Option<WaitingLine> {
    let lazy = pl.lazy.as_deref()?;
    let q = &pl.paragraphs[p.index];
    let h = lazy.ascii.height;
    if q.lines <= 1 {
        let height = if p.height > 0.0 { p.height } else { h };
        return Some(WaitingLine { line: 0, start: p.start, end: p.end, y: p.y, height });
    }
    let len = lazy.content.len();
    let run_start = p.start.min(len);
    let run_end = p.end.min(len).max(run_start);
    let slice = lazy.content.slice(run_start..run_end);
    let b = slice.as_bytes();
    let mut rel = at.clamp(run_start, run_end) - run_start;
    if rel < b.len() && b[rel] == b'\n' && rel > 0 && b[rel - 1] == b'\r' {
        rel += 1;
    }
    let max_line = (q.lines as usize).saturating_sub(1);
    let line = count_newlines(&b[..rel]).min(max_line);
    let ls = b[..rel].iter().rposition(|&c| c == b'\n').map_or(0, |i| i + 1);
    let le = match b[rel..].iter().position(|&c| c == b'\n') {
        Some(off) => {
            let nl = rel + off;
            if nl > ls && b[nl - 1] == b'\r' { nl - 1 } else { nl }
        }
        None => b.len(),
    };
    Some(WaitingLine {
        line,
        start: run_start + ls,
        end: run_start + le,
        y: line_top(p.y, line, h),
        height: h,
    })
}

/// Resolves the `target`-th (0-based, clamped) waiting line inside unshaped piece `p`.
pub(in crate::paragraphs) fn line_nth(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    target: usize,
) -> Option<WaitingLine> {
    let lazy = pl.lazy.as_deref()?;
    let q = &pl.paragraphs[p.index];
    let h = lazy.ascii.height;
    if q.lines <= 1 {
        let height = if p.height > 0.0 { p.height } else { h };
        return Some(WaitingLine { line: 0, start: p.start, end: p.end, y: p.y, height });
    }
    let max_line = (q.lines as usize).saturating_sub(1);
    let target = target.min(max_line);
    let len = lazy.content.len();
    let run_start = p.start.min(len);
    let run_end = p.end.min(len).max(run_start);
    let slice = lazy.content.slice(run_start..run_end);
    let b = slice.as_bytes();
    let (mut line, mut ls) = (0usize, 0usize);
    for (i, &c) in b.iter().enumerate() {
        if c == b'\n' {
            if line == target {
                let le = if i > ls && b[i - 1] == b'\r' { i - 1 } else { i };
                return Some(WaitingLine {
                    line,
                    start: run_start + ls,
                    end: run_start + le,
                    y: line_top(p.y, line, h),
                    height: h,
                });
            }
            line += 1;
            ls = i + 1;
        }
    }
    let line = line.min(max_line);
    Some(WaitingLine {
        line,
        start: run_start + ls,
        end: run_end,
        y: line_top(p.y, line, h),
        height: h,
    })
}

fn line_x_offset(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    bytes: &[u8],
    ascii: &AsciiLine,
    line_adv: f32,
) -> f32 {
    let is_rtl = p.flow == Flow::Rtl;
    let Some(mw) = pl.max_width else {
        if is_rtl {
            let base_x = if pl.paragraphs[p.index].is_run() {
                (pl.width - line_adv).max(0.0)
            } else {
                p.x
            };
            return base_x + p.pad[0];
        }
        return p.x + p.pad[0];
    };
    let line_width = (mw - p.pad[0] - p.pad[1]).max(0.0);
    let trailing_spaces = bytes.iter().rev().take_while(|&&c| c == b' ').count();
    let raw_trailing = trailing_spaces as f32 * ascii.advance[0];
    let hanging = raw_trailing.min(line_adv - line_width).max(0.0);
    let mut offset = if is_rtl { -hanging } else { 0.0 };
    let free_space = line_width - line_adv + hanging;
    if free_space <= 0.0 {
        if is_rtl {
            offset += free_space;
        }
    } else {
        let line_align = if pl.align == Alignment::Justify {
            Alignment::Start
        } else {
            pl.align
        };
        match (line_align, is_rtl) {
            (Alignment::Left, _) | (Alignment::Start, false) | (Alignment::End, true) => {}
            (Alignment::Right, _) | (Alignment::Start, true) | (Alignment::End, false) => {
                offset += free_space;
            }
            (Alignment::Center, _) => offset += free_space * 0.5,
            (Alignment::Justify, _) => {}
        }
    }
    p.x + p.pad[0] + offset
}

fn line_x_at(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    wl: WaitingLine,
    at: usize,
) -> Option<f32> {
    let lazy = pl.lazy.as_deref()?;
    let slice = lazy.content.slice(wl.start..wl.end);
    let bytes = slice.as_bytes();
    let line_adv = advance_sum(&lazy.ascii, bytes);
    let x0 = line_x_offset(pl, p, bytes, &lazy.ascii, line_adv);
    let col = at.clamp(wl.start, wl.end) - wl.start;
    Some(x0 + advance_sum(&lazy.ascii, &bytes[..col]))
}

pub(super) fn caret(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    at: usize,
    size: f32,
) -> Option<BoundingBox> {
    let wl = line_at(pl, p, at)?;
    let x = line_x_at(pl, p, wl, at)?;
    Some(BoundingBox::new(x, wl.y, x + size, wl.y + wl.height))
}

pub(super) fn line_and_x(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    at: usize,
) -> Option<(usize, f32)> {
    let wl = line_at(pl, p, at)?;
    let x = line_x_at(pl, p, wl, at)?;
    Some((wl.line, x))
}

fn hit_on_line(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    wl: WaitingLine,
    x: f32,
) -> Option<(usize, crate::Affinity)> {
    let lazy = pl.lazy.as_deref()?;
    let slice = lazy.content.slice(wl.start..wl.end);
    let bytes = slice.as_bytes();
    let line_adv = advance_sum(&lazy.ascii, bytes);
    let x0 = line_x_offset(pl, p, bytes, &lazy.ascii, line_adv);
    if bytes.is_empty() || x <= x0 {
        return Some((wl.start, crate::Affinity::Downstream));
    }
    let mut cx = x0;
    for (i, &b) in bytes.iter().enumerate() {
        let adv = char_advance(&lazy.ascii, b);
        if x <= cx + adv {
            return Some(if x - cx <= adv * 0.5 {
                (wl.start + i, crate::Affinity::Downstream)
            } else {
                (wl.start + i + 1, crate::Affinity::Upstream)
            });
        }
        cx += adv;
    }
    Some((wl.end, crate::Affinity::Upstream))
}

pub(super) fn hit_line(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    line: usize,
    x: f32,
) -> Option<(usize, crate::Affinity)> {
    let wl = line_nth(pl, p, line)?;
    hit_on_line(pl, p, wl, x)
}

pub(super) fn hit_point(pl: &ParagraphLayout, p: &Piece<'_>, x: f32, y: f32) -> Option<Hit> {
    let lazy = pl.lazy.as_deref()?;
    let n = (pl.paragraphs[p.index].lines as usize).max(1);
    let h = lazy.ascii.height;
    let target = if n <= 1 || !h.is_finite() || h <= 0.0 || y <= p.y {
        0
    } else {
        let raw = ((f64::from(y) - f64::from(p.y)) / f64::from(h)).floor();
        let mut idx = if raw.is_finite() {
            raw.clamp(0.0, (n - 1) as f64) as usize
        } else {
            0
        };
        if idx > 0 && y < line_top(p.y, idx, h) {
            idx -= 1;
        } else if idx + 1 < n && y >= line_top(p.y, idx + 1, h) {
            idx += 1;
        }
        idx
    };
    let wl = line_nth(pl, p, target)?;
    let (index, side) = hit_on_line(pl, p, wl, x)?;
    let before = if side == crate::Affinity::Upstream && index > wl.start {
        Some(index - 1)
    } else {
        None
    };
    Some(Hit { index, side, before })
}

pub(super) fn line_span(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    start: usize,
    end: usize,
) -> Option<(f32, f32)> {
    let a = start.max(p.start);
    let b = end.min(p.end);
    if a >= b {
        return None;
    }
    let n = (pl.paragraphs[p.index].lines as usize).max(1);
    let mut first = line_at(pl, p, a)?;
    if first.end <= a {
        if first.line + 1 >= n {
            return None;
        }
        first = line_nth(pl, p, first.line + 1)?;
    }
    if first.start >= b {
        return None;
    }
    let mut last = line_at(pl, p, b - 1)?;
    if last.start >= b {
        if last.line == 0 {
            return None;
        }
        last = line_nth(pl, p, last.line - 1)?;
    }
    if last.line < first.line {
        return None;
    }
    Some((first.y, (last.y + last.height).max(first.y)))
}

fn for_each_waiting_line(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    mut f: impl FnMut(usize, usize, usize, f32, f32, &[u8]),
) {
    let Some(lazy) = pl.lazy.as_deref() else { return };
    let q = &pl.paragraphs[p.index];
    let n = (q.lines as usize).max(1);
    let len = lazy.content.len();
    let run_start = p.start.min(len);
    let run_end = p.end.min(len).max(run_start);
    let slice = lazy.content.slice(run_start..run_end);
    let bytes = slice.as_bytes();
    if n <= 1 {
        let h = if p.height > 0.0 { p.height } else { lazy.ascii.height };
        f(0, run_start, run_end, p.y, h, bytes);
        return;
    }
    let h = lazy.ascii.height;
    let mut at = 0usize;
    let mut line_idx = 0usize;
    for raw in bytes.split(|&c| c == b'\n') {
        let raw_len = raw.len();
        let line_bytes = if at + raw_len < bytes.len() {
            raw.strip_suffix(b"\r").unwrap_or(raw)
        } else {
            raw
        };
        let doc_ls = run_start + at;
        let doc_le = doc_ls + line_bytes.len();
        let y = line_top(p.y, line_idx, h);
        f(line_idx, doc_ls, doc_le, y, h, line_bytes);
        at += raw_len + 1;
        line_idx += 1;
        if line_idx >= n {
            break;
        }
    }
}

pub(super) fn push_range_boxes(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    a: usize,
    b: usize,
    out: &mut Vec<(BoundingBox, f32, usize)>,
    line_tops: &mut Vec<f64>,
) {
    if a >= b {
        return;
    }
    let Some(lazy) = pl.lazy.as_deref() else { return };
    let ascii = &lazy.ascii;
    let base_line = pl.paragraph_line_offset(p.index);
    let n = (pl.paragraphs[p.index].lines as usize).max(1);
    let rtl = p.flow == Flow::Rtl;
    let has_following_para = p.index + 1 < pl.paragraphs.len();
    for_each_waiting_line(pl, p, |line_idx, doc_ls, doc_le, y, h, line_bytes| {
        if doc_ls >= b {
            return;
        }
        let has_nl = (line_idx + 1 < n) || has_following_para;
        let nl_selected = has_nl && a <= doc_le && doc_le < b;
        let sa = a.max(doc_ls);
        let sb = b.min(doc_le);
        if sa >= sb && !nl_selected {
            return;
        }
        let line_adv = advance_sum(ascii, line_bytes);
        let x0 = line_x_offset(pl, p, line_bytes, ascii, line_adv);
        let (mut bx0, mut bx1) = if sa < sb {
            (
                x0 + advance_sum(ascii, &line_bytes[..sa - doc_ls]),
                x0 + advance_sum(ascii, &line_bytes[..sb - doc_ls]),
            )
        } else if rtl {
            (x0 - pl.newline, x0)
        } else {
            (x0 + line_adv, x0 + line_adv + pl.newline)
        };
        if sa < sb && nl_selected {
            if rtl {
                bx0 -= pl.newline;
            } else {
                bx1 += pl.newline;
            }
        }
        if bx1 > bx0 {
            out.push((
                BoundingBox::new(bx0, y, bx1, y + h),
                pl.blank_box[0] + y,
                base_line + line_idx,
            ));
            line_tops.push(f64::from(y));
        }
    });
}

pub(super) fn push_inline_boxes(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    a: usize,
    b: usize,
    out: &mut Vec<BoundingBox>,
) {
    if a >= b {
        return;
    }
    let Some(lazy) = pl.lazy.as_deref() else { return };
    let ascii = &lazy.ascii;
    for_each_waiting_line(pl, p, |_, doc_ls, doc_le, y, h, line_bytes| {
        if doc_ls >= b {
            return;
        }
        let sa = a.max(doc_ls);
        let sb = b.min(doc_le);
        if sa >= sb {
            return;
        }
        let line_adv = advance_sum(ascii, line_bytes);
        let x0 = line_x_offset(pl, p, line_bytes, ascii, line_adv);
        let bx0 = x0 + advance_sum(ascii, &line_bytes[..sa - doc_ls]);
        let bx1 = x0 + advance_sum(ascii, &line_bytes[..sb - doc_ls]);
        if bx1 > bx0 {
            let base = y + pl.blank_box[0];
            let (iy0, iy1) = (base - pl.blank_box[1], base + pl.blank_box[2].abs());
            let (y0, y1) = if iy0 < iy1 { (iy0, iy1) } else { (y, y + h) };
            out.push(BoundingBox::new(bx0, y0, bx1, y1));
        }
    });
}
