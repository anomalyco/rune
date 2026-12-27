//! Gutter drag state and event handlers for line selection, comments, gap expansion, file collapse,
//! and built-in keyboard cursor routing.

use rune::{Key, Phase};

use super::*;
use crate::diff::state::DiffAction;

/// Lifecycle phase of a line-selection interaction in [`DiffView`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DiffSelectPhase {
    /// Selection changed while an interaction is in progress (touch re-tap emits `Active(None)`).
    Active(Option<LineRange>),
    /// Interaction finished or cancelled with this resulting selection (touch re-tap emits `Ended(None)`).
    Ended(Option<LineRange>),
    /// Gutter press on an already-selected single line released without dragging, clearing selection to `None`.
    SingleLineReclick(LineRange),
}

/// Structured line-selection lifecycle event delivered by [`DiffView::on_select_event`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DiffSelectEvent {
    pub file: usize,
    pub phase: DiffSelectPhase,
}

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
    /// # use rune_kit_core::{Kit, diff::{DiffState, DiffView}};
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

    /// Hashes `version` into every memoised row's version (lines, notes, and hidden-lines gaps)
    /// so rows rebuild when values captured by closures passed to `DiffView` change, while keeping
    /// element identity, scroll position, and keyboard focus intact.
    pub fn handlers_version(mut self, version: impl std::hash::Hash) -> Self {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        1u8.hash(&mut h);
        version.hash(&mut h);
        self.handlers_version = h.finish();
        self
    }

    /// Called when a click, shift-click or drag on the line numbers ends, with the selection.
    pub fn on_select(mut self, f: impl Fn(&mut S, Option<LineRange>, &mut Tx) + 'static) -> Self {
        self.handlers.on_select = Some(Rc::new(f));
        self
    }
    /// Observe the full line-selection lifecycle (`Active`, `Ended`, `SingleLineReclick`).
    pub fn on_select_event(mut self, f: impl Fn(&mut S, DiffSelectEvent, &mut Tx) + 'static) -> Self {
        self.handlers.on_select_event = Some(Rc::new(f));
        self
    }
    /// Allow touch taps on code cells to toggle single-line selection (`false` by default).
    pub fn touch_select_code(mut self, on: bool) -> Self {
        self.touch_select_code = on;
        self
    }
    /// Allow selecting lines by pressing or dragging the line-number gutter (`true` by default).
    /// Pass `false` to omit the line-number drag handler and pointer cursor.
    pub fn select_by_numbers(mut self, on: bool) -> Self {
        self.select_by_numbers = on;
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
    /// # use rune_kit_core::{Kit, diff::{DiffState, DiffView, LineRange, Side}};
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

    /// Called when the virtual list's visible row range changes while scrolling or resizing
    /// (after [`DiffState::visible_rows`] updates). Return `true` only when view state changed.
    pub fn on_visible_rows(mut self, f: impl Fn(&mut S, Range<usize>) -> bool + 'static) -> Self {
        self.handlers.on_visible_rows = Some(Rc::new(f));
        self
    }

    /// Observe the diff viewport's scroll position on every scroll and resize frame before paint
    /// to drive [`rune::Live`] values with zero view rebuilds.
    pub fn on_scroll_offset(mut self, f: impl Fn(ScrollPos) + 'static) -> Self {
        self.scroll_offset = Some(Rc::new(f));
        self
    }

    /// Draws kit scroll bars on the diff's viewport using [`ScrollBarStyle::from_kit`] when `on`
    /// is true, following [`rune::system_scroll_bars`]. When lines are unwrapped (unified or
    /// split), both vertical and horizontal bars are attached; when lines wrap, only a vertical
    /// bar is attached. Off by default.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, diff::{DiffState, DiffView}};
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
    /// # use rune_kit_core::{Kit, ScrollBarStyle, diff::{DiffState, DiffView}};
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

type SelectOut = (Option<Option<LineRange>>, Option<Option<LineRange>>, Option<DiffSelectPhase>);

impl View {
    pub(super) fn comment_sides(&self, st: &DiffState, r: Row) -> (bool, bool) {
        if !self.bind.has_comment() {
            return (false, false);
        }
        let can = |s: Side| st.row_line(r, s).is_some_and(|n| self.bind.can_comment(r.file(), LineRef::new(s, n)));
        (can(Side::Old), can(Side::New))
    }
    pub(super) fn unified_comment_target(&self, f: usize, c: Cell<'_>) -> Option<LineRef> {
        if !self.bind.has_comment() {
            return None;
        }
        let ok = |s: Side, n: Option<u32>| n.map(|n| LineRef::new(s, n)).filter(|&at| self.bind.can_comment(f, at));
        ok(Side::New, c.new).or_else(|| ok(Side::Old, c.old))
    }
}

pub(super) fn bind_number_drag<S: 'static>(h: &DiffHandlers<S>, el: El, drag: GutterDrag) -> El {
    let (get, cbs) = (h.get_mut.clone(), (h.on_select.clone(), h.on_select_event.clone()));
    el.touch_drag_axis(true).on_drag(move |s: &mut S, d: &mut Drag, tx| {
        let out = number_drag(get(s), d, tx, drag);
        emit_select(s, tx, drag.file, (&cbs.0, &cbs.1), out);
    })
}
pub(super) fn bind_code_tap<S: 'static>(h: &DiffHandlers<S>, el: El, file: usize, at: LineRef) -> El {
    let (get, cbs) = (h.get_mut.clone(), (h.on_select.clone(), h.on_select_event.clone()));
    el.on_background_press(move |s: &mut S, tx: &mut Tx| {
        if !tx.touch_tap() {
            return tx.live_only();
        }
        let st = get(s);
        let before = st.selection();
        st.tap_code_line(file, at);
        let a = st.selection();
        let out = (Some(a), (before != a).then_some(a), Some(DiffSelectPhase::Ended(a)));
        emit_select(s, tx, file, (&cbs.0, &cbs.1), out);
    })
}
pub(super) fn bind_root_key<S: 'static>(h: &DiffHandlers<S>, el: El, root_key: String) -> El {
    let (g, sc) = (h.get_mut.clone(), (h.on_select.clone(), h.on_select_event.clone()));
    let (oc, cf) = (h.on_comment.clone(), h.comment_filter.clone());
    el.on_key(move |s: &mut S, ev, tx| {
        let before = g(s).selection();
        match g(s).handle_key(ev, tx) {
            DiffAction::Ignored => false,
            DiffAction::Handled => {
                if !tx.key_on_focused() && is_cursor_nav_key(&ev.key) {
                    tx.focus(root_key.clone(), true);
                }
                true
            }
            DiffAction::Select(sel) => {
                if !tx.key_on_focused() && is_cursor_nav_key(&ev.key) {
                    tx.focus(root_key.clone(), true);
                }
                let st = g(s);
                let f = sel
                    .or(before)
                    .map(|r| r.file)
                    .or(st.cursor().map(|c| c.file))
                    .or(st.only())
                    .unwrap_or(st.visible_file());
                emit_select(s, tx, f, (&sc.0, &sc.1), (Some(sel), Some(sel), Some(DiffSelectPhase::Ended(sel))));
                true
            }
            DiffAction::Comment(range) => {
                let (Some(cb), Some(r)) = (&oc, resolve_comment_action(g(s), range, cf.as_ref())) else { return false };
                cb(s, r, tx);
                true
            }
        }
    })
}
type SelCbs<'a, S> = (&'a Option<SelectFn<S>>, &'a Option<SelectEventFn<S>>);
fn emit_select<S>(s: &mut S, tx: &mut Tx, file: usize, cbs: SelCbs<'_, S>, out: SelectOut) {
    if let (Some(sel), Some(cb)) = (out.0, cbs.0) {
        cb(s, sel, tx);
    }
    let Some(cb) = cbs.1 else { return };
    if let Some(sel) = out.1 {
        cb(s, DiffSelectEvent { file: sel.map_or(file, |r| r.file), phase: DiffSelectPhase::Active(sel) }, tx);
    }
    if let Some(phase) = out.2 {
        let f = match phase {
            DiffSelectPhase::Active(sel) | DiffSelectPhase::Ended(sel) => sel.map_or(file, |r| r.file),
            DiffSelectPhase::SingleLineReclick(r) => r.file,
        };
        cb(s, DiffSelectEvent { file: f, phase }, tx);
    }
}
fn number_drag(st: &mut DiffState, d: &mut Drag, tx: &Tx, drag: GutterDrag) -> SelectOut {
    let GutterDrag { file: f, at, side, unified, row_at } = drag;
    let ((before, unselect), (mut legacy, mut ended)) = ((st.selection(), st.unselecting()), (None, None));
    if d.touch() {
        // Vertical touch swipes pan the diff (via `touch_drag_axis(true)`) and deliver a cancelled
        // `Phase::Up`. Defer selection until a non-cancelled tap release within the 8 pt slop.
        const TAP_SLOP_SQ: f32 = 64.0;
        let moved = d.dx * d.dx + d.dy * d.dy > TAP_SLOP_SQ;
        match d.phase {
            Phase::Down => {
                d.data = 0.0;
                return (None, None, None);
            }
            Phase::Move => {
                if moved {
                    d.data = 1.0;
                }
                return (None, None, None);
            }
            Phase::Up if d.cancelled() || d.data != 0.0 || moved => return (None, None, None),
            Phase::Up => {
                st.press_line(f, at, tx.mods().shift);
                let unselect = st.unselecting();
                let sel = st.release_line();
                let ph = unselect.map_or(DiffSelectPhase::Ended(sel), DiffSelectPhase::SingleLineReclick);
                let active = (!matches!(ph, DiffSelectPhase::SingleLineReclick(_)) && before != sel).then_some(sel);
                return (Some(sel), active, Some(ph));
            }
        }
    }
    match d.phase {
        Phase::Down => st.press_line(f, at, tx.mods().shift),
        Phase::Move => {
            if let Some(r) = st.row_from(row_at, d.y).map(|r| st.rows[r as usize]).filter(|r| r.file() == f) {
                let to = st.row_line(r, side).map(|n| LineRef::new(side, n)).or_else(|| {
                    let other = if side == Side::Old { Side::New } else { Side::Old };
                    unified.then(|| st.row_line(r, other).map(|n| LineRef::new(other, n))).flatten()
                });
                if let Some(to) = to {
                    st.drag_to(f, to);
                }
            }
        }
        Phase::Up if d.cancelled() => {
            st.cancel_line();
            ended = Some(DiffSelectPhase::Ended(st.selection()));
        }
        Phase::Up => {
            let sel = st.release_line();
            let ph = unselect.map_or(DiffSelectPhase::Ended(sel), DiffSelectPhase::SingleLineReclick);
            (legacy, ended) = (Some(sel), Some(ph));
        }
    }
    let after = st.selection();
    let active = (!matches!(ended, Some(DiffSelectPhase::SingleLineReclick(_))) && before != after).then_some(after);
    (legacy, active, ended)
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
    col().key(["a.", a.id.as_str()].concat()).w_full().child(el)
}
