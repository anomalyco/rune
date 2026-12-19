//! Piece geometry and mapping between content bytes and shaped spans.

use super::{
    BrokenParagraph, Color, Cow, Cursor, Flow, Hash, Hasher, ISOLATE, Paragraph, Piece, Pieces, PillChip,
    ShiftDelta, Span, SpanBoxRun, SpanProof, SpanStyle, TextDecoration, TextFlow, cursor, cursor_geometry,
};

impl<'a> Piece<'a> {
    pub(in crate::paragraphs::types) fn of_paragraph_shifted(k: usize, p: &'a Paragraph, sh: ShiftDelta, disjoint_spans: bool, nowrap_width: Option<f32>) -> Piece<'a> {
        let flow = p.flow();
        let (start, end) = p.byte_range_shifted(sh);
        let x = if let Some(w) = nowrap_width && flow == Flow::Rtl && start < end { (w - p.widths[0]).max(0.0) } else { 0.0 };
        Piece { layout: &p.layout, shared: Some(&p.layout), start, end, x, y: p.y_shifted(sh), height: p.height, flow, index: k, shaped: p.is_shaped(), pad: p.pad(), isolates: p.isolates(), disjoint_spans, whole: false, line_start: 0, line_end: p.layout.len() }
    }

    pub(crate) fn of_column(k: usize, cl: &'a crate::ColumnLayout, col: &'a crate::ColumnSlice) -> Piece<'a> {
        Piece { layout: &cl.layout, shared: Some(&cl.layout), start: col.byte_range.start, end: col.byte_range.end, x: col.x, y: col.y_offset, height: col.height, flow: Flow::of_layout(&cl.layout), index: k, shaped: true, pad: [0.0, 0.0], isolates: &[], disjoint_spans: false, whole: true, line_start: col.lines.start, line_end: col.lines.end }
    }

    pub(in crate::paragraphs) fn whole(layout: &'a BrokenParagraph) -> Piece<'a> {
        Piece { layout, shared: None, start: 0, end: usize::MAX, x: 0.0, y: 0.0, height: layout.height(), flow: Flow::of_layout(layout), index: 0, shaped: true, pad: [0.0, 0.0], isolates: &[], disjoint_spans: false, whole: true, line_start: 0, line_end: layout.len() }
    }

    /// Visual line index range owned by this piece inside [`Self::layout`].
    #[inline]
    pub fn line_range(&self) -> std::ops::Range<usize> {
        self.line_start..self.line_end
    }

    /// Whether it shares the text's full authored byte/span space rather than a split paragraph.
    #[inline]
    pub(in crate::paragraphs) const fn isolates(&self) -> &'a [(u32, u32)] {
        self.isolates
    }

    pub fn is_whole(&self) -> bool {
        self.whole
    }

    /// Whether it's a paragraph with no words.
    pub fn is_blank(&self) -> bool {
        !self.whole && self.start == self.end
    }

    /// Whether this piece is a real, non-empty, independently shaped paragraph whose shaped
    /// bytes map 1:1 onto content bytes `self.start..self.end` without synthetic isolate marks.
    #[inline]
    pub fn is_shaped_identity_paragraph(&self) -> bool {
        !self.whole
            && self.shaped
            && self.shared.is_some()
            && self.start < self.end
            && self.isolates.is_empty()
    }

    /// Its shaped text's byte at content byte `at` (clamped into it).
    pub fn shaped(&self, at: usize) -> usize {
        if self.whole { return at; }
        shaped(self.isolates, at.clamp(self.start, self.end) - self.start)
    }

    /// The content byte at its shaped text's byte `at`.
    pub fn content(&self, at: usize) -> usize {
        if self.whole { return at; }
        self.start + content(self.isolates, at)
    }

