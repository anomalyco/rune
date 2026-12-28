//! Caller-supplied inline boxes, style spans, and range highlights for Markdown blocks
//! ([`Markdown::on_inline_text`] and [`Markdown::on_inline_text_key`]).

use std::any::TypeId;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use rune::{Color, El, InlineBox, Span, TextHighlight, TextStyle};

use super::shortcuts::ShortcutHit;
use super::{AlertKind, Inline, Markdown, MarkdownStyle, Renderer, Style};

/// Zero-advance non-breaking placeholder replacing visually substituted token bytes so
/// `CaseSource` keeps a non-empty atomic span for Find highlight reads and partial drag
/// selections across the box (matching `shortcuts.rs`).
const PLACEHOLDER: &str = "\u{2060}";

/// The kind of Markdown block whose inline text is passed to [`Markdown::on_inline_text`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum InlineBlockKind {
    /// A paragraph (top-level, inside a list item, or inside a block quote).
    Paragraph,
    /// A heading (`1..=6`).
    Heading(u8),
    /// A GFM table header cell (`columnheader`).
    TableHeader,
    /// A GFM table body cell (`cell`).
    TableCell,
}

/// Context about the Markdown inline block passed to [`Markdown::on_inline_text`].
#[non_exhaustive]
pub struct InlineTextCtx<'a> {
    kind: InlineBlockKind,
    font: TextStyle,
    color: Color,
    style: &'a MarkdownStyle,
    text: &'a str,
    spans: &'a [(u32, u32, Style)],
    links: &'a [(usize, usize, String)],
    images: &'a [(u32, u32)],
    spans_disjoint: bool,
    images_disjoint: bool,
    list_depth: u32,
    quoted: bool,
    alert: Option<AlertKind>,
    streaming: bool,
    selectable: bool,
}

#[inline]
fn is_excluded_style(st: Style) -> bool {
    matches!(st, Style::Code | Style::CodePad | Style::Link | Style::Math)
}

impl<'a> InlineTextCtx<'a> {
    /// The kind of block being decorated.
    pub fn kind(&self) -> InlineBlockKind {
        self.kind
    }

    /// The resolved base font for this block (body, heading, or table header/body font).
    pub fn font(&self) -> TextStyle {
        self.font
    }

    /// The resolved base ink colour for this block (body, quote ink, heading, or table header).
    pub fn color(&self) -> Color {
        self.color
    }

