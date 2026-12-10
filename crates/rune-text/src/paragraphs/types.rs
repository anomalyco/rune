//! Paragraph layout types, piece slices, and content-to-shaped byte mapping.

use super::*;

/// A text node's layout: one paragraph layout, a multi-column flow over one layout, or a
/// by-paragraph field's stack of them.
#[derive(Clone)]
pub enum TextLayout {
    Single(Rc<Layout<Ink>>),
    Columns(Rc<crate::ColumnLayout>),
    Paragraphs(Rc<ParagraphLayout>),
    Custom(Rc<crate::CustomTextLayout>),
}

impl TextLayout {
    /// The one layout, when it is a single-column layout.
    pub fn single(&self) -> Option<&Rc<Layout<Ink>>> {
        match self {
            TextLayout::Single(l) => Some(l),
            TextLayout::Columns(_) | TextLayout::Paragraphs(_) | TextLayout::Custom(_) => None,
        }
    }

    /// The multi-column layout, when this text flows across columns.
    pub fn columns(&self) -> Option<&Rc<crate::ColumnLayout>> {
        match self {
            TextLayout::Columns(c) => Some(c),
            TextLayout::Single(_) | TextLayout::Paragraphs(_) | TextLayout::Custom(_) => None,
        }
    }

    /// The provider-measured text geometry, when laid out by a [`crate::TextMeasurer`].
    pub fn custom(&self) -> Option<&crate::MeasuredText> {
        match self {
            TextLayout::Custom(c) => Some(&c.measured),
            TextLayout::Single(_) | TextLayout::Columns(_) | TextLayout::Paragraphs(_) => None,
        }
    }

    pub fn view(&self) -> TextFlow<'_> {
        match self {
            TextLayout::Single(l) => TextFlow::Single(l),
            TextLayout::Columns(c) => TextFlow::Columns(c),
            TextLayout::Paragraphs(p) => TextFlow::Paragraphs(p),
            TextLayout::Custom(c) => TextFlow::Custom(c),
        }
    }

    /// Which layout it is, for telling a changed one apart.
    pub fn address(&self) -> usize {
        match self {
            TextLayout::Single(l) => Rc::as_ptr(l).addr(),
            TextLayout::Columns(c) => Rc::as_ptr(c).addr(),
            TextLayout::Paragraphs(p) => Rc::as_ptr(p).addr(),
            TextLayout::Custom(c) => Rc::as_ptr(c).addr(),
        }
    }

    pub fn content_key(&self) -> Option<u64> {
        match self {
            TextLayout::Single(_) | TextLayout::Columns(_) | TextLayout::Custom(_) => None,
            TextLayout::Paragraphs(p) => Some(p.whole),
        }
    }

    /// Proven span classification recorded on this layout when laid out by paragraph.
    pub fn span_proof(&self) -> Option<SpanProof> {
        match self {
            TextLayout::Single(_) | TextLayout::Columns(_) | TextLayout::Custom(_) => None,
            TextLayout::Paragraphs(p) => Some(p.span_proof),
        }
    }
}

/// A full-width block widget reserved after a visual line in a [`ParagraphLayout`], in device px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlacedLineWidget {
    /// Direct child ordinal on the text element (`El::line_widget`).
    pub child: u32,
    /// Top of the reserved gap in layout device px relative to the text origin.
    pub y: f32,
    /// Height of the reserved gap in layout device px.
    pub height: f32,
}

