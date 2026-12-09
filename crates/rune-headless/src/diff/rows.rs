//! Pure-data row, cursor, selection, highlight, and key-action types used by [`super::DiffState`].

use std::ops::Range;

use super::Side;

/// Unified (single column) vs split (side-by-side) diff layout mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DiffMode {
    /// One column, removed lines above the added lines that replace them.
    #[default]
    Unified,
    /// Old on the left, new on the right, changed lines side by side.
    Split,
}

/// Stable pointer to a specific rendered hunk line and side inside [`super::DiffState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DiffLineRef {
    pub file: usize,
    pub hunk: usize,
    pub line: usize,
    pub side: Side,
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
        Self {
            anchor: at,
            focus: at,
        }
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

/// One flattened visible row produced by [`super::DiffState::visible_rows`].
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
    /// Expanded unchanged context line revealed via [`super::DiffState::expand_gap`].
    ExpandedContext {
        file: usize,
        old_line: u32,
        new_line: u32,
        text: String,
    },
    /// Hunk `@@ ... @@` separator header.
    HunkHeader { file: usize, hunk: usize },
    /// Single line in [`DiffMode::Unified`].
    UnifiedLine {
        file: usize,
        hunk: usize,
        line: usize,
    },
    /// Paired line in [`DiffMode::Split`].
    SplitLine {
        file: usize,
        hunk: usize,
        old: Option<usize>,
        new: Option<usize>,
    },
}

impl DiffVisibleRow {
    /// Stable deterministic element key for this row inside a diff keyed `prefix`.
    pub fn element_key(&self, prefix: &str) -> String {
        match self {
            Self::FileHeader { file, .. } => format!("{prefix}-f{file}-hdr"),
            Self::FoldGap {
                file, gap_index, ..
            } => format!("{prefix}-f{file}-gap{gap_index}"),
            Self::ExpandedContext { file, old_line, .. } => {
                format!("{prefix}-f{file}-ctx{old_line}")
            }
            Self::HunkHeader { file, hunk } => format!("{prefix}-f{file}-h{hunk}"),
            Self::UnifiedLine { file, hunk, line } => {
                format!("{prefix}-f{file}-h{hunk}-l{line}")
            }
            Self::SplitLine {
                file,
                hunk,
                old,
                new,
            } => match (old, new) {
                (Some(o), Some(n)) => format!("{prefix}-f{file}-h{hunk}-s{o}_{n}"),
                (Some(o), None) => format!("{prefix}-f{file}-h{hunk}-so{o}"),
                (None, Some(n)) => format!("{prefix}-f{file}-h{hunk}-sn{n}"),
                (None, None) => format!("{prefix}-f{file}-h{hunk}-se"),
            },
        }
    }

    pub(super) fn is_navigable_line(&self) -> bool {
        matches!(self, Self::UnifiedLine { .. } | Self::SplitLine { .. })
    }
}

/// Caller-supplied inline UTF-8 byte-range highlight attached to a diff line (e.g. search matches
/// or diagnostic spans), keyed for [`rune::Tx::scroll_center_highlight_in`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffHighlight {
    pub file: usize,
    pub side: Side,
    /// 1-based line number on `side`.
    pub line_number: u32,
    /// UTF-8 byte range within the line's text.
    pub range: Range<usize>,
    /// Stable highlight key.
    pub key: String,
    /// Whether this highlight is the active match.
    pub active: bool,
}

/// Structured outcome returned by [`super::DiffState::handle_key`].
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