    /// `spans` over its words, on its shaped text (a whole layout's own).
    pub fn spans<'s>(&self, spans: &'s [Span]) -> Cow<'s, [Span]> {
        if self.whole || spans.is_empty() { return Cow::Borrowed(spans); }
        Cow::Owned(spans_in(spans, self.start, self.end, self.isolates, self.disjoint_spans).collect())
    }

    /// `spans` over its words on its shaped text, borrowing `spans` directly when this piece is
    /// whole or `spans` is empty and reusing `scratch` otherwise.
    #[inline]
    pub fn spans_into<'s>(&self, spans: &'s [Span], scratch: &'s mut Vec<Span>) -> &'s [Span] {
        if self.whole || spans.is_empty() {
            return spans;
        }
        scratch.clear();
        scratch.extend(spans_in(spans, self.start, self.end, self.isolates, self.disjoint_spans));
        scratch.as_slice()
    }

    /// Visits `(shaped_start, shaped_end, color)` for each span overlapping this piece, matching
    /// [`Self::spans`] order and range clipping without allocating. Returns the count visited.
    #[inline]
    pub fn for_each_span_color(
        &self,
        spans: &[Span],
        mut f: impl FnMut(u32, u32, Option<Color>),
    ) -> usize {
        if self.whole || spans.is_empty() {
            for sp in spans {
                f(sp.start, sp.end, sp.color);
            }
            return spans.len();
        }
        let window = span_window(spans, self.start, self.end, self.disjoint_spans);
        let (a, b, isolates) = (self.start, self.end, self.isolates);
        let mut count = 0usize;
        for s in window {
            if (s.start as usize) < b && a < s.end as usize {
                let start = shaped(isolates, (s.start as usize).max(a) - a) as u32;
                let end = shaped(isolates, (s.end as usize).min(b) - a) as u32;
                f(start, end, s.color);
                count += 1;
            }
        }
        count
    }

    /// Hashes this piece's clipped span ranges and mapped colors into `h` without allocating,
    /// matching the length-prefixed sequence produced by hashing [`Self::spans`].
    #[inline]
    pub fn hash_span_colors<H: Hasher, C: Hash>(
        &self,
        spans: &[Span],
        h: &mut H,
        mut map_range: impl FnMut(u32, u32) -> (u32, u32),
        mut map_color: impl FnMut(Color) -> C,
    ) {
        if self.whole || spans.is_empty() {
            spans.len().hash(h);
            for sp in spans {
                let (start, end) = map_range(sp.start, sp.end);
                (start, end, sp.color.map(&mut map_color)).hash(h);
            }
            return;
        }
        let window = span_window(spans, self.start, self.end, self.disjoint_spans);
        let (a, b, isolates) = (self.start, self.end, self.isolates);
        let count = window.iter().filter(|s| (s.start as usize) < b && a < s.end as usize).count();
        count.hash(h);
        if count == 0 {
            return;
        }
        for s in window {
            if (s.start as usize) < b && a < s.end as usize {
                let start = shaped(isolates, (s.start as usize).max(a) - a) as u32;
                let end = shaped(isolates, (s.end as usize).min(b) - a) as u32;
                let (start, end) = map_range(start, end);
                (start, end, s.color.map(&mut map_color)).hash(h);
            }
        }
    }

    /// `pills` inside it, on its shaped text.
    pub fn pills<'s>(&self, pills: &'s [PillChip]) -> Cow<'s, [PillChip]> {
        if self.whole || pills.is_empty() { return Cow::Borrowed(pills); }
        Cow::Owned(pills_in(pills, self.start, self.end, self.isolates).collect())
    }

    /// `pills` inside it on its shaped text, borrowing `pills` directly when this piece is whole
    /// or `pills` is empty and reusing `scratch` otherwise.
    #[inline]
    pub fn pills_into<'s>(&self, pills: &'s [PillChip], scratch: &'s mut Vec<PillChip>) -> &'s [PillChip] {
        if self.whole || pills.is_empty() {
            return pills;
        }
        scratch.clear();
        scratch.extend(pills_in(pills, self.start, self.end, self.isolates));
        scratch.as_slice()
    }

    /// Strikethrough byte ranges over its words, on its shaped text.
    pub fn strikes<'s>(&self, strikes: &'s [(u32, u32, Option<Color>)]) -> Cow<'s, [(u32, u32, Option<Color>)]> {
        if self.whole || strikes.is_empty() { return Cow::Borrowed(strikes); }
        Cow::Owned(strikes.iter().filter_map(|&(a, b, c)| {
            let (a, b) = self.clip(a as usize, b as usize)?;
            Some((a as u32, b as u32, c))
        }).collect())
    }

    /// Double-underline byte ranges over its words, on its shaped text.
    pub fn double_underlines<'s>(&self, underlines: &'s [(u32, u32, Option<Color>)]) -> Cow<'s, [(u32, u32, Option<Color>)]> {
        self.strikes(underlines)
    }

    /// Double-strikethrough byte ranges over its words, on its shaped text.
    pub fn double_strikes<'s>(&self, strikes: &'s [(u32, u32, Option<Color>)]) -> Cow<'s, [(u32, u32, Option<Color>)]> {
        self.strikes(strikes)
    }

    /// Overline byte ranges over its words, on its shaped text.
    pub fn overlines<'s>(&self, overlines: &'s [(u32, u32, Option<Color>)]) -> Cow<'s, [(u32, u32, Option<Color>)]> {
        self.strikes(overlines)
    }

    /// Styled [`TextDecoration`] ranges over its words, on its shaped text.
    pub fn text_decorations<'s>(&self, decorations: &'s [TextDecoration]) -> Cow<'s, [TextDecoration]> {
        if self.whole || decorations.is_empty() { return Cow::Borrowed(decorations); }
        Cow::Owned(decorations.iter().filter_map(|&d| {
            let (a, b) = self.clip(d.start as usize, d.end as usize)?;
            Some(d.with_range(a..b))
        }).collect())
    }

    /// [`SpanBoxRun`]s meeting its words, clipped to its paragraph on its shaped text.
    pub fn span_boxes<'s>(&self, span_boxes: &'s [SpanBoxRun]) -> Cow<'s, [SpanBoxRun]> {
        if self.whole || span_boxes.is_empty() { return Cow::Borrowed(span_boxes); }
        Cow::Owned(span_boxes_in(span_boxes, self.start, self.end, self.isolates).collect())
    }

    /// [`SpanBoxRun`]s meeting its words, clipped to its paragraph on its shaped text, borrowing
    /// `span_boxes` directly when this piece is whole or `span_boxes` is empty and reusing
    /// `scratch` otherwise.
    #[inline]
    pub fn span_boxes_into<'s>(&self, span_boxes: &'s [SpanBoxRun], scratch: &'s mut Vec<SpanBoxRun>) -> &'s [SpanBoxRun] {
        if self.whole || span_boxes.is_empty() {
            return span_boxes;
        }
        scratch.clear();
        scratch.extend(span_boxes_in(span_boxes, self.start, self.end, self.isolates));
        scratch.as_slice()
    }

    /// Content bytes `a..b` on its shaped text, when they meet its words.
    pub fn clip(&self, a: usize, b: usize) -> Option<(usize, usize)> {
        if self.whole { return (a < b).then_some((a, b)); }
        (a < self.end && self.start < b && a < b).then(|| (self.shaped(a), self.shaped(b)))
    }
}