/// A by-paragraph field's paragraphs, top to bottom, in device px.
pub struct ParagraphLayout {
    pub paragraphs: Vec<Paragraph>,
    /// Placed full-width block widgets (`El::line_widget`), empty when none are attached.
    pub line_widgets: Vec<PlacedLineWidget>,
    pub(crate) width: f32,
    pub(super) full_width: f32,
    pub(super) height: f32,
    /// What its lines were broken at; the next edit's paragraphs re-break theirs when it changed.
    pub(crate) max_width: Option<f32>,
    pub(super) align: Alignment,
    /// First-line `text_indent` in points and device pixels (paragraph 0, line 0 only).
    pub(super) text_indent: f32,
    pub(super) text_indent_px: f32,
    /// Continuation-line hanging indent applied to wrapped lines of every paragraph.
    pub(super) hanging_indent: HangingIndent,
    /// Per-source-line horizontal layout overrides (normalized, trailing defaults trimmed).
    pub(super) line_layouts: Box<[LineLayout]>,
    /// Display scale this layout was broken at (used for empty-paragraph `first_line_x`).
    pub(super) scale: f32,
    /// [`Block::Code`] spacing and gutter settings this layout was built with.
    pub(super) code_block: crate::CodeBlockLayout,
    /// Its text's shape key, which its layouts at other widths are cached under.
    pub(super) whole: u64,
    /// The [`TextSystem::shaped_epoch`] that built this layout; older epochs are not reused.
    pub(super) shaped_epoch: u64,
    /// The width a selected line break highlights, as a selection across a newline shows.
    pub(crate) newline: f32,
    /// `[baseline, ascent, descent]` of one line in the base font (device px), for blank lines.
    pub(crate) blank_box: [f32; 3],
    /// Whether `spec.spans` is sorted and non-overlapping, allowing binary-search slicing.
    pub(crate) disjoint_spans: bool,
    /// Proven layout-impact and disjointness metadata for the `spans` slice this layout resolved.
    pub(crate) span_proof: SpanProof,
    /// What the next edit's keys start from (`Keyed`): the text and layout spans it laid out,
    /// when it had no pills, boxes, indent or non-paragraph blocks, in the style and starting
    /// direction its keys were made in.
    pub(super) keyed: Option<Keyed>,
    /// While some of its paragraphs wait to be shaped: what shapes them.
    pub(super) lazy: Option<Rc<Lazy>>,
}

impl ParagraphLayout {
    /// Whether some of its paragraphs wait to be shaped.
    pub fn waiting(&self) -> bool {
        self.lazy.is_some()
    }

    /// Proven span classification resolved when this paragraph layout was constructed.
    #[inline]
    pub const fn span_proof(&self) -> SpanProof {
        self.span_proof
    }

    /// Character advances for waiting start-aligned ASCII paragraphs (`a11y::text::lines`).
    pub fn waiting_ascii(&self) -> Option<&AsciiLine> {
        self.lazy.as_deref().filter(|_| self.align == Alignment::Start).map(|l| &*l.ascii)
    }

    /// Total visual line count across all paragraphs in this layout.
    #[inline]
    pub(super) fn total_visual_lines(&self) -> usize {
        self.paragraphs.last().map_or(0, |q| q.line_offset as usize + flow::para_visual_lines(q))
    }

    /// 0-based visual line index where paragraph `index` begins within this document.
    #[doc(hidden)]
    #[inline]
    pub fn paragraph_line_offset(&self, index: usize) -> usize {
        match self.paragraphs.get(index) {
            Some(q) => q.line_offset as usize,
            None => self.total_visual_lines(),
        }
    }

    /// Widest line width (device px) when this layout is unwrapped (`max_width.is_none()`),
    /// used to right-align non-blank RTL paragraphs against the widest line as Parley does.
    #[inline]
    pub(super) fn nowrap_rtl_width(&self) -> Option<f32> {
        self.max_width.is_none().then_some(self.width)
    }

