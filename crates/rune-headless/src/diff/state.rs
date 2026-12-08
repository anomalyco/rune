//! Caller-owned [`DiffState`] managing unified/split projection, file collapse state,
//! hunk/context fold expansion, keyboard hunk/line cursor navigation, range selection, clipboard
//! text extraction, range highlight lookup, ARIA decorators, and a type-erased virtualized
//! [`super::HeadlessDiff`] builder.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use rune::{Key, KeyEvent};

use super::{DiffLineKind, DiffSide, FileDiff, pair_hunk_lines};

/// Unified (single column) vs split (side-by-side) diff layout mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DiffMode {
    #[default]
    Unified,
    Split,
}

/// Stable pointer to a specific rendered hunk line and side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DiffLineRef {
    pub file: usize,
    pub hunk: usize,
    pub line: usize,
    pub side: DiffSide,
}

/// Inclusive line-selection range anchored at `anchor` and extended to `focus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DiffLineRange {
    pub anchor: DiffLineRef,
    pub focus: DiffLineRef,
}

impl DiffLineRange {
    /// Creates a single-line selection range.
    pub const fn single(at: DiffLineRef) -> Self {
        Self { anchor: at, focus: at }
    }

    /// Returns `(start, end)` ordered lexicographically in document order.
    pub fn ordered(self) -> (DiffLineRef, DiffLineRef) {
        if self.anchor <= self.focus {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }
}

/// One flattened visible row produced by [`DiffState::visible_rows`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffVisibleRow {
    /// File banner / collapse toggle row.
    FileHeader { file: usize, collapsed: bool },
    /// Collapsed unchanged context gap between hunks (or before the first / after the last hunk).
    FoldGap {
        file: usize,
        gap_index: usize,
        old_range: Range<u32>,
        new_range: Range<u32>,
        hidden_lines: usize,
    },
    /// Expanded unchanged context line revealed via [`DiffState::expand_gap`].
    ExpandedContext {
        file: usize,
        old_line: u32,
        new_line: u32,
        text: String,
    },
    /// Hunk `@@ ... @@` separator header.
    HunkHeader { file: usize, hunk: usize },
    /// Single line in [`DiffMode::Unified`].
    UnifiedLine { file: usize, hunk: usize, line: usize },
    /// Paired line in [`DiffMode::Split`].
    SplitLine { file: usize, hunk: usize, old: Option<usize>, new: Option<usize> },
}

impl DiffVisibleRow {
    /// Stable deterministic element key for this row inside a diff keyed `prefix`.
    pub fn element_key(&self, prefix: &str) -> String {
        match self {
            Self::FileHeader { file, .. } => format!("{prefix}-f{file}-hdr"),
            Self::FoldGap { file, gap_index, .. } => format!("{prefix}-f{file}-gap{gap_index}"),
            Self::ExpandedContext { file, old_line, .. } => {
                format!("{prefix}-f{file}-ctx{old_line}")
            }
            Self::HunkHeader { file, hunk } => format!("{prefix}-f{file}-h{hunk}"),
            Self::UnifiedLine { file, hunk, line } => {
                format!("{prefix}-f{file}-h{hunk}-l{line}")
            }
            Self::SplitLine { file, hunk, old, new } => match (old, new) {
                (Some(o), Some(n)) => format!("{prefix}-f{file}-h{hunk}-s{o}_{n}"),
                (Some(o), None) => format!("{prefix}-f{file}-h{hunk}-so{o}"),
                (None, Some(n)) => format!("{prefix}-f{file}-h{hunk}-sn{n}"),
                (None, None) => format!("{prefix}-f{file}-h{hunk}-se"),
            },
        }
    }

    fn is_navigable_line(&self) -> bool {
        matches!(self, Self::UnifiedLine { .. } | Self::SplitLine { .. })
    }
}