/// Its shaped text's byte at byte `local` of a paragraph with these isolated pills.
pub(in crate::paragraphs) fn shaped(isolates: &[(u32, u32)], local: usize) -> usize {
    local + isolates.iter().map(|&(a, b)| ISOLATE * (usize::from((a as usize) < local) + usize::from(b as usize <= local))).sum::<usize>()
}

/// The paragraph byte at its shaped text's byte `at`: inside an FSI it's the pill's start, inside
/// a PDI its end.
fn content(isolates: &[(u32, u32)], at: usize) -> usize {
    let mut shift = 0;
    for &(a, b) in isolates {
        let (a, b) = (a as usize, b as usize);
        let fsi = a + shift;
        if at <= fsi { return at - shift; }
        if at <= fsi + ISOLATE { return a; }
        let pdi = b + shift + ISOLATE;
        if at < pdi { return at - shift - ISOLATE; }
        if at <= pdi + ISOLATE { return b; }
        shift += 2 * ISOLATE;
    }
    at - shift
}

#[inline]
fn span_window(spans: &[Span], a: usize, b: usize, disjoint: bool) -> &[Span] {
    if disjoint && spans.len() > 8 {
        let lo = spans.partition_point(|s| (s.end as usize) <= a);
        let hi = lo + spans[lo..].partition_point(|s| (s.start as usize) < b);
        &spans[lo..hi]
    } else {
        spans
    }
}