    /// The [`MarkdownStyle`] active for this render.
    pub fn style(&self) -> &'a MarkdownStyle {
        self.style
    }

    /// Parsed Markdown inline style spans (`Code`, `CodePad`, `Strong`, `Em`, `Strike`, `Link`,
    /// `Math`) as `(start, end, Style)` byte ranges into `text`.
    pub fn spans(&self) -> &'a [(u32, u32, Style)] {
        self.spans
    }

    /// Resolved links in this block as `(start, end, destination)` byte ranges into `text`.
    pub fn links(&self) -> &'a [(usize, usize, String)] {
        self.links
    }

    /// Nesting depth of enclosing lists (`0` outside any list).
    pub fn list_depth(&self) -> u32 {
        self.list_depth
    }

    /// Whether this block sits inside a list item.
    pub fn in_list(&self) -> bool {
        self.list_depth > 0
    }

    /// Whether this block sits inside a block quote.
    pub fn in_quote(&self) -> bool {
        self.quoted
    }

    /// The [`AlertKind`] of the innermost enclosing block quote, or `None` outside an alert.
    ///
    /// Returns `None` in a plain block quote, including a plain block quote nested inside an
    /// alert; returns the inner alert's kind for an alert nested inside a plain block quote.
    pub fn alert(&self) -> Option<AlertKind> {
        self.alert
    }

    /// Whether [`Markdown::streaming`] is enabled on this render.
    pub fn streaming(&self) -> bool {
        self.streaming
    }

    /// Whether [`Markdown::selectable`] is enabled on this render.
    pub fn selectable(&self) -> bool {
        self.selectable
    }

    /// Heading level (`1..=6`) when [`Self::kind`] is [`InlineBlockKind::Heading`].
    pub fn heading_level(&self) -> Option<u8> {
        match self.kind {
            InlineBlockKind::Heading(level) => Some(level),
            _ => None,
        }
    }

    /// Sorted, non-overlapping UTF-8 byte ranges in `text` that lie outside inline code
    /// (`Style::Code` / `Style::CodePad`), links (`Style::Link` / `links`), inline math
    /// (`Style::Math`), and inline image alt text. Emphasis (`*…*`, `**…**`, `~~…~~`) does not
    /// split a run, matching [`Markdown::text_links`].
    pub fn plain_runs(&self) -> Vec<Range<usize>> {
        let len = self.text.len();
        if len == 0 {
            return Vec::new();
        }
        let mut excluded: Vec<(usize, usize)> = self
            .spans
            .iter()
            .filter(|(_, _, st)| is_excluded_style(*st))
            .map(|&(a, b, _)| (a as usize, b as usize))
            .chain(self.links.iter().map(|&(a, b, _)| (a, b)))
            .chain(self.images.iter().map(|&(a, b)| (a as usize, b as usize)))
            .collect();
        if excluded.is_empty() {
            return Vec::from([0..len]);
        }
        rune_core::sort::small_sort_unstable_by(&mut excluded, |a, b| a.0 < b.0);
        let mut out = Vec::new();
        let mut cursor = 0usize;
        for (ex_a, ex_b) in excluded {
            let ex_a = ex_a.min(len);
            let ex_b = ex_b.min(len);
            if cursor < ex_a && self.text.is_char_boundary(cursor) && self.text.is_char_boundary(ex_a) {
                out.push(cursor..ex_a);
            }
            cursor = cursor.max(ex_b);
        }
        if cursor < len && self.text.is_char_boundary(cursor) {
            out.push(cursor..len);
        }
        out
    }

    /// Returns `true` when `range` is a valid UTF-8 character-boundary range inside `text` that
    /// does not intersect inline code, links, inline math, or inline image alt text.
    ///
    /// For a zero-length point `at..at`, returns `true` when `at` is a valid char boundary not
    /// strictly inside an excluded span (so boundary offsets before/after code or at `text.len()`
    /// are allowed).
    pub fn is_plain(&self, range: Range<usize>) -> bool {
        if range.start > range.end
            || range.end > self.text.len()
            || !self.text.is_char_boundary(range.start)
            || !self.text.is_char_boundary(range.end)
            || super::links::links_overlap(self.links, range.start, range.end)
        {
            return false;
        }
        let img_hit = if self.images_disjoint {
            let i = self.images.partition_point(|&(a, _)| (a as usize) < range.end);
            i > 0 && range.start < self.images[i - 1].1 as usize
        } else {
            self.images.iter().any(|&(a, b)| (a as usize) < range.end && range.start < b as usize)
        };
        if img_hit { return false; }
        if !self.spans_disjoint {
            return !self.spans.iter().any(|&(a, b, st)| {
                is_excluded_style(st) && (a as usize) < range.end && range.start < b as usize
            });
        }
        let mut i = self.spans.partition_point(|&(a, _, _)| (a as usize) < range.end);
        while i > 0 {
            i -= 1;
            let (_, b, st) = self.spans[i];
            if range.start >= b as usize { break; }
            if is_excluded_style(st) { return false; }
        }
        true
    }
}

/// How an [`InlineBoxItem`] attaches to a Markdown block's rendered text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InlineBoxPlacement {
    /// Insert the box before UTF-8 byte offset `at` (`0..=text.len()`) without hiding any text.
    At(usize),
    /// Visually replace UTF-8 byte `range` with the box while preserving the authored text for
    /// layout coordinates, Find highlights, and (by default) selection and clipboard copy.
    Replace(Range<usize>),
}

