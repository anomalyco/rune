//! Editing in place ([`DiffState::start_edit`]): the line the caret is on drawn as a text field
//! (wrapping when [`DiffState::wrap`] is on) over its text with syntax colours and word-change
//! highlights, its keys and pastes, and presses on other new-side lines that move the caret there.

use std::ops::Range;
use std::rc::Rc;

use rune::{
    ClipboardContent, Color, Drag, El, Key, KeyEvent, Phase, TextHighlight, TextStyle, Tx, col,
    edit_access_opt, text_input,
};

use super::marks::clamp_char_range;
use super::rows::{CodeSelect, MAX_SHAPED_LINE_BYTES, truncate_shaped_line};
use super::spans::{LineSurface, layer, raw_byte_from_tabbed, tabbed};
use super::{CODE_PAD, Cell, DiffHandlers, DiffView, Look, View};
use crate::diff::edit::Keyed;
use crate::diff::state::{CompactDiffKey, DiffState};
use crate::diff::{DiffMode, LineKind, LineRef, Side};

/// What happened to the file being edited in place (see [`DiffView::on_edit`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiffEdit {
    /// A press put the caret in this file, which was not being edited: [`DiffState::edit_text`]
    /// holds its text before any change.
    Started,
    /// The file's new-side text changed: [`DiffState::edit_text`] holds the updated text and the
    /// diff has already been recomputed.
    Changed,
    /// A press is moving the caret to another file. During this callback [`DiffState::edit_text`]
    /// still holds this file's text so the app can flush or save it.
    Left,
    /// Escape was pressed in the inline field. Without a [`DiffView::on_edit`] handler, editing
    /// stops automatically via [`DiffState::stop_edit`]; with one, the app decides whether to
    /// call [`DiffState::stop_edit`], [`DiffState::cancel_edit`], or stay in edit mode.
    Escape,
}

pub(super) type EditFn<S> = Rc<dyn Fn(&mut S, usize, DiffEdit, &mut Tx)>;

impl<S: 'static> DiffView<S> {
    /// Called as a file edited in place ([`DiffState::start_edit`]) changes, with the file index
    /// in [`DiffState::files`] and the [`DiffEdit`] event.
    ///
    /// Does not enable editing by itself: call [`DiffState::start_edit`] to enter edit mode.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, diff::{DiffEdit, DiffState, DiffView}};
    /// # struct App { diff: DiffState }
    /// # impl App { fn save(&mut self, _: usize, _: String) {} }
    /// # let s = &App { diff: DiffState::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
    ///     .on_edit(|s: &mut App, file, ev, _| match ev {
    ///         DiffEdit::Changed | DiffEdit::Left => {
    ///             if let Some(text) = s.diff.edit_text() {
    ///                 s.save(file, text);
    ///             }
    ///         }
    ///         DiffEdit::Escape => s.diff.stop_edit(),
    ///         _ => {}
    ///     })
    ///     .build(s, &k)
    /// # ;
    /// ```
    pub fn on_edit(mut self, f: impl Fn(&mut S, usize, DiffEdit, &mut Tx) + 'static) -> Self {
        self.handlers.on_edit = Some(Rc::new(f));
        self
    }
}

impl View {
    /// The code of a line as [`View::code`] draws it when read-only. While a file is edited in
    /// place, the active new-side line renders as a `text_input` and any other editable new-side
    /// line places the caret where clicked instead of starting read-only text selection.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn code_or_field(
        &self,
        st: &DiffState,
        f: usize,
        c: &Cell<'_>,
        copy: bool,
        side: Side,
        row_key: CompactDiffKey,
        highlights: Vec<TextHighlight>,
        row_fill: Color,
    ) -> El {
        let new_line = c.new.filter(|_| side == Side::New && c.kind != LineKind::Removed);
        if st.edit_at(f, side, new_line) {
            return self.edit_code(st, f, c, highlights, row_fill);
        }
        match new_line.filter(|_| st.edit_places(f)) {
            Some(n) => self.bind.bind_place(self.code(st, f, c, CodeSelect::Off, side, row_key, highlights, row_fill), f, n, self.look.font),
            None => {
                let select = if copy { CodeSelect::Active } else { CodeSelect::Isolated };
                self.code(st, f, c, select, side, row_key, highlights, row_fill)
            }
        }
    }

    /// The code of the line the caret is on: a `text_input` (single-line when unwrapped,
    /// soft-wrapping when `st.wraps()`) styled with the line's syntax colours, word-change
    /// highlights, and default 4-column monospace tab stops.
    fn edit_code(&self, st: &DiffState, f: usize, c: &Cell<'_>, highlights: Vec<TextHighlight>, row_fill: Color) -> El {
        let l = &self.look;
        let Some(edit) = st.edit_field_ref() else { return col() };
        // Word changes and paint highlights are byte ranges of the text the diff was built from.
        let same_text = c.text == edit.text;
        let (line_ink, spans) = edit_spans(l, st, f, c, &edit.text, row_fill);
        let split_unwrapped = !st.wraps() && st.mode() == DiffMode::Split;
        let mut field = text_input(edit, l.font);
        if st.wraps() {
            field = field.wrap_anywhere().word_break(self.word_break);
        } else {
            field = field.single_line();
        }
        field = field
            .key("field")
            .color(line_ink)
            .caret(line_ink, l.selection)
            .spans(spans);
        if same_text && !highlights.is_empty() {
            let highlights: Vec<TextHighlight> = highlights
                .into_iter()
                .filter_map(|h| clamp_char_range(&edit.text, h.range()).map(|r| h.with_range(r)))
                .collect();
            if !highlights.is_empty() {
                field = field.text_highlights(highlights);
            }
        }
        if split_unwrapped {
            field = field.live_offset(st.split_scroll_x());
        } else {
            field = field.w_full();
        }
        let mut box_el = col().grow(1.0).min_w(0.0).pl(CODE_PAD.0).pr(CODE_PAD.1);
        if split_unwrapped {
            box_el = box_el.items_start().clip_soft(0.0);
        }
        box_el.child(self.bind.bind_field(field))
    }
}

