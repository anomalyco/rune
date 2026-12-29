//! What a diff view shows and where: the rows files, hunks and expanded ranges make, the
//! selection, annotations, the side text selection copies, and the reading position.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::BuildHasherDefault;
use std::ops::{Index, IndexMut, Range};
use std::rc::Rc;

use super::copy::CopySide;
use super::edit::Editing;
use super::{DiffMode, FileDiff, Hunk, LineRef, Side};
use crate::line_selection::{LinePoint, LineSelection, Lines};
use crate::syntax::Highlighter;

mod chunks;
mod cursor;
mod display;
mod edit;
mod layout;
mod measure;
mod nav;
mod prepared;
mod selection;

pub use cursor::DiffAction;
pub use display::OpenedRanges;
pub use prepared::{DiffHighlightProvider, DiffRowKind, DiffRowMeta, PreparedDiff, ProvidedHighlights};

/// UI-thread shared file-diff vector: O(1) clone across viewers/caches and O(1) unwrap for off-UI drop.
pub type SharedFileDiffs = Rc<Vec<FileDiff>>;

pub(super) fn empty_shared_files() -> SharedFileDiffs {
    rune_core::tls::thread_local! { static EMPTY: SharedFileDiffs = Rc::new(Vec::new()); }
    EMPTY.with(Rc::clone)
}

use chunks::ChunkCache;
pub(crate) use layout::CompactDiffKey;
#[cfg(test)]
use layout::DiffKeyKind;
use layout::{BuiltLayout, for_each_gap};
pub(crate) use measure::mono_advance;
use prepared::{AttachedText, FileMetrics, GapFold, is_file_monotonic};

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
    show_unknown_tail: bool,
    select_both_sides: bool,
    only: Option<usize>,
    annotations: Vec<Annotation>,
    by_line: HashMap<(u32, Side, u32), Vec<u32>, BuildHasherDefault<rune_motion::Fx>>,
    lines: LineSelection<DiffLine>,
    cursor: Option<DiffLine>,
    cursor_side: Side,
    cursor_before_drag: Option<DiffLine>,
    has_annotation: std::cell::Cell<bool>,
    copy: CopySide,
    highlighter: Highlighter,
    highlight_provider: Option<Rc<dyn DiffHighlightProvider>>,
    chunks: RefCell<ChunkCache>,
    attached_texts: HashMap<usize, AttachedText, BuildHasherDefault<rune_motion::Fx>>,
    side_lines: SideLinesCsr,
    hunks_ordered: Vec<[bool; 2]>,
    monotonic: Vec<bool>,
    gaps: GapsCsr,
    digits: Vec<u32>,
    file_widths: RefCell<Option<measure::MeasuredWidths>>,
    split_scroll_x: rune::Live<[f32; 2]>,
    pub(crate) rows: Vec<Row>,
    pub(crate) keys: Vec<CompactDiffKey>,
    file_rows: Vec<u32>,
    hunk_rows: Vec<u32>,
    pub(crate) rev: u64,
    pub(crate) keys_rev: u64,
    alt_layout: RefCell<Option<(DiffMode, BuiltLayout)>>,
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
    edit_settled_rev: Option<u64>,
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
            show_unknown_tail: false,
            select_both_sides: false,
            only: None,
            annotations: Vec::new(),
            by_line: HashMap::default(),
            lines: LineSelection::default(),
            cursor: None,
            cursor_side: Side::New,
            cursor_before_drag: None,
            has_annotation: std::cell::Cell::new(false),
            copy: CopySide::default(),
            highlighter: Highlighter::builtin(),
            highlight_provider: None,
            chunks: RefCell::new(ChunkCache::default()),
            attached_texts: HashMap::default(),
            side_lines: SideLinesCsr::default(),
            hunks_ordered: Vec::new(),
            monotonic: Vec::new(),
            gaps: GapsCsr::default(),
            digits: Vec::new(),
            file_widths: RefCell::new(None),
            split_scroll_x: rune::Live::new([0.0, 0.0]),
            rows: Vec::new(),
            keys: Vec::new(),
            file_rows: Vec::new(),
            hunk_rows: Vec::new(),
            rev: 0,
            keys_rev: 0,
            alt_layout: RefCell::new(None),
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
            edit_settled_rev: None,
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
        let had_edit = self.edit.is_some();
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
        if had_edit && self.edit.is_none() {
            self.edit_settled_rev = Some(self.rev);
        }
    }

    fn apply_metrics(&mut self, m: FileMetrics) {
        (self.sole_sides, self.ui, self.side_lines, self.hunks_ordered, self.gaps, self.monotonic, self.digits) =
            (m.sole_sides, m.ui, m.side_lines, m.hunks_ordered, m.gaps, m.monotonic, m.digits);
    }

    fn reset_transient(&mut self, visible: usize) {
        self.attached_texts.clear();
        *self.file_widths.borrow_mut() = None;
        *self.alt_layout.get_mut() = None;
        self.chunks.borrow_mut().clear();
        self.set_selection(None);
        (self.cursor, self.cursor_before_drag, self.cursor_side) = (None, None, Side::New);
        (self.visible, self.reported, self.visible_rows, self.nav) = (visible, None, 0..0, None);
        self.edit_settled_rev = None;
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
}