    /// Paragraphs whose byte range or trailing newline intersects `a..b`.
    pub(crate) fn paragraph_window(&self, a: usize, b: usize) -> impl Iterator<Item = Piece<'_>> {
        let (from, disjoint, nowrap_w) = (self.paragraphs.partition_point(|q| q.end_byte() < a), self.disjoint_spans, self.nowrap_rtl_width());
        self.paragraphs[from..].iter().enumerate().take_while(move |(_, q)| q.start_byte() < b).map(move |(i, q)| Piece::of_paragraph(from + i, q, disjoint, nowrap_w))
    }

    /// Rebuilds this layout after filling waiting paragraphs, preserving all metadata fields
    /// (exhaustive destructure prevents field drift across fills).
    /// Device-pixel first-line offset from [`LineLayout::first_line_x`] for paragraph `para_idx`.
    #[inline]
    pub(crate) fn line_layout_first_px(&self, para_idx: usize) -> f32 {
        self.line_layouts.get(para_idx).map_or(0.0, |ll| line_break::indent_px(ll.first_line_x, self.scale))
    }

    pub(super) fn with_filled(&self, paragraphs: Vec<Paragraph>, width: f32, full_width: f32, height: f32, shaped_epoch: u64, lazy: Option<Rc<Lazy>>) -> Self {
        let Self { paragraphs: _, line_widgets, width: _, full_width: _, height: _, shaped_epoch: _, lazy: _, max_width, align, text_indent, text_indent_px, hanging_indent, line_layouts, scale, code_block, whole, newline, blank_box, disjoint_spans, span_proof, keyed } = self;
        Self { paragraphs, line_widgets: line_widgets.clone(), width, full_width, height, shaped_epoch, lazy, max_width: *max_width, align: *align, text_indent: *text_indent, text_indent_px: *text_indent_px, hanging_indent: *hanging_indent, line_layouts: line_layouts.clone(), scale: *scale, code_block: *code_block, whole: *whole, newline: *newline, blank_box: *blank_box, disjoint_spans: *disjoint_spans, span_proof: *span_proof, keyed: keyed.clone() }
    }

    pub(super) fn with_span_proof(&self, disjoint_spans: bool, span_proof: SpanProof) -> Self {
        let Self { paragraphs, line_widgets, width, full_width, height, max_width, align, text_indent, text_indent_px, hanging_indent, line_layouts, scale, code_block, whole, shaped_epoch, newline, blank_box, disjoint_spans: _, span_proof: _, keyed, lazy } = self;
        Self { paragraphs: paragraphs.clone(), line_widgets: line_widgets.clone(), width: *width, full_width: *full_width, height: *height, max_width: *max_width, align: *align, text_indent: *text_indent, text_indent_px: *text_indent_px, hanging_indent: *hanging_indent, line_layouts: line_layouts.clone(), scale: *scale, code_block: *code_block, whole: *whole, shaped_epoch: *shaped_epoch, newline: *newline, blank_box: *blank_box, disjoint_spans, span_proof, keyed: keyed.clone(), lazy: lazy.clone() }
    }

    /// Cache cost in `LAYOUT_PER_BYTE` units: shaped text bytes plus one `LAYOUT_BASE` (`32`)
    /// per extra shaped paragraph plus the `Paragraph` vec and any boxed `ParagraphExtra` metadata.
    pub(super) fn cache_cost(&self) -> usize {
        let (bytes, n, extra_bytes) = self.paragraphs.iter().fold((0usize, 0usize, 0usize), |(b, n, ex), p| {
            let p_ex = p.extra_bytes();
            if p.is_shaped() {
                (b + (p.end_byte() - p.start_byte()), n + 1, ex + p_ex)
            } else {
                (b, n, ex + p_ex)
            }
        });
        let meta_bytes = self.paragraphs.len() * size_of::<Paragraph>() + extra_bytes;
        bytes + n.saturating_sub(1) * 32 + meta_bytes.div_ceil(64)
    }
}

/// Rarely populated per-paragraph metadata (isolated pill byte ranges and non-zero block padding),
/// stored behind an 8-byte thin pointer so plain paragraphs allocate nothing.
#[derive(Clone)]
pub(super) struct ParagraphExtra {
    /// Its pills' labels, as bytes from its start, each shaped between FSI and PDI.
    pub(super) isolates: Box<[(u32, u32)]>,
    /// Left indent and right padding in device px for this paragraph's [`Block`].
    pub(super) pad: [f32; 2],
}

