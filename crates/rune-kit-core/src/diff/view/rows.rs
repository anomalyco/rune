//! Unified and split diff line row builders, line-number cells, comment `+`, and code cells.

use rune::{Color, Cursor, TextHighlight, icon, rich, text};

use super::marks::{RowHighlights, clamp_char_range};
use super::spans::{LineSurface, layer, tabbed, with_code_spans_scratch};
use super::*;
use crate::tokens::legible::opaque_over;

/// Maximum post-expansion UTF-8 byte length shaped for a single diff line (excluding the trailing
/// ellipsis `…`). Keeps multi-megabyte minified or heavily tabbed lines bounded in both
/// [`View::code`] and unwrapped width measurement while preserving 100% of raw line text in
/// [`DiffState`] for copy, selection, search, and editing.
pub(crate) const MAX_SHAPED_LINE_BYTES: usize = 4096;

/// Truncates `text` to at most [`MAX_SHAPED_LINE_BYTES`] on a clean UTF-8 character boundary.
/// Returns `(prefix, truncated)`.
#[inline]
pub(super) fn truncate_shaped_line(text: &str) -> (&str, bool) {
    if text.len() <= MAX_SHAPED_LINE_BYTES {
        return (text, false);
    }
    let end = text.floor_char_boundary(MAX_SHAPED_LINE_BYTES);
    (&text[..end], true)
}

/// Prepares an unwrapped diff line for Parley shaping/measurement: expands tabs to four-column
/// stops, enforces [`MAX_SHAPED_LINE_BYTES`] after expansion on a UTF-8 character boundary, and
/// appends `…` when truncated. Shared by unwrapped width measurement (`diff/state/measure.rs`) so
/// horizontal scroll ranges match `View::code` without shaping multi-megabyte lines.
pub(crate) fn shaped_unwrapped_line(line: &str) -> Cow<'_, str> {
    if line.len() <= MAX_SHAPED_LINE_BYTES && !line.contains('\t') {
        return Cow::Borrowed(line);
    }
    let (raw_prefix, mut truncated) = truncate_shaped_line(line);
    let expanded = super::spans::expand_tabs(raw_prefix);
    if !truncated && expanded.len() <= MAX_SHAPED_LINE_BYTES {
        return expanded;
    }
    let mut shown = expanded.into_owned();
    if shown.len() > MAX_SHAPED_LINE_BYTES {
        let cut = shown.floor_char_boundary(MAX_SHAPED_LINE_BYTES);
        shown.truncate(cut);
        truncated = true;
    }
    if truncated {
        shown.push('…');
    }
    Cow::Owned(shown)
}

pub(super) fn code_spans<'a>(
    l: &Look,
    st: &DiffState,
    f: usize,
    c: &Cell<'a>,
    src: Side,
    n: u32,
    highlights: Vec<TextHighlight>,
    row_fill: Color,
) -> (Color, Cow<'a, str>, Vec<rune::Span>, Vec<TextHighlight>, Vec<Range<usize>>) {
    let (display_raw, mut truncated) = truncate_shaped_line(c.text);
    let word = l.tints(c.kind).map(|t| t.word);
    let surface = LineSurface {
        line_fill: row_fill,
        base_ink: l.text,
        word_fill: word,
        contrast_floor: l.text_floor,
    };
    let (line_ink, spans) = with_code_spans_scratch(|scratch| {
        st.highlights_for_into(f, src, n, c.text, &mut scratch.highlights);
        scratch.syntax.clear();
        scratch.syntax.reserve(scratch.highlights.len());
        for (r, p) in &scratch.highlights {
            if let Some(r) = clamp_char_range(display_raw, r.clone()) {
                scratch.syntax.push((r, l.syntax.paint(*p)));
            }
        }
        scratch.words.clear();
        if word.is_some() {
            scratch.words.reserve(c.changes.len());
            for r in c.changes {
                if let Some(r) = clamp_char_range(display_raw, r.clone()) {
                    scratch.words.push(r);
                }
            }
        }
        layer(display_raw.len(), &scratch.syntax, &scratch.words, surface)
    });
    let (mut shown, mut spans, mut highlights, mut pads) = tabbed(display_raw, spans, highlights, st.wraps());
    if shown.len() > MAX_SHAPED_LINE_BYTES {
        let cut = shown.floor_char_boundary(MAX_SHAPED_LINE_BYTES);
        match &mut shown {
            Cow::Borrowed(s) => *s = &s[..cut],
            Cow::Owned(s) => s.truncate(cut),
        }
        truncated = true;
        let cut_u32 = cut as u32;
        spans.retain_mut(|sp| {
            if sp.start >= cut_u32 {
                return false;
            }
            sp.end = sp.end.min(cut_u32);
            sp.start < sp.end
        });
        highlights = highlights
            .into_iter()
            .filter_map(|h| {
                let r = h.range();
                if r.start >= cut {
                    return None;
                }
                let end = r.end.min(cut);
                (r.start < end).then(|| h.with_range(r.start..end))
            })
            .collect();
        pads.retain_mut(|p| {
            if p.start >= cut {
                return false;
            }
            p.end = p.end.min(cut);
            p.start < p.end
        });
    }
    if truncated {
        let ellipsis_start = shown.len();
        shown.to_mut().push('…');
        let mut sp = rune::Span::new(ellipsis_start, shown.len());
        sp.color = Some(l.muted);
        spans.push(sp);
        pads.push(ellipsis_start..shown.len());
    }
    (line_ink, shown, spans, highlights, pads)
}