/// Flat CSR index of per-hunk, per-side line indices (3 `Vec`s regardless of file/hunk count).
///
/// `file_hunk_offs` is empty when there are zero files and has length `files + 1` otherwise.
/// Single-file edits append to `line_indices` and compact once dead slots exceed half its length.
#[derive(Clone, Debug, Default)]
pub(super) struct SideLinesCsr {
    line_indices: Vec<u32>,
    hunk_ranges: Vec<[Range<u32>; 2]>,
    file_hunk_offs: Vec<u32>,
    dead: usize,
}

impl SideLinesCsr {
    pub(super) fn from_files(files: &[FileDiff]) -> Self {
        if files.is_empty() {
            return Self::default();
        }
        let total_hunks = to_u32(files.iter().map(|f| f.hunks.len()).sum()) as usize;
        let total_lines = to_u32(files.iter().map(file_side_line_count).sum()) as usize;
        let mut hunk_ranges = Vec::with_capacity(total_hunks);
        let mut line_indices = Vec::with_capacity(total_lines);
        let mut file_hunk_offs = Vec::with_capacity(files.len() + 1);
        file_hunk_offs.push(0);
        for f in files {
            for h in &f.hunks {
                hunk_ranges.push(push_hunk_side_lines(h, &mut line_indices));
            }
            file_hunk_offs.push(hunk_ranges.len() as u32);
        }
        Self { line_indices, hunk_ranges, file_hunk_offs, dead: 0 }
    }

    pub(super) fn hunk(&self, file: usize, hunk: usize, side: usize) -> &[u32] {
        let Some(&h_start) = self.file_hunk_offs.get(file) else { return &[] };
        let Some(&h_end) = self.file_hunk_offs.get(file + 1) else { return &[] };
        let Some(r) = self
            .hunk_ranges
            .get(h_start as usize..h_end as usize)
            .and_then(|hs| hs.get(hunk))
            .and_then(|p| p.get(side))
        else {
            return &[];
        };
        self.line_indices.get(r.start as usize..r.end as usize).unwrap_or_default()
    }

    pub(super) fn replace_file(&mut self, file: usize, diff: &FileDiff) {
        let h_start = self.file_hunk_offs[file] as usize;
        let h_end = self.file_hunk_offs[file + 1] as usize;
        let old_count = h_end - h_start;
        let new_count = diff.hunks.len();
        if old_count == 0 && new_count == 0 {
            return;
        }
        let mut reclaimed = 0usize;
        for pair in &self.hunk_ranges[h_start..h_end] {
            reclaimed += (pair[0].end - pair[0].start) as usize + (pair[1].end - pair[1].start) as usize;
        }
        let next_dead = self.dead + reclaimed;
        let live = self.line_indices.len() - next_dead;
        let new_lines = file_side_line_count(diff);
        assert!(new_lines <= u32::MAX as usize - live, "diff CSR index exceeds u32::MAX");
        if new_count != old_count {
            shift_offsets(&mut self.file_hunk_offs[file + 1..], old_count, new_count);
        }
        self.dead = next_dead;
        if self.dead > self.line_indices.len() / 2 || new_lines > u32::MAX as usize - self.line_indices.len() {
            self.compact(h_start..h_end, new_lines);
        } else {
            self.line_indices.reserve(new_lines);
        }
        let lines = &mut self.line_indices;
        if new_count == old_count {
            for (slot, h) in self.hunk_ranges[h_start..h_end].iter_mut().zip(&diff.hunks) {
                *slot = push_hunk_side_lines(h, lines);
            }
        } else {
            self.hunk_ranges.splice(h_start..h_end, diff.hunks.iter().map(|h| push_hunk_side_lines(h, lines)));
            if self.hunk_ranges.capacity() > self.hunk_ranges.len().saturating_mul(2).max(64) {
                self.hunk_ranges.shrink_to_fit();
            }
        }
    }