/// One paragraph: content bytes `start..end` (its newline left out), laid out at `y`.
#[derive(Clone)]
pub struct Paragraph {
    /// What its layout depends on but the width: its words, their shaping spans, its pills,
    /// block and direction, in the field's style.
    pub(super) key: u64,
    pub layout: Rc<Layout<Ink>>,
    /// Isolated pill byte ranges and non-zero block padding (`None` on plain paragraphs).
    pub(super) extra: Option<Box<ParagraphExtra>>,
    pub start: u32,
    pub end: u32,
    pub y: f32,
    /// Fractional vertical phase (`y - y.floor()`) a wrapped paragraph's lines were broken from.
    pub(crate) y_frac: f32,
    pub height: f32,
    /// Its layout's width and full width, so a later edit that keeps it reads neither from it.
    pub(super) widths: [f32; 2],
    /// How many lines of the text it holds: more than one for a run of waiting lines, which a
    /// long paste keeps as one record so its frame doesn't touch every line.
    pub lines: u32,
    /// Cumulative 0-based visual line index where this paragraph begins.
    pub(super) line_offset: u32,
    /// Packed `(flow, shaped, run)` flags (`FLAG_RTL | FLAG_SHAPED | FLAG_RUN`).
    pub(super) flags: u8,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Paragraph>() == 64);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(std::mem::size_of::<Paragraph>() == 56);
const _: () = assert!(std::mem::size_of::<Paragraph>() <= 64);

impl Paragraph {
    const FLAG_RTL: u8 = 1 << 0;
    const FLAG_SHAPED: u8 = 1 << 1;
    const FLAG_RUN: u8 = 1 << 2;

    #[inline]
    pub(super) fn sat_u32(n: usize) -> u32 {
        u32::try_from(n).unwrap_or(u32::MAX)
    }

    #[inline]
    pub(super) const fn pack_flags(flow: Flow, shaped: bool, run: bool) -> u8 {
        (if matches!(flow, Flow::Rtl) { Self::FLAG_RTL } else { 0 })
            | (if shaped { Self::FLAG_SHAPED } else { 0 })
            | (if run { Self::FLAG_RUN } else { 0 })
    }

    #[inline]
    pub(super) fn pack_extra(isolates: Box<[(u32, u32)]>, pad: [f32; 2]) -> Option<Box<ParagraphExtra>> {
        if isolates.is_empty() && pad == [0.0, 0.0] {
            None
        } else {
            Some(Box::new(ParagraphExtra { isolates, pad }))
        }
    }

    /// Start byte offset in content bytes.
    #[inline]
    pub const fn start_byte(&self) -> usize {
        self.start as usize
    }

    /// End byte offset in content bytes.
    #[inline]
    pub const fn end_byte(&self) -> usize {
        self.end as usize
    }

    /// Resolved base direction of this paragraph.
    #[inline]
    pub const fn flow(&self) -> Flow {
        if self.flags & Self::FLAG_RTL != 0 { Flow::Rtl } else { Flow::Ltr }
    }

    /// Whether this paragraph has been shaped (false while waiting for lazy fill).
    #[inline]
    pub const fn is_shaped(&self) -> bool {
        self.flags & Self::FLAG_SHAPED != 0
    }

    #[inline]
    pub(super) fn set_shaped(&mut self, shaped: bool) {
        if shaped {
            self.flags |= Self::FLAG_SHAPED;
        } else {
            self.flags &= !Self::FLAG_SHAPED;
        }
    }