impl View {
    pub(super) fn unified(&self, st: &DiffState, i: usize, f: usize, c: Cell<'_>, hl: Vec<TextHighlight>, mk: bool) -> El {
        let l = &self.look;
        let selected = st.row_selected(i, None);
        let lit = selected || mk;
        let is_cursor = st.row_cursor(i).is_some();
        let tints = l.tints(c.kind);
        let bg = Color { a: 1.0, ..l.bg };
        let base_fill = opaque_over(if lit { l.selected } else { tints.map_or(l.bg, |t| t.line) }, bg);
        let fill = if is_cursor { crate::over(l.hover, base_fill) } else { base_fill };
        let base_gutter = opaque_over(l.gutter_fill(c.kind, lit), bg);
        let gutter_fill = if is_cursor { crate::over(l.hover, base_gutter) } else { base_gutter };
        let digits = st.digits(f);
        let copy = st.selects_both_sides()
            || match c.kind {
                LineKind::Context => true,
                LineKind::Added => st.copy_side() == Side::New,
                LineKind::Removed => st.copy_side() == Side::Old,
            };
        let hover_side = if c.kind == LineKind::Removed { Side::Old } else { Side::New };
        // The marker, numbers and "+" hold to the viewport's left edge while the code scrolls
        // sideways under them, on the gutter's own opaque fill.
        let mut gutter = row()
            .key("gutter")
            .self_stretch()
            .items_stretch()
            .fill(gutter_fill)
            .child(self.bar(c.kind, mk));
        if self.line_numbers == DiffNumbers::Both {
            gutter = gutter.child(self.number(st, i, f, c.old, Side::Old, c.kind, lit, is_cursor, digits).key("no"));
        }
        gutter = gutter.child(self.number(st, i, f, c.new, Side::New, c.kind, lit, is_cursor, digits).key("nn"));
        if let Some(at) = self.unified_comment_target(f, c) {
            gutter = gutter.child(self.plus(f, at, is_cursor).absolute(self.gutter_w(st, f) - 10.0, l.plus_y()));
        }
        if !st.wraps() {
            gutter = gutter.sticky_left(0.0);
        }
        let mut inner = row()
            .w_full()
            .min_h(l.line_h())
            .items_start()
            .fill(fill)
            .hover(l.hover)
            .hover_group()
            .role("listitem")
            .focus_selected(selected);
        if self.a11y_line_labels {
            inner = inner.label(self.cell_label(&c));
        }
        let mut line = l.apply_hover_motion(
            inner
                .child(gutter)
                .child(self.code_or_field(st, f, &c, copy, hover_side, st.keys[i], hl, fill).key("code")),
        );
        if is_cursor {
            line = line.outline(1.0, -1.0, l.focus);
        }
        line
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn split<'a>(
        &self,
        st: &'a DiffState,
        i: usize,
        f: usize,
        old: Option<Cell<'a>>,
        new: Option<Cell<'a>>,
        highlights: RowHighlights,
        marked: (bool, bool),
    ) -> El {
        let digits = st.digits(f);
        let single = st.single_column(f);
        let half = |side: Side, c: Option<Cell<'a>>, side_hl: Vec<TextHighlight>, side_marked: bool| -> El {
            let l = &self.look;
            let key = if side == Side::Old { "old" } else { "new" };
            let mut h = row().key(key).grow(1.0).min_w(0.0).min_h(l.line_h()).items_start().self_stretch();
            let Some(c) = c else {
                return h.fill(l.empty_bg);
            };
            // An unchanged line shows on both sides as context.
            let kind = c.kind;
            let (selected, lit) = (st.row_selected(i, Some(side)), st.row_selected(i, Some(side)) || side_marked);
            let is_cursor = st.row_cursor(i) == Some(side);
            let bg = Color { a: 1.0, ..l.bg };
            let base_fill = opaque_over(if lit { l.selected } else { l.tints(kind).map_or(l.bg, |t| t.line) }, bg);
            let fill = if is_cursor { crate::over(l.hover, base_fill) } else { base_fill };
            let n = if side == Side::Old { c.old } else { c.new };
            let mut cell = c;
            if kind == LineKind::Context
                && let Some(line) = n
            {
                cell.text = st.side_line(f, side, line).unwrap_or(c.text);
            }
            let copy = st.copy_side() == side;
            h = l.apply_hover_motion(h.fill(fill).hover(l.hover).hover_group())
                .role("listitem")
                .focus_selected(selected);
            if self.a11y_line_labels {
                let number = n.unwrap_or_else(|| cell.source().1);
                h = h.label(self.label(DiffLabel::Line { kind: cell.kind, number, text: cell.text }));
            }
            h = h
                .child(self.bar(kind, side_marked))
                .child(self.number(st, i, f, n, side, kind, lit, is_cursor, digits).key("n"))
                .child(self.code_or_field(st, f, &cell, copy, side, st.keys[i], side_hl, fill).key("code"));
            if let Some(at) = n.map(|n| LineRef::new(side, n)).filter(|&at| self.bind.can_comment(f, at)) {
                h = h.child(self.plus(f, at, is_cursor).absolute(BAR + l.number_w(digits) - 10.0, l.plus_y()));
            }
            if is_cursor {
                h = h.outline(1.0, -1.0, l.focus);
            }
            h
        };
        let mut line = row().w_full().min_h(self.look.line_h()).items_stretch();
        if let Some(w) = self.view_w(st, false) {
            line = line.w(w).sticky_left(0.0);
        }
        // An added or deleted file has one side: it takes the whole width, as one column.
        match single {
            Some(Side::Old) => line.child(half(Side::Old, old, highlights.old, marked.0)),
            Some(Side::New) => line.child(half(Side::New, new, highlights.new, marked.1)),
            None => {
                let divider = col().key("divider").w(1.0).self_stretch().fill(self.look.border);
                let (o, n) = (half(Side::Old, old, highlights.old, marked.0), half(Side::New, new, highlights.new, marked.1));
                line.child(o).child(divider).child(n)
            }
        }
    }

    fn bar(&self, kind: LineKind, marked: bool) -> El {
        let b = col().key("bar").w(BAR).self_stretch().a11y_hidden();
        match self.look.tints(kind) {
            Some(t) => b.fill(t.bar),
            None if marked => b.fill(self.look.accent),
            None => b,
        }
    }

    /// A line-number cell: pressing it selects the line, shift-pressing extends the selection
    /// to it, and dragging down the numbers selects the lines passed.
    #[allow(clippy::too_many_arguments)]
    fn number(&self, st: &DiffState, i: usize, f: usize, n: Option<u32>, side: Side, kind: LineKind, selected: bool, cursor: bool, digits: u32) -> El {
        let l = &self.look;
        let unified = st.mode() == DiffMode::Unified;
        let mut c = row().w(l.number_w(digits)).min_h(l.line_h()).self_stretch().px(8.0).justify_end().items_start().a11y_hidden();
        if !unified {
            let base = opaque_over(l.gutter_fill(kind, selected), Color { a: 1.0, ..l.bg });
            c = c.fill(if cursor { crate::over(l.hover, base) } else { base });
        }
        if let Some(n) = n {
            let color = if selected { l.text } else { l.tints(kind).map_or(l.faint, |t| t.number) };
            c = c.child(text(format_args!("{n}")).font(l.font).color(color));
        }
        let at = n.map(|n| LineRef::new(side, n)).or_else(|| {
            let other = if side == Side::Old { Side::New } else { Side::Old };
            unified.then(|| st.row_line(st.rows[i], other).map(|n| LineRef::new(other, n))).flatten()
        });
        if !self.select_by_numbers { return c; }
        let Some(at) = at else { return c };
        self.bind.bind_number_drag(c.cursor(Cursor::Pointer), GutterDrag { file: f, at, side, unified, row_at: i as u32 })
    }

    /// The "+" that appears by the numbers of the hovered or cursor line.
    fn plus(&self, f: usize, at: LineRef, visible: bool) -> El {
        let l = &self.look;
        let mut button = row()
            .key("plus")
            .size(l.glyph(16.0), l.glyph(16.0))
            .center()
            .radius(4.0)
            .fill(l.accent)
            .cursor(Cursor::Pointer)
            .child(icon(&PLUS, l.glyph(12.0)).color(l.on_accent));
        if visible {
            button = button.role("button").label(self.label(DiffLabel::CommentLine));
        } else {
            button = button.group_opacity(0.0, 1.0).a11y_hidden();
        }
        self.bind.bind_plus(button, f, at)
    }

    /// The code of a line: syntax colours under word changes, tabs padded to four columns.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn code(
        &self,
        st: &DiffState,
        f: usize,
        c: &Cell<'_>,
        select: CodeSelect,
        side: Side,
        row_key: CompactDiffKey,
        highlights: Vec<TextHighlight>,
        row_fill: Color,
    ) -> El {
        let l = &self.look;
        let (src, n) = match (side, c.old, c.new) {
            (Side::Old, Some(n), _) => (Side::Old, n),
            (Side::New, _, Some(n)) => (Side::New, n),
            _ => c.source(),
        };
        let (line_ink, shown, spans, highlights, pads) = code_spans(l, st, f, c, src, n, highlights, row_fill);
        let first_a11y = (self.a11y_line_labels && c.kind != LineKind::Context).then(|| {
            let start = (0..shown.len()).find(|&b| shown.is_char_boundary(b) && !pads.iter().any(|r| r.contains(&b)))?;
            let ch = shown[start..].chars().next()?;
            Some((start..start + ch.len_utf8(), ch))
        }).flatten();
        let split_unwrapped = !st.wraps() && st.mode() == DiffMode::Split;
        let mut t = rich(shown, spans).font(l.font).color(line_ink).key("text");
        if let Some((range, ch)) = first_a11y {
            let mut prefix = self.label(DiffLabel::Line { kind: c.kind, number: n, text: "" });
            prefix.push(ch);
            t = t.a11y_replace(range, prefix);
        }
        if !highlights.is_empty() {
            t = t.text_highlights(highlights);
        }
        t = if st.wraps() {
            let t = t.w_full().wrap_anywhere().word_break(self.word_break);
            match self.wrap_indent {
                Some(extra) => t.hanging_indent_leading_whitespace(extra),
                None => t,
            }
        } else {
            t.nowrap()
        };
        if split_unwrapped {
            t = t.live_offset(st.split_scroll_x());
        }
        if select != CodeSelect::Off {
            t = t.selectable(true).trailing_space_on_double_click(self.trailing_space_on_double_click).selection_color(l.selection);
            t = pads.into_iter().fold(t, |t, r| t.uncopied(r));
        }
        let mut box_el = col().grow(1.0).min_w(0.0).pl(CODE_PAD.0).pr(CODE_PAD.1);
        if select == CodeSelect::Isolated {
            // Keep the inactive side out of the outer `rows` selection group while still letting
            // a press on it start a new selection immediately without losing the current one on hover.
            box_el = box_el.selection_group(true);
        }
        if split_unwrapped {
            box_el = box_el.items_start().clip_soft(0.0);
        }
        if self.touch_select_code {
            box_el = self.bind.bind_code_tap(box_el, f, LineRef::new(src, n));
        }
        let switch_on_press = select != CodeSelect::Off && !st.selects_both_sides() && side != st.copy_side();
        let mut code = self.bind.bind_code_hover(box_el.child(t), side, row_key, switch_on_press);
        if c.no_newline {
            let mut eof = text(self.label(DiffLabel::NoNewlineAtEndOfFile)).font(l.small).color(l.muted).opacity(0.6).key("eof").pb(2.0);
            if split_unwrapped {
                eof = eof.nowrap().live_offset(st.split_scroll_x());
            }
            code = code.child(eof);
        }
        code
    }

    pub(super) fn gutter_w(&self, st: &DiffState, f: usize) -> f32 {
        let n = self.look.number_w(st.digits(f));
        BAR + if st.mode() == DiffMode::Unified && self.line_numbers == DiffNumbers::Both { 2.0 * n } else { n }
    }
}

