//! Drawing a [`DiffState`]: a virtual list of file headers, hunk separators and lines, a
//! sticky header for the file being read, and the handlers that feed selection, expansion and
//! the reading position back into the state.

use std::any::Any;
use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;

use rune::{Drag, El, GrowthSpec, Icon, ScrollSpec, TextHighlight, Tx, col, memo, row};

use super::model::{LineKind, Side};
use super::state::{Annotation, DiffMode, DiffState, Expand, LineRange, LineRef, Row};
use crate::{FindHighlightColors, Kit, ScrollBar, ScrollBarStyle};

mod actions;
mod chrome;
mod edit;
mod labels;
mod line_info;
mod look;
mod marks;
mod rows;
mod spans;

pub use edit::DiffEdit;
pub use labels::DiffLabel;
pub use line_info::FoldRow;
pub use look::DiffLook;
pub use marks::Mark;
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
type GetMut<S> = Rc<dyn Fn(&mut S) -> &mut DiffState>;
type AnnotateFn<S> = Rc<dyn Fn(&S, &Annotation) -> El>;
type FileHeaderFn<S> = Rc<dyn Fn(&S, usize, bool) -> El>;
type HeaderFn<S> = Rc<dyn Fn(&S, usize) -> El>;
type SelectFn<S> = Rc<dyn Fn(&mut S, Option<LineRange>, &mut Tx)>;
type CommentFn<S> = Rc<dyn Fn(&mut S, LineRange, &mut Tx)>;
type CommentFilterFn = Rc<dyn Fn(usize, LineRef) -> bool>;
type VisibleFileFn<S> = Rc<dyn Fn(&mut S, usize)>;
type FileToggleFn<S> = Rc<dyn Fn(&mut S, usize, bool, &mut Tx)>;

trait DiffBind {
    fn has_comment(&self) -> bool;
    fn can_comment(&self, f: usize, at: LineRef) -> bool;
    fn has_annotation(&self) -> bool;
    fn has_highlights(&self) -> bool;
    fn line_highlights(&self, s: &dyn Any, f: usize, at: LineRef, colors: Option<&FindHighlightColors>) -> Vec<TextHighlight>;
    fn file_header(&self, s: &dyn Any, f: usize, collapsed: bool) -> Option<El>;
    fn header_action(&self, s: &dyn Any, f: usize) -> Option<El>;
    fn annotation(&self, s: &dyn Any, a: &Annotation) -> Option<El>;
    fn bind_list(&self, list: El, count: usize, view: Rc<View>) -> El;
    fn bind_number_drag(&self, el: El, drag: GutterDrag) -> El;
    fn bind_plus(&self, el: El, f: usize, at: LineRef) -> El;
    fn bind_code_hover(&self, el: El, side: Side, cell: String) -> El;
    fn bind_expand(&self, el: El, f: usize, gap: usize, how: Expand, shift_all: bool) -> El;
    fn bind_expand_both(&self, el: El, f: usize, gap: usize, first: bool, last: bool) -> El;
    fn bind_toggle_file(&self, el: El, f: usize, sticky: bool) -> El;
    fn bind_root_key(&self, el: El, root_key: String) -> El;
    fn bind_field(&self, el: El) -> El;
    fn bind_place(&self, el: El, f: usize, line: u32, adv: f32) -> El;
}

struct DiffHandlers<S> {
    get: Get<S>,
    get_mut: GetMut<S>,
    annotation: Option<AnnotateFn<S>>,
    file_header: Option<FileHeaderFn<S>>,
    header: Option<HeaderFn<S>>,
    on_select: Option<SelectFn<S>>,
    on_comment: Option<CommentFn<S>>,
    comment_filter: Option<CommentFilterFn>,
    on_visible_file: Option<VisibleFileFn<S>>,
    on_file_toggle: Option<FileToggleFn<S>>,
    on_edit: Option<edit::EditFn<S>>,
    marks: Option<marks::MarksFn<S>>,
    text_highlights: Option<marks::HighlightsFn<S>>,
}