/// Caller-supplied inline UTF-8 byte-range highlight attached to a diff line (e.g. search matches
/// or diagnostic spans), keyed for [`rune::Tx::scroll_center_highlight_in`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffHighlight {
    pub file: usize,
    pub side: DiffSide,
    /// 1-based line number on `side`.
    pub line_number: u32,
    /// UTF-8 byte range within the line's text.
    pub range: Range<usize>,
    /// Stable highlight key.
    pub key: String,
    /// Whether this highlight is the active match.
    pub active: bool,
}

/// Structured outcome returned by [`DiffState::handle_key`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffKeyAction {
    /// Key was not handled by the diff.
    Ignored,
    /// Cursor moved or split side changed without altering selection.
    Handled,
    /// Line selection changed (`Shift` nav, `Space`, or `Escape` clear).
    SelectionChanged(Option<DiffLineRange>),
    /// User pressed `Cmd/Ctrl+C` while a line or selection was active.
    CopyText(String),
    /// User pressed `Enter` to activate commenting on the active line or selection.
    Comment(DiffLineRange),
    /// Jumped directly to `(file, hunk)`.
    JumpHunk { file: usize, hunk: usize },
}

/// Tracks how many lines have been expanded from the top of `(file, gap_index)`.
type GapKey = (usize, usize);

/// Caller-owned headless diff state machine (zero `thread_local!`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffState {
    files: Vec<FileDiff>,
    mode: DiffMode,
    collapsed_files: BTreeSet<usize>,
    expanded_gaps: BTreeMap<GapKey, usize>,
    cursor: Option<DiffLineRef>,
    preferred_side: DiffSide,
    selection: Option<DiffLineRange>,
    highlights: Vec<DiffHighlight>,
    rows: Vec<DiffVisibleRow>,
}

impl DiffState {
    /// Creates a unified [`DiffState`] initialized from `files`.
    pub fn new(files: Vec<FileDiff>) -> Self {
        let mut s = Self {
            files,
            mode: DiffMode::Unified,
            collapsed_files: BTreeSet::new(),
            expanded_gaps: BTreeMap::new(),
            cursor: None,
            preferred_side: DiffSide::New,
            selection: None,
            highlights: Vec::new(),
            rows: Vec::new(),
        };
        s.rebuild_rows();
        s
    }

    /// Underlying parsed/computed files.
    pub fn files(&self) -> &[FileDiff] {
        &self.files
    }

    /// Replaces the diff files and resets collapse, fold, cursor, and selection state.
    pub fn set_files(&mut self, files: Vec<FileDiff>) {
        self.files = files;
        self.collapsed_files.clear();
        self.expanded_gaps.clear();
        self.cursor = None;
        self.selection = None;
        self.rebuild_rows();
    }

    /// Active layout mode (`Unified` or `Split`).
    pub fn mode(&self) -> DiffMode {
        self.mode
    }

    /// Switches between [`DiffMode::Unified`] and [`DiffMode::Split`] and rebuilds visible rows.
    pub fn set_mode(&mut self, mode: DiffMode) {
        if self.mode != mode {
            self.mode = mode;
            self.rebuild_rows();
        }
    }

    // ---- File collapse state ----

    /// Returns `true` when `file` is collapsed.
    pub fn is_file_collapsed(&self, file: usize) -> bool {
        self.collapsed_files.contains(&file)
    }

    /// Sets collapse state for `file`.
    pub fn set_file_collapsed(&mut self, file: usize, collapsed: bool) {
        if file >= self.files.len() {
            return;
        }
        let changed = if collapsed {
            self.collapsed_files.insert(file)
        } else {
            self.collapsed_files.remove(&file)
        };
        if changed {
            if collapsed && self.cursor.is_some_and(|c| c.file == file) {
                self.cursor = None;
            }
            self.rebuild_rows();
        }
    }

    /// Toggles collapse state for `file` and returns the new `collapsed` state.
    pub fn toggle_file_collapsed(&mut self, file: usize) -> bool {
        let next = !self.is_file_collapsed(file);
        self.set_file_collapsed(file, next);
        self.is_file_collapsed(file)
    }

