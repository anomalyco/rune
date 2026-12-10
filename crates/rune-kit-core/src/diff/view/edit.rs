//! Editing in place ([`DiffState::start_edit`]): the line the caret is on drawn as a single-line
//! text field over its text with syntax colours and word-change highlights, its keys and pastes,
//! and presses on other new-side lines that move the caret there.

use std::ops::Range;
use std::rc::Rc;

use rune::{ClipboardContent, Color, Drag, El, KeyEvent, Phase, TextHighlight, Tx, col, edit_access_opt, text_input};

use super::spans::{LineSurface, layer};
use super::{CODE_PAD, Cell, DiffHandlers, DiffView, View};
use crate::diff::edit::Keyed;
use crate::diff::state::DiffState;
use crate::diff::{DiffMode, LineKind, Side};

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
        row_key: &str,
        highlights: Vec<TextHighlight>,
        row_fill: Color,
    ) -> El {
        let new_line = c.new.filter(|_| side == Side::New && c.kind != LineKind::Removed);
        if st.edit_at(f, side, new_line) {
            return self.edit_code(st, f, c, highlights, row_fill);
        }
        match new_line.filter(|_| st.edit_places(f)) {
            Some(n) => self.bind.bind_place(self.code(st, f, c, false, side, row_key, highlights, row_fill), f, n, self.look.adv),
            None => self.code(st, f, c, copy, side, row_key, highlights, row_fill),
        }
    }

    /// The code of the line the caret is on: a single-line `text_input` styled with the line's
    /// syntax colours, word-change highlights, and default 4-column monospace tab stops.
    fn edit_code(&self, st: &DiffState, f: usize, c: &Cell<'_>, highlights: Vec<TextHighlight>, row_fill: Color) -> El {
        let l = &self.look;
        let Some(edit) = st.edit_field_ref() else { return col() };
        let n = c.new.unwrap_or(0);
        let syntax: Vec<(Range<usize>, Color)> =
            st.highlights_for(f, Side::New, n, &edit.text).into_iter().map(|(r, p)| (r, l.syntax.paint(p))).collect();
        let word = l.tints(c.kind).map(|t| t.word);
        // Word changes and paint highlights are byte ranges of the text the diff was built from.
        let same_text = c.text == edit.text;
        let changes = if same_text { c.changes } else { &[] };
        let surface = LineSurface {
            line_fill: row_fill,
            base_ink: l.text,
            word_fill: word,
            contrast_floor: l.text_floor,
        };
        let (line_ink, spans) = layer(edit.text.len(), &syntax, word.map_or(&[][..], |_| changes), surface);
        let split_unwrapped = !st.wraps() && st.mode() == DiffMode::Split;
        let mut field = text_input(edit, l.font)
            .single_line()
            .key("field")
            .color(line_ink)
            .caret(line_ink, l.selection)
            .spans(spans);
        if same_text && !highlights.is_empty() {
            field = field.text_highlights(highlights);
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
        let file = get(s).editing();
        let keyed = get(s).edit_typed(ev, tx);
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
        if let Some(f) = get(s).editing() {
            notify(&on_edit, s, f, DiffEdit::Changed, tx);
        }
        true
    };
    el.on_edit_opt(field).on_input_change(input).on_input_key(key).on_input_paste(paste)
}

/// A press on the code of file `f`'s new line `line` puts the caret where it lands.
pub(super) fn bind_place<S: 'static>(h: &DiffHandlers<S>, el: El, f: usize, line: u32, adv: f32) -> El {
    let (get, on_edit) = (h.get_mut.clone(), h.on_edit.clone());
    el.cursor(rune::Cursor::Text).on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
        if d.phase != Phase::Down || !get(s).edit_places(f) {
            return;
        }
        let was = get(s).editing().filter(|&was| was != f);
        if let Some(was) = was {
            notify(&on_edit, s, was, DiffEdit::Left, tx);
        }
        let st = get(s);
        let shift_x = if !st.wraps() && st.mode() == DiffMode::Split { st.split_scroll_x().get()[0] } else { 0.0 };
        let column = if adv > 0.0 { (d.x - CODE_PAD.0 - shift_x) / adv } else { 0.0 };
        st.edit_place(f, line, column);
        if was.is_some() && get(s).editing() == Some(f) {
            notify(&on_edit, s, f, DiffEdit::Started, tx);
        }
    })
}
