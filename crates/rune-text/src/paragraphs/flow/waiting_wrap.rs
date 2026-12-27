//! Affinity-aware visual-line, caret, hit-test, and range-box queries for fixed-pitch
//! wrapped/tab waiting records (`!p.shaped && p.is_fixed_wrap()`).

#![forbid(unsafe_code)]

use std::ops::ControlFlow;
use std::rc::Rc;

use super::super::lazy::{self, FixedWrapCfg, Lazy};
use super::super::{Affinity, Alignment, Flow, Paragraph, ParagraphLayout, Piece};
use super::waiting::{WaitingLine, advance_range, line_x_offset as waiting_line_x, make_waiting_line, waiting_base_y};

fn for_each_line_inner<R>(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    lazy: &Lazy,
    cfg: FixedWrapCfg,
    mut f: impl FnMut(WaitingLine, &[u8]) -> ControlFlow<R>,
) -> ControlFlow<R> {
    let len = lazy.content.len();
    let run_start = p.start.min(len);
    let run_end = p.end.min(len).max(run_start);
    let slice = lazy.content.slice(run_start..run_end);
    let bytes = slice.as_bytes();
    let ascii = &lazy.ascii;
    let h = ascii.height;
    let mut y_f64 = waiting_base_y(pl, p);
    let h_f64 = f64::from(h);
    let mut at = 0usize;
    let mut vis_idx = 0usize;
    for raw in bytes.split(|&c| c == b'\n') {
        let raw_len = raw.len();
        let line_bytes = if at + raw_len < bytes.len() {
            raw.strip_suffix(b"\r").unwrap_or(raw)
        } else {
            raw
        };
        let src_doc_start = run_start + at;
        let has_tab = !cfg.proportional && line_bytes.contains(&b'\t');
        cfg.for_each_visual_line(ascii, line_bytes, has_tab, None, |vl| {
            let y = y_f64.round() as f32;
            let mut wl = make_waiting_line(
                vis_idx,
                src_doc_start + vl.start,
                src_doc_start + vl.end,
                y,
                h,
                ascii,
                true,
            );
            wl.soft_wrap_end = vl.soft_wrap_end;
            wl.start_col = vl.start_col;
            wl.line_adv = vl.advance;
            wl.hanging = vl.hanging;
            wl.indent = vl.indent;
            wl.src_start = src_doc_start;
            wl.src_end = src_doc_start + line_bytes.len();
            vis_idx += 1;
            y_f64 += h_f64;
            f(wl, &line_bytes[vl.start..vl.end])
        })?;
        at += raw_len + 1;
    }
    ControlFlow::Continue(())
}

/// Single-entry cache sharing one shaped `!can_shape` source row across its wrapped visual lines
/// inside a single budgeted selection query without consuming extra budget slots.
pub(super) type ShapedRowCache = Option<(usize, usize, Option<Rc<[f32]>>)>;

fn shaped_row_advances(
    lazy: &Lazy,
    cfg: FixedWrapCfg,
    wl: WaitingLine,
    partial: bool,
    budget: Option<&mut usize>,
    cache: Option<&mut ShapedRowCache>,
) -> Option<Rc<[f32]>> {
    if !cfg.proportional || wl.src_end <= wl.src_start {
        return None;
    }
    let key = (wl.src_start, wl.src_end);
    if let Some(Some((cs, ce, advs))) = cache.as_deref()
        && (*cs, *ce) == key
    {
        return advs.clone();
    }
    if let Some(rem) = &budget
        && !partial
        && **rem <= 1
    {
        return None;
    }
    let src = lazy.content.slice(wl.src_start..wl.src_end);
    let res = lazy
        .ascii
        .shaped_ltr_advances(src.as_bytes(), budget)
        .map(|(a, _)| a);
    if let Some(slot) = cache {
        *slot = Some((key.0, key.1, res.clone()));
    }
    res
}

fn shaped_visual_metrics(
    advs: &[f32],
    line_bytes: &[u8],
    soft_wrap_end: bool,
    avail: f32,
) -> (f32, f32) {
    let mut line_adv = 0.0_f32;
    for &a in advs {
        line_adv += a;
    }
    let mut ws_start = line_bytes.len();
    while ws_start > 0 && line_bytes[ws_start - 1] == b' ' {
        ws_start -= 1;
    }
    if ws_start >= line_bytes.len() {
        return (line_adv, 0.0);
    }
    let mut raw_hang = 0.0_f32;
    let mut j = line_bytes.len();
    while j > ws_start {
        j -= 1;
        raw_hang += advs[j];
    }
    let hanging = if soft_wrap_end {
        raw_hang
    } else {
        raw_hang - (raw_hang - raw_hang.min(line_adv - avail).max(0.0))
    };
    (line_adv, hanging)
}

