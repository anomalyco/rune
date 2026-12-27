//! Drawing a [`DiffState`]: a virtual list of file headers, hunk separators and lines, a
//! sticky header for the file being read, and the handlers that feed selection, expansion and
//! the reading position back into the state.

use std::any::Any;
use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;

use rune::{Drag, El, GrowthSpec, Icon, PointerButton, ScrollPos, ScrollSpec, TextHighlight, TextStyle, Tx, WordBreak, col, memo, row};

use super::state::{Annotation, CompactDiffKey, DiffState, Expand, LineRange, Row};
use super::{DiffMode, DiffRowMeta, LineKind, LineRef, Side};
use crate::{FindHighlightColors, FocusRingMetrics, Kit, ScrollBar, ScrollBarStyle};

mod actions;
mod chrome;
mod edit;
mod labels;
mod line_info;
mod look;
mod marks;
mod rows;
mod spans;

pub use actions::{DiffSelectEvent, DiffSelectPhase};
pub use edit::DiffEdit;
pub use labels::DiffLabel;
pub use line_info::FoldRow;
pub use look::DiffLook;
pub use marks::Mark;
pub use rows::DiffNumbers;
pub(crate) use rows::{MAX_SHAPED_LINE_BYTES, shaped_unwrapped_line};
#[cfg(test)]
pub(crate) use spans::expand_tabs;

use actions::*;
use look::Look;

static PLUS: Icon = Icon {
    name: "kit-diff-plus",
    view: 16.0,
    body: r#"<path d="M8 4V12M4 8H12" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>"#,
};

/// Width of the coloured bar that marks an added or removed line.
const BAR: f32 = 3.0;
/// Space between the line numbers and the code, and after the code.
const CODE_PAD: (f32, f32) = (12.0, 24.0);

type Get<S> = Rc<dyn Fn(&S) -> &DiffState>;
type SelectFn<S> = Rc<dyn Fn(&mut S, Option<LineRange>, &mut Tx)>;
type SelectEventFn<S> = Rc<dyn Fn(&mut S, DiffSelectEvent, &mut Tx)>;
type CommentFilterFn = Rc<dyn Fn(usize, LineRef) -> bool>;
type MarkedLineFn<S> = Rc<dyn Fn(&S, usize, Side, u32) -> bool>;

trait DiffBind {
    fn has_comment(&self) -> bool;
    fn can_comment(&self, f: usize, at: LineRef) -> bool;
    fn row_marked(&self, s: &dyn Any, st: &DiffState, r: Row) -> (bool, bool);
    fn has_annotation(&self) -> bool;
    fn has_highlights(&self) -> bool;
    fn has_fetch_text(&self) -> bool;
    fn has_decorate_row(&self) -> bool;
    fn line_highlights(
        &self,
        s: &dyn Any,
        f: usize,
        at: LineRef,
        colors: Option<&FindHighlightColors>,
    ) -> Vec<TextHighlight>;
    fn file_header(&self, s: &dyn Any, f: usize, collapsed: bool) -> Option<El>;
    fn header_action(&self, s: &dyn Any, f: usize) -> Option<El>;
    fn file_note(&self, s: &dyn Any, f: usize) -> Option<El>;
    fn decorate_row(&self, s: &dyn Any, meta: DiffRowMeta, el: El) -> El;
    fn annotation(&self, s: &dyn Any, a: &Annotation) -> Option<El>;
    fn bind_list(&self, list: El, count: usize, view: Rc<View>) -> El;
    fn bind_number_drag(&self, el: El, drag: GutterDrag) -> El;
    fn bind_plus(&self, el: El, f: usize, at: LineRef) -> El;
    fn bind_code_hover(&self, el: El, side: Side, cell: CompactDiffKey, switch_on_press: bool) -> El;
    fn bind_code_tap(&self, el: El, f: usize, at: LineRef) -> El;
    fn bind_expand(&self, el: El, f: usize, gap: usize, how: Expand, shift_all: bool) -> El;
    fn bind_expand_both(&self, el: El, f: usize, gap: usize) -> El;
    fn bind_toggle_file(&self, el: El, f: usize, sticky: bool) -> El;
    fn bind_root_key(&self, el: El, root_key: String) -> El;
    fn bind_field(&self, el: El) -> El;
    fn bind_place(&self, el: El, f: usize, line: u32, font: TextStyle) -> El;
}

