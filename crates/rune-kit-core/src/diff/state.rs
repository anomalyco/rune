//! What a diff view shows and where: the rows files, hunks and expanded ranges make, the
//! selection, annotations, the side text selection copies, and the reading position.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use super::copy::CopySide;
use super::edit::Editing;
use super::{DiffMode, FileDiff, LineRef, Side};
use crate::line_selection::{Column, LineEvent, LinePoint, LineSelection, Lines};
use crate::syntax::Highlighter;

mod chunks;
mod cursor;
mod edit;
mod layout;
mod measure;
mod nav;
mod prepared;

pub use cursor::DiffAction;
pub use prepared::{DiffHighlightProvider, DiffRowKind, DiffRowMeta, PreparedDiff, ProvidedHighlights};

/// UI-thread shared file-diff vector: O(1) clone across viewers/caches and O(1) unwrap for off-UI drop.
pub type SharedFileDiffs = Rc<Vec<FileDiff>>;

pub(super) fn empty_shared_files() -> SharedFileDiffs {
    thread_local! { static EMPTY: SharedFileDiffs = Rc::new(Vec::new()); }
    EMPTY.with(Rc::clone)
}

use chunks::ChunkCache;
pub(crate) use layout::CompactDiffKey;
#[cfg(test)]
use layout::DiffKeyKind;
use layout::gaps_with_len;
pub(crate) use measure::mono_advance;
use prepared::{AttachedText, FileMetrics, GapEvent, GapFold, GapReveal, is_file_monotonic};

/// Selected lines of one file, from where the selection started to where it ends (either
/// way round), as a click, shift-click or drag down the line numbers makes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LineRange {
    pub file: usize,
    pub start: LineRef,
    pub end: LineRef,
}

impl LineRange {
    /// One line.
    pub fn line(file: usize, at: LineRef) -> LineRange {
        LineRange { file, start: at, end: at }
    }

    /// The range as the line-selection gesture keeps it.
    pub fn lines(self) -> Lines<DiffLine> {
        Lines { start: DiffLine { file: self.file, at: self.start }, end: DiffLine { file: self.file, at: self.end } }
    }
}

impl From<Lines<DiffLine>> for LineRange {
    fn from(l: Lines<DiffLine>) -> LineRange {
        LineRange { file: l.start.file, start: l.start.at, end: l.end.at }
    }
}

/// A line of one file of a diff: what the line-selection gesture runs between. A selection
/// stays in one file and may cross from one side to the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DiffLine {
    pub file: usize,
    pub at: LineRef,
}

impl LinePoint for DiffLine {
    fn joins(&self, other: &DiffLine) -> bool {
        self.file == other.file
    }
}

/// A widget the app shows under a line, such as a review comment or a composer. The app
/// builds it from `id` (see [`DiffView::annotation`](super::DiffView::annotation)).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Annotation {
    pub file: usize,
    pub at: LineRef,
    pub id: String,
}

impl Annotation {
    pub fn new(file: usize, at: LineRef, id: impl Into<String>) -> Annotation {
        Annotation { file, at, id: id.into() }
    }
}

/// Which way an unchanged range between hunks opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expand {
    /// Twenty lines up from the hunk below it.
    Up,
    /// Twenty lines down from the hunk above it.
    Down,
    /// All of it.
    All,
}

impl Expand {
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Expand::Up => "Up",
            Expand::Down => "Down",
            Expand::All => "All",
        }
    }
}

/// Lines one expand step reveals.
pub const EXPAND_STEP: u32 = 20;

/// Row heights in points. Lines are fixed unless they wrap or carry annotations.
pub(crate) const LINE_H: f32 = 20.0;
pub(crate) const HEADER_H: f32 = 44.0;
pub(crate) const GAP_H: f32 = 32.0;
pub(crate) const NOTE_H: f32 = 40.0;