    /// Whether this record is a compact waiting run of lines (`keying` / `lazy`).
    #[inline]
    pub(super) const fn is_run(&self) -> bool {
        self.flags & Self::FLAG_RUN != 0
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn set_run(&mut self, run: bool) {
        if run {
            self.flags |= Self::FLAG_RUN;
        } else {
            self.flags &= !Self::FLAG_RUN;
        }
    }

    /// Its pills' labels, as bytes from `self.start`, each shaped between FSI and PDI.
    #[inline]
    pub(super) fn isolates(&self) -> &[(u32, u32)] {
        self.extra.as_deref().map_or(&[], |e| &e.isolates)
    }

    /// Left indent and right padding in device px for this paragraph's [`Block`].
    #[inline]
    pub(super) fn pad(&self) -> [f32; 2] {
        self.extra.as_deref().map_or([0.0, 0.0], |e| e.pad)
    }

    /// Heap bytes owned by this paragraph's boxed [`ParagraphExtra`] and its `isolates` slice.
    #[inline]
    pub(super) fn extra_bytes(&self) -> usize {
        self.extra.as_deref().map_or(0, |e| {
            size_of::<ParagraphExtra>() + e.isolates.len() * size_of::<(u32, u32)>()
        })
    }
}

/// One layout of a text and where it sits: its whole layout, one column slice of a
/// multi-column layout, or one paragraph of a field's.
#[derive(Clone, Copy)]
pub struct Piece<'a> {
    pub layout: &'a Layout<Ink>,
    /// A paragraph's or column flow's shared layout, which glyph caching keys on.
    pub shared: Option<&'a Rc<Layout<Ink>>>,
    /// Its content bytes; a whole layout's run past the end.
    pub start: usize,
    pub end: usize,
    /// Horizontal offset in device px from the text origin (non-zero for columns past the first).
    pub x: f32,
    pub y: f32,
    pub height: f32,
    pub flow: Flow,
    /// Its paragraph index (or column index for multi-column layouts).
    pub index: usize,
    pub shaped: bool,
    pub(super) pad: [f32; 2],
    isolates: &'a [(u32, u32)],
    disjoint_spans: bool,
    pub(super) whole: bool,
    line_start: usize,
    line_end: usize,
}

impl<'a> Piece<'a> {
    pub(crate) fn of_paragraph(k: usize, p: &'a Paragraph, disjoint_spans: bool, nowrap_width: Option<f32>) -> Piece<'a> {
        let flow = p.flow();
        let x = if let Some(w) = nowrap_width && flow == Flow::Rtl && p.start < p.end { (w - p.widths[0]).max(0.0) } else { 0.0 };
        Piece { layout: &p.layout, shared: Some(&p.layout), start: p.start_byte(), end: p.end_byte(), x, y: p.y, height: p.height, flow, index: k, shaped: p.is_shaped(), pad: p.pad(), isolates: p.isolates(), disjoint_spans, whole: false, line_start: 0, line_end: p.layout.len() }
    }

    pub(crate) fn of_column(k: usize, cl: &'a crate::ColumnLayout, col: &'a crate::ColumnSlice) -> Piece<'a> {
        Piece { layout: &cl.layout, shared: Some(&cl.layout), start: col.byte_range.start, end: col.byte_range.end, x: col.x, y: col.y_offset, height: col.height, flow: Flow::of_layout(&cl.layout), index: k, shaped: true, pad: [0.0, 0.0], isolates: &[], disjoint_spans: false, whole: true, line_start: col.lines.start, line_end: col.lines.end }
    }