macro_rules! diff_handlers {
    ($S:ident; $($f:ident: $t:ty),* $(,)?) => {
        struct DiffHandlers<$S> { get: Get<$S>, get_mut: Rc<dyn Fn(&mut $S) -> &mut DiffState>, $($f: Option<$t>,)* }
        impl<$S: 'static> DiffHandlers<$S> {
            fn new(get: Get<$S>, get_mut: Rc<dyn Fn(&mut $S) -> &mut DiffState>) -> Self {
                Self { get, get_mut, $($f: None,)* }
            }
            fn bind_expand_with(&self, el: El, f: usize, req: impl Fn(&mut DiffState, &Tx) -> bool + 'static) -> El {
                let (get, fetch) = (self.get_mut.clone(), self.on_fetch_text.clone());
                el.on_press(move |s: &mut $S, tx: &mut Tx| {
                    if req(get(s), tx) && let Some(cb) = &fetch { cb(s, f, tx); }
                })
            }
        }
    };
}

diff_handlers! {
    S;
    annotation: Rc<dyn Fn(&S, &Annotation) -> El>,
    file_header: Rc<dyn Fn(&S, usize, bool) -> El>,
    header: Rc<dyn Fn(&S, usize) -> El>,
    file_note: Rc<dyn Fn(&S, usize) -> El>,
    decorate_row: Rc<dyn Fn(&S, DiffRowMeta, El) -> El>,
    on_fetch_text: Rc<dyn Fn(&mut S, usize, &mut Tx)>,
    on_select: SelectFn<S>,
    on_select_event: SelectEventFn<S>,
    on_comment: Rc<dyn Fn(&mut S, LineRange, &mut Tx)>,
    comment_filter: CommentFilterFn,
    marked_line: MarkedLineFn<S>,
    on_visible_file: Rc<dyn Fn(&mut S, usize)>,
    on_visible_rows: Rc<dyn Fn(&mut S, Range<usize>) -> bool>,
    on_file_toggle: Rc<dyn Fn(&mut S, usize, bool, &mut Tx)>,
    on_edit: edit::EditFn<S>,
    marks: marks::MarksFn<S>,
    text_highlights: marks::HighlightsFn<S>,
}

macro_rules! diff_bind {
    () => {};
    ([has] $m:ident => $f:ident; $($rest:tt)*) => {
        fn $m(&self) -> bool { self.$f.is_some() }
        diff_bind!($($rest)*);
    };
    ([render $S:ident] $m:ident($($p:ident: $T:ty),+) => $f:ident; $($rest:tt)*) => {
        fn $m(&self, s: &dyn Any, $($p: $T),+) -> Option<El> {
            let s = s.downcast_ref::<$S>()?;
            self.$f.as_ref().map(|h| h(s, $($p),+))
        }
        diff_bind!($($rest)*);
    };
    ([fwd] $m:ident($($p:ident: $T:ty),*) => $mod:ident::$target:ident; $($rest:tt)*) => {
        fn $m(&self, el: El $(, $p: $T)*) -> El { $mod::$target(self, el $(, $p)*) }
        diff_bind!($($rest)*);
    };
}

