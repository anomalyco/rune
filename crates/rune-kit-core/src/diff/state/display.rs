//! Which files, rows and gaps the diff displays, and how it draws them.

use std::rc::Rc;

use super::prepared::{GapEvent, GapFold, GapReveal};
use super::{
    DiffHighlightProvider, DiffMode, DiffRowKind, DiffRowMeta, DiffState, Expand, LineRef, Row, Side,
    mono_advance,
};
use crate::syntax::Highlighter;

/// Opaque snapshot of the opened unchanged ranges of one file in [`DiffState`].
///
/// Capture with [`DiffState::opened_ranges`] before [`DiffState::set_files`] and restore with
/// [`DiffState::set_opened_ranges`] afterwards to keep expanded context open across a reload.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenedRanges {
    folds: Box<[GapFold]>,
}

impl OpenedRanges {
    /// Returns `true` when no range in the snapshot has opened lines.
    pub fn is_empty(&self) -> bool {
        self.folds.iter().all(|f| matches!(f, GapFold::Folded { top: 0, bottom: 0 }))
    }
}

impl DiffState {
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
        self.switch_mode(mode);
    }

    /// In split mode, the one side `file` shows across the whole width, as a single column:
    /// an added file's new side or a deleted file's old side ([`FileDiff::sole_side`](crate::diff::FileDiff::sole_side)).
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
            if let Some(e) = self.edit.as_mut() {
                e.set_wrap(wrap);
            }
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
            self.rebuild_file(file);
        }
    }

    /// Whether a fold row is shown after a file's last hunk while its trailing length is unknown
    /// (patch-only diffs before whole-file text is attached). `false` by default.
    pub fn show_unknown_tail(&self) -> bool {
        self.show_unknown_tail
    }

    /// Show or hide the fold row after each file's last hunk while its trailing length is unknown
    /// (`hidden(file, hunks.len()) == None`). Pressing it in [`DiffView`](crate::diff::DiffView)
    /// requests expansion and invokes `on_fetch_text` when installed.
    ///
    /// Added and deleted files are skipped because they have no unchanged context.
    pub fn set_show_unknown_tail(&mut self, show: bool) {
        if self.show_unknown_tail != show {
            self.show_unknown_tail = show;
            self.rebuild();
        }
    }

    /// Snapshot of `file`'s opened unchanged ranges, to restore after [`Self::set_files`] with
    /// [`Self::set_opened_ranges`].
    ///
    /// In-flight deferred fetches ([`Self::gap_pending`]) are not carried over; only already-opened
    /// lines at each end (and fully expanded ranges) are recorded. Returns an empty snapshot when
    /// `file` is out of bounds.
    pub fn opened_ranges(&self, file: usize) -> OpenedRanges {
        let Some(u) = self.ui.get(file) else { return OpenedRanges::default() };
        let folds = u
            .folds
            .iter()
            .map(|&f| match f {
                GapFold::Pending { top, bottom, .. } => GapFold::Folded { top, bottom },
                other => other,
            })
            .collect();
        OpenedRanges { folds }
    }

    /// Restores `file`'s opened unchanged ranges from a snapshot taken by [`Self::opened_ranges`].
    ///
    /// Applies the snapshot when `file` is in bounds, is not being edited in place, has whole-file
    /// text available ([`Self::can_expand`]), and has the same number of unchanged ranges
    /// (`hunks.len() + 1`). Each range's opened counts are clamped against its current length.
    /// For patch-only diffs, call [`Self::attach_file_text`] before restoring. Returns `true` when
    /// applied, or `false` without changing state otherwise.
    pub fn set_opened_ranges(&mut self, file: usize, ranges: &OpenedRanges) -> bool {
        if !self.can_expand(file) || self.editing() == Some(file) {
            return false;
        }
        let Some(file_gaps) = self.gaps.get(file) else { return false };
        if ranges.folds.len() != file_gaps.len() {
            return false;
        }
        let mut changed = false;
        for (gap, (&saved, &g)) in ranges.folds.iter().zip(file_gaps.iter()).enumerate() {
            let next = saved.clamped(g.len);
            if self.ui[file].folds[gap] != next {
                self.ui[file].folds[gap] = next;
                changed = true;
            }
        }
        if changed {
            self.rebuild_file(file);
        }
        true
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
            self.rebuild_file(file);
        }
        needs_fetch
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