    fn compact(&mut self, skip: Range<usize>, extra: usize) {
        let live = self.line_indices.len() - self.dead;
        let total = live + extra;
        if live == 0 {
            self.hunk_ranges.fill([0..0, 0..0]);
            let cap = self.line_indices.capacity();
            if total == 0 {
                self.line_indices = Vec::new();
            } else if total <= cap && cap <= total.saturating_mul(2).max(64) {
                self.line_indices.clear();
            } else {
                self.line_indices = Vec::with_capacity(total);
            }
            self.dead = 0;
            return;
        }
        let mut next = Vec::with_capacity(total);
        for (hi, pair) in self.hunk_ranges.iter_mut().enumerate() {
            if skip.contains(&hi) {
                continue;
            }
            for r in pair {
                if Range::is_empty(r) {
                    *r = 0..0;
                    continue;
                }
                let start = next.len() as u32;
                next.extend_from_slice(&self.line_indices[r.start as usize..r.end as usize]);
                *r = start..next.len() as u32;
            }
        }
        self.line_indices = next;
        self.dead = 0;
    }
}

/// Flat CSR storage for per-file unchanged gap slices (2 `Vec`s regardless of file count).
///
/// `file_offs` is empty when there are zero files and has length `files + 1` otherwise.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct GapsCsr {
    gaps: Vec<Gap>,
    file_offs: Vec<u32>,
}

impl GapsCsr {
    pub(super) fn from_files(files: &[FileDiff]) -> Self {
        if files.is_empty() {
            return Self::default();
        }
        let total_gaps = to_u32(files.iter().map(|f| f.hunks.len() + 1).sum()) as usize;
        let mut gaps = Vec::with_capacity(total_gaps);
        let mut file_offs = Vec::with_capacity(files.len() + 1);
        file_offs.push(0);
        for f in files {
            for_each_gap(f, None, |g| gaps.push(g));
            file_offs.push(gaps.len() as u32);
        }
        Self { gaps, file_offs }
    }

    pub(super) fn get(&self, file: usize) -> Option<&[Gap]> {
        let start = *self.file_offs.get(file)? as usize;
        let end = *self.file_offs.get(file + 1)? as usize;
        Some(&self.gaps[start..end])
    }

    pub(super) fn replace_file(&mut self, file: usize, diff: &FileDiff, ext_new_len: Option<u32>) {
        let start = self.file_offs[file] as usize;
        let end = self.file_offs[file + 1] as usize;
        let old_count = end - start;
        let new_count = diff.hunks.len() + 1;
        if new_count != old_count {
            shift_offsets(&mut self.file_offs[file + 1..], old_count, new_count);
            self.gaps.splice(start..end, std::iter::repeat_n(Gap { old: 0, new: 0, len: None }, new_count));
            if self.gaps.capacity() > self.gaps.len().saturating_mul(2).max(64) {
                self.gaps.shrink_to_fit();
            }
        }
        let dst = &mut self.gaps[start..start + new_count];
        let mut i = 0;
        for_each_gap(diff, ext_new_len, |g| {
            dst[i] = g;
            i += 1;
        });
        debug_assert_eq!(i, new_count);
    }
}

impl Index<usize> for GapsCsr {
    type Output = [Gap];

    fn index(&self, file: usize) -> &[Gap] {
        let start = self.file_offs[file] as usize;
        let end = self.file_offs[file + 1] as usize;
        &self.gaps[start..end]
    }
}

impl IndexMut<usize> for GapsCsr {
    fn index_mut(&mut self, file: usize) -> &mut [Gap] {
        let start = self.file_offs[file] as usize;
        let end = self.file_offs[file + 1] as usize;
        &mut self.gaps[start..end]
    }
}

fn file_side_line_count(f: &FileDiff) -> usize {
    f.hunks.iter().flat_map(|h| &h.lines).map(|l| usize::from(l.old.is_some()) + usize::from(l.new.is_some())).sum()
}

fn push_hunk_side_lines(h: &Hunk, out: &mut Vec<u32>) -> [Range<u32>; 2] {
    let old_start = to_u32(out.len());
    for (i, line) in h.lines.iter().enumerate() {
        if line.number(Side::Old).is_some() {
            out.push(i as u32);
        }
    }
    let new_start = to_u32(out.len());
    for (i, line) in h.lines.iter().enumerate() {
        if line.number(Side::New).is_some() {
            out.push(i as u32);
        }
    }
    [old_start..new_start, new_start..to_u32(out.len())]
}