/// An interactive or visual [`InlineBox`] element spliced into a Markdown text block by
/// [`Markdown::on_inline_text`].
pub struct InlineBoxItem {
    placement: InlineBoxPlacement,
    slot: InlineBox,
    child: El,
    copy_replaced: bool,
    a11y_exclude_replaced: bool,
    order: u32,
}

impl InlineBoxItem {
    /// Inserts `child` inside `slot` before UTF-8 byte offset `at` (`0..=text.len()`).
    pub fn at(at: usize, slot: InlineBox, child: El) -> Self {
        Self {
            placement: InlineBoxPlacement::At(at),
            slot,
            child,
            copy_replaced: true,
            a11y_exclude_replaced: false,
            order: 0,
        }
    }

    /// Visually replaces UTF-8 byte `range` with `child` inside `slot`.
    ///
    /// By default, the replaced authored bytes remain copyable and searchable (matching Markdown's
    /// shortcut keycaps). Call [`Self::copy_replaced`]`(false)` to omit the replaced token from
    /// clipboard copy, or [`Self::a11y_exclude_replaced`]`(true)` to exclude it from assistive
    /// technology text runs when `child` exposes its own accessible label/role.
    pub fn replace(range: Range<usize>, slot: InlineBox, child: El) -> Self {
        Self {
            placement: InlineBoxPlacement::Replace(range),
            slot,
            child,
            copy_replaced: true,
            a11y_exclude_replaced: false,
            order: 0,
        }
    }

    /// Controls whether the replaced byte range of [`Self::replace`] is included when copying
    /// selected text (`true` by default; ignored for [`Self::at`]).
    pub fn copy_replaced(mut self, copy: bool) -> Self {
        self.copy_replaced = copy;
        self
    }

    /// Controls whether the replaced byte range of [`Self::replace`] is excluded from assistive
    /// technology text runs (`false` by default; ignored for [`Self::at`]). Set `true` when
    /// `child` supplies its own accessible label so screen readers do not announce both.
    pub fn a11y_exclude_replaced(mut self, exclude: bool) -> Self {
        self.a11y_exclude_replaced = exclude;
        self
    }

    /// Where this box attaches in the block's text.
    pub fn placement(&self) -> &InlineBoxPlacement {
        &self.placement
    }

    /// The reserved [`InlineBox`] geometry and alignment for this item.
    pub fn slot(&self) -> InlineBox {
        self.slot
    }

    /// Whether replaced text stays included in clipboard copy.
    pub fn copies_replaced(&self) -> bool {
        self.copy_replaced
    }

    /// Whether replaced text is excluded from assistive technology text runs.
    pub fn excludes_replaced_from_a11y(&self) -> bool {
        self.a11y_exclude_replaced
    }

    fn anchor_offset(&self) -> usize {
        match &self.placement {
            InlineBoxPlacement::At(at) => *at,
            InlineBoxPlacement::Replace(r) => r.start,
        }
    }
}

/// Caller-supplied inline decorations spliced into a Markdown text block by
/// [`Markdown::on_inline_text`].
///
/// All byte offsets and ranges refer to the UTF-8 `text` slice passed to the hook. Out-of-bounds,
/// empty, or non-character-boundary offsets and ranges are safely ignored; overlapping
/// [`InlineBoxPlacement::Replace`] entries keep the earliest non-overlapping entry in start-byte
/// order.
#[derive(Default)]
pub struct InlineDecorations {
    spans: Vec<Span>,
    highlights: Vec<TextHighlight>,
    boxes: Vec<InlineBoxItem>,
}