impl<S: 'static> DiffBind for DiffHandlers<S> {
    diff_bind! {
        [has] has_comment => on_comment;
        [has] has_annotation => annotation;
        [has] has_fetch_text => on_fetch_text;
        [has] has_decorate_row => decorate_row;
        [render S] file_header(f: usize, collapsed: bool) => file_header;
        [render S] header_action(f: usize) => header;
        [render S] file_note(f: usize) => file_note;
        [render S] annotation(a: &Annotation) => annotation;
        [fwd] bind_number_drag(drag: GutterDrag) => actions::bind_number_drag;
        [fwd] bind_code_tap(f: usize, at: LineRef) => actions::bind_code_tap;
        [fwd] bind_root_key(root_key: String) => actions::bind_root_key;
        [fwd] bind_field() => edit::bind_field;
        [fwd] bind_place(f: usize, line: u32, font: TextStyle) => edit::bind_place;
    }

    fn can_comment(&self, f: usize, at: LineRef) -> bool {
        self.on_comment.is_some() && self.comment_filter.as_ref().is_none_or(|allow| allow(f, at))
    }
    fn row_marked(&self, s: &dyn Any, st: &DiffState, r: Row) -> (bool, bool) {
        marks::row_marked(self.marked_line.as_ref(), s, st, r)
    }
    fn has_highlights(&self) -> bool {
        self.marks.is_some() || self.text_highlights.is_some()
    }
    fn line_highlights(
        &self,
        s: &dyn Any,
        f: usize,
        at: LineRef,
        colors: Option<&FindHighlightColors>,
    ) -> Vec<TextHighlight> {
        let Some(s) = s.downcast_ref::<S>() else { return Vec::new() };
        marks::collect_line_highlights(s, f, at, self.marks.as_ref(), self.text_highlights.as_ref(), colors)
    }
    fn decorate_row(&self, s: &dyn Any, meta: DiffRowMeta, el: El) -> El {
        match (&self.decorate_row, s.downcast_ref::<S>()) {
            (Some(f), Some(s)) => f(s, meta, el),
            _ => el,
        }
    }
    fn bind_list(&self, list: El, count: usize, view: Rc<View>) -> El {
        let (get, row_get, vis_mut) = (self.get.clone(), self.get.clone(), self.get_mut.clone());
        let (on_file, on_rows) = (self.on_visible_file.clone(), self.on_visible_rows.clone());
        list.virtual_rows_key_with(count, view.look.line_h(), keys(get), move |s: &S, i| view.row(s, row_get(s), i))
            .on_visible_rows(move |s: &mut S, rows| {
                let (reported, mut rebuild) = vis_mut(s).set_visible_rows(rows.clone());
                if let (Some(f), Some(cb)) = (reported, &on_file) {
                    cb(s, f);
                    rebuild = true;
                }
                on_rows.as_ref().map_or(rebuild, |cb| cb(s, rows) || rebuild)
            })
    }
    fn bind_plus(&self, el: El, f: usize, at: LineRef) -> El {
        let (get, cb, filter) = (self.get_mut.clone(), self.on_comment.clone(), self.comment_filter.clone());
        el.on_press(move |s: &mut S, tx: &mut Tx| {
            if filter.as_ref().is_some_and(|allow| !allow(f, at)) {
                return;
            }
            let lines = comment_lines(get(s), f, at);
            if let Some(cb) = &cb {
                cb(s, lines, tx);
            }
        })
    }
    fn bind_code_hover(&self, el: El, side: Side, cell: CompactDiffKey, switch_on_press: bool) -> El {
        let get = self.get_mut.clone();
        let el = el.on_hover_change(move |s: &mut S, inside, tx: &mut Tx| {
            let hold = tx.virtual_document_selection().is_some() || tx.text_selection().is_some();
            if !get(s).hover_text(side, cell, inside, hold) {
                tx.live_only();
            }
        });
        if !switch_on_press {
            return el;
        }
        let get = self.get_mut.clone();
        el.on_press_within(move |s: &mut S, tx: &mut Tx| {
            if tx.button() != PointerButton::Primary || tx.mods().shift || !get(s).press_text(side) {
                tx.live_only();
            }
        })
    }
    fn bind_expand(&self, el: El, f: usize, gap: usize, how: Expand, shift_all: bool) -> El {
        self.bind_expand_with(el, f, move |st, tx| {
            st.request_expand(f, gap, if shift_all && tx.mods().shift { Expand::All } else { how })
        })
    }
    fn bind_expand_both(&self, el: El, f: usize, gap: usize) -> El {
        self.bind_expand_with(el, f, move |st, _| st.request_expand_around(f, gap))
    }
    fn bind_toggle_file(&self, el: El, f: usize, sticky: bool) -> El {
        let (get, on_toggle) = (self.get_mut.clone(), self.on_file_toggle.clone());
        el.on_press(move |s: &mut S, tx: &mut Tx| {
            if let Some(expanded) = toggle_file(get(s), f, sticky, tx)
                && let Some(cb) = &on_toggle
            {
                cb(s, f, expanded, tx);
            }
        })
    }
}

// `Copy` per-view builder value; boxing would heap-allocate on every view build.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Default)]
enum DiffScrollBar {
    #[default]
    None,
    Kit,
    Styled(ScrollBarStyle),
}