fn shift_offsets(tail: &mut [u32], old_count: usize, new_count: usize) {
    if new_count > old_count {
        let grow = to_u32(new_count - old_count);
        if let Some(&last) = tail.last() {
            assert!(last.checked_add(grow).is_some(), "diff CSR index exceeds u32::MAX");
        }
        for off in tail {
            *off += grow;
        }
    } else {
        let shrink = to_u32(old_count - new_count);
        for off in tail {
            *off -= shrink;
        }
    }
}

fn to_u32(n: usize) -> u32 {
    u32::try_from(n).expect("diff CSR index exceeds u32::MAX")
}

/// Per side: whether `f`'s hunks are sorted, disjoint, and match their line counts.
pub(super) fn hunks_ordered(f: &FileDiff, sl: &SideLinesCsr, file: usize) -> [bool; 2] {
    let ordered = |side: Side| {
        let counts_match = f.hunks.iter().enumerate().all(|(hi, h)| {
            let count = if side == Side::Old { h.old_count } else { h.new_count };
            sl.hunk(file, hi, side as usize).len() == count as usize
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
mod layout_cache_tests;
#[cfg(test)]
mod nav_visible_tests;
#[cfg(test)]
mod opened_ranges_tests;
#[cfg(test)]
mod prepared_arc_tests;
#[cfg(test)]
mod prepared_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod csr_tests {
    use super::*;

    #[test]
    fn compact_rebases_empty_hunks_and_hunk_guards_oob() {
        let empty: &[u32] = &[];
        let patch = concat!(
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,2 +1,2 @@\n one\n two\n",
            "diff --git a/b.rs b/b.rs\n--- a/b.rs\n+++ b/b.rs\n@@ -0,0 +0,0 @@\n",
        );
        let files = crate::diff::parse(patch);
        let empty_a = FileDiff::from_texts("a.rs", "", "");
        let two_a = &crate::diff::parse("diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,1 +1,1 @@\n one\n")[0];

        let mut csr = SideLinesCsr::from_files(&files);
        assert_eq!(csr.line_indices.len(), 4);
        assert_eq!(csr.hunk_ranges[1], [4..4, 4..4]);

        csr.replace_file(0, &empty_a);
        assert!(csr.line_indices.is_empty());
        assert_eq!(csr.hunk_ranges, [[0..0, 0..0]]);
        assert_eq!(csr.hunk(1, 0, 0), empty);
        assert_eq!(csr.hunk(1, 0, 1), empty);

        let mut csr2 = SideLinesCsr::from_files(&files);
        csr2.replace_file(0, two_a);
        assert_eq!(csr2.line_indices.len(), 2);
        assert_eq!(csr2.hunk_ranges[1], [0..0, 0..0]);
        assert_eq!(csr2.hunk(1, 0, 0), empty);
        assert_eq!(csr2.hunk(1, 0, 1), empty);

        let three = crate::diff::parse(concat!(
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,2 +1,2 @@\n one\n two\n",
            "diff --git a/c.rs b/c.rs\n--- a/c.rs\n+++ b/c.rs\n@@ -1,1 +1,1 @@\n keep\n",
            "diff --git a/b.rs b/b.rs\n--- a/b.rs\n+++ b/b.rs\n@@ -0,0 +0,0 @@\n",
        ));
        let mut csr3 = SideLinesCsr::from_files(&three);
        assert_eq!(csr3.hunk_ranges[2], [6..6, 6..6]);
        csr3.replace_file(0, &empty_a);
        assert_eq!(csr3.line_indices.len(), 2);
        assert_eq!(csr3.hunk_ranges[1], [0..0, 0..0]);
        assert_eq!(csr3.hunk(1, 0, 0), &[0u32][..]);
        assert_eq!(csr3.hunk(2, 0, 0), empty);

        assert_eq!(csr2.hunk(99, 0, 0), empty);
        assert_eq!(csr2.hunk(0, 99, 0), empty);
        assert_eq!(csr2.hunk(0, 0, 2), empty);
        assert_eq!(csr2.hunk(usize::MAX, 0, 0), empty);
        assert_eq!(SideLinesCsr::default().hunk(0, 0, 0), empty);
    }
}