/// `spans` meeting content bytes `a..b`, cut to them and moved onto the shaped text.
pub(in crate::paragraphs) fn spans_in<'s>(spans: &'s [Span], a: usize, b: usize, isolates: &'s [(u32, u32)], disjoint: bool) -> impl Iterator<Item = Span> + 's {
    let window = span_window(spans, a, b, disjoint);
    window.iter().filter(move |s| (s.start as usize) < b && a < s.end as usize).map(move |s| Span {
        start: shaped(isolates, (s.start as usize).max(a) - a) as u32,
        end: shaped(isolates, (s.end as usize).min(b) - a) as u32,
        ..s.clone()
    })
}

/// `pills` inside content bytes `a..b`, each its label's shaped bytes.
pub(in crate::paragraphs) fn pills_in<'s>(pills: &'s [PillChip], a: usize, b: usize, isolates: &'s [(u32, u32)]) -> impl Iterator<Item = PillChip> + 's {
    pills.iter().filter(move |p| inside(p, a, b)).map(move |p| PillChip {
        start: (shaped(isolates, p.start as usize - a) + ISOLATE) as u32,
        end: (shaped(isolates, p.end as usize - a) - ISOLATE) as u32,
        ..p.clone()
    })
}

pub(in crate::paragraphs) fn inside(p: &PillChip, a: usize, b: usize) -> bool {
    a <= p.start as usize && p.end as usize <= b && p.start < p.end
}

/// `span_styles` meeting content bytes `a..b`, clipped to them and moved onto the shaped text.
pub(in crate::paragraphs) fn span_styles_in<'s>(styles: &'s [SpanStyle], a: usize, b: usize, isolates: &'s [(u32, u32)]) -> impl Iterator<Item = SpanStyle> + 's {
    styles.iter().filter(move |s| (s.start() as usize) < b && a < s.end() as usize && s.has_effect()).map(move |s| {
        let start = shaped(isolates, (s.start() as usize).max(a) - a) as u32;
        let end = shaped(isolates, (s.end() as usize).min(b) - a) as u32;
        s.with_range(start, end)
    })
}

/// `no_wrap_ranges` meeting content bytes `a..b`, clipped to them and moved onto the shaped text.
pub(in crate::paragraphs) fn no_wrap_ranges_in<'s>(ranges: &'s [(u32, u32)], a: usize, b: usize, isolates: &'s [(u32, u32)]) -> impl Iterator<Item = (u32, u32)> + 's {
    ranges.iter().filter(move |&&(s, e)| (s as usize) < b && a < e as usize && s < e).map(move |&(s, e)| {
        let start = shaped(isolates, (s as usize).max(a) - a) as u32;
        let end = shaped(isolates, (e as usize).min(b) - a) as u32;
        (start, end)
    })
}

/// `span_boxes` meeting content bytes `a..b`, clipped to them and moved onto the shaped text.
pub(in crate::paragraphs) fn span_boxes_in<'s>(span_boxes: &'s [SpanBoxRun], a: usize, b: usize, isolates: &'s [(u32, u32)]) -> impl Iterator<Item = SpanBoxRun> + 's {
    span_boxes.iter().filter(move |sb| (sb.start as usize) < b && a < sb.end as usize && sb.start < sb.end).map(move |sb| {
        let clip_start = (sb.start as usize) < a;
        let clip_end = (sb.end as usize) > b;
        let start = shaped(isolates, (sb.start as usize).max(a) - a) as u32;
        let end = shaped(isolates, (sb.end as usize).min(b) - a) as u32;
        let mut style = sb.style;
        if clip_start || clip_end {
            let pl = if clip_start { 0.0 } else { style.pad_left() };
            let pr = if clip_end { 0.0 } else { style.pad_right() };
            style = style.pad_x(pl, pr).with_open_edges(clip_start, clip_end);
        }
        SpanBoxRun { start, end, style }
    })
}