    pub(super) fn whole(layout: &'a Layout<Ink>) -> Piece<'a> {
        Piece { layout, shared: None, start: 0, end: usize::MAX, x: 0.0, y: 0.0, height: layout.height(), flow: Flow::of_layout(layout), index: 0, shaped: true, pad: [0.0, 0.0], isolates: &[], disjoint_spans: false, whole: true, line_start: 0, line_end: layout.len() }
    }

    /// Visual line index range owned by this piece inside [`Self::layout`].
    #[inline]
    pub fn line_range(&self) -> std::ops::Range<usize> {
        self.line_start..self.line_end
    }

    /// Whether it shares the text's full authored byte/span space rather than a split paragraph.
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

    /// Content bytes `a..b` on its shaped text, when they meet its words.
    pub fn clip(&self, a: usize, b: usize) -> Option<(usize, usize)> {
        if self.whole { return (a < b).then_some((a, b)); }
        (a < self.end && self.start < b && a < b).then(|| (self.shaped(a), self.shaped(b)))
    }
}

/// Its shaped text's byte at byte `local` of a paragraph with these isolated pills.
pub(super) fn shaped(isolates: &[(u32, u32)], local: usize) -> usize {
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
pub(super) fn spans_in<'s>(spans: &'s [Span], a: usize, b: usize, isolates: &'s [(u32, u32)], disjoint: bool) -> impl Iterator<Item = Span> + 's {
    let window = span_window(spans, a, b, disjoint);
    window.iter().filter(move |s| (s.start as usize) < b && a < s.end as usize).map(move |s| Span {
        start: shaped(isolates, (s.start as usize).max(a) - a) as u32,
        end: shaped(isolates, (s.end as usize).min(b) - a) as u32,
        ..s.clone()
    })
}

/// `pills` inside content bytes `a..b`, each its label's shaped bytes.
pub(super) fn pills_in<'s>(pills: &'s [PillChip], a: usize, b: usize, isolates: &'s [(u32, u32)]) -> impl Iterator<Item = PillChip> + 's {
    pills.iter().filter(move |p| inside(p, a, b)).map(move |p| PillChip {
        start: (shaped(isolates, p.start as usize - a) + ISOLATE) as u32,
        end: (shaped(isolates, p.end as usize - a) - ISOLATE) as u32,
        ..p.clone()
    })
}

pub(super) fn inside(p: &PillChip, a: usize, b: usize) -> bool {
    a <= p.start as usize && p.end as usize <= b && p.start < p.end
}

/// `span_styles` meeting content bytes `a..b`, clipped to them and moved onto the shaped text.
pub(super) fn span_styles_in<'s>(styles: &'s [SpanStyle], a: usize, b: usize, isolates: &'s [(u32, u32)]) -> impl Iterator<Item = SpanStyle> + 's {
    styles.iter().filter(move |s| (s.start() as usize) < b && a < s.end() as usize && s.has_effect()).map(move |s| {
        let start = shaped(isolates, (s.start() as usize).max(a) - a) as u32;
        let end = shaped(isolates, (s.end() as usize).min(b) - a) as u32;
        s.with_range(start, end)
    })
}

/// `no_wrap_ranges` meeting content bytes `a..b`, clipped to them and moved onto the shaped text.
pub(super) fn no_wrap_ranges_in<'s>(ranges: &'s [(u32, u32)], a: usize, b: usize, isolates: &'s [(u32, u32)]) -> impl Iterator<Item = (u32, u32)> + 's {
    ranges.iter().filter(move |&&(s, e)| (s as usize) < b && a < e as usize && s < e).map(move |&(s, e)| {
        let start = shaped(isolates, (s as usize).max(a) - a) as u32;
        let end = shaped(isolates, (e as usize).min(b) - a) as u32;
        (start, end)
    })
}

/// `span_boxes` meeting content bytes `a..b`, clipped to them and moved onto the shaped text.
pub(super) fn span_boxes_in<'s>(span_boxes: &'s [SpanBoxRun], a: usize, b: usize, isolates: &'s [(u32, u32)]) -> impl Iterator<Item = SpanBoxRun> + 's {
    span_boxes.iter().filter(move |sb| (sb.start as usize) < b && a < sb.end as usize && sb.start < sb.end).map(move |sb| {
        let clip_start = (sb.start as usize) < a;
        let clip_end = (sb.end as usize) > b;
        let start = shaped(isolates, (sb.start as usize).max(a) - a) as u32;
        let end = shaped(isolates, (sb.end as usize).min(b) - a) as u32;
        let mut style = sb.style;
        if clip_start || clip_end {
            let pl = if clip_start { 0.0 } else { style.pad_left() };
            let pr = if clip_end { 0.0 } else { style.pad_right() };
            let c = style.corner_radii();
            style = style.pad_x(pl, pr).corners([
                if clip_start { 0.0 } else { c[0] },
                if clip_end { 0.0 } else { c[1] },
                if clip_end { 0.0 } else { c[2] },
                if clip_start { 0.0 } else { c[3] },
            ]);
        }
        SpanBoxRun { start, end, style }
    })
}

/// A run of paragraphs, columns, or a whole layout to draw.
pub struct Pieces<'a> {
    pub(super) whole: Option<Piece<'a>>,
    pub(super) paragraphs: std::iter::Enumerate<std::slice::Iter<'a, Paragraph>>,
    pub(super) columns: Option<(&'a crate::ColumnLayout, std::iter::Enumerate<std::slice::Iter<'a, crate::ColumnSlice>>)>,
    pub(super) disjoint_spans: bool,
    pub(super) nowrap_width: Option<f32>,
    pub(super) top: f32,
    pub(super) bottom: f32,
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
        (p.y <= self.bottom).then(|| Piece::of_paragraph(k, p, self.disjoint_spans, self.nowrap_width))
    }
}