impl<S: 'static> DiffBind for DiffHandlers<S> {
    fn has_comment(&self) -> bool { self.on_comment.is_some() }
    fn can_comment(&self, f: usize, at: LineRef) -> bool {
        self.on_comment.is_some() && self.comment_filter.as_ref().is_none_or(|allow| allow(f, at))
    }
    fn has_annotation(&self) -> bool { self.annotation.is_some() }
    fn has_highlights(&self) -> bool { self.marks.is_some() || self.text_highlights.is_some() }
    fn line_highlights(&self, s: &dyn Any, f: usize, at: LineRef, colors: Option<&FindHighlightColors>) -> Vec<TextHighlight> {
        let s = s.downcast_ref::<S>().expect("diff view state type mismatch");
        marks::collect_line_highlights(s, f, at, self.marks.as_ref(), self.text_highlights.as_ref(), colors)
    }

    fn file_header(&self, s: &dyn Any, f: usize, collapsed: bool) -> Option<El> {
        let s = s.downcast_ref::<S>().expect("diff view state type mismatch");
        self.file_header.as_ref().map(|h| h(s, f, collapsed))
    }

    fn header_action(&self, s: &dyn Any, f: usize) -> Option<El> {
        let s = s.downcast_ref::<S>().expect("diff view state type mismatch");
        self.header.as_ref().map(|h| h(s, f))
    }

    fn annotation(&self, s: &dyn Any, a: &Annotation) -> Option<El> {
        let s = s.downcast_ref::<S>().expect("diff view state type mismatch");
        self.annotation.as_ref().map(|build| build(s, a))
    }

    fn bind_list(&self, list: El, count: usize, view: Rc<View>) -> El {
        let (get, row_get, vis_mut, on_file) = (self.get.clone(), self.get.clone(), self.get_mut.clone(), self.on_visible_file.clone());
        list.virtual_rows(count, view.look.line_h(), keys(get), move |s: &S, i| view.row(s, row_get(s), i))
            .on_visible_rows(move |s: &mut S, rows| {
                let (reported, sticky_changed) = vis_mut(s).set_visible_rows(rows);
                if let (Some(f), Some(cb)) = (reported, &on_file) {
                    cb(s, f);
                    return true;
                }
                sticky_changed
            })
    }

    fn bind_number_drag(&self, el: El, drag: GutterDrag) -> El {
        let (get, on_select) = (self.get_mut.clone(), self.on_select.clone());
        el.on_drag(move |s: &mut S, d: &mut Drag, tx| {
            if let Some(sel) = number_drag(get(s), d, tx, drag)
                && let Some(cb) = &on_select
            {
                cb(s, sel, tx);
            }
        })
    }

    fn bind_plus(&self, el: El, f: usize, at: LineRef) -> El {
        let (get, cb, filter) = (self.get_mut.clone(), self.on_comment.clone(), self.comment_filter.clone());
        el.on_press_tx(move |s: &mut S, tx| {
            if filter.as_ref().is_some_and(|allow| !allow(f, at)) {
                return;
            }
            let lines = comment_lines(get(s), f, at);
            if let Some(cb) = &cb {
                cb(s, lines, tx);
            }
        })
    }

    fn bind_code_hover(&self, el: El, side: Side, cell: String) -> El {
        let get = self.get_mut.clone();
        el.on_hover_change(move |s: &mut S, inside, tx: &mut Tx| {
            if !get(s).hover_text(side, &cell, inside) { tx.live_only(); }
        })
    }

    fn bind_expand(&self, el: El, f: usize, gap: usize, how: Expand, shift_all: bool) -> El {
        let get = self.get_mut.clone();
        el.on_press_tx(move |s: &mut S, tx: &mut Tx| {
            let how = if shift_all && tx.mods().shift { Expand::All } else { how };
            get(s).expand(f, gap, how);
        })
    }

    fn bind_expand_both(&self, el: El, f: usize, gap: usize, first: bool, last: bool) -> El {
        let get = self.get_mut.clone();
        el.on_press_tx(move |s: &mut S, _| expand_ends(get(s), f, gap, first, last))
    }

    fn bind_toggle_file(&self, el: El, f: usize, sticky: bool) -> El {
        let (get, on_toggle) = (self.get_mut.clone(), self.on_file_toggle.clone());
        el.on_press_tx(move |s: &mut S, tx| {
            if let Some(expanded) = toggle_file(get(s), f, sticky, tx)
                && let Some(cb) = &on_toggle
            {
                cb(s, f, expanded, tx);
            }
        })
    }

    fn bind_root_key(&self, el: El, root_key: String) -> El {
        let (get, on_select, on_comment, filter) = (
            self.get_mut.clone(),
            self.on_select.clone(),
            self.on_comment.clone(),
            self.comment_filter.clone(),
        );
        el.on_key(move |s: &mut S, ev, tx| {
            handle_view_key(s, ev, tx, &root_key, &get, on_select.as_ref(), on_comment.as_ref(), filter.as_ref())
        })
    }

    fn bind_field(&self, el: El) -> El { edit::bind_field(self, el) }
    fn bind_place(&self, el: El, f: usize, line: u32, adv: f32) -> El { edit::bind_place(self, el, f, line, adv) }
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
/// # use rune_kit::{Kit, diff::{Annotation, DiffState, DiffView, LineRange}};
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
    fold_row: FoldRow,
    header_height: Option<f32>,
    trailing_space_on_double_click: bool,
    look: look::LookSpec,
    labels: Option<labels::LabelsFn>,
    scroll_bar: DiffScrollBar,
    handlers: DiffHandlers<S>,
}