impl<'a> Iterator for Pieces<'a> {
    type Item = Piece<'a>;
    fn next(&mut self) -> Option<Piece<'a>> {
        if let Some(w) = self.whole.take() { return Some(w); }
        if let Some((cl, ref mut cols)) = self.columns {
            for (k, col) in cols.by_ref() {
                if col.height >= self.top && 0.0 <= self.bottom {
                    return Some(Piece::of_column(k, cl, col));
                }
            }
            return None;
        }
        let (k, p) = self.paragraphs.next()?;
        let sh = self.shift_cursor.delta_at(k);
        (p.y_shifted(sh) <= self.bottom).then(|| Piece::of_paragraph_shifted(k, p, sh, self.disjoint_spans, self.nowrap_width))
    }
}

pub(in crate::paragraphs) fn move_line_columns(
    cl: &crate::ColumnLayout,
    at: usize,
    side: crate::Affinity,
    down: bool,
    goal: Option<f32>,
    strict: bool,
) -> Option<(usize, crate::Affinity, f32)> {
    let total = cl.columns.last().map_or(0, |c| c.lines.end);
    if total == 0 {
        return None;
    }
    let (idx, _) = cursor::line_for_cursor(&cl.layout, at, side)?;
    let idx = idx.min(total - 1);
    let src_col = cl.column_for_line(idx)?;
    let cur = Cursor::from_byte_index(&cl.layout, at, side);
    let bb = cursor_geometry(&cur, &cl.layout, 0.0);
    let local_x = goal.map_or(bb.x0, |gx| gx - src_col.x);
    let next_idx = if down {
        if idx + 1 >= total {
            return None;
        }
        idx + 1
    } else if idx == 0 {
        return (!strict).then_some((0, crate::Affinity::Downstream, src_col.x + local_x));
    } else {
        idx - 1
    };
    let dst_col = cl.column_for_line(next_idx)?;
    let m = cl.layout.get(next_idx)?.metrics();
    let hit = cursor::cursor_from_point_in_lines(
        &cl.layout,
        dst_col.lines.clone(),
        local_x,
        (m.block_min_coord + m.block_max_coord) * 0.5,
    );
    Some((hit.index(), hit.affinity(), dst_col.x + local_x))
}