/// A text's layout, borrowed: one paragraph's, multi-column slices of one layout, or a field's
/// paragraphs. Bytes are the text's content bytes; positions are device px from the text's top-left.
#[derive(Clone, Copy)]
pub enum TextFlow<'a> {
    Single(&'a Layout<Ink>),
    Columns(&'a crate::ColumnLayout),
    Paragraphs(&'a ParagraphLayout),
    Custom(&'a crate::CustomTextLayout),
}

pub(super) fn move_line_columns(
    cl: &crate::ColumnLayout,
    at: usize,
    side: parley::layout::Affinity,
    down: bool,
    goal: Option<f32>,
    strict: bool,
) -> Option<(usize, parley::layout::Affinity, f32)> {
    let total = cl.columns.last().map_or(0, |c| c.lines.end);
    if total == 0 {
        return None;
    }
    let (idx, _) = cursor::line_for_cursor(&cl.layout, at, side)?;
    let idx = idx.min(total - 1);
    let src_col = cl.column_for_line(idx)?;
    let cur = parley::editing::Cursor::from_byte_index(&cl.layout, at, side);
    let bb = cursor_geometry(&cur, &cl.layout, 0.0);
    let local_x = goal.map_or(bb.x0 as f32, |gx| gx - src_col.x);
    let next_idx = if down {
        if idx + 1 >= total {
            return None;
        }
        idx + 1
    } else if idx == 0 {
        return (!strict).then_some((0, parley::layout::Affinity::Downstream, src_col.x + local_x));
    } else {
        idx - 1
    };
    let dst_col = cl.column_for_line(next_idx)?;
    let m = *cl.layout.get(next_idx)?.metrics();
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
    /// (`parley::LineMetrics::baseline`), or `None` when the flow has no finite line metrics.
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
                let first = p.paragraphs.first()?;
                let base = if !first.is_shaped() || first.start == first.end {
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

/// Where a point lands in a text.
pub struct Hit {
    pub index: usize,
    /// Which side of `index` the press was on, where two runs meet.
    pub side: parley::layout::Affinity,
    /// The cluster before a caret that ends a line's text, when it's not the line break.
    pub before: Option<usize>,
}

/// A laid-out line, for paragraph block decorations.
pub struct BlockLine {
    pub top: f32,
    pub bottom: f32,
    pub baseline: f32,
    /// A paragraph ends with it.
    pub last: bool,
}