/// Draws the [`DiffState`] an app keeps in its state: give it the state's accessors and build
/// it in the view. It fills the height it's given and scrolls; Cmd-C, `j`/`k` and `]`/`[` work
/// once the app routes keys to [`DiffState::key`].
///
/// ```
/// # use rune::{El, el};
/// # use rune_kit_core::{Kit, diff::{Annotation, DiffState, DiffView, LineRange}};
/// # struct FileTree;
/// # impl FileTree { fn reveal(&mut self, _: usize) {} }
/// # struct App { diff: DiffState, tree: FileTree }
/// # impl App { fn compose(&mut self, _: LineRange) {} }
/// # fn comment(_: &App, _: &str) -> El { el() }
/// # let s = &App { diff: DiffState::default(), tree: FileTree };
/// # let k = Kit::neutral(true);
/// # let _ =
/// DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
///     .annotation(|s: &App, a: &Annotation| comment(s, &a.id))
///     .on_comment(|s: &mut App, lines, _| s.compose(lines))
///     .on_visible_file(|s: &mut App, f| s.tree.reveal(f))
///     .build(s, &k)
/// # ;
/// ```
pub struct DiffView<S> {
    key: String,
    focusable: bool,
    sticky_headers: bool,
    whole: bool,
    fold_row: FoldRow,
    header_height: Option<f32>,
    trailing_space_on_double_click: bool,
    touch_select_code: bool,
    select_by_numbers: bool,
    line_numbers: DiffNumbers,
    wrap_indent: Option<u8>,
    word_break: WordBreak,
    caret_browsing: bool,
    a11y_line_labels: bool,
    look: look::LookSpec,
    labels: Option<labels::LabelsFn>,
    handlers_version: u64,
    scroll_bar: DiffScrollBar,
    scroll_offset: Option<Rc<dyn Fn(ScrollPos)>>,
    handlers: DiffHandlers<S>,
}

