//! Gutter drag state and event handlers for line selection, comments, gap expansion, file collapse,
//! and built-in keyboard cursor routing.

use rune::{Key, KeyEvent, Phase};

use super::*;
use crate::diff::state::DiffAction;

impl<S: 'static> DiffView<S> {
    /// Make the diff root itself a keyboard focus stop with built-in key handling and
    /// `aria-activedescendant` tracking for the line cursor (`false` by default).
    ///
    /// Off by default so existing apps that wrap `DiffView` in their own focus stop (routing keys
    /// to [`DiffState::key`] or [`DiffState::handle_key`]) do not get duplicate Tab stops. When
    /// enabled, `Up`/`Down`, `Home`/`End`, `PageUp`/`PageDown`, `Left`/`Right` (in split mode),
    /// `Shift` range selection, `Space` line toggle, `Enter` commenting (honouring
    /// [`Self::comment_filter`]), `j`/`k`, `]`/`[`, `Escape`, and `Cmd/Ctrl+C` work directly on
    /// the focused view and invoke [`Self::on_select`] and [`Self::on_comment`].
    ///
    /// ```
    /// # use rune_kit::{Kit, diff::{DiffState, DiffView}};
    /// # struct App { diff: DiffState }
    /// # let s = &App { diff: DiffState::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
    ///     .focusable(true)
    ///     .build(s, &k)
    /// # ;
    /// ```
    pub fn focusable(mut self, on: bool) -> Self {
        self.focusable = on;
        self
    }

    /// Called when a click, shift-click or drag on the line numbers ends, with the selection.
    pub fn on_select(mut self, f: impl Fn(&mut S, Option<LineRange>, &mut Tx) + 'static) -> Self {
        self.handlers.on_select = Some(Rc::new(f));
        self
    }

    /// Show a "+" by the line numbers of the hovered line, and call `f` with the lines it
    /// stands for when pressed: the selection when the line is in it, else that line.
    pub fn on_comment(mut self, f: impl Fn(&mut S, LineRange, &mut Tx) + 'static) -> Self {
        self.handlers.on_comment = Some(Rc::new(f));
        self
    }

    /// Restrict which lines show the "+" comment button (when [`Self::on_comment`] is set) and
    /// can invoke it. `file` is the index in [`DiffState::files`] and `at` is the candidate
    /// line. Both sides are enabled by default.
    ///
    /// In [`DiffMode::Unified`], unchanged context lines carry both an old and a new line number;
    /// the new side is tried first and the old side is used as a fallback so old-side-only filters
    /// work on context lines too.
    ///
    /// ```
    /// # use rune_kit::{Kit, diff::{DiffState, DiffView, LineRange, Side}};
    /// # struct App { diff: DiffState }
    /// # impl App { fn compose(&mut self, _: LineRange) {} }
    /// # let s = &App { diff: DiffState::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
    ///     .on_comment(|s: &mut App, lines, _| s.compose(lines))
    ///     .comment_filter(|_, at| at.side == Side::New)
    ///     .build(s, &k)
    /// # ;
    /// ```
    pub fn comment_filter(mut self, f: impl Fn(usize, LineRef) -> bool + 'static) -> Self {
        self.handlers.comment_filter = Some(Rc::new(f));
        self
    }

    /// Called when the file at the top of the view changes as it scrolls, to follow it in a
    /// file tree.
    pub fn on_visible_file(mut self, f: impl Fn(&mut S, usize) + 'static) -> Self {
        self.handlers.on_visible_file = Some(Rc::new(f));
        self
    }

    /// Draws kit scroll bars on the diff's viewport using [`ScrollBarStyle::from_kit`] when `on`
    /// is true, following [`rune::system_scroll_bars`]. When lines are unwrapped (unified or
    /// split), both vertical and horizontal bars are attached; when lines wrap, only a vertical
    /// bar is attached. Off by default.
    ///
    /// ```
    /// # use rune_kit::{Kit, diff::{DiffState, DiffView}};
    /// # struct App { diff: DiffState }
    /// # let s = &App { diff: DiffState::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
    ///     .scroll_bar(true)
    ///     .build(s, &k)
    /// # ;
    /// ```
    pub fn scroll_bar(mut self, on: bool) -> Self {
        self.scroll_bar = if on { DiffScrollBar::Kit } else { DiffScrollBar::None };
        self
    }

    /// Draws scroll bars on the diff's viewport in `style`, following
    /// [`rune::system_scroll_bars`]. When lines are unwrapped (unified or split), the vertical
    /// bar uses `style` and the horizontal bar uses `style.horizontal()`; when lines wrap, only
    /// the vertical bar is attached.
    ///
    /// ```
    /// # use rune_kit::{Kit, ScrollBarStyle, diff::{DiffState, DiffView}};
    /// # struct App { diff: DiffState }
    /// # let s = &App { diff: DiffState::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
    ///     .scroll_bar_styled(ScrollBarStyle::scroll_view(&k))
    ///     .build(s, &k)
    /// # ;
    /// ```
    pub fn scroll_bar_styled(mut self, style: ScrollBarStyle) -> Self {
        self.scroll_bar = DiffScrollBar::Styled(style);
        self
    }
}