    /// Collapses every file.
    pub fn collapse_all(&mut self) {
        self.collapsed_files = (0..self.files.len()).collect();
        self.cursor = None;
        self.rebuild_rows();
    }

    /// Expands every file.
    pub fn expand_all(&mut self) {
        if !self.collapsed_files.is_empty() {
            self.collapsed_files.clear();
            self.rebuild_rows();
        }
    }

    // ---- Context / hunk fold expansion ----

    /// Reveals up to `step` hidden unchanged lines from `(file, gap_index)`.
    ///
    /// Returns `true` when additional lines became visible.
    pub fn expand_gap(&mut self, file: usize, gap_index: usize, step: usize) -> bool {
        if step == 0 || file >= self.files.len() {
            return false;
        }
        let total = self.gap_total_lines(file, gap_index);
        if total == 0 {
            return false;
        }
        let cur = self.expanded_gaps.get(&(file, gap_index)).copied().unwrap_or(0);
        if cur >= total {
            return false;
        }
        let next = cur.saturating_add(step).min(total);
        self.expanded_gaps.insert((file, gap_index), next);
        self.rebuild_rows();
        true
    }

    /// Expands every context gap in `file`.
    pub fn expand_all_context(&mut self, file: usize) {
        let Some(f) = self.files.get(file) else { return };
        let gap_count = f.hunks.len() + 1;
        for g in 0..gap_count {
            let total = self.gap_total_lines(file, g);
            if total > 0 {
                self.expanded_gaps.insert((file, g), total);
            }
        }
        self.rebuild_rows();
    }

    /// Refolds all previously expanded unchanged context gaps.
    pub fn reset_folds(&mut self) {
        if !self.expanded_gaps.is_empty() {
            self.expanded_gaps.clear();
            self.rebuild_rows();
        }
    }

    // ---- Visible row projection ----

    /// Flattened visible rows reflecting current mode, file collapse state, and expanded folds.
    pub fn visible_rows(&self) -> &[DiffVisibleRow] {
        &self.rows
    }

    fn gap_bounds(&self, file_idx: usize, gap_index: usize) -> Option<(Range<u32>, Range<u32>)> {
        let f = self.files.get(file_idx)?;
        if f.hunks.is_empty() {
            return None;
        }
        let (old_start, new_start, old_end, new_end) = if gap_index == 0 {
            let first = &f.hunks[0];
            (1u32, 1u32, first.old_start.max(1), first.new_start.max(1))
        } else if gap_index < f.hunks.len() {
            let prev = &f.hunks[gap_index - 1];
            let next = &f.hunks[gap_index];
            (
                prev.old_start.saturating_add(prev.old_count),
                prev.new_start.saturating_add(prev.new_count),
                next.old_start,
                next.new_start,
            )
        } else if gap_index == f.hunks.len() && !f.old_lines.is_empty() {
            let last = &f.hunks[f.hunks.len() - 1];
            let o_s = last.old_start.saturating_add(last.old_count);
            let n_s = last.new_start.saturating_add(last.new_count);
            let o_e = (f.old_lines.len() as u32).saturating_add(1);
            let n_e = (f.new_lines.len() as u32).saturating_add(1);
            (o_s, n_s, o_e, n_e)
        } else {
            return None;
        };
        if old_end <= old_start && new_end <= new_start {
            return None;
        }
        Some((old_start..old_end, new_start..new_end))
    }