impl<S: 'static> DiffView<S> {
    pub fn new(
        get: impl Fn(&S) -> &DiffState + 'static,
        get_mut: impl Fn(&mut S) -> &mut DiffState + 'static,
    ) -> DiffView<S> {
        DiffView {
            key: "diff".into(),
            focusable: false,
            sticky_headers: true,
            whole: false,
            fold_row: FoldRow::default(),
            header_height: None,
            trailing_space_on_double_click: false,
            touch_select_code: false,
            select_by_numbers: true,
            line_numbers: DiffNumbers::default(),
            wrap_indent: None,
            word_break: WordBreak::Normal,
            caret_browsing: false,
            a11y_line_labels: true,
            look: look::LookSpec::default(),
            labels: None,
            handlers_version: 0,
            scroll_bar: DiffScrollBar::None,
            scroll_offset: None,
            handlers: DiffHandlers::new(Rc::new(get), Rc::new(get_mut)),
        }
    }

    /// The view's element key (`"diff"` by default); give each diff in a window its own.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = key.into();
        self
    }

    /// How folded unchanged lines draw: [`FoldRow::Summary`] by default, or Pierre's
    /// [`FoldRow::LineInfo`] as OpenCode Desktop's review has them.
    pub fn fold_row(mut self, fold_row: FoldRow) -> Self {
        self.fold_row = fold_row;
        self
    }

    /// Whether double-clicking a word in a code line on Windows also selects immediately following
    /// spaces and tabs
    /// ([`El::trailing_space_on_double_click`](rune::El::trailing_space_on_double_click)).
    /// Defaults to `false` so code words select without trailing whitespace; pass `true` to
    /// restore Windows' prose default. Comment annotations are unaffected.
    pub fn trailing_space_on_double_click(mut self, on: bool) -> Self {
        self.trailing_space_on_double_click = on;
        self
    }

    /// Enables keyboard caret browsing across the diff's selectable rows (`false` by default).
    pub fn caret_browsing(mut self, on: bool) -> Self {
        self.caret_browsing = on;
        self
    }

    /// Whether each diff line row carries a per-line accessible label and inline-change
    /// `a11y_replace` prefix (`true` by default).
    ///
    /// Passing `false` skips per-line `DiffLabel::Line` formatting and `a11y_replace` attachment
    /// while keeping list, file-header, gap, note, and visible comment-button labels intact.
    /// Toggling back to `true` invalidates memoised rows and restores every line label and prefix.
    pub fn a11y_line_labels(mut self, on: bool) -> Self {
        self.a11y_line_labels = on;
        self
    }

    /// Localise or rename every visible and accessible string `DiffView` emits.
    ///
    /// Returning `None` (or an empty or whitespace-only string) keeps the default English text
    /// for that [`DiffLabel`].
    ///
    /// ```
    /// # use rune_kit_core::{Kit, diff::{DiffLabel, DiffState, DiffView}};
    /// # struct App { diff: DiffState }
    /// # let s = &App { diff: DiffState::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
    ///     .labels(|label| match label {
    ///         DiffLabel::ExpandFile => Some("Déplier le fichier".into()),
    ///         DiffLabel::CollapseFile => Some("Replier le fichier".into()),
    ///         DiffLabel::CommentLine => Some("Commenter cette ligne".into()),
    ///         _ => None,
    ///     })
    ///     .build(s, &k)
    /// # ;
    /// ```
    pub fn labels(mut self, f: impl Fn(DiffLabel<'_>) -> Option<String> + 'static) -> Self {
        self.labels = Some(Rc::new(f));
        self
    }

    /// Build each [`Annotation`] under its line. Rows holding annotations are built every
    /// commit, so a widget can read app state (a composer's text) freely.
    pub fn annotation(mut self, f: impl Fn(&S, &Annotation) -> El + 'static) -> Self {
        self.handlers.annotation = Some(Rc::new(f));
        self
    }

    pub fn build(self, s: &S, k: &Kit) -> El {
        let st = (self.handlers.get)(s);
        let labels_version = labels::fingerprint(self.labels.as_ref());
        let scroll_bar = match self.scroll_bar {
            DiffScrollBar::None => None,
            DiffScrollBar::Kit => Some(ScrollBarStyle::from_kit(k)),
            DiffScrollBar::Styled(style) => Some(style),
        };
        let find_colors = self.handlers.marks.is_some().then(|| FindHighlightColors::from_kit(k));
        let view = Rc::new(View {
            look: Look::new(k, self.look),
            focusable: self.focusable,
            sticky_headers: self.sticky_headers,
            whole: self.whole,
            fold_row: self.fold_row,
            header_height: self.header_height,
            trailing_space_on_double_click: self.trailing_space_on_double_click,
            touch_select_code: self.touch_select_code,
            select_by_numbers: self.select_by_numbers,
            line_numbers: self.line_numbers,
            wrap_indent: self.wrap_indent,
            word_break: self.word_break,
            caret_browsing: self.caret_browsing,
            a11y_line_labels: self.a11y_line_labels,
            labels: self.labels,
            labels_version,
            handlers_version: self.handlers_version,
            scroll_bar,
            scroll_offset: self.scroll_offset,
            find_colors,
            bind: Box::new(self.handlers),
        });
        view.build_root(st, self.key, s, k.focus_ring_metrics_or(FocusRingMetrics::inset(2.0)))
    }
}

/// The row-key callback for [`El::virtual_rows_key_with`], formatting the compact key into a
/// stack buffer with zero heap allocation per row.
fn keys<S: 'static>(get: Get<S>) -> impl Fn(&S, usize, &mut dyn FnMut(&str)) + 'static {
    move |s, i, emit| {
        if let Some(key) = get(s).keys.get(i) {
            let buf = key.format_buf();
            emit(buf.as_str());
        }
    }
}

/// One side's line in a row: what a cell draws.
#[derive(Clone, Copy)]
struct Cell<'a> {
    kind: LineKind,
    old: Option<u32>,
    new: Option<u32>,
    text: &'a str,
    changes: &'a [Range<usize>],
    no_newline: bool,
}

impl Cell<'_> {
    /// The side its text is read from, and its number there.
    fn source(&self) -> (Side, u32) {
        match (self.kind, self.old, self.new) {
            (LineKind::Removed, Some(n), _) => (Side::Old, n),
            (_, _, Some(n)) => (Side::New, n),
            (_, Some(n), None) => (Side::Old, n),
            _ => (Side::New, 1),
        }
    }
}