/// One row of the virtual list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Row {
    /// A file's header.
    File(u32),
    /// A file with no lines to show: binary, or only renamed or re-moded.
    Note(u32),
    /// The unchanged range before hunk `gap` (the last one: after the last hunk), with its
    /// expand buttons and the hunk's header.
    Gap { f: u32, gap: u32 },
    /// An unchanged line revealed from a range, by its old and new numbers.
    Ctx { f: u32, old: u32, new: u32 },
    /// Line `i` of hunk `h`. In split mode, one without a partner on the other side.
    Line { f: u32, h: u32, i: u32 },
    /// Split mode: removed line `del` beside added line `add`, both of hunk `h`.
    Pair { f: u32, h: u32, del: u32, add: u32 },
    /// Empty trailing new-side line kept visible while editing (e.g. an empty file or after
    /// breaking a line that lacks a trailing newline).
    EditTail { f: u32, new: u32 },
}

impl Row {
    pub(crate) fn file(self) -> usize {
        match self {
            Row::File(f)
            | Row::Note(f)
            | Row::Gap { f, .. }
            | Row::Ctx { f, .. }
            | Row::Line { f, .. }
            | Row::Pair { f, .. }
            | Row::EditTail { f, .. } => f as usize,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct FileUi {
    collapsed: bool,
    folds: Vec<GapFold>,
}

/// An unchanged range before a hunk: its first old and new line numbers and its length
/// (`None` when unknown: after the last hunk without the whole text).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Gap {
    pub(crate) old: u32,
    pub(crate) new: u32,
    pub(crate) len: Option<u32>,
}

/// A diff and everything about how it is shown: the app keeps one in its state and
/// [`DiffView`](super::DiffView) draws it.
pub struct DiffState {
    text_scale: std::cell::Cell<f32>,
    files: SharedFileDiffs,
    sole_sides: Vec<Option<Side>>,
    ui: Vec<FileUi>,
    mode: DiffMode,
    wrap: bool,
    only: Option<usize>,
    annotations: Vec<Annotation>,
    by_line: HashMap<(u32, Side, u32), Vec<u32>>,
    lines: LineSelection<DiffLine>,
    cursor: Option<DiffLine>,
    cursor_side: Side,
    cursor_before_drag: Option<DiffLine>,
    has_annotation: std::cell::Cell<bool>,
    copy: CopySide,
    highlighter: Highlighter,
    highlight_provider: Option<Rc<dyn DiffHighlightProvider>>,
    chunks: RefCell<ChunkCache>,
    attached_texts: HashMap<usize, AttachedText>,
    side_lines: Vec<Vec<[Vec<u32>; 2]>>,
    hunks_ordered: Vec<[bool; 2]>,
    monotonic: Vec<bool>,
    gaps: Vec<Vec<Gap>>,
    digits: Vec<u32>,
    file_widths: RefCell<Option<measure::MeasuredWidths>>,
    split_scroll_x: rune::Live<[f32; 2]>,
    pub(crate) rows: Vec<Row>,
    pub(crate) keys: Vec<CompactDiffKey>,
    file_rows: Vec<u32>,
    hunk_rows: Vec<u32>,
    pub(crate) rev: u64,
    pub(crate) keys_rev: u64,
    visible_rows: std::ops::Range<usize>,
    view_w: std::cell::Cell<f32>,
    pub(crate) mono_adv: std::cell::Cell<f32>,
    line_h: std::cell::Cell<f32>,
    header_h: std::cell::Cell<Option<f32>>,
    sticky_enabled: std::cell::Cell<bool>,
    view_scope: RefCell<ViewScope>,
    visible: usize,
    reported: Option<usize>,
    nav: Option<u32>,
    edit: Option<Editing>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct ViewScope {
    pub(super) root: String,
    pub(super) rows: String,
}

impl std::fmt::Debug for DiffState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiffState")
            .field("files", &self.files.len())
            .field("rows", &self.rows.len())
            .field("mode", &self.mode)
            .finish()
    }
}

impl Default for DiffState {
    fn default() -> DiffState {
        DiffState::new(Vec::new())
    }
}

impl DiffState {
    pub(super) fn empty() -> DiffState {
        DiffState {
            files: empty_shared_files(),
            sole_sides: Vec::new(),
            ui: Vec::new(),
            mode: DiffMode::Unified,
            wrap: false,
            only: None,
            annotations: Vec::new(),
            by_line: HashMap::new(),
            lines: LineSelection::default(),
            cursor: None,
            cursor_side: Side::New,
            cursor_before_drag: None,
            has_annotation: std::cell::Cell::new(false),
            copy: CopySide::default(),
            highlighter: Highlighter::builtin(),
            highlight_provider: None,
            chunks: RefCell::new(ChunkCache::default()),
            attached_texts: HashMap::new(),
            side_lines: Vec::new(),
            hunks_ordered: Vec::new(),
            monotonic: Vec::new(),
            gaps: Vec::new(),
            digits: Vec::new(),
            file_widths: RefCell::new(None),
            split_scroll_x: rune::Live::new([0.0, 0.0]),
            rows: Vec::new(),
            keys: Vec::new(),
            file_rows: Vec::new(),
            hunk_rows: Vec::new(),
            rev: 0,
            keys_rev: 0,
            visible_rows: 0..0,
            view_w: std::cell::Cell::new(0.0),
            mono_adv: std::cell::Cell::new(0.0),
            line_h: std::cell::Cell::new(LINE_H),
            header_h: std::cell::Cell::new(None),
            sticky_enabled: std::cell::Cell::new(true),
            text_scale: std::cell::Cell::new(1.0),
            view_scope: RefCell::new(ViewScope::default()),
            visible: 0,
            reported: None,
            nav: None,
            edit: None,
        }
    }