    fn gap_total_lines(&self, file_idx: usize, gap_index: usize) -> usize {
        let Some((old_r, new_r)) = self.gap_bounds(file_idx, gap_index) else {
            return 0;
        };
        let o = old_r.end.saturating_sub(old_r.start) as usize;
        let n = new_r.end.saturating_sub(new_r.start) as usize;
        o.max(n)
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        let file_count = self.files.len();
        for fi in 0..file_count {
            let collapsed = self.collapsed_files.contains(&fi);
            self.rows.push(DiffVisibleRow::FileHeader { file: fi, collapsed });
            if collapsed {
                continue;
            }
            let hunk_count = self.files[fi].hunks.len();
            for hi in 0..hunk_count {
                self.push_gap_rows(fi, hi);
                self.rows.push(DiffVisibleRow::HunkHeader { file: fi, hunk: hi });
                match self.mode {
                    DiffMode::Unified => {
                        let line_count = self.files[fi].hunks[hi].lines.len();
                        for li in 0..line_count {
                            self.rows.push(DiffVisibleRow::UnifiedLine {
                                file: fi,
                                hunk: hi,
                                line: li,
                            });
                        }
                    }
                    DiffMode::Split => {
                        let pairs = pair_hunk_lines(&self.files[fi].hunks[hi].lines);
                        for pair in pairs {
                            self.rows.push(DiffVisibleRow::SplitLine {
                                file: fi,
                                hunk: hi,
                                old: pair.old,
                                new: pair.new,
                            });
                        }
                    }
                }
            }
            if hunk_count > 0 {
                self.push_gap_rows(fi, hunk_count);
            }
        }
    }

    fn push_gap_rows(&mut self, fi: usize, gap_index: usize) {
        let Some((old_r, new_r)) = self.gap_bounds(fi, gap_index) else {
            return;
        };
        let total = (old_r.end.saturating_sub(old_r.start))
            .max(new_r.end.saturating_sub(new_r.start)) as usize;
        if total == 0 {
            return;
        }
        let expanded = self.expanded_gaps.get(&(fi, gap_index)).copied().unwrap_or(0).min(total);
        for k in 0..expanded {
            let old_line = old_r.start.saturating_add(k as u32);
            let new_line = new_r.start.saturating_add(k as u32);
            let text = self.files[fi]
                .old_lines
                .get(old_line.saturating_sub(1) as usize)
                .or_else(|| self.files[fi].new_lines.get(new_line.saturating_sub(1) as usize))
                .cloned()
                .unwrap_or_default();
            self.rows.push(DiffVisibleRow::ExpandedContext {
                file: fi,
                old_line,
                new_line,
                text,
            });
        }
        let remaining = total - expanded;
        if remaining > 0 {
            let rem_old = old_r.start.saturating_add(expanded as u32)..old_r.end;
            let rem_new = new_r.start.saturating_add(expanded as u32)..new_r.end;
            self.rows.push(DiffVisibleRow::FoldGap {
                file: fi,
                gap_index,
                old_range: rem_old,
                new_range: rem_new,
                hidden_lines: remaining,
            });
        }
    }

    // ---- Cursor, hunk nav, selection & copy ----

    /// Active line cursor, if positioned on a visible hunk line.
    pub fn cursor(&self) -> Option<DiffLineRef> {
        self.cursor
    }

    /// Sets or clears the active line cursor (clears if target does not exist or its file is
    /// collapsed).
    pub fn set_cursor(&mut self, cursor: Option<DiffLineRef>) {
        self.cursor = cursor.filter(|c| {
            !self.is_file_collapsed(c.file)
                && self
                    .files
                    .get(c.file)
                    .and_then(|f| f.hunks.get(c.hunk))
                    .and_then(|h| h.lines.get(c.line))
                    .is_some()
        });
        if let Some(c) = self.cursor {
            self.preferred_side = c.side;
        }
    }

    /// Visible row index of the active cursor, if any.
    pub fn cursor_row_index(&self) -> Option<usize> {
        let c = self.cursor?;
        self.rows.iter().position(|r| match *r {
            DiffVisibleRow::UnifiedLine { file, hunk, line } => {
                file == c.file && hunk == c.hunk && line == c.line
            }
            DiffVisibleRow::SplitLine { file, hunk, old, new } => {
                file == c.file && hunk == c.hunk && (old == Some(c.line) || new == Some(c.line))
            }
            _ => false,
        })
    }