#[inline]
fn line_x_offset_with(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    cfg: FixedWrapCfg,
    line_adv: f32,
    hanging: f32,
    indent: f32,
) -> f32 {
    let line_width = (cfg.max_width - p.pad[0] - p.pad[1]).max(0.0);
    let free_space = line_width - line_adv + hanging;
    let offset = if free_space <= 0.0 {
        0.0
    } else {
        match pl.align {
            Alignment::Left | Alignment::Start | Alignment::Justify => 0.0,
            Alignment::Right | Alignment::End => free_space,
            Alignment::Center => free_space * 0.5,
        }
    };
    p.x + p.pad[0] + indent + offset
}

#[inline]
fn line_x_offset(pl: &ParagraphLayout, p: &Piece<'_>, cfg: FixedWrapCfg, wl: WaitingLine) -> f32 {
    line_x_offset_with(pl, p, cfg, wl.line_adv, wl.hanging, wl.indent)
}

pub(super) fn line_at(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    at: usize,
    side: Affinity,
) -> Option<WaitingLine> {
    let lazy = pl.lazy.as_deref()?;
    let cfg = FixedWrapCfg::from_lazy(lazy, pl.max_width, pl.align, pl.hanging_indent)?;
    let total = (pl.paragraphs[p.index].lines as usize).max(1);
    let len = lazy.content.len();
    let run_start = p.start.min(len);
    let run_end = p.end.min(len).max(run_start);
    let mut target = at.clamp(run_start, run_end);
    if target > run_start && target < run_end {
        let run = lazy.content.slice(run_start..run_end);
        let rb = run.as_bytes();
        let rel = target - run_start;
        if rb.get(rel - 1) == Some(&b'\r') && rb.get(rel) == Some(&b'\n') {
            target += 1;
        }
    }
    let mut last: Option<WaitingLine> = None;
    match for_each_line_inner(pl, p, lazy, cfg, |wl, _| {
        last = Some(wl);
        if target < wl.end {
            return ControlFlow::Break(wl);
        }
        if target == wl.end
            && (wl.line + 1 >= total || !wl.soft_wrap_end || side == Affinity::Upstream)
        {
            return ControlFlow::Break(wl);
        }
        ControlFlow::Continue(())
    }) {
        ControlFlow::Break(wl) => Some(wl),
        ControlFlow::Continue(()) => last,
    }
}

pub(super) fn line_nth(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    target: usize,
) -> Option<WaitingLine> {
    let lazy = pl.lazy.as_deref()?;
    let cfg = FixedWrapCfg::from_lazy(lazy, pl.max_width, pl.align, pl.hanging_indent)?;
    let max_line = (pl.paragraphs[p.index].lines as usize).saturating_sub(1);
    let want = target.min(max_line);
    let mut last: Option<WaitingLine> = None;
    match for_each_line_inner(pl, p, lazy, cfg, |wl, _| {
        last = Some(wl);
        if wl.line == want {
            ControlFlow::Break(wl)
        } else {
            ControlFlow::Continue(())
        }
    }) {
        ControlFlow::Break(wl) => Some(wl),
        ControlFlow::Continue(()) => last,
    }
}

pub(super) fn line_x_at(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    wl: WaitingLine,
    at: usize,
) -> Option<f32> {
    let lazy = pl.lazy.as_deref()?;
    let cfg = FixedWrapCfg::from_lazy(lazy, pl.max_width, pl.align, pl.hanging_indent)?;
    let line_len = wl.end.saturating_sub(wl.start);
    let end_plus = if wl.soft_wrap_end && wl.src_end >= wl.end { wl.src_end } else { wl.end }.min(lazy.content.len());
    let slice = lazy.content.slice(wl.start..end_plus);
    let bytes = slice.as_bytes();
    let n = line_len.min(bytes.len());
    let rel = (at.clamp(wl.start, wl.end) - wl.start).min(n);
    let after = (wl.soft_wrap_end && n < bytes.len()).then(|| &bytes[n..]);
    if cfg.proportional && (!bytes[..n].is_ascii() || after.is_some_and(|a| !a.is_ascii())) {
        return Some(lazy::latin1_line_x_at(&lazy.ascii, &bytes[..n], after, rel, |_| line_x_offset(pl, p, cfg, wl)));
    }
    let (rs, re) = (
        wl.start.saturating_sub(wl.src_start),
        wl.end.saturating_sub(wl.src_start),
    );
    if let Some(row) = shaped_row_advances(lazy, cfg, wl, true, None, None)
        && let Some(advs) = row.get(rs..re).filter(|s| s.len() == n)
    {
        let (la, hg) = shaped_visual_metrics(advs, &bytes[..n], wl.soft_wrap_end, cfg.max_width);
        let mut cx = line_x_offset_with(pl, p, cfg, la, hg, wl.indent);
        for &a in &advs[..rel] {
            cx += a;
        }
        return Some(cx);
    }
    let mut cx = line_x_offset(pl, p, cfg, wl);
    let mut col = wl.start_col;
    for i in 0..rel {
        cx += cfg.byte_advance(&lazy.ascii, bytes[i], bytes.get(i + 1).copied(), &mut col);
    }
    Some(cx)
}