    pub fn new(files: Vec<FileDiff>) -> DiffState {
        let mut s = DiffState::empty();
        s.set_files(files);
        s
    }

    /// Show `files` instead, every range collapsed again and the selection cleared.
    pub fn set_files(&mut self, files: Vec<FileDiff>) {
        self.set_shared_files(if files.is_empty() { empty_shared_files() } else { Rc::new(files) });
    }

    /// Installs already-shared `files` without cloning hunks or file buffers.
    pub fn set_shared_files(&mut self, files: SharedFileDiffs) {
        let edit = self.edit.take().and_then(|e| {
            let i = files.iter().position(|f| e.matches(f))?;
            e.carry(i, &files[i])
        });
        self.apply_metrics(FileMetrics::compute(&files));
        self.only = None;
        self.files = files;
        if let Some(e) = &edit {
            self.reveal_all(e.file);
        }
        self.edit = edit;
        self.reset_transient(0);
        self.rebuild();
    }

    fn apply_metrics(&mut self, m: FileMetrics) {
        (self.sole_sides, self.ui, self.side_lines, self.hunks_ordered, self.gaps, self.monotonic, self.digits) =
            (m.sole_sides, m.ui, m.side_lines, m.hunks_ordered, m.gaps, m.monotonic, m.digits);
    }

    fn reset_transient(&mut self, visible: usize) {
        self.attached_texts.clear();
        *self.file_widths.borrow_mut() = None;
        self.chunks.borrow_mut().clear();
        self.set_selection(None);
        (self.cursor, self.cursor_before_drag, self.cursor_side) = (None, None, Side::New);
        (self.visible, self.reported, self.visible_rows, self.nav) = (visible, None, 0..0, None);
        self.index_annotations();
    }

    pub fn files(&self) -> &[FileDiff] {
        &self.files
    }
    pub fn shared_files(&self) -> SharedFileDiffs {
        Rc::clone(&self.files)
    }
    pub fn files_ptr(&self) -> usize {
        Rc::as_ptr(&self.files).addr()
    }
    pub fn rev(&self) -> u64 {
        self.rev
    }
    pub fn keys_rev(&self) -> u64 {
        self.keys_rev
    }
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }
    pub fn visible_rows(&self) -> std::ops::Range<usize> {
        self.visible_rows.clone()
    }
    pub fn sticky_file(&self) -> Option<usize> {
        self.sticky()
    }
    pub fn sole_side(&self, file: usize) -> Option<Side> {
        self.sole_sides.get(file).copied().flatten().or_else(|| self.files.get(file)?.sole_side())
    }