    /// Active line-selection range, if any.
    pub fn selection(&self) -> Option<DiffLineRange> {
        self.selection
    }

    /// Sets or clears the active line selection.
    pub fn set_selection(&mut self, range: Option<DiffLineRange>) {
        self.selection = range;
    }

    /// Clears the active line selection.
    pub fn clear_selection(&mut self) {
        self.selection = None;
    }

    fn line_ref_for_row(&self, row_idx: usize, preferred: DiffSide) -> Option<DiffLineRef> {
        match *self.rows.get(row_idx)? {
            DiffVisibleRow::UnifiedLine { file, hunk, line } => {
                let kind = self.files[file].hunks[hunk].lines[line].kind;
                let side = match kind {
                    DiffLineKind::Removed => DiffSide::Old,
                    DiffLineKind::Added | DiffLineKind::Context => DiffSide::New,
                };
                Some(DiffLineRef { file, hunk, line, side })
            }
            DiffVisibleRow::SplitLine { file, hunk, old, new } => match preferred {
                DiffSide::Old => old
                    .map(|l| DiffLineRef { file, hunk, line: l, side: DiffSide::Old })
                    .or_else(|| {
                        new.map(|l| DiffLineRef { file, hunk, line: l, side: DiffSide::New })
                    }),
                DiffSide::New => new
                    .map(|l| DiffLineRef { file, hunk, line: l, side: DiffSide::New })
                    .or_else(|| {
                        old.map(|l| DiffLineRef { file, hunk, line: l, side: DiffSide::Old })
                    }),
            },
            _ => None,
        }
    }