pub(super) fn hit_on_line(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    wl: WaitingLine,
    x: f32,
) -> Option<(usize, Affinity, Option<usize>)> {
    let lazy = pl.lazy.as_deref()?;
    let cfg = FixedWrapCfg::from_lazy(lazy, pl.max_width, pl.align, pl.hanging_indent)?;
    let line_len = wl.end.saturating_sub(wl.start);
    let end_plus = if wl.soft_wrap_end && wl.src_end >= wl.end { wl.src_end } else { wl.end }.min(lazy.content.len());
    let slice = lazy.content.slice(wl.start..end_plus);
    let bytes = slice.as_bytes();
    let n = line_len.min(bytes.len());
    let after = (wl.soft_wrap_end && n < bytes.len()).then(|| &bytes[n..]);
    if cfg.proportional && (!bytes[..n].is_ascii() || after.is_some_and(|a| !a.is_ascii())) {
        return Some(lazy::latin1_hit_on_line(&lazy.ascii, &bytes[..n], after, wl.start, wl.end, x, |_| line_x_offset(pl, p, cfg, wl)));
    }
    let (rs, re) = (
        wl.start.saturating_sub(wl.src_start),
        wl.end.saturating_sub(wl.src_start),
    );
    if let Some(row) = shaped_row_advances(lazy, cfg, wl, true, None, None)
        && let Some(advs) = row.get(rs..re).filter(|s| s.len() == n)
    {
        let (la, hg) = shaped_visual_metrics(advs, &bytes[..n], wl.soft_wrap_end, cfg.max_width);
        let x0 = line_x_offset_with(pl, p, cfg, la, hg, wl.indent);
        if n == 0 || x <= x0 {
            return Some((wl.start, Affinity::Downstream, None));
        }
        let mut cx = x0;
        for (i, &adv) in advs.iter().enumerate() {
            if x <= cx + adv {
                return Some(if x - cx <= adv * 0.5 {
                    (wl.start + i, Affinity::Downstream, None)
                } else {
                    (wl.start + i + 1, Affinity::Upstream, Some(wl.start + i))
                });
            }
            cx += adv;
        }
        return Some((wl.end, Affinity::Upstream, wl.end.checked_sub(1)));
    }
    let x0 = line_x_offset(pl, p, cfg, wl);
    if n == 0 || x <= x0 {
        return Some((wl.start, Affinity::Downstream, None));
    }
    let mut cx = x0;
    let mut col = wl.start_col;
    for i in 0..n {
        let adv = cfg.byte_advance(&lazy.ascii, bytes[i], bytes.get(i + 1).copied(), &mut col);
        if x <= cx + adv {
            return Some(if x - cx <= adv * 0.5 {
                (wl.start + i, Affinity::Downstream, None)
            } else {
                (wl.start + i + 1, Affinity::Upstream, Some(wl.start + i))
            });
        }
        cx += adv;
    }
    Some((wl.end, Affinity::Upstream, wl.end.checked_sub(1)))
}

pub(super) fn for_each_line(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    mut f: impl FnMut(WaitingLine, &[u8]),
) {
    let Some(lazy) = pl.lazy.as_deref() else { return };
    let Some(cfg) = FixedWrapCfg::from_lazy(lazy, pl.max_width, pl.align, pl.hanging_indent) else { return };
    if let ControlFlow::Break(()) = for_each_line_inner(pl, p, lazy, cfg, |wl, bytes| {
        f(wl, bytes);
        ControlFlow::Continue(())
    }) {}
}