impl InlineDecorations {
    /// Creates an empty decoration set (zero allocations).
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` when no spans, highlights, or inline boxes have been added.
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty() && self.highlights.is_empty() && self.boxes.is_empty()
    }

    /// Appends a styled [`Span`] over a UTF-8 byte range of the block's text.
    pub fn with_span(mut self, span: Span) -> Self {
        self.spans.push(span);
        self
    }

    /// Appends multiple [`Span`]s.
    pub fn with_spans(mut self, spans: impl IntoIterator<Item = Span>) -> Self {
        self.spans.extend(spans);
        self
    }

    /// Appends a paint-only [`TextHighlight`] over a UTF-8 byte range of the block's text.
    pub fn with_highlight(mut self, highlight: TextHighlight) -> Self {
        self.highlights.push(highlight);
        self
    }

    /// Appends multiple [`TextHighlight`]s.
    pub fn with_highlights(mut self, highlights: impl IntoIterator<Item = TextHighlight>) -> Self {
        self.highlights.extend(highlights);
        self
    }

    /// Appends an [`InlineBoxItem`].
    pub fn with_inline_box(mut self, item: InlineBoxItem) -> Self {
        self.boxes.push(item);
        self
    }

    /// Inserts `child` inside `slot` before UTF-8 byte offset `at` (`0..=text.len()`).
    pub fn with_box_at(mut self, at: usize, slot: InlineBox, child: El) -> Self {
        self.boxes.push(InlineBoxItem::at(at, slot, child));
        self
    }

    /// Visually replaces UTF-8 byte `range` with `child` inside `slot`.
    pub fn with_box_replacing(mut self, range: Range<usize>, slot: InlineBox, child: El) -> Self {
        self.boxes.push(InlineBoxItem::replace(range, slot, child));
        self
    }

    /// Pushes a styled [`Span`].
    pub fn push_span(&mut self, span: Span) -> &mut Self {
        self.spans.push(span);
        self
    }

    /// Pushes a paint-only [`TextHighlight`].
    pub fn push_highlight(&mut self, highlight: TextHighlight) -> &mut Self {
        self.highlights.push(highlight);
        self
    }

    /// Pushes an [`InlineBoxItem`].
    pub fn push_inline_box(&mut self, item: InlineBoxItem) -> &mut Self {
        self.boxes.push(item);
        self
    }

    /// Inserts `child` inside `slot` before UTF-8 byte offset `at` (`0..=text.len()`).
    pub fn push_box_at(&mut self, at: usize, slot: InlineBox, child: El) -> &mut Self {
        self.boxes.push(InlineBoxItem::at(at, slot, child));
        self
    }

    /// Visually replaces UTF-8 byte `range` with `child` inside `slot`.
    pub fn push_box_replacing(&mut self, range: Range<usize>, slot: InlineBox, child: El) -> &mut Self {
        self.boxes.push(InlineBoxItem::replace(range, slot, child));
        self
    }

    /// Spans added to this decoration set.
    pub fn spans(&self) -> &[Span] {
        &self.spans
    }

    /// Highlights added to this decoration set.
    pub fn highlights(&self) -> &[TextHighlight] {
        &self.highlights
    }

    /// Inline box items added to this decoration set.
    pub fn boxes(&self) -> &[InlineBoxItem] {
        &self.boxes
    }
}

type InlineTextFn = Rc<dyn Fn(&InlineTextCtx<'_>, &str) -> InlineDecorations>;

#[derive(Clone)]
pub(super) struct InlineTextWire {
    pub(super) run: InlineTextFn,
    pub(super) type_id: TypeId,
    pub(super) captures: bool,
}

impl InlineTextWire {
    /// Returns `Some((type_id, key))` when settled blocks, list items, table rows, and streaming
    /// chunks may stay memoised; `None` when a capturing closure has no explicit key.
    pub(super) fn memo_key(&self, key: Option<u64>) -> Option<(TypeId, Option<u64>)> {
        if !self.captures || key.is_some() {
            Some((self.type_id, key))
        } else {
            None
        }
    }
}

impl Markdown {
    /// Splices caller-supplied [`Span`]s, [`TextHighlight`]s, and interactive [`InlineBox`]
    /// elements (such as citation badges, mention chips, or status pills) into each rendered
    /// Markdown inline block (paragraphs, headings, list items, block quotes, and GFM table
    /// cells) without replacing Markdown's block layout, bidi isolation, selection/copy, or
    /// streaming block keys.
    ///
    /// Called with an [`InlineTextCtx`] describing the block and the block's rendered UTF-8
    /// `text`. Use [`InlineTextCtx::plain_runs`] or [`InlineTextCtx::is_plain`] to scan prose
    /// outside inline code, links, math, and inline images. Inline box widths are also measured
    /// for GFM table column sizing.
    ///
    /// When unset (the default), zero extra work is performed and output is identical.
    ///
    /// Non-capturing closures keep settled blocks and streaming chunks memoised automatically.
    /// For capturing closures while [`Self::streaming`] is active, pair with
    /// [`Self::on_inline_text_key`] so settled blocks, table rows, and 32-block chunks stay
    /// memoised across streaming tokens and rebuild only when the key changes.
    ///
    /// ```
    /// # use rune::{Color, InlineAlign, InlineBox, TextHighlight, TextStyle, row, text};
    /// # use rune_kit_core::{InlineBoxItem, InlineDecorations, Kit, Markdown};
    /// # let kit = Kit::neutral(true);
    /// # let pill_bg = Color::WHITE.alpha(0.14);
    /// # let hl_bg = Color::WHITE.alpha(0.18);
    /// let _view = Markdown::new("Verified claim [1] in prose.")
    ///     .on_inline_text(move |ctx, content| {
    ///         let mut out = InlineDecorations::new();
    ///         for run in ctx.plain_runs() {
    ///             for (off, m) in content[run.clone()].match_indices("[1]") {
    ///                 let range = run.start + off..run.start + off + m.len();
    ///                 let slot = InlineBox::new(22.0, 16.0).align(InlineAlign::TextCenter);
    ///                 let pill = row()
    ///                     .key("cite-1")
    ///                     .center()
    ///                     .radius(8.0)
    ///                     .fill(pill_bg)
    ///                     .child(text("1").font(TextStyle::new(11.0, 600.0)));
    ///                 out.push_inline_box(InlineBoxItem::replace(range, slot, pill));
    ///             }
    ///             if let Some(off) = content[run.clone()].find("Verified claim") {
    ///                 let range = run.start + off..run.start + off + "Verified claim".len();
    ///                 out.push_highlight(TextHighlight::new(range, hl_bg));
    ///             }
    ///         }
    ///         out
    ///     })
    ///     .build(&kit);
    /// ```
    pub fn on_inline_text<F>(mut self, f: F) -> Self
    where
        F: Fn(&InlineTextCtx<'_>, &str) -> InlineDecorations + 'static,
    {
        let type_id = TypeId::of::<F>();
        let captures = std::mem::size_of::<F>() != 0;
        self.inline_text = Some(InlineTextWire { run: Rc::new(f), type_id, captures });
        self
    }

    /// Cache key for [`Self::on_inline_text`]: pass everything a capturing closure depends on
    /// (such as hovered/selected citation state, entity table revision, or badge palette) so
    /// settled blocks, list items, table rows, and 32-block streaming chunks stay memoised
    /// across streaming tokens and invalidate only when the key changes.
    pub fn on_inline_text_key(mut self, key: impl Hash) -> Self {
        self.inline_text_key = Some(crate::syntax::hash_of(key));
        self
    }
}

pub(in crate::markdown) struct ResolvedInlineDecorations {
    pub(in crate::markdown) spans: Vec<Span>,
    pub(in crate::markdown) highlights: Vec<TextHighlight>,
    pub(in crate::markdown) boxes: Vec<InlineBoxItem>,
}

fn valid_nonempty_range(text: &str, start: usize, end: usize) -> bool {
    start < end && end <= text.len() && text.is_char_boundary(start) && text.is_char_boundary(end)
}

fn resolve_decorations(
    raw: InlineDecorations,
    text: &str,
    shortcuts: &[ShortcutHit],
) -> Option<ResolvedInlineDecorations> {
    if raw.is_empty() {
        return None;
    }
    let spans: Vec<Span> = raw
        .spans
        .into_iter()
        .filter(|sp| valid_nonempty_range(text, sp.start as usize, sp.end as usize))
        .collect();
    let highlights: Vec<TextHighlight> = raw
        .highlights
        .into_iter()
        .filter(|th| valid_nonempty_range(text, th.start as usize, th.end as usize))
        .collect();

    let shortcuts_sorted = !raw.boxes.is_empty()
        && shortcuts.iter().all(|h| { let r = h.full_range(); r.start <= r.end })
        && shortcuts.windows(2).all(|w| w[0].full_range().end <= w[1].full_range().start);
    let hits_shortcut = |start: usize, end: usize| {
        if shortcuts.is_empty() { return false; }
        if shortcuts_sorted {
            let i = shortcuts.partition_point(|h| h.full_range().end <= start);
            shortcuts.get(i).is_some_and(|h| h.full_range().start < end)
        } else {
            shortcuts.iter().any(|h| { let full = h.full_range(); full.start < end && start < full.end })
        }
    };

    let mut replaces = Vec::new();
    let mut inserts = Vec::new();
    for (idx, mut item) in raw.boxes.into_iter().enumerate() {
        item.order = idx as u32;
        match &item.placement {
            InlineBoxPlacement::Replace(r) => {
                if valid_nonempty_range(text, r.start, r.end) && !hits_shortcut(r.start, r.end) {
                    replaces.push(item);
                }
            }
            InlineBoxPlacement::At(at) => {
                let at = *at;
                if at <= text.len() && text.is_char_boundary(at) && !hits_shortcut(at, at) {
                    inserts.push(item);
                }
            }
        }
    }

    rune_core::sort::small_sort_unstable_by(&mut replaces, |a, b| (a.anchor_offset(), a.order) < (b.anchor_offset(), b.order));
    let mut boxes: Vec<InlineBoxItem> = Vec::with_capacity(replaces.len());
    let mut last_end = 0usize;
    for item in replaces {
        let InlineBoxPlacement::Replace(r) = &item.placement else { continue };
        if r.start < last_end { continue; }
        last_end = r.end;
        boxes.push(item);
    }

    let replace_count = boxes.len();
    for item in inserts {
        let InlineBoxPlacement::At(at) = item.placement else { continue };
        let i = boxes[..replace_count]
            .partition_point(|b| matches!(&b.placement, InlineBoxPlacement::Replace(r) if r.end <= at));
        if i < replace_count && boxes[i].anchor_offset() < at { continue; }
        boxes.push(item);
    }
    rune_core::sort::small_sort_unstable_by(&mut boxes, |a, b| {
        (a.anchor_offset(), matches!(a.placement, InlineBoxPlacement::At(_)), a.order)
            < (b.anchor_offset(), matches!(b.placement, InlineBoxPlacement::At(_)), b.order)
    });

    if spans.is_empty() && highlights.is_empty() && boxes.is_empty() {
        return None;
    }
    Some(ResolvedInlineDecorations { spans, highlights, boxes })
}

impl Renderer<'_> {
    /// Whether settled blocks, list items, table rows, and streaming chunks may stay memoised
    /// under the active [`Markdown::on_inline_text`] configuration.
    pub(in crate::markdown) fn can_memo_inline_text(&self) -> bool {
        self.inline_text
            .as_ref()
            .is_none_or(|w| w.memo_key(self.inline_text_key).is_some())
    }