/// How a rendered code cell participates in read-only text selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CodeSelect {
    /// Selectable inside the diff's shared `rows` selection group.
    Active,
    /// Selectable inside its own nested selection group so drags on the active side skip it,
    /// while pressing it directly starts a selection that switches the active side.
    Isolated,
    /// Not selectable (used when clicking a line places the inline-edit caret).
    Off,
}

/// Which line-number columns [`DiffView`] draws in [`DiffMode::Unified`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DiffNumbers {
    /// Both the old and new line-number columns (the default).
    #[default]
    Both,
    /// Only the new line-number column. Removed lines draw an empty cell that still selects the
    /// removed line when pressed.
    New,
}

impl<S: 'static> DiffView<S> {
    /// Indents wrapped continuation lines to each line's own leading whitespace (after tab
    /// expansion) plus `chars` extra columns (clamped to `u8::MAX`), with the total indent clamped
    /// to half the line width. Off by default.
    pub fn wrap_indent(mut self, chars: usize) -> Self {
        self.wrap_indent = Some(chars.min(usize::from(u8::MAX)) as u8);
        self
    }

    /// Sets the word-breaking mode for wrapped diff lines (default [`WordBreak::Normal`]),
    /// forwarded to [`El::word_break`].
    pub fn word_break(mut self, mode: WordBreak) -> Self {
        self.word_break = mode;
        self
    }

    /// Which line-number columns to draw in [`DiffMode::Unified`] ([`DiffNumbers::Both`] by
    /// default). Has no effect in [`DiffMode::Split`].
    pub fn line_numbers(mut self, numbers: DiffNumbers) -> Self {
        self.line_numbers = numbers;
        self
    }

    /// Exact annotation gutter width in points (`BAR + 2 * number_w` unified with
    /// [`DiffNumbers::Both`], `BAR + number_w` in split mode or with [`DiffNumbers::New`]).
    pub fn annotation_gutter_w(&self, st: &DiffState, file: usize) -> f32 {
        let adv = self
            .look
            .resolved_code_font()
            .map_or_else(|| st.resolved_mono_advance(), crate::diff::state::mono_advance);
        let n = (st.digits(file) as f32 * adv + 16.0).ceil();
        BAR + if st.mode() == DiffMode::Unified && self.line_numbers == DiffNumbers::Both { 2.0 * n } else { n }
    }
    /// Clamps and sticks a full-width annotation to the viewport when unwrapped (`!st.wrap()`).
    pub fn sticky_annotation(st: &DiffState, el: El) -> El {
        let w = st.view_width();
        if w > 0.0 && !st.wrap() { el.w(w).sticky_left(0.0) } else { el }
    }
}

#[cfg(test)]
#[path = "rows_tests.rs"]
mod tests;