impl<S: 'static> DiffView<S> {
    pub fn new(get: impl Fn(&S) -> &DiffState + 'static, get_mut: impl Fn(&mut S) -> &mut DiffState + 'static) -> DiffView<S> {
        DiffView {
            key: "diff".into(),
            focusable: false,
            fold_row: FoldRow::default(),
            header_height: None,
            trailing_space_on_double_click: false,
            look: look::LookSpec::default(),
            labels: None,
            scroll_bar: DiffScrollBar::None,
            handlers: DiffHandlers {
                get: Rc::new(get),
                get_mut: Rc::new(get_mut),
                annotation: None,
                file_header: None,
                header: None,
                on_select: None,
                on_comment: None,
                comment_filter: None,
                on_visible_file: None,
                on_file_toggle: None,
                on_edit: None,
                marks: None,
                text_highlights: None,
            },
        }
    }

    /// The view's element key (`"diff"` by default); give each diff in a window its own.
    pub fn key(mut self, key: impl Into<String>) -> Self { self.key = key.into(); self }

    /// How folded unchanged lines draw: [`FoldRow::Summary`] by default, or Pierre's
    /// [`FoldRow::LineInfo`] as OpenCode Desktop's review has them.
    pub fn fold_row(mut self, fold_row: FoldRow) -> Self { self.fold_row = fold_row; self }

    /// Whether double-clicking a word in a code line on Windows also selects immediately following
    /// spaces and tabs
    /// ([`El::trailing_space_on_double_click`](rune::El::trailing_space_on_double_click)).
    /// Defaults to `false` so code words select without trailing whitespace; pass `true` to
    /// restore Windows' prose default. Comment annotations are unaffected.
    pub fn trailing_space_on_double_click(mut self, on: bool) -> Self {
        self.trailing_space_on_double_click = on;
        self
    }

    /// Localise or rename every visible and accessible string `DiffView` emits.
    ///
    /// Returning `None` (or an empty or whitespace-only string) keeps the default English text
    /// for that [`DiffLabel`].
    ///
    /// ```
    /// # use rune_kit::{Kit, diff::{DiffLabel, DiffState, DiffView}};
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
    pub fn annotation(mut self, f: impl Fn(&S, &Annotation) -> El + 'static) -> Self { self.handlers.annotation = Some(Rc::new(f)); self }

    /// Replace the built-in file header for each file (called with the app state, the
    /// file's index in [`DiffState::files`], and whether it is currently collapsed).
    ///
    /// The built-in header background fill and top/bottom 1-point rules are omitted so the app
    /// owns the band's chrome (give the custom header an opaque fill so scrolled code does not
    /// show through behind the sticky overlay). The band defaults to 44 points (scaled by
    /// `Kit::text_scale`); call [`Self::header_height`] to match a custom header's height or
    /// `0.0` to hide file headers altogether. `DiffView` keeps the heading accessible label,
    /// horizontal left-pinning in unwrapped mode, and the sticky top header overlay while the
    /// height is positive. Collapse files from the custom header via
    /// [`DiffState::set_collapsed`]. When set, [`Self::header_actions`] is ignored.
    ///
    /// ```
    /// # use rune::{row, text};
    /// # use rune_kit::{Kit, diff::{DiffState, DiffView}};
    /// # struct App { diff: DiffState }
    /// # let s = &App { diff: DiffState::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
    ///     .file_header(|s: &App, file, collapsed| {
    ///         let path = s.diff.files()[file].path().to_owned();
    ///         row().w_full().h_full().px(10.0).items_center()
    ///             .on_press(move |s: &mut App| s.diff.set_collapsed(file, !collapsed))
    ///             .child(text(path))
    ///     })
    ///     .build(s, &k)
    /// # ;
    /// ```
    pub fn file_header(mut self, f: impl Fn(&S, usize, bool) -> El + 'static) -> Self {
        self.handlers.file_header = Some(Rc::new(f));
        self
    }

    /// Extra controls at the end of each file's header (a "viewed" toggle, a menu), by file.
    pub fn header_actions(mut self, f: impl Fn(&S, usize) -> El + 'static) -> Self { self.handlers.header = Some(Rc::new(f)); self }

    /// Called when a click, shift-click or drag on the line numbers ends, with the selection.
    pub fn on_select(mut self, f: impl Fn(&mut S, Option<LineRange>, &mut Tx) + 'static) -> Self { self.handlers.on_select = Some(Rc::new(f)); self }

    /// Show a "+" by the line numbers of the hovered line, and call `f` with the lines it
    /// stands for when pressed: the selection when the line is in it, else that line.
    pub fn on_comment(mut self, f: impl Fn(&mut S, LineRange, &mut Tx) + 'static) -> Self { self.handlers.on_comment = Some(Rc::new(f)); self }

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
    pub fn on_visible_file(mut self, f: impl Fn(&mut S, usize) + 'static) -> Self { self.handlers.on_visible_file = Some(Rc::new(f)); self }

    /// Called when the user expands (`expanded == true`) or collapses (`expanded == false`) a
    /// file through the built-in file header or sticky header toggle button (pointer, keyboard,
    /// or assistive `Click` / `Expand` / `Collapse` action), after [`DiffState`] has updated and
    /// any sticky-header scroll-to-file has been queued.
    ///
    /// Does not fire on programmatic [`DiffState::set_collapsed`] or
    /// [`DiffState::scroll_to_line`] calls, and is unused when [`Self::file_header`] replaces
    /// the built-in header.
    ///
    /// ```
    /// # use rune_kit::{Kit, diff::{DiffState, DiffView}};
    /// # struct App { diff: DiffState }
    /// # impl App { fn load_patch(&mut self, _: usize) {} }
    /// # let s = &App { diff: DiffState::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
    ///     .on_file_toggle(|s: &mut App, file, expanded, _| {
    ///         if expanded {
    ///             s.load_patch(file);
    ///         }
    ///     })
    ///     .build(s, &k)
    /// # ;
    /// ```
    pub fn on_file_toggle(mut self, f: impl Fn(&mut S, usize, bool, &mut Tx) + 'static) -> Self {
        self.handlers.on_file_toggle = Some(Rc::new(f));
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
            fold_row: self.fold_row,
            header_height: self.header_height,
            trailing_space_on_double_click: self.trailing_space_on_double_click,
            labels: self.labels,
            labels_version,
            scroll_bar,
            find_colors,
            bind: Box::new(self.handlers),
        });
        view.build_root(st, self.key, s)
    }
}

/// The row-key closure for [`El::virtual_rows`], borrowing the keys from the state.
fn keys<S: 'static>(get: Get<S>) -> impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static {
    move |s, i| Cow::Borrowed(get(s).keys[i].as_str())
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
    fold_row: FoldRow,
    header_height: Option<f32>,
    trailing_space_on_double_click: bool,
    labels: Option<labels::LabelsFn>,
    labels_version: u64,
    scroll_bar: Option<ScrollBarStyle>,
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

    fn comment_sides(&self, st: &DiffState, r: Row) -> (bool, bool) {
        if !self.bind.has_comment() {
            return (false, false);
        }
        let f = r.file();
        let can = |side: Side| st.row_line(r, side).is_some_and(|n| self.bind.can_comment(f, LineRef::new(side, n)));
        (can(Side::Old), can(Side::New))
    }

    fn unified_comment_target(&self, f: usize, c: Cell<'_>) -> Option<LineRef> {
        if !self.bind.has_comment() {
            return None;
        }
        let new = c.new.map(|n| LineRef::new(Side::New, n)).filter(|&at| self.bind.can_comment(f, at));
        new.or_else(|| c.old.map(|n| LineRef::new(Side::Old, n)).filter(|&at| self.bind.can_comment(f, at)))
    }

    fn build_root(self: &Rc<Self>, st: &DiffState, key: String, s: &dyn Any) -> El {
        let wrap = st.wraps();
        let split_unwrapped = !wrap && st.mode() == DiffMode::Split;
        let scroll_path = if self.scroll_bar.is_some() { format!("{key}/scroll-scroll-area/scroll") } else { format!("{key}/scroll") };
        if !wrap && let Some(r) = rune::memo::layout(&scroll_path) {
            st.set_viewport(r);
        }
        st.set_line_height(self.look.line_h());
        st.set_header_height(self.header_height);
        st.set_text_scale(self.look.scale);
        st.set_view_scope(&key, &scroll_path);
        st.set_has_annotation(self.bind.has_annotation());
        let count = st.rows.len();
        let mut list = col().key("rows").w_full().growth(GrowthSpec::default()).selection_group(true).role("list").label(self.label(DiffLabel::List));
        if !wrap {
            list = list.min_w(self.content_width(st).max(st.view_width()));
        }
        let list = self.bind.bind_list(list, count, self.clone()).virtual_rows_version(st.keys_rev);
        let scroll = col().key("scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: false });
        let scroll = if wrap {
            scroll
        } else if split_unwrapped {
            let sx = st.split_scroll_x().clone();
            scroll.scroll_xy().on_scroll_offset(move |at| {
                sx.set([-at.offset[0], 0.0]);
            })
        } else {
            scroll.scroll_xy()
        };
        let scroll = scroll.child(list);
        let scroll = match self.scroll_bar {
            None => scroll,
            Some(style) => {
                // Keep the vertical track below the sticky file header unless the caller
                // set a custom top offset, so the sticky overlay never covers the top of the thumb.
                let v = if style.top_offset() == 0.0 { style.track_offset(self.header_h(), style.end_offset()) } else { style };
                if wrap { scroll.scroll_bar_styled(v) } else { scroll.scroll_bars_xy_styled(v, style.horizontal()) }
            }
        };
        // Code reads left to right in any window: gutters at the left, old before new.
        let root_key = key.clone();
        let mut root = col().key(key).dir(rune::Direction::Ltr).w_full().grow(1.0).min_h(0.0).fill(self.look.bg).child(scroll);
        if self.focusable {
            root = self.bind.bind_root_key(root.focusable(true).focus_ring(2.0, -2.0, self.look.focus), root_key);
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
        if st.mode() == DiffMode::Split {
            let w = st.view_width();
            let half_w = ((w - 1.0) / 2.0).max(0.0);
            let overflow = (0..st.files().len())
                .map(|f| {
                    let line_w = st.file_code_width(f, l.font);
                    if line_w <= 0.0 {
                        return 0.0;
                    }
                    let code_w = line_w + CODE_PAD.0 + CODE_PAD.1;
                    let col_w = if st.single_column(f).is_some() { w } else { half_w };
                    let avail = (col_w - self.gutter_w(st, f)).max(0.0);
                    (code_w - avail).max(0.0)
                })
                .fold(0.0f32, f32::max);
            return w + overflow;
        }
        (0..st.files().len())
            .map(|f| {
                let line_w = st.file_code_width(f, l.font);
                if line_w <= 0.0 {
                    return 0.0;
                }
                BAR + 2.0 * l.number_w(st.digits(f)) + line_w + CODE_PAD.0 + CODE_PAD.1
            })
            .fold(0.0f32, f32::max)
    }

    /// The most a full-width part of a row (a header, an annotation) spans: the viewport, not
    /// the unwrapped content.
    fn view_w(&self, st: &DiffState, split_half: bool) -> Option<f32> {
        let w = st.view_width();
        (w > 0.0 && !st.wraps()).then_some(if split_half { (w / 2.0).floor() } else { w })
    }

    fn row(&self, s: &dyn Any, st: &DiffState, i: usize) -> El {
        let r = st.rows[i];
        let key = st.keys[i].as_str();
        match r {
            Row::File(f) => self.file_header(s, st, f as usize, false),
            Row::Note(f) => memo(key, (self.look.version, st.rev, st.view_width().to_bits(), self.labels_version), || self.note(st, f as usize)),
            Row::Gap { f, gap } => memo(key, (self.look.version, st.rev, st.view_width().to_bits(), self.fold_row, self.labels_version), || match self.fold_row {
                FoldRow::Summary => self.gap(st, f as usize, gap as usize),
                FoldRow::LineInfo => self.line_info(st, f as usize, gap as usize),
            }),
            _ if st.edit_row(i) || (!st.annotations().is_empty() && self.bind.has_annotation() && self.annotated(st, r)) => {
                self.line(s, st, i, self.row_highlights(s, st, r))
            }
            _ => {
                let split_w = if !st.wraps() && st.mode() == DiffMode::Split { st.view_width().to_bits() } else { 0 };
                let highlights = self.row_highlights(s, st, r);
                let version = (
                    self.look.version,
                    st.rev,
                    split_w,
                    (st.row_selected(i, Some(Side::Old)), st.row_selected(i, Some(Side::New))),
                    st.row_cursor(i),
                    st.copy_side(),
                    self.comment_sides(st, r),
                    self.labels_version,
                    self.trailing_space_on_double_click,
                    highlights.version(),
                );
                memo(key, version, move || self.line(s, st, i, highlights))
            }
        }
    }

    fn annotated(&self, st: &DiffState, r: Row) -> bool {
        st.row_has_annotations(r)
    }

    fn cells<'a>(&self, st: &'a DiffState, r: Row) -> (Option<Cell<'a>>, Option<Cell<'a>>) {
        let of = |f: u32, h: u32, i: u32| {
            let l = &st.files()[f as usize].hunks[h as usize].lines[i as usize];
            Cell { kind: l.kind, old: l.old, new: l.new, text: &l.text, changes: &l.changes, no_newline: l.no_newline }
        };
        match r {
            Row::Ctx { f, old, new } => {
                let text = st.side_line(f as usize, Side::New, new).or_else(|| st.side_line(f as usize, Side::Old, old)).unwrap_or("");
                let c = Cell { kind: LineKind::Context, old: Some(old), new: Some(new), text, changes: &[], no_newline: false };
                (Some(c), None)
            }
            Row::Line { f, h, i } => (Some(of(f, h, i)), None),
            Row::Pair { f, h, del, add } => (Some(of(f, h, del)), Some(of(f, h, add))),
            Row::EditTail { f, new } => {
                let kind = if st.files()[f as usize].hunks.is_empty() { LineKind::Context } else { LineKind::Added };
                (Some(Cell { kind, old: None, new: Some(new), text: "", changes: &[], no_newline: false }), None)
            }
            _ => (None, None),
        }
    }

    fn line(&self, s: &dyn Any, st: &DiffState, i: usize, highlights: marks::RowHighlights) -> El {
        let r = st.rows[i];
        let f = r.file();
        let (a, b) = self.cells(st, r);
        let Some(a) = a else { return col() };
        let line = match st.mode() {
            DiffMode::Unified => self.unified(st, i, f, a, highlights.new),
            DiffMode::Split => {
                let (old, new) = match (b, a.kind) {
                    (Some(b), _) => (Some(a), Some(b)),
                    (None, LineKind::Removed) => (Some(a), None),
                    (None, LineKind::Added) => (None, Some(a)),
                    (None, LineKind::Context) if a.old.is_none() => (None, Some(a)),
                    (None, LineKind::Context) => (Some(a), Some(a)),
                };
                self.split(st, i, f, old, new, highlights)
            }
        };
        if !self.bind.has_annotation() {
            return line;
        }
        let notes = |side: Side| -> Vec<El> {
            st.row_line(r, side).map_or(Vec::new(), |n| {
                st.annotations_at(f, LineRef::new(side, n))
                    .filter_map(|a| self.bind.annotation(s, a).map(|el| note(el, a)))
                    .collect()
            })
        };
        let (old, new) = (notes(Side::Old), notes(Side::New));
        if old.is_empty() && new.is_empty() {
            return line;
        }
        let mut out = col().w_full().child(line.key("line"));
        match st.mode() {
            DiffMode::Unified => {
                let mut c = col().key("notes").w_full();
                if let Some(w) = self.view_w(st, false) {
                    c = c.w(w).sticky_left(0.0);
                }
                // An unchanged line's annotations from either side, once.
                let mut seen = std::collections::HashSet::new();
                let all = st
                    .row_line(r, Side::Old)
                    .into_iter()
                    .flat_map(|n| st.annotations_at(f, LineRef::new(Side::Old, n)))
                    .chain(st.row_line(r, Side::New).into_iter().flat_map(|n| st.annotations_at(f, LineRef::new(Side::New, n))))
                    .filter(|a| seen.insert(a.id.clone()));
                out = out.child(c.children(all.filter_map(|a| self.bind.annotation(s, a).map(|el| note(el, a)))));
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
                let mut notes = row().key("notes").w_full().items_start();
                if let Some(w) = self.view_w(st, false) {
                    notes = notes.w(w).sticky_left(0.0);
                }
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