    /// Removes and returns owned files (O(1) unwrap when uniquely owned, clones only when shared).
    pub fn take_files(&mut self) -> Vec<FileDiff> {
        let old = std::mem::replace(&mut self.files, empty_shared_files());
        self.set_shared_files(empty_shared_files());
        if old.is_empty() { Vec::new() } else { Rc::unwrap_or_clone(old) }
    }

    /// Consumes `self`, returning the owned file vector iff this state is its sole non-empty owner
    /// (ready for off-UI drop with zero clones), or `None` when empty or shared.
    pub fn into_files(self) -> Option<Vec<FileDiff>> {
        Rc::try_unwrap(self.files).ok().filter(|v| !v.is_empty())
    }

    /// Restricts built rows to `file` (`None`: every file stacked).
    pub fn show_only(&mut self, file: Option<usize>) {
        let file = file.filter(|&f| f < self.files.len());
        if self.only != file {
            self.only = file;
            self.set_selection(None);
            self.cursor = None;
            self.visible = file.unwrap_or(0);
            self.reported = None;
            self.visible_rows = 0..0;
            self.rebuild();
        }
    }

    pub fn only(&self) -> Option<usize> {
        self.only
    }

    pub fn row_meta(&self, index: usize) -> Option<DiffRowMeta> {
        let &r = self.rows.get(index)?;
        let kind = match r {
            Row::File(_) => DiffRowKind::FileHeader,
            Row::Note(_) => DiffRowKind::FileNote,
            Row::Gap { gap, .. } => DiffRowKind::Gap(gap as usize),
            Row::Ctx { .. } | Row::Line { .. } | Row::Pair { .. } | Row::EditTail { .. } => DiffRowKind::Line,
        };
        Some(DiffRowMeta {
            index,
            file: r.file(),
            kind,
            old_line: self.row_line(r, Side::Old),
            new_line: self.row_line(r, Side::New),
        })
    }

    /// The index of the file at `path` (its new path, or old for a deleted file).
    pub fn file_index(&self, path: &str) -> Option<usize> {
        self.files.iter().position(|f| f.path() == path || f.old_path.as_deref() == Some(path))
    }

    /// The raw (unexpanded) text of `file`'s line `at` (`1`-based), from its stored whole text,
    /// its hunks, or an unchanged range.
    pub fn line_text(&self, file: usize, at: LineRef) -> Option<&str> {
        self.side_line(file, at.side, at.line)
    }

    pub fn mode(&self) -> DiffMode {
        self.mode
    }

    /// Switch between unified and split. Rows keep their keys where they can (unchanged and
    /// removed lines), so a switch made in a handler that calls `Tx::motion` springs them to
    /// their new places.
    pub fn set_mode(&mut self, mode: DiffMode) {
        if self.mode != mode {
            self.mode = mode;
            self.rebuild();
        }
    }

    /// In split mode, the one side `file` shows across the whole width, as a single column:
    /// an added file's new side or a deleted file's old side ([`FileDiff::sole_side`]).
    /// `None` in unified mode and for a file with both sides.
    pub fn single_column(&self, file: usize) -> Option<Side> {
        if self.mode != DiffMode::Split {
            return None;
        }
        let side = self.sole_side(file)?;
        if side == Side::Old && self.editing() == Some(file) {
            return None;
        }
        Some(side)
    }

    pub fn wrap(&self) -> bool {
        self.wrap
    }
    pub(crate) fn wraps(&self) -> bool {
        self.wrap
    }

    pub fn set_wrap(&mut self, wrap: bool) {
        if self.wrap != wrap {
            self.wrap = wrap;
            self.rev += 1;
        }
    }

    /// Highlight code with `h` instead of the built-in highlighter.
    pub fn set_highlighter(&mut self, h: Highlighter) {
        self.highlighter = h;
        self.chunks.borrow_mut().clear();
        self.rev += 1;
    }

    /// Installs a non-blocking syntax highlight provider (disabling synchronous chunk lexing).
    pub fn set_highlight_provider(&mut self, provider: Rc<dyn DiffHighlightProvider>) {
        self.highlight_provider = Some(provider);
        self.chunks.borrow_mut().clear();
        self.rev = self.rev.wrapping_add(1);
    }