struct View {
    look: Look,
    focusable: bool,
    sticky_headers: bool,
    whole: bool,
    fold_row: FoldRow,
    header_height: Option<f32>,
    trailing_space_on_double_click: bool,
    touch_select_code: bool,
    select_by_numbers: bool,
    line_numbers: DiffNumbers,
    wrap_indent: Option<u8>,
    word_break: WordBreak,
    caret_browsing: bool,
    a11y_line_labels: bool,
    labels: Option<labels::LabelsFn>,
    labels_version: u64,
    handlers_version: u64,
    scroll_bar: Option<ScrollBarStyle>,
    scroll_offset: Option<Rc<dyn Fn(ScrollPos)>>,
    find_colors: Option<FindHighlightColors>,
    bind: Box<dyn DiffBind>,
}

impl View {
    pub(super) fn header_h(&self) -> f32 {
        self.header_height.unwrap_or_else(|| self.look.header_h())
    }

    pub(super) fn label(&self, label: DiffLabel<'_>) -> String {
        labels::resolve(self.labels.as_ref(), label)
    }

    fn cell_label(&self, c: &Cell<'_>) -> String {
        let (_, number) = c.source();
        self.label(DiffLabel::Line { kind: c.kind, number, text: c.text })
    }

    fn build_root(self: &Rc<Self>, st: &DiffState, key: String, s: &dyn Any, focus_ring: FocusRingMetrics) -> El {
        let wrap = st.wraps();
        let split_unwrapped = !wrap && st.mode() == DiffMode::Split;
        let rows_parent = if self.whole {
            Cow::Borrowed(key.as_str())
        } else if self.scroll_bar.is_some() {
            Cow::Owned([key.as_str(), "/scroll-scroll-area/scroll"].concat())
        } else {
            Cow::Owned([key.as_str(), "/scroll"].concat())
        };
        if !self.whole
            && !wrap
            && let Some(r) = rune::memo::layout(&rows_parent)
        {
            st.set_viewport(r);
        }
        st.mono_adv.set(self.look.adv);
        st.set_line_height(self.look.line_h());
        st.set_header_height(self.header_height);
        st.set_sticky_enabled(!self.whole && self.sticky_headers);
        st.set_text_scale(self.look.scale);
        st.set_view_scope(&key, &rows_parent);
        st.set_has_annotation(self.bind.has_annotation());
        let count = st.rows.len();
        let root_key = key.clone();
        let mut list = col().key("rows").w_full().selection_group(true).role("list").label(self.label(DiffLabel::List));
        if self.caret_browsing {
            list = list.caret_browsing(true);
        }
        if st.instant_edit_rows() {
            list = list.instant_changes();
        }
        let mut root = col().key(key).dir(rune::Direction::Ltr).w_full().fill(self.look.bg);
        root = if self.whole {
            root.child(list.children((0..count).map(|i| self.row(s, st, i).key(st.keys[i].to_key_string()))))
        } else {
            list = list.growth(GrowthSpec::default());
            if !wrap {
                list = list.min_w(self.content_width(st).max(st.view_width()));
            }
            let list = self
                .bind
                .bind_list(list, count, self.clone())
                .virtual_rows_version(st.keys_rev)
                .virtual_overscan(0.6, 0.3);
            let mut scroll =
                col().key("scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: false });
            if !wrap {
                scroll = scroll.scroll_xy();
                if split_unwrapped {
                    let sx = st.split_scroll_x().clone();
                    scroll = scroll.on_scroll_offset(move |at| {
                        sx.set([-at.offset[0], 0.0]);
                    });
                }
            }
            if let Some(f) = self.scroll_offset.clone() {
                scroll = scroll.chain_scroll_offset(move |at| f(at));
            }
            let scroll = match self.scroll_bar {
                None => scroll.child(list),
                Some(style) => {
                    let v = if self.sticky_headers && style.top_offset() == 0.0 {
                        style.track_offset(self.header_h(), style.end_offset())
                    } else {
                        style
                    };
                    let s = scroll.child(list);
                    if wrap { s.scroll_bar_styled(v) } else { s.scroll_bars_xy_styled(v, style.horizontal()) }
                }
            };
            root.grow(1.0).min_h(0.0).child(scroll)
        };
        if self.focusable {
            root = self.bind.bind_root_key(root.focusable(true).focus_ring(focus_ring.width, focus_ring.offset, self.look.focus), root_key);
        }
        if let Some(ck) = st.cursor_key() {
            root = root.active_descendant(ck);
        }
        if let Some(f) = st.sticky() {
            root = root.child(self.file_header(s, st, f, true).key("sticky").absolute(0.0, 0.0).w_full());
        }
        root
    }

    /// How wide unwrapped content is, so the list doesn't change width as rows are built.
    /// Uses measured rendered line widths (cached per `(font, font_epoch)`) so the trailing end
    /// of every line is reachable regardless of platform monospace metrics, wide scripts, tabs,
    /// or custom `code_font` settings.
    /// In split mode, both panes stay inside the viewport while the list grows by the widest
    /// pane's horizontal overflow so `scroll_xy` drives synchronized horizontal scrolling.
    fn content_width(&self, st: &DiffState) -> f32 {
        let l = &self.look;
        let files = st.only().map_or(0..st.files().len(), |f| f..f.saturating_add(1).min(st.files().len()));
        let split = st.mode() == DiffMode::Split;
        let w = st.view_width();
        let half_w = ((w - 1.0) / 2.0).max(0.0);
        let max_w = files
            .map(|f| {
                let line_w = st.file_code_width(f, l.font);
                if line_w <= 0.0 {
                    return 0.0;
                }
                let code_w = line_w + CODE_PAD.0 + CODE_PAD.1;
                if split {
                    let col_w = if st.single_column(f).is_some() { w } else { half_w };
                    (code_w - (col_w - self.gutter_w(st, f)).max(0.0)).max(0.0)
                } else {
                    self.gutter_w(st, f) + code_w
                }
            })
            .fold(0.0f32, f32::max);
        if split { w + max_w } else { max_w }
    }

    /// The most a full-width part of a row (a header, an annotation) spans: the viewport, not
    /// the unwrapped content.
    fn view_w(&self, st: &DiffState, split_half: bool) -> Option<f32> {
        let w = st.view_width();
        (w > 0.0 && !st.wraps()).then_some(if split_half { (w / 2.0).floor() } else { w })
    }

    fn row(&self, s: &dyn Any, st: &DiffState, i: usize) -> El {
        let (Some(&r), Some(k)) = (st.rows.get(i), st.keys.get(i)) else {
            return col();
        };
        let key_buf = k.format_buf();
        let key = key_buf.as_str();
        let base_ver = ((self.look.version, st.rev, st.view_width().to_bits(), self.labels_version, self.a11y_line_labels), self.line_numbers, self.handlers_version);
        let el = match r {
            Row::File(f) => self.file_header(s, st, f as usize, false),
            Row::Note(f) => {
                self.bind.file_note(s, f as usize).unwrap_or_else(|| memo(key, base_ver, || self.note(st, f as usize)))
            }
            Row::Gap { f, gap } => {
                memo(key, (base_ver, self.fold_row, self.bind.has_fetch_text()), || match self.fold_row {
                    FoldRow::Summary => self.gap(st, f as usize, gap as usize),
                    FoldRow::LineInfo => self.line_info(st, f as usize, gap as usize),
                })
            }
            _ if st.edit_row(i)
                || (!st.annotations().is_empty() && self.bind.has_annotation() && st.row_has_annotations(r)) =>
            {
                self.line(s, st, i, self.row_highlights(s, st, r), self.bind.row_marked(s, st, r))
            }
            _ => {
                let split_w = if !st.wraps() && st.mode() == DiffMode::Split { st.view_width().to_bits() } else { 0 };
                let (highlights, marked) = (self.row_highlights(s, st, r), self.bind.row_marked(s, st, r));
                let version = (
                    (self.look.version, st.rev, split_w, self.labels_version, self.a11y_line_labels),
                    (st.row_selected(i, Some(Side::Old)), st.row_selected(i, Some(Side::New)), marked),
                    (st.row_cursor(i), (!st.selects_both_sides()).then(|| st.copy_side()), self.comment_sides(st, r)),
                    (
                        self.trailing_space_on_double_click,
                        self.touch_select_code,
                        self.select_by_numbers,
                        highlights.version(),
                        st.syntax_version(r),
                    ),
                    (self.line_numbers, self.wrap_indent, self.word_break, self.handlers_version),
                );
                memo(key, version, move || self.line(s, st, i, highlights, marked))
            }
        };
        if self.bind.has_decorate_row()
            && let Some(meta) = st.row_meta(i)
        {
            self.bind.decorate_row(s, meta, el)
        } else {
            el
        }
    }

    fn cells<'a>(&self, st: &'a DiffState, r: Row) -> (Option<Cell<'a>>, Option<Cell<'a>>) {
        let of = |f: u32, h: u32, i: u32| {
            let l = &st.files()[f as usize].hunks[h as usize].lines[i as usize];
            Cell { kind: l.kind, old: l.old, new: l.new, text: &l.text, changes: &l.changes, no_newline: l.no_newline }
        };
        let plain = |kind, old, new, text| Cell { kind, old, new, text, changes: &[], no_newline: false };
        match r {
            Row::Ctx { f, old, new } => {
                let text = st
                    .side_line(f as usize, Side::New, new)
                    .or_else(|| st.side_line(f as usize, Side::Old, old))
                    .unwrap_or("");
                (Some(plain(LineKind::Context, Some(old), Some(new), text)), None)
            }
            Row::Line { f, h, i } => (Some(of(f, h, i)), None),
            Row::Pair { f, h, del, add } => (Some(of(f, h, del)), Some(of(f, h, add))),
            Row::EditTail { f, new } => {
                let kind = if st.files()[f as usize].hunks.is_empty() { LineKind::Context } else { LineKind::Added };
                (Some(plain(kind, None, Some(new), "")), None)
            }
            _ => (None, None),
        }
    }