#[allow(clippy::too_many_arguments)]
pub(super) fn range_x(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    wl: WaitingLine,
    sa: usize,
    sb: usize,
    line_bytes: &[u8],
    is_last: bool,
    budget: &mut usize,
    cache: &mut ShapedRowCache,
) -> Option<(f32, f32, f32, f32)> {
    let lazy = pl.lazy.as_deref()?;
    let cfg = FixedWrapCfg::from_lazy(lazy, pl.max_width, pl.align, pl.hanging_indent)?;
    let ra = sa.saturating_sub(wl.start).min(line_bytes.len());
    let rb = sb.saturating_sub(wl.start).min(line_bytes.len());
    let tail = (wl.soft_wrap_end && wl.end < wl.src_end && wl.src_end <= lazy.content.len())
        .then(|| lazy.content.slice(wl.end..wl.src_end));
    let tail_bytes = tail.as_deref().map(str::as_bytes);
    if cfg.proportional && (!line_bytes.is_ascii() || tail_bytes.is_some_and(|a| !a.is_ascii())) {
        return Some(lazy::latin1_range_x(&lazy.ascii, line_bytes, tail_bytes, ra, rb, |_| line_x_offset(pl, p, cfg, wl)));
    }
    let endpoint = is_last || ((ra > 0 || rb < line_bytes.len()) && ra < rb);
    let (rs, re) = (
        wl.start.saturating_sub(wl.src_start),
        wl.end.saturating_sub(wl.src_start),
    );
    if let Some(row) = shaped_row_advances(lazy, cfg, wl, endpoint, Some(budget), Some(cache))
        && let Some(advs) = row.get(rs..re).filter(|s| s.len() == line_bytes.len())
    {
        let (la, hg) = shaped_visual_metrics(advs, line_bytes, wl.soft_wrap_end, cfg.max_width);
        let x0 = line_x_offset_with(pl, p, cfg, la, hg, wl.indent);
        if ra == 0 && rb == line_bytes.len() {
            return Some((x0, la, x0, (f64::from(x0) + f64::from(la)) as f32));
        }
        let mut cx = f64::from(x0);
        let mut xa = cx;
        for (i, &adv) in advs[..rb].iter().enumerate() {
            if i == ra {
                xa = cx;
            }
            cx += f64::from(adv);
        }
        if ra == rb {
            xa = cx;
        }
        return Some((x0, la, xa as f32, cx as f32));
    }
    let x0 = line_x_offset(pl, p, cfg, wl);
    // Match `layout::cursor::selection::range_boxes_unclamped` (full-line `f32` advance vs `f64` cluster sum).
    if ra == 0 && rb == line_bytes.len() {
        return Some((x0, wl.line_adv, x0, (f64::from(x0) + f64::from(wl.line_adv)) as f32));
    }
    let after = if rb > 0 && rb == line_bytes.len() {
        tail_bytes.and_then(|b| b.first().copied())
    } else {
        None
    };
    let mut cx = f64::from(x0);
    let mut col = wl.start_col;
    let mut xa = cx;
    for (i, &b) in line_bytes[..rb].iter().enumerate() {
        if i == ra {
            xa = cx;
        }
        let next = line_bytes.get(i + 1).copied().or(after);
        cx += f64::from(cfg.byte_advance(&lazy.ascii, b, next, &mut col));
    }
    if ra == rb {
        xa = cx;
    }
    Some((x0, wl.line_adv, xa as f32, cx as f32))
}

impl ParagraphLayout {
    /// Streams visual lines of a fixed-pitch wrapped/tab waiting piece for accessibility,
    /// returning `true` when `p` was a fixed-wrap waiting piece.
    ///
    /// Callback receives `(start, end, [x, y], soft_wrap_end, start_col, tab_columns, mono_style, scale)`.
    #[doc(hidden)]
    pub fn for_each_waiting_a11y_line(
        &self,
        p: &Piece<'_>,
        mut f: impl FnMut(usize, usize, [f32; 2], bool, u32, u8, bool, f32) -> bool,
    ) -> bool {
        self.for_each_waiting_a11y_line_inner(p, false, |ls, le, pos, sw, col, tc, ms, ts, _| {
            f(ls, le, pos, sw, col, tc, ms, ts)
        })
    }

    /// Like [`Self::for_each_waiting_a11y_line`], also passing the borrowed per-byte shaped
    /// advances for proportional LTR `!can_shape` logical rows (shaped once per logical row and
    /// reused across its wrapped visual lines; `None` for clean `can_shape` rows).
    #[doc(hidden)]
    pub fn for_each_waiting_a11y_line_with_advances(
        &self,
        p: &Piece<'_>,
        f: impl FnMut(usize, usize, [f32; 2], bool, u32, u8, bool, f32, Option<&[f32]>) -> bool,
    ) -> bool {
        self.for_each_waiting_a11y_line_inner(p, true, f)
    }