    pub fn clear_highlight_provider(&mut self) {
        if self.highlight_provider.take().is_some() {
            self.rev = self.rev.wrapping_add(1);
        }
    }

    /// Bumps the view revision so rows re-query settled highlights without rebuilding rows.
    pub fn invalidate_highlights(&mut self) {
        self.rev = self.rev.wrapping_add(1);
    }

    pub fn collapsed(&self, file: usize) -> bool {
        self.ui.get(file).is_some_and(|u| u.collapsed)
    }

    pub fn set_collapsed(&mut self, file: usize, collapsed: bool) {
        if let Some(u) = self.ui.get_mut(file).filter(|u| u.collapsed != collapsed) {
            u.collapsed = collapsed;
            self.rebuild();
        }
    }

    /// Whether `file` has whole text available (source-backed or attached) to expand context gaps.
    pub fn can_expand(&self, file: usize) -> bool {
        self.files.get(file).is_some_and(|f| f.expandable()) || self.attached_texts.contains_key(&file)
    }

    /// Lines of `file`'s unchanged range before hunk `gap` still hidden, when known.
    pub fn hidden(&self, file: usize, gap: usize) -> Option<u32> {
        let g = self.gaps.get(file)?.get(gap)?;
        self.ui[file].folds[gap].hidden(g.len)
    }

    /// Whether `gap` of `file` is waiting on deferred whole-file text fetch.
    pub fn gap_pending(&self, file: usize, gap: usize) -> bool {
        self.ui.get(file).and_then(|u| u.folds.get(gap)).is_some_and(|f| matches!(f, GapFold::Pending { .. }))
    }

    /// Reveal more of `file`'s unchanged range before hunk `gap` (`hunks.len()`: after the
    /// last). Does nothing without the file's whole text.
    pub fn expand(&mut self, file: usize, gap: usize, how: Expand) {
        if self.can_expand(file) {
            let _ = self.step_gap(file, gap, GapEvent::Reveal(GapReveal::Step(how)));
        }
    }

    /// Reveals `gap` by `how`, or marks it pending and returns `true` when deferred text fetch is needed.
    pub fn request_expand(&mut self, file: usize, gap: usize, how: Expand) -> bool {
        self.step_gap(file, gap, GapEvent::Reveal(GapReveal::Step(how)))
    }

    /// Reveals `EXPAND_STEP` lines from both ends of `gap`, or marks it pending and returns `true` for deferred fetch.
    pub fn request_expand_around(&mut self, file: usize, gap: usize) -> bool {
        self.step_gap(file, gap, GapEvent::Reveal(GapReveal::Around))
    }

    /// Expands or collapses every context gap across all files that have text available.
    pub fn set_gaps_expanded(&mut self, expanded: bool) {
        let ev = if expanded { GapEvent::ExpandAll } else { GapEvent::CollapseAll };
        if (0..self.files.len()).fold(false, |any, f| any | self.step_file_gaps(f, ev)) {
            self.rebuild();
        }
    }

    fn step_gap(&mut self, file: usize, gap: usize, event: GapEvent) -> bool {
        let Some(&g) = self.gaps.get(file).and_then(|gs| gs.get(gap)) else { return false };
        let prev = self.ui[file].folds[gap];
        if prev.hidden(g.len) == Some(0) && matches!(event, GapEvent::Reveal(_)) {
            return false;
        }
        let last = gap + 1 == self.gaps[file].len();
        let (next, needs_fetch) = prev.step(event, g.len, self.can_expand(file), gap == 0, last);
        if next != prev {
            self.ui[file].folds[gap] = next;
            self.rebuild();
        }
        needs_fetch
    }

    pub fn annotations(&self) -> &[Annotation] {
        &self.annotations
    }

    /// Show these annotations under their lines, in order where several share a line.
    pub fn set_annotations(&mut self, annotations: Vec<Annotation>) {
        self.annotations = annotations;
        self.index_annotations();
        self.rev += 1;
    }