    fn move_cursor_to_nav_pos(&mut self, nav_pos: usize, extend: bool) -> bool {
        let nav: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.is_navigable_line().then_some(i))
            .collect();
        if nav.is_empty() {
            return false;
        }
        let target_row = nav[nav_pos.min(nav.len() - 1)];
        let Some(next) = self.line_ref_for_row(target_row, self.preferred_side) else {
            return false;
        };
        let prev = self.cursor;
        self.cursor = Some(next);
        if extend {
            let anchor = self.selection.map(|s| s.anchor).or(prev).unwrap_or(next);
            self.selection = Some(DiffLineRange { anchor, focus: next });
        }
        prev != Some(next) || extend
    }

    /// Moves the keyboard line cursor by `delta` navigable lines (clamping at first/last line).
    pub fn step_line(&mut self, delta: isize, extend_selection: bool) -> bool {
        let nav: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.is_navigable_line().then_some(i))
            .collect();
        if nav.is_empty() {
            return false;
        }
        let cur_pos = self
            .cursor_row_index()
            .and_then(|ri| nav.iter().position(|&x| x == ri));
        let next_pos = match cur_pos {
            Some(p) => (p as isize + delta).clamp(0, (nav.len() - 1) as isize) as usize,
            None if delta < 0 => nav.len() - 1,
            None => 0,
        };
        self.move_cursor_to_nav_pos(next_pos, extend_selection)
    }

    /// Jumps to the first line of the next visible hunk after the cursor (or the first hunk).
    pub fn next_hunk(&mut self) -> Option<(usize, usize)> {
        let cur = self.cursor.map(|c| (c.file, c.hunk));
        for ri in 0..self.rows.len() {
            if let Some(lr) = self.line_ref_for_row(ri, self.preferred_side) {
                let loc = (lr.file, lr.hunk);
                if cur.is_none_or(|c| loc > c) {
                    self.cursor = Some(lr);
                    return Some(loc);
                }
            }
        }
        None
    }

    /// Jumps to the first line of the previous visible hunk before the cursor.
    pub fn prev_hunk(&mut self) -> Option<(usize, usize)> {
        let cur = self.cursor.map(|c| (c.file, c.hunk));
        let mut hunks: Vec<(usize, usize, DiffLineRef)> = Vec::new();
        for ri in 0..self.rows.len() {
            if let Some(lr) = self.line_ref_for_row(ri, self.preferred_side) {
                let loc = (lr.file, lr.hunk);
                if hunks.last().is_none_or(|(f, h, _)| (*f, *h) != loc) {
                    hunks.push((loc.0, loc.1, lr));
                }
            }
        }
        let target = match cur {
            Some(c) => hunks.into_iter().rev().find(|(f, h, _)| (*f, *h) < c),
            None => hunks.into_iter().last(),
        }?;
        self.cursor = Some(target.2);
        Some((target.0, target.1))
    }

    /// Switches the cursor to `side` on the current split row when available.
    pub fn switch_split_side(&mut self, side: DiffSide) -> bool {
        self.preferred_side = side;
        if self.mode != DiffMode::Split {
            return false;
        }
        let Some(ri) = self.cursor_row_index() else {
            return false;
        };
        let Some(next) = self.line_ref_for_row(ri, side) else {
            return false;
        };
        let changed = self.cursor != Some(next);
        self.cursor = Some(next);
        changed
    }

    /// Extracts plain text of the active selection (or single cursor line when no selection is
    /// active) joined by `'\n'`. In [`DiffMode::Split`], when both endpoints share the same
    /// [`DiffSide`], only lines belonging to that side are copied.
    pub fn selected_text(&self) -> Option<String> {
        let range = self.selection.or_else(|| self.cursor.map(DiffLineRange::single))?;
        let (start, end) = range.ordered();
        let side_filter = (self.mode == DiffMode::Split && start.side == end.side)
            .then_some(start.side);

        let mut lines: Vec<&str> = Vec::new();
        for fi in start.file..=end.file.min(self.files.len().saturating_sub(1)) {
            let file = &self.files[fi];
            let h_lo = if fi == start.file { start.hunk } else { 0 };
            let h_hi = if fi == end.file {
                end.hunk.min(file.hunks.len().saturating_sub(1))
            } else {
                file.hunks.len().saturating_sub(1)
            };
            if file.hunks.is_empty() || h_lo > h_hi {
                continue;
            }
            for hi in h_lo..=h_hi {
                let hunk = &file.hunks[hi];
                let l_lo = if fi == start.file && hi == start.hunk { start.line } else { 0 };
                let l_hi = if fi == end.file && hi == end.hunk {
                    end.line.min(hunk.lines.len().saturating_sub(1))
                } else {
                    hunk.lines.len().saturating_sub(1)
                };
                if hunk.lines.is_empty() || l_lo > l_hi {
                    continue;
                }
                for line in &hunk.lines[l_lo..=l_hi] {
                    if let Some(side) = side_filter {
                        let matches_side = match side {
                            DiffSide::Old => line.old.is_some(),
                            DiffSide::New => line.new.is_some(),
                        };
                        if !matches_side {
                            continue;
                        }
                    }
                    lines.push(line.text.as_str());
                }
            }
        }
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    // ---- Range highlights ----

    /// Replaces inline range highlights (e.g. search matches).
    pub fn set_highlights(&mut self, highlights: Vec<DiffHighlight>) {
        self.highlights = highlights;
    }

    /// Clears all inline highlights.
    pub fn clear_highlights(&mut self) {
        self.highlights.clear();
    }

    /// Iterates highlights attached to `(file, side, line_number)`.
    pub fn highlights_for(
        &self,
        file: usize,
        side: DiffSide,
        line_number: u32,
    ) -> impl Iterator<Item = &DiffHighlight> {
        self.highlights
            .iter()
            .filter(move |h| h.file == file && h.side == side && h.line_number == line_number)
    }

    // ---- Keyboard handling ----

    /// Handles diff keyboard navigation, selection, hunk jumping, commenting, and copy:
    /// - `Up` / `Down` (`+ Shift` extends selection)
    /// - `PageUp` / `PageDown` (`+ Shift` extends selection)
    /// - `Home` / `End` (`+ Shift` extends selection)
    /// - `Left` / `Right` (switches active column side in [`DiffMode::Split`])
    /// - `]` / `[` (jumps to next / previous hunk)
    /// - `Space` (toggles selection on the active cursor line)
    /// - `Enter` (emits [`DiffKeyAction::Comment`] for active selection or cursor line)
    /// - `Escape` (clears active selection)
    /// - `Cmd/Ctrl+C` (emits [`DiffKeyAction::CopyText`] for active selection or cursor line)
    pub fn handle_key(&mut self, ev: &KeyEvent, page_step: usize) -> DiffKeyAction {
        let page = page_step.max(1) as isize;
        let extend = ev.mods.shift && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt;
        let plain = !ev.mods.shift && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.logo;

        match &ev.key {
            Key::Command('c') => {
                if let Some(text) = self.selected_text() {
                    DiffKeyAction::CopyText(text)
                } else {
                    DiffKeyAction::Ignored
                }
            }
            Key::Up if plain || extend => {
                self.step_line(-1, extend);
                if extend {
                    DiffKeyAction::SelectionChanged(self.selection)
                } else {
                    DiffKeyAction::Handled
                }
            }
            Key::Down if plain || extend => {
                self.step_line(1, extend);
                if extend {
                    DiffKeyAction::SelectionChanged(self.selection)
                } else {
                    DiffKeyAction::Handled
                }
            }
            Key::PageUp if plain || extend => {
                self.step_line(-page, extend);
                if extend {
                    DiffKeyAction::SelectionChanged(self.selection)
                } else {
                    DiffKeyAction::Handled
                }
            }
            Key::PageDown if plain || extend => {
                self.step_line(page, extend);
                if extend {
                    DiffKeyAction::SelectionChanged(self.selection)
                } else {
                    DiffKeyAction::Handled
                }
            }
            Key::Home if plain || extend => {
                self.move_cursor_to_nav_pos(0, extend);
                if extend {
                    DiffKeyAction::SelectionChanged(self.selection)
                } else {
                    DiffKeyAction::Handled
                }
            }
            Key::End if plain || extend => {
                self.move_cursor_to_nav_pos(usize::MAX, extend);
                if extend {
                    DiffKeyAction::SelectionChanged(self.selection)
                } else {
                    DiffKeyAction::Handled
                }
            }
            Key::Left if plain && self.mode == DiffMode::Split => {
                self.switch_split_side(DiffSide::Old);
                DiffKeyAction::Handled
            }
            Key::Right if plain && self.mode == DiffMode::Split => {
                self.switch_split_side(DiffSide::New);
                DiffKeyAction::Handled
            }
            Key::Text(s) if plain && s == "]" => match self.next_hunk() {
                Some((file, hunk)) => DiffKeyAction::JumpHunk { file, hunk },
                None => DiffKeyAction::Handled,
            },
            Key::Text(s) if plain && s == "[" => match self.prev_hunk() {
                Some((file, hunk)) => DiffKeyAction::JumpHunk { file, hunk },
                None => DiffKeyAction::Handled,
            },
            Key::Text(s) if plain && s == " " => {
                let Some(c) = self.cursor else {
                    return DiffKeyAction::Ignored;
                };
                if self.selection == Some(DiffLineRange::single(c)) {
                    self.selection = None;
                } else {
                    self.selection = Some(DiffLineRange::single(c));
                }
                DiffKeyAction::SelectionChanged(self.selection)
            }
            Key::Enter if plain => {
                let Some(range) = self.selection.or_else(|| self.cursor.map(DiffLineRange::single))
                else {
                    return DiffKeyAction::Ignored;
                };
                DiffKeyAction::Comment(range)
            }
            Key::Escape if plain => {
                if self.selection.take().is_some() {
                    DiffKeyAction::SelectionChanged(None)
                } else {
                    DiffKeyAction::Ignored
                }
            }
            _ => DiffKeyAction::Ignored,
        }
    }
}