    fn for_each_waiting_a11y_line_inner(
        &self,
        p: &Piece<'_>,
        resolve_advances: bool,
        mut f: impl FnMut(usize, usize, [f32; 2], bool, u32, u8, bool, f32, Option<&[f32]>) -> bool,
    ) -> bool {
        if p.shaped || !self.paragraphs.get(p.index).is_some_and(Paragraph::is_fixed_wrap) {
            return false;
        }
        let Some(lazy) = self.lazy.as_deref() else { return false };
        let Some(cfg) = FixedWrapCfg::from_lazy(lazy, self.max_width, self.align, self.hanging_indent) else { return false };
        let needs_align = !matches!(self.align, Alignment::Left | Alignment::Start | Alignment::Justify);
        let want_shaped = (resolve_advances || needs_align) && p.flow != Flow::Rtl;
        let mut cache = None;
        if let ControlFlow::Break(()) = for_each_line_inner(self, p, lazy, cfg, |wl, vis| {
            let (rs, re) = (
                wl.start.saturating_sub(wl.src_start),
                wl.end.saturating_sub(wl.src_start),
            );
            let row = want_shaped
                .then(|| shaped_row_advances(lazy, cfg, wl, true, None, Some(&mut cache)))
                .flatten();
            let advs = row.as_deref().and_then(|r| r.get(rs..re).filter(|s| s.len() == vis.len()));
            let x = if needs_align && let Some(advs) = advs {
                let (la, hg) = shaped_visual_metrics(advs, vis, wl.soft_wrap_end, cfg.max_width);
                line_x_offset_with(self, p, cfg, la, hg, wl.indent)
            } else {
                line_x_offset(self, p, cfg, wl)
            };
            if f(wl.start, wl.end, [x, wl.y], wl.soft_wrap_end, wl.start_col, cfg.tab_columns, cfg.mono_style, cfg.scale, advs) {
                ControlFlow::Continue(())
            } else {
                ControlFlow::Break(())
            }
        }) {}
        true
    }

    /// Whether paragraph `index` uses fixed/bounded proportional wrapping (`Paragraph::is_fixed_wrap`).
    #[doc(hidden)]
    #[inline]
    pub fn is_piece_fixed_wrap(&self, index: usize) -> bool {
        self.paragraphs.get(index).is_some_and(Paragraph::is_fixed_wrap)
    }

    /// Whether total visual lines across `self.paragraphs` reach at least `min`, stopping early.
    #[doc(hidden)]
    pub fn has_at_least_visual_lines(&self, min: usize) -> bool {
        let mut total = 0usize;
        for para in self.paragraphs.iter() {
            total = total.saturating_add(para.visual_lines());
            if total >= min { return true; }
        }
        total >= min
    }

    /// Exact unrounded `f64` starting vertical offset (device px) of waiting piece `p`.
    #[doc(hidden)]
    #[inline]
    pub fn waiting_piece_base_y(&self, p: &Piece<'_>) -> f64 {
        waiting_base_y(self, p)
    }

    /// Aligned horizontal start coordinate (device px) of a single-line waiting ASCII line,
    /// matching `flow::waiting::line_x_offset` across all alignments.
    #[doc(hidden)]
    #[inline]
    pub fn waiting_line_x_offset(&self, p: &Piece<'_>, words: &str) -> f32 {
        self.waiting_line_x_offset_with(p, words, None)
    }

    /// Like [`Self::waiting_line_x_offset`], using a precomputed contextual `shaped_line_adv` when
    /// available so `!can_shape` aligned rows match shaped layout without reshaping twice.
    #[doc(hidden)]
    #[inline]
    pub fn waiting_line_x_offset_with(
        &self,
        p: &Piece<'_>,
        words: &str,
        shaped_line_adv: Option<f32>,
    ) -> f32 {
        if self.align == Alignment::Start && p.flow != Flow::Rtl {
            return p.x + p.pad[0];
        }
        let Some(lazy) = self.lazy.as_deref() else { return p.x + p.pad[0] };
        let bytes = words.as_bytes();
        let line_adv = shaped_line_adv.unwrap_or_else(|| advance_range(&lazy.ascii, bytes, 0, bytes.len()));
        waiting_line_x(self, p, bytes, &lazy.ascii, line_adv)
    }
}