    /// Hashes [`Markdown::on_inline_text`] identity and explicit key into a memo digest.
    pub(in crate::markdown) fn hash_inline_text_meta(&self, h: &mut impl Hasher) {
        match &self.inline_text {
            None => 0u8.hash(h),
            Some(w) => (1u8, w.type_id, self.inline_text_key).hash(h),
        }
    }

    /// Evaluates [`Markdown::on_inline_text`] for one rendered inline block and validates its
    /// returned spans, highlights, and inline boxes. Returns `None` immediately when unset.
    pub(in crate::markdown) fn inline_decorations(
        &self,
        kind: InlineBlockKind,
        resolved: &Inline,
        images: &[(u32, u32)],
        shortcuts: &[ShortcutHit],
        font: TextStyle,
        color: Color,
    ) -> Option<ResolvedInlineDecorations> {
        let wire = self.inline_text.as_ref()?;
        let flow = self.flow.get();
        let spans_disjoint = resolved.spans.iter().all(|&(a, b, _)| a <= b)
            && resolved.spans.windows(2).all(|w| w[0].1 <= w[1].0);
        let images_disjoint = images.iter().all(|&(a, b)| a <= b)
            && images.windows(2).all(|w| w[0].1 <= w[1].0);
        let ctx = InlineTextCtx {
            kind,
            font,
            color,
            style: self.s,
            text: &resolved.text,
            spans: &resolved.spans,
            links: &resolved.links,
            images,
            spans_disjoint,
            images_disjoint,
            list_depth: flow.lists,
            quoted: flow.quoted,
            alert: flow.alert,
            streaming: self.streaming,
            selectable: self.selectable,
        };
        let raw = (wire.run)(&ctx, &resolved.text);
        resolve_decorations(raw, &resolved.text, shortcuts)
    }