pub(super) fn edit_spans(
    l: &Look,
    st: &DiffState,
    f: usize,
    c: &Cell<'_>,
    text: &str,
    row_fill: Color,
) -> (Color, Vec<rune::Span>) {
    let n = c.new.unwrap_or(0);
    let syntax: Vec<(Range<usize>, Color)> = st
        .highlights_for(f, Side::New, n, text)
        .into_iter()
        .filter_map(|(r, p)| clamp_char_range(text, r).map(|r| (r, l.syntax.paint(p))))
        .collect();
    let word = l.tints(c.kind).map(|t| t.word);
    // Word changes and paint highlights are byte ranges of the text the diff was built from.
    let changes: Vec<Range<usize>> = if c.text == text && word.is_some() {
        c.changes.iter().filter_map(|r| clamp_char_range(text, r.clone())).collect()
    } else {
        Vec::new()
    };
    let surface = LineSurface {
        line_fill: row_fill,
        base_ink: l.text,
        word_fill: word,
        contrast_floor: l.text_floor,
    };
    layer(text.len(), &syntax, &changes, surface)
}

fn notify<S>(on_edit: &Option<EditFn<S>>, s: &mut S, f: usize, ev: DiffEdit, tx: &mut Tx) {
    if let Some(cb) = on_edit {
        cb(s, f, ev, tx);
    }
}

pub(super) fn bind_field<S: 'static>(h: &DiffHandlers<S>, el: El) -> El {
    let get = h.get_mut.clone();
    // Fallible EditLens: exiting edit mode drops stale same-turn events/focus sync without panicking.
    let field = edit_access_opt(move |s: &mut S| get(s).edit_field_opt());
    let (get, on_edit) = (h.get_mut.clone(), h.on_edit.clone());
    let input = move |s: &mut S, tx: &mut Tx| {
        if let Some(f) = get(s).edit_input(tx) {
            notify(&on_edit, s, f, DiffEdit::Changed, tx);
        }
    };
    let (get, on_edit) = (h.get_mut.clone(), h.on_edit.clone());
    let key = move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
        let m = ev.mods;
        if matches!(ev.key, Key::Up | Key::Down) && !m.shift && !m.ctrl && !m.alt && !m.cmd {
            let st = get(s);
            if st.wraps()
                && st.edit_field_ref().is_some_and(|e| !e.is_composing())
                && tx.input_at_visual_edge("field", matches!(ev.key, Key::Up)) == Some(false)
            {
                return false;
            }
        }
        let file = get(s).editing();
        let keyed = get(s).edit_typed(ev, tx);
        if matches!(keyed, Keyed::Changed | Keyed::Moved | Keyed::Done) {
            tx.instant();
        }
        match (keyed, file) {
            (Keyed::Pass, _) => false,
            (Keyed::Changed, Some(f)) => {
                notify(&on_edit, s, f, DiffEdit::Changed, tx);
                true
            }
            (Keyed::Done, Some(f)) if on_edit.is_some() => {
                notify(&on_edit, s, f, DiffEdit::Escape, tx);
                true
            }
            (Keyed::Done, _) => {
                get(s).stop_edit();
                true
            }
            _ => true,
        }
    };
    let (get, on_edit) = (h.get_mut.clone(), h.on_edit.clone());
    let paste = move |s: &mut S, content: &ClipboardContent, tx: &mut Tx| {
        if !get(s).edit_paste(content.text(), tx) {
            return false;
        }
        tx.instant();
        if let Some(f) = get(s).editing() {
            notify(&on_edit, s, f, DiffEdit::Changed, tx);
        }
        true
    };
    el.on_edit_opt(field).on_input_change(input).on_input_key(key).on_input_paste(paste)
}