    /// The annotations under `file`'s line `at`.
    pub(crate) fn annotations_at(&self, file: usize, at: LineRef) -> impl Iterator<Item = &Annotation> {
        self.by_line.get(&(file as u32, at.side, at.line)).into_iter().flatten().map(|&i| &self.annotations[i as usize])
    }

    pub(crate) fn row_has_annotations(&self, r: Row) -> bool {
        if self.annotations.is_empty() {
            return false;
        }
        let f = r.file();
        [Side::Old, Side::New].into_iter().any(|side| {
            self.row_line(r, side).is_some_and(|n| self.annotations_at(f, LineRef::new(side, n)).next().is_some())
        })
    }

    fn index_annotations(&mut self) {
        self.by_line.clear();
        for (i, a) in self.annotations.iter().enumerate() {
            self.by_line.entry((a.file as u32, a.at.side, a.at.line)).or_default().push(i as u32);
        }
    }

    pub fn selection(&self) -> Option<LineRange> {
        self.lines.selected().map(LineRange::from)
    }

    /// Select `sel`, ending any press on the line numbers.
    pub fn set_selection(&mut self, sel: Option<LineRange>) {
        let _ = self.lines.step(LineEvent::Set(sel.map(LineRange::lines)), |_| None);
    }

    /// The selected lines' text on the side the selection started on, one per line, without
    /// numbers or markers: what copying the selection gives.
    pub fn selected_text(&self) -> Option<String> {
        let sel = self.selection()?;
        let side = sel.start.side;
        let (a, b) = self.selected_rows(&sel)?;
        let mut out = Vec::new();
        for r in a..=b {
            if let Some(&row) = self.rows.get(r as usize)
                && let Some(n) = self.row_line(row, side)
            {
                out.push(self.side_line(sel.file, side, n).unwrap_or_default().to_owned());
            }
        }
        Some(out.join("\n"))
    }

    /// The selection's first and last rows.
    fn selected_rows(&self, sel: &LineRange) -> Option<(u32, u32)> {
        let a = self.row_of_line(sel.file, sel.start.side, sel.start.line)? as u32;
        let b = self.row_of_line(sel.file, sel.end.side, sel.end.line)? as u32;
        Some((a.min(b), a.max(b)))
    }

    /// Whether line `at` is in `sel`.
    pub(crate) fn contains(&self, sel: &LineRange, at: LineRef) -> bool {
        let Some((a, b)) = self.selected_rows(sel) else { return false };
        self.row_of_line(sel.file, at.side, at.line).is_some_and(|r| (a..=b).contains(&(r as u32)))
    }

    /// Whether row `r`'s line on `side` is selected.
    pub(crate) fn row_selected(&self, r: usize, side: Option<Side>) -> bool {
        let Some(sel) = self.selection() else { return false };
        let Some((a, b)) = self.selected_rows(&sel) else { return false };
        if self.rows[r].file() != sel.file || !(a as usize..=b as usize).contains(&r) {
            return false;
        }
        side.is_none_or(|s| s == sel.start.side || s == sel.end.side)
    }

    /// A press on line `at`'s number: a new selection, or with `shift` one extended to it.
    /// Pressing the one selected line clears it on release, unless the press drags.
    pub(crate) fn press_line(&mut self, file: usize, at: LineRef, shift: bool) {
        self.cursor_before_drag = self.cursor;
        let point = DiffLine { file, at };
        let event = LineEvent::Press { at: point, column: Column::Numbers, shift };
        let mut lines = std::mem::take(&mut self.lines);
        let _ = lines.step(event, |p| self.row_of_line(p.file, p.at.side, p.at.line).map(|r| r as u32));
        self.lines = lines;
        if self.cursor_valid(point) {
            self.cursor = Some(point);
            self.cursor_side = at.side;
        }
    }
    /// The pointer, dragging from a line number, reached line `at`.
    pub(crate) fn drag_to(&mut self, file: usize, at: LineRef) {
        let point = DiffLine { file, at };
        let _ = self.lines.step(LineEvent::Move { at: point }, |_| None);
        if self.lines.tracking() && self.cursor_valid(point) {
            self.cursor = Some(point);
            self.cursor_side = at.side;
        }
    }