    /// Attaches validated [`InlineBoxItem`] entries onto `e` (preserving any earlier shortcut
    /// replacements and conceals by appending via [`El::replace_range`]).
    pub(in crate::markdown) fn with_inline_decorations(
        &self,
        mut e: El,
        decor: Option<ResolvedInlineDecorations>,
    ) -> El {
        let Some(decor) = decor else {
            return e;
        };
        for item in decor.boxes {
            match item.placement {
                InlineBoxPlacement::At(at) => {
                    e = e.inline(at, item.slot, item.child);
                }
                InlineBoxPlacement::Replace(range) => {
                    e = e.inline(range.start, item.slot, item.child);
                    e = e.replace_range(range.clone(), PLACEHOLDER);
                    if !item.copy_replaced && self.selectable {
                        e = e.uncopied(range.clone());
                    }
                    if item.a11y_exclude_replaced {
                        e = e.a11y_exclude(range);
                    }
                }
            }
        }
        e
    }

    /// Adjusts table cell `(min, max)` content widths for inline boxes returned by
    /// [`Markdown::on_inline_text`].
    pub(in crate::markdown) fn inline_decorations_content_widths(
        &self,
        resolved: &Inline,
        spans: &[Span],
        decor: Option<&ResolvedInlineDecorations>,
        font: TextStyle,
        (min, max): (f32, f32),
    ) -> (f32, f32) {
        let Some(decor) = decor.filter(|d| !d.boxes.is_empty()) else {
            return (min, max);
        };
        let mut max = max;
        let mut widest = 0.0f32;
        for item in &decor.boxes {
            let box_w = item.slot.width();
            match &item.placement {
                InlineBoxPlacement::At(_) => {
                    max += box_w;
                }
                InlineBoxPlacement::Replace(range) => {
                    let text_w = resolved.text.get(range.clone()).map_or(0.0, |t| {
                        let (rs, re) = (range.start as u32, range.end as u32);
                        let sub: Vec<Span> = spans
                            .iter()
                            .filter(|sp| sp.start < re && rs < sp.end)
                            .map(|sp| Span {
                                start: sp.start.max(rs) - rs,
                                end: sp.end.min(re) - rs,
                                ..sp.clone()
                            })
                            .collect();
                        let w = rune::text::measure(t, &sub, font, None).0;
                        if w.is_finite() { w.max(0.0) } else { 0.0 }
                    });
                    max += box_w - text_w;
                }
            }
            widest = widest.max(box_w);
        }
        let max = max.max(widest);
        (min.min(max).max(widest), max)
    }
}

#[cfg(test)]
#[path = "inline_text_tests.rs"]
mod tests;