/// A press on the code of file `f`'s new line `line` puts the caret where it lands.
pub(super) fn bind_place<S: 'static>(
    h: &DiffHandlers<S>,
    el: El,
    f: usize,
    line: u32,
    font: TextStyle,
) -> El {
    let (get, on_edit) = (h.get_mut.clone(), h.on_edit.clone());
    el.cursor(rune::Cursor::Text).on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
        if d.phase != Phase::Down || !get(s).edit_places(f) {
            return;
        }
        tx.instant();
        let was = get(s).editing().filter(|&was| was != f);
        if let Some(was) = was {
            notify(&on_edit, s, was, DiffEdit::Left, tx);
        }
        let st = get(s);
        let wrap = st.wraps();
        let shift_x = if !wrap && st.mode() == DiffMode::Split { st.split_scroll_x().get()[0] } else { 0.0 };
        let lx = d.x - CODE_PAD.0 - shift_x;
        let ly = d.y;
        let avail_w = (d.w - CODE_PAD.0 - CODE_PAD.1).max(0.0);
        let byte = st
            .line_text(f, LineRef::new(Side::New, line))
            .map_or(0, |raw| hit_test_line_byte(raw, font, wrap, avail_w, lx, ly));
        st.edit_place_byte(f, line, byte);
        if was.is_some() && get(s).editing() == Some(f) {
            notify(&on_edit, s, f, DiffEdit::Started, tx);
        }
    })
}

/// Returns true when `s` contains right-to-left or bidi-control codepoints where visual `x`
/// positions across UTF-8 byte offsets are not guaranteed monotonic.
fn has_bidi(s: &str) -> bool {
    !s.is_ascii()
        && s.chars().any(|c| {
            matches!(
                c,
                '\u{0590}'..='\u{08FF}'
                    | '\u{200E}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{FB1D}'..='\u{FDFF}'
                    | '\u{FE70}'..='\u{FEFF}'
                    | '\u{10800}'..='\u{10FFF}'
                    | '\u{1E800}'..='\u{1EFFF}'
            )
        })
}

/// Hit-tests local text coordinates `(lx, ly)` against the shaped layout of raw line `raw`
/// (laid out with the same forced `Direction::Ltr` as diff display rows, wrapped at `avail_w`
/// when `wrap`), returning the nearest raw UTF-8 character boundary.
fn hit_test_line_byte(raw: &str, font: TextStyle, wrap: bool, avail_w: f32, lx: f32, ly: f32) -> usize {
    if raw.is_empty() || !lx.is_finite() || !ly.is_finite() {
        return 0;
    }
    let (display_raw, _) = truncate_shaped_line(raw);
    let (shown, _, _, _) = tabbed(display_raw, Vec::new(), Vec::new(), wrap);
    let shown: &str = if shown.len() > MAX_SHAPED_LINE_BYTES {
        &shown[..shown.floor_char_boundary(MAX_SHAPED_LINE_BYTES)]
    } else {
        &shown
    };
    if shown.is_empty() {
        return 0;
    }
    let mut opts = rune::text::RichLayoutOptions::new().direction(rune::Direction::Ltr);
    if wrap {
        opts = opts.wrap_anywhere();
    }
    let max_w = (wrap && avail_w.is_finite() && avail_w > 0.0).then_some(avail_w);
    let metrics = rune::text::measure_line_metrics_with(shown, font, max_w, opts);
    let Some(first) = metrics.first() else { return 0 };
    let line = if ly <= first.block_min {
        first
    } else {
        metrics.iter().find(|m| ly < m.block_max).unwrap_or_else(|| metrics.last().unwrap_or(first))
    };
    let start = line.range.start.min(shown.len());
    let end = line.range.end.clamp(start, shown.len());
    let vis_text = &shown[start..end];
    let rel_byte = if vis_text.is_empty() {
        0
    } else {
        nearest_byte_in_visual_line(vis_text, font, opts, lx)
    };
    raw_byte_from_tabbed(display_raw, start + rel_byte, wrap)
}

fn nearest_byte_in_visual_line(
    vis_text: &str,
    font: TextStyle,
    opts: rune::text::RichLayoutOptions,
    lx: f32,
) -> usize {
    let mut bounds: Vec<usize> = vis_text.char_indices().map(|(i, _)| i).collect();
    bounds.push(vis_text.len());
    if bounds.len() <= 1 {
        return 0;
    }
    if has_bidi(vis_text) {
        let mut best_byte = bounds[0];
        let mut best_dist = f32::INFINITY;
        for &b in &bounds {
            let x = rune::text::measure_byte_x_with(vis_text, b, font, opts);
            let d = (x - lx).abs();
            if d < best_dist {
                best_dist = d;
                best_byte = b;
            }
        }
        return best_byte;
    }
    if lx <= 0.0 {
        return 0;
    }
    let last = bounds.len() - 1;
    let mut x_lo = 0.0f32;
    let mut x_hi = rune::text::measure_byte_x_with(vis_text, bounds[last], font, opts);
    if lx >= x_hi {
        return bounds[last];
    }
    let (mut lo, mut hi) = (0usize, last);
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        let x_mid = rune::text::measure_byte_x_with(vis_text, bounds[mid], font, opts);
        if x_mid <= lx {
            lo = mid;
            x_lo = x_mid;
        } else {
            hi = mid;
            x_hi = x_mid;
        }
    }
    if lx - x_lo < x_hi - lx { bounds[lo] } else { bounds[hi] }
}