#[derive(Clone, Copy)]
pub(super) struct GutterDrag {
    pub(super) file: usize,
    pub(super) at: LineRef,
    pub(super) side: Side,
    pub(super) unified: bool,
    pub(super) row_at: u32,
}

pub(super) fn number_drag(st: &mut DiffState, d: &Drag, tx: &Tx, drag: GutterDrag) -> Option<Option<LineRange>> {
    let GutterDrag { file: f, at, side, unified, row_at } = drag;
    match d.phase {
        Phase::Down => {
            st.press_line(f, at, tx.mods().shift);
            None
        }
        Phase::Move => {
            let r = st.row_from(row_at, d.y)?;
            let r = st.rows[r as usize];
            if r.file() != f {
                return None;
            }
            // Unified rows hold one side or both: keep to the pressed side where it can.
            let to = st.row_line(r, side).map(|n| LineRef::new(side, n)).or_else(|| {
                let other = if side == Side::Old { Side::New } else { Side::Old };
                unified.then(|| st.row_line(r, other).map(|n| LineRef::new(other, n))).flatten()
            });
            if let Some(to) = to {
                st.drag_to(f, to);
            }
            None
        }
        Phase::Up => {
            if d.cancelled() {
                st.cancel_line();
                return None;
            }
            Some(st.release_line())
        }
    }
}

pub(super) fn comment_lines(st: &DiffState, f: usize, at: LineRef) -> LineRange {
    st.comment_range_for(f, at)
}

/// Resolve the line range for a keyboard comment activation (`Enter`) against `comment_filter`.
/// In unified mode, context lines fall back to their opposite side when the cursor's side is
/// filtered out, matching [`View::unified_comment_target`].
pub(super) fn resolve_comment_action(
    st: &DiffState,
    range: LineRange,
    filter: Option<&CommentFilterFn>,
) -> Option<LineRange> {
    let cursor = st.cursor()?;
    let allow = |at: LineRef| filter.is_none_or(|f| f(cursor.file, at));
    if allow(cursor.at) {
        return Some(range);
    }
    if st.mode() == DiffMode::Unified {
        let other = if cursor.at.side == Side::Old { Side::New } else { Side::Old };
        if let Some(r) = st.cursor_row()
            && let Some(line) = st.row_line(st.rows[r], other)
        {
            let alt = LineRef::new(other, line);
            if allow(alt) {
                return Some(st.comment_range_for(cursor.file, alt));
            }
        }
    }
    None
}

pub(super) fn is_cursor_nav_key(key: &Key) -> bool {
    matches!(key, Key::Up | Key::Down | Key::Left | Key::Right | Key::Home | Key::End | Key::PageUp | Key::PageDown)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_view_key<S>(
    s: &mut S,
    ev: &KeyEvent,
    tx: &mut Tx,
    root_key: &str,
    get: &GetMut<S>,
    on_select: Option<&SelectFn<S>>,
    on_comment: Option<&CommentFn<S>>,
    filter: Option<&CommentFilterFn>,
) -> bool {
    let action = get(s).handle_key(ev, tx);
    match action {
        DiffAction::Ignored => false,
        DiffAction::Handled => {
            if !tx.key_on_focused() && is_cursor_nav_key(&ev.key) {
                tx.focus(root_key.to_owned(), true);
            }
            true
        }
        DiffAction::Select(sel) => {
            if !tx.key_on_focused() && is_cursor_nav_key(&ev.key) {
                tx.focus(root_key.to_owned(), true);
            }
            if let Some(cb) = on_select {
                cb(s, sel, tx);
            }
            true
        }
        DiffAction::Comment(range) => {
            let Some(cb) = on_comment else { return false };
            let Some(resolved) = resolve_comment_action(get(s), range, filter) else { return false };
            cb(s, resolved, tx);
            true
        }
    }
}

pub(super) fn toggle_file(st: &mut DiffState, f: usize, sticky: bool, tx: &mut Tx) -> Option<bool> {
    if f >= st.files().len() {
        return None;
    }
    let expanded = st.collapsed(f);
    st.set_collapsed(f, !expanded);
    if sticky {
        st.scroll_to_file(f, tx);
    }
    Some(expanded)
}

/// An annotation's widget, keyed by its id so it keeps its state as rows come and go.
pub(super) fn note(el: El, a: &Annotation) -> El {
    col().key(format!("a.{}", a.id)).w_full().child(el)
}