impl TextFlow<'_> {
    /// Proven span classification when backed by a [`ParagraphLayout`].
    pub fn span_proof(self) -> Option<SpanProof> {
        match self {
            TextFlow::Paragraphs(p) => Some(p.span_proof),
            TextFlow::Single(_) | TextFlow::Columns(_) | TextFlow::Custom(_) => None,
        }
    }

    /// First visual line's alphabetic baseline offset from the layout's top edge in device px
    /// (`LineMetrics::baseline`), or `None` when the flow has no finite line metrics.
    #[doc(hidden)]
    pub fn first_baseline(self) -> Option<f32> {
        let b = match self {
            TextFlow::Custom(c) => c.first_baseline(),
            TextFlow::Single(l) => l.get(0).map(|line| line.metrics().baseline),
            TextFlow::Columns(c) => match c.columns.first() {
                Some(col) => c.layout.get(col.lines.start).map(|line| line.metrics().baseline + col.y_offset),
                None => c.layout.get(0).map(|line| line.metrics().baseline),
            },
            TextFlow::Paragraphs(p) => {
                let first = p.paragraph(0)?;
                let base = if !first.is_shaped() || first.is_blank() {
                    p.blank_box[0]
                } else {
                    first.layout.get(0).map_or(p.blank_box[0], |line| line.metrics().baseline)
                };
                Some(first.y + base)
            }
        }?;
        b.is_finite().then_some(b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Alignment, SpanBox, TextInput, TextStyle, TextSystem};

    fn pill(start: u32, end: u32, bg: Option<Color>) -> PillChip {
        PillChip {
            start,
            end,
            icon: None,
            icon_anim_rate: None,
            icon_playback: None,
            image: None,
            bg,
            fg: None,
            ring: None,
            radius: Some(4.0),
            pad_x: Some(3.0),
            margin_x: Some(1.0),
            bare: None,
        }
    }

    #[allow(clippy::type_complexity)]
    fn pill_key(p: &PillChip) -> (u32, u32, Option<Color>, Option<Color>, Option<(Color, f32)>, Option<f32>, Option<f32>, Option<f32>) {
        (p.start, p.end, p.bg, p.fg, p.ring, p.radius, p.pad_x, p.margin_x)
    }

    fn assert_pills_and_boxes_parity(
        piece: &Piece<'_>,
        pills: &[PillChip],
        boxes: &[SpanBoxRun],
        pill_scratch: &mut Vec<PillChip>,
        box_scratch: &mut Vec<SpanBoxRun>,
    ) {
        let exp_pills = piece.pills(pills);
        let got_pills = piece.pills_into(pills, pill_scratch);
        let exp_keys: Vec<_> = exp_pills.iter().map(pill_key).collect();
        let got_keys: Vec<_> = got_pills.iter().map(pill_key).collect();
        assert_eq!(got_keys, exp_keys);
        if piece.is_whole() || pills.is_empty() {
            assert!(std::ptr::eq(got_pills.as_ptr(), pills.as_ptr()));
        }

        let exp_boxes = piece.span_boxes(boxes);
        let got_boxes = piece.span_boxes_into(boxes, box_scratch);
        assert_eq!(got_boxes, exp_boxes.as_ref());
        if piece.is_whole() || boxes.is_empty() {
            assert!(std::ptr::eq(got_boxes.as_ptr(), boxes.as_ptr()));
        }
    }

    #[test]
    fn pills_into_and_span_boxes_into_match_cow_methods() {
        let mut ts = TextSystem::default();
        let style = TextStyle::new(14.0, 400.0);
        let red = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
        let blue = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
        let mut pill_scratch = Vec::new();
        let mut box_scratch = Vec::new();

        // 1. Empty layout and inputs.
        let empty = ts.layout_text(&TextInput::plain("", &[], style), false, 1.0, Some(240.0), Alignment::Start, None);
        for piece in empty.view().pieces() {
            assert_pills_and_boxes_parity(&piece, &[], &[], &mut pill_scratch, &mut box_scratch);
        }

        // 2. Single-paragraph whole layout: borrows input slices without allocating scratch.
        let single_pills = [pill(0, 4, Some(red))];
        let single_boxes = [SpanBoxRun { start: 5, end: 10, style: SpanBox::new().bg(blue).pad_x(4.0, 4.0) }];
        let single = ts.layout_text(
            &TextInput { pills: &single_pills, span_boxes: &single_boxes, ..TextInput::plain("@tag world", &[], style) },
            false, 1.0, Some(240.0), Alignment::Start, None,
        );
        for piece in single.view().pieces() {
            assert!(piece.is_whole());
            assert_pills_and_boxes_parity(&piece, &[], &[], &mut pill_scratch, &mut box_scratch);
            assert_pills_and_boxes_parity(&piece, &single_pills, &single_boxes, &mut pill_scratch, &mut box_scratch);
        }
        assert_eq!(pill_scratch.capacity(), 0);
        assert_eq!(box_scratch.capacity(), 0);

        // 3. Multi-paragraph layout with pill isolates, a blank line, and a cross-paragraph span box.
        let doc = "@tag alpha\nplain\n\n@end omega";
        let pills = [pill(0, 4, Some(red)), pill(18, 22, Some(blue))];
        let boxes = [
            SpanBoxRun { start: 5, end: 16, style: SpanBox::new().bg(red).pad_x(3.0, 5.0) },
            SpanBoxRun { start: 23, end: 28, style: SpanBox::new().bg(blue) },
        ];
        let laid = ts.layout_text(
            &TextInput { pills: &pills, span_boxes: &boxes, by_paragraph: true, by_line: true, ..TextInput::plain(doc, &[], style) },
            false, 1.0, Some(240.0), Alignment::Start, None,
        );
        let pieces: Vec<_> = laid.view().pieces().collect();
        assert_eq!(pieces.len(), 4);
        assert!(pieces.iter().all(|p| !p.is_whole()));

        pill_scratch.reserve(4);
        box_scratch.reserve(4);
        let pill_ptr = pill_scratch.as_ptr();
        let box_ptr = box_scratch.as_ptr();
        for piece in &pieces {
            assert_pills_and_boxes_parity(piece, &[], &[], &mut pill_scratch, &mut box_scratch);
            assert_pills_and_boxes_parity(piece, &pills, &boxes, &mut pill_scratch, &mut box_scratch);
        }
        assert_eq!(pill_scratch.as_ptr(), pill_ptr);
        assert_eq!(box_scratch.as_ptr(), box_ptr);
    }
}