    fn line(
        &self,
        s: &dyn Any,
        st: &DiffState,
        i: usize,
        highlights: marks::RowHighlights,
        marked: (bool, bool),
    ) -> El {
        let Some(&r) = st.rows.get(i) else { return col() };
        let f = r.file();
        let (a, b) = self.cells(st, r);
        let Some(a) = a else { return col() };
        let line = match st.mode() {
            DiffMode::Unified => self.unified(st, i, f, a, highlights.new, marked.0 || marked.1),
            DiffMode::Split => {
                let (old, new) = match (b, a.kind) {
                    (Some(b), _) => (Some(a), Some(b)),
                    (None, LineKind::Removed) => (Some(a), None),
                    (None, LineKind::Added) => (None, Some(a)),
                    (None, LineKind::Context) if a.old.is_none() => (None, Some(a)),
                    (None, LineKind::Context) => (Some(a), Some(a)),
                };
                self.split(st, i, f, old, new, highlights, marked)
            }
        };
        if !self.bind.has_annotation() {
            return line;
        }
        let side_anns = |side: Side| {
            st.row_line(r, side).into_iter().flat_map(move |n| st.annotations_at(f, LineRef::new(side, n)))
        };
        let render = |a: &Annotation| self.bind.annotation(s, a).map(|el| note(el, a));
        let (old, new): (Vec<El>, Vec<El>) =
            (side_anns(Side::Old).filter_map(render).collect(), side_anns(Side::New).filter_map(render).collect());
        if old.is_empty() && new.is_empty() {
            return line;
        }
        let pin = |e: El| if let Some(w) = self.view_w(st, false) { e.w(w).sticky_left(0.0) } else { e };
        let mut out = col().w_full().child(line.key("line"));
        match st.mode() {
            DiffMode::Unified => {
                // An unchanged line's annotations from either side, once.
                let mut seen: std::collections::HashSet<String, std::hash::BuildHasherDefault<rune_motion::Fx>> =
                    std::collections::HashSet::default();
                let all = side_anns(Side::Old).chain(side_anns(Side::New)).filter(|a| seen.insert(a.id.clone()));
                out = out.child(pin(col().key("notes").w_full()).children(all.filter_map(render)));
            }
            DiffMode::Split => {
                let single = st.single_column(f);
                let half = |key: &'static str, els: Vec<El>| {
                    let mut c = col().key(key).w_frac(if single.is_some() { 1.0 } else { 0.5 }).min_w(0.0);
                    if let Some(w) = self.view_w(st, single.is_none()) {
                        c = c.max_w(w);
                    }
                    c.children(els)
                };
                let notes = pin(row().key("notes").w_full().items_start());
                out = out.child(match single {
                    Some(Side::Old) => notes.child(half("old", old)),
                    Some(Side::New) => notes.child(half("new", new)),
                    None => notes.child(half("old", old)).child(half("new", new)),
                });
            }
        }
        out
    }
}