    /// The press on the line numbers ended: the selection it leaves.
    pub(crate) fn release_line(&mut self) -> Option<LineRange> {
        self.cursor_before_drag = None;
        let _ = self.lines.step(LineEvent::Release, |_| None);
        self.selection()
    }

    pub(crate) fn cancel_line(&mut self) {
        self.cursor = self.cursor_before_drag.take();
        if let Some(c) = self.cursor {
            self.cursor_side = c.at.side;
        }
        let _ = self.lines.step(LineEvent::Cancel, |_| None);
    }
    pub(crate) fn unselecting(&self) -> Option<LineRange> {
        if let LineSelection::Unselecting { line } = self.lines { Some(LineRange::from(line)) } else { None }
    }
    pub(crate) fn tap_code_line(&mut self, file: usize, at: LineRef) {
        let p = DiffLine { file, at };
        let _ = self.lines.step(LineEvent::Press { at: p, column: Column::Text, shift: false }, |_| None);
        let _ = self.lines.step(LineEvent::Release, |_| None);
        if self.cursor_valid(p) {
            (self.cursor, self.cursor_side) = (Some(p), at.side);
        }
    }

    pub(crate) fn copy_side(&self) -> Side {
        self.copy.side()
    }

    /// The pointer entered or left a line's text on `side`: text selection then copies that
    /// side. A held press keeps the cell it started in entered, so dragging across to the
    /// other side doesn't switch.
    /// Notes the pointer entering or leaving a line's code; returns whether that changed the
    /// side a selection copies, the only part the view reads.
    pub(crate) fn hover_text(&mut self, side: Side, cell: &str, inside: bool) -> bool {
        self.copy.step(side, cell, inside)
    }

    /// The digits `file`'s line numbers take.
    pub(crate) fn digits(&self, file: usize) -> u32 {
        self.digits.get(file).copied().unwrap_or(3)
    }
    pub(crate) fn resolved_mono_advance(&self) -> f32 {
        let a = self.mono_adv.get();
        if a > 0.0 { a } else { mono_advance(rune::TextStyle::new(13.0 * self.text_scale.get(), 400.0).mono()) }
    }

    /// Live horizontal offset `[-scroll_x, 0]` shared by unwrapped split code cells.
    pub(crate) fn split_scroll_x(&self) -> &rune::Live<[f32; 2]> {
        &self.split_scroll_x
    }
}

/// Per hunk, per side: the index in the hunk of each of its lines on that side.
pub(super) fn side_lines(f: &FileDiff) -> Vec<[Vec<u32>; 2]> {
    f.hunks
        .iter()
        .map(|h| {
            let on = |side: Side| {
                (0..h.lines.len() as u32).filter(|&i| h.lines[i as usize].number(side).is_some()).collect()
            };
            [on(Side::Old), on(Side::New)]
        })
        .collect()
}

/// Per side: whether `f`'s hunks are sorted, disjoint, and match their line counts.
pub(super) fn hunks_ordered(f: &FileDiff, sl: &[[Vec<u32>; 2]]) -> [bool; 2] {
    let ordered = |side: Side| {
        let counts_match = f.hunks.iter().zip(sl).all(|(h, s)| {
            let count = if side == Side::Old { h.old_count } else { h.new_count };
            s[side as usize].len() == count as usize
        });
        counts_match && f.hunks.windows(2).all(|w| w[0].end_u64(side) <= w[1].first_u64(side))
    };
    [ordered(Side::Old), ordered(Side::New)]
}

/// The digits `f`'s line numbers take (at least three).
pub(super) fn digits(f: &FileDiff, ext_len: Option<u32>) -> u32 {
    (f.last_line().max(ext_len.unwrap_or(0)).max(1).ilog10() + 1).max(3)
}

#[cfg(test)]
mod cursor_tests;
#[cfg(test)]
mod edit_tests;
#[cfg(test)]
mod key_tests;
#[cfg(test)]
mod nav_visible_tests;
#[cfg(test)]
mod prepared_arc_tests;
#[cfg(test)]
mod prepared_tests;
#[cfg(test)]
mod tests;
