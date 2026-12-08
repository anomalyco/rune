//! Zero-chrome, `Kit`-free headless unified and split diff engine: [`parse`] for unified patches,
//! [`FileDiff::between`] for deterministic Myers line diffing, hunk/context folding, file collapse
//! state, keyboard hunk/line cursor navigation, range selection + copy extraction, inline range
//! highlights, WAI-ARIA helpers, and the type-erased virtualized [`HeadlessDiff`] builder.

mod builder;
mod myers;
mod parse;
mod state;

pub use builder::{
    DiffActionHandler, DiffRowRender, DiffStateRef, HeadlessDiff, aria_diff_file, aria_diff_line,
    aria_diff_region,
};
pub use parse::parse;
pub use state::{
    DiffHighlight, DiffKeyAction, DiffLineRange, DiffLineRef, DiffMode, DiffState, DiffVisibleRow,
};

use myers::{EditOp, diff_lines};

/// Side of a diff (`Old` = before change, `New` = after change).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DiffSide {
    Old,
    #[default]
    New,
}

/// Kind of a single line inside a [`DiffHunk`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
}

/// High-level change status of a [`FileDiff`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DiffFileStatus {
    #[default]
    Modified,
    Added,
    Removed,
    Renamed,
    Binary,
}

/// One line inside a [`DiffHunk`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DiffLine {
    pub kind: DiffLineKind,
    /// 1-based line number on the old side (`None` for added lines).
    pub old: Option<u32>,
    /// 1-based line number on the new side (`None` for removed lines).
    pub new: Option<u32>,
    /// Line text without its trailing line break.
    pub text: String,
    /// `true` when followed by `\ No newline at end of file`.
    pub no_newline: bool,
}

impl DiffLine {
    /// Returns the 1-based line number on `side`, if present.
    pub const fn number(&self, side: DiffSide) -> Option<u32> {
        match side {
            DiffSide::Old => self.old,
            DiffSide::New => self.new,
        }
    }
}

/// One contiguous hunk of context and changed lines.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DiffHunk {
    /// 1-based starting line on the old side (`0` for empty old file insertions).
    pub old_start: u32,
    /// Number of old-side lines covered by this hunk.
    pub old_count: u32,
    /// 1-based starting line on the new side (`0` for full deletions).
    pub new_start: u32,
    /// Number of new-side lines covered by this hunk.
    pub new_count: u32,
    /// Optional function/section context trailing the closing `@@`.
    pub header: String,
    /// Ordered lines in this hunk.
    pub lines: Vec<DiffLine>,
}

/// One side-by-side row pairing line indices within a [`DiffHunk::lines`] slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DiffSplitRow {
    pub old: Option<usize>,
    pub new: Option<usize>,
}

/// Pairs [`DiffLine`] entries in a hunk into side-by-side [`DiffSplitRow`] entries for split view.
///
/// Context lines occupy both columns; contiguous runs of removed lines followed by added lines
/// are paired in order with `None` padding on the shorter side.
pub fn pair_hunk_lines(lines: &[DiffLine]) -> Vec<DiffSplitRow> {
    let mut rows = Vec::with_capacity(lines.len());
    let mut i = 0usize;
    while i < lines.len() {
        match lines[i].kind {
            DiffLineKind::Context => {
                rows.push(DiffSplitRow { old: Some(i), new: Some(i) });
                i += 1;
            }
            DiffLineKind::Removed => {
                let rem_start = i;
                while i < lines.len() && lines[i].kind == DiffLineKind::Removed {
                    i += 1;
                }
                let rem_end = i;
                let add_start = i;
                while i < lines.len() && lines[i].kind == DiffLineKind::Added {
                    i += 1;
                }
                let add_end = i;
                let pairs = (rem_end - rem_start).max(add_end - add_start);
                for k in 0..pairs {
                    rows.push(DiffSplitRow {
                        old: (rem_start + k < rem_end).then_some(rem_start + k),
                        new: (add_start + k < add_end).then_some(add_start + k),
                    });
                }
            }
            DiffLineKind::Added => {
                rows.push(DiffSplitRow { old: None, new: Some(i) });
                i += 1;
            }
        }
    }
    rows
}

/// Parsed or computed diff for one file.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FileDiff {
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub status: DiffFileStatus,
    pub hunks: Vec<DiffHunk>,
    /// Optional full old-side lines enabling [`DiffState::expand_gap`] context unfolding.
    pub old_lines: Vec<String>,
    /// Optional full new-side lines enabling [`DiffState::expand_gap`] context unfolding.
    pub new_lines: Vec<String>,
}

impl FileDiff {
    pub(super) fn empty_modified() -> Self {
        Self {
            old_path: None,
            new_path: None,
            status: DiffFileStatus::Modified,
            hunks: Vec::new(),
            old_lines: Vec::new(),
            new_lines: Vec::new(),
        }
    }

    /// Best display path (`new_path`, falling back to `old_path`, then `""`).
    pub fn display_path(&self) -> &str {
        self.new_path
            .as_deref()
            .or(self.old_path.as_deref())
            .unwrap_or("")
    }

    /// Total added lines across all hunks.
    pub fn added_count(&self) -> usize {
        self.hunks
            .iter()
            .flat_map(|h| &h.lines)
            .filter(|l| l.kind == DiffLineKind::Added)
            .count()
    }

    /// Total removed lines across all hunks.
    pub fn removed_count(&self) -> usize {
        self.hunks
            .iter()
            .flat_map(|h| &h.lines)
            .filter(|l| l.kind == DiffLineKind::Removed)
            .count()
    }

    /// Computes a [`FileDiff`] between `old_text` and `new_text` with `context_lines` unchanged
    /// context lines around each change group. Populates `old_lines` / `new_lines` so
    /// [`DiffState::expand_gap`] can unfold any collapsed unchanged range.
    pub fn between(
        old_path: Option<&str>,
        new_path: Option<&str>,
        old_text: &str,
        new_text: &str,
        context_lines: usize,
    ) -> Self {
        let old_p = old_path.map(str::to_owned);
        let new_p = new_path.map(str::to_owned);
        let status = match (&old_p, &new_p) {
            (None, Some(_)) => DiffFileStatus::Added,
            (Some(_), None) => DiffFileStatus::Removed,
            (Some(a), Some(b)) if a != b => DiffFileStatus::Renamed,
            _ => DiffFileStatus::Modified,
        };

        let old_lines_ref = split_lines_strip_cr(old_text);
        let new_lines_ref = split_lines_strip_cr(new_text);
        let old_no_nl = !old_text.is_empty() && !old_text.ends_with('\n');
        let new_no_nl = !new_text.is_empty() && !new_text.ends_with('\n');

        let ops = diff_lines(&old_lines_ref, &new_lines_ref);
        let changed_indices: Vec<usize> = ops
            .iter()
            .enumerate()
            .filter_map(|(i, op)| (!matches!(op, EditOp::Equal(..))).then_some(i))
            .collect();

        let mut hunks = Vec::new();
        if !changed_indices.is_empty() {
            let mut groups: Vec<(usize, usize)> = Vec::new();
            let mut g_start = changed_indices[0].saturating_sub(context_lines);
            let mut g_end = (changed_indices[0] + context_lines + 1).min(ops.len());

            for &ci in &changed_indices[1..] {
                let s = ci.saturating_sub(context_lines);
                let e = (ci + context_lines + 1).min(ops.len());
                if s <= g_end {
                    g_end = e;
                } else {
                    groups.push((g_start, g_end));
                    g_start = s;
                    g_end = e;
                }
            }
            groups.push((g_start, g_end));

            for (s, e) in groups {
                let mut lines = Vec::with_capacity(e - s);
                let mut first_old: Option<u32> = None;
                let mut first_new: Option<u32> = None;
                let mut old_count: u32 = 0;
                let mut new_count: u32 = 0;

                for &op in &ops[s..e] {
                    match op {
                        EditOp::Equal(oi, ni) => {
                            let o1 = (oi + 1) as u32;
                            let n1 = (ni + 1) as u32;
                            first_old.get_or_insert(o1);
                            first_new.get_or_insert(n1);
                            old_count += 1;
                            new_count += 1;
                            let no_nl = (old_no_nl && oi + 1 == old_lines_ref.len())
                                || (new_no_nl && ni + 1 == new_lines_ref.len());
                            lines.push(DiffLine {
                                kind: DiffLineKind::Context,
                                old: Some(o1),
                                new: Some(n1),
                                text: old_lines_ref[oi].to_owned(),
                                no_newline: no_nl,
                            });
                        }
                        EditOp::Delete(oi) => {
                            let o1 = (oi + 1) as u32;
                            first_old.get_or_insert(o1);
                            old_count += 1;
                            lines.push(DiffLine {
                                kind: DiffLineKind::Removed,
                                old: Some(o1),
                                new: None,
                                text: old_lines_ref[oi].to_owned(),
                                no_newline: old_no_nl && oi + 1 == old_lines_ref.len(),
                            });
                        }
                        EditOp::Insert(ni) => {
                            let n1 = (ni + 1) as u32;
                            first_new.get_or_insert(n1);
                            new_count += 1;
                            lines.push(DiffLine {
                                kind: DiffLineKind::Added,
                                old: None,
                                new: Some(n1),
                                text: new_lines_ref[ni].to_owned(),
                                no_newline: new_no_nl && ni + 1 == new_lines_ref.len(),
                            });
                        }
                    }
                }

                hunks.push(DiffHunk {
                    old_start: first_old.unwrap_or(0),
                    old_count,
                    new_start: first_new.unwrap_or(0),
                    new_count,
                    header: String::new(),
                    lines,
                });
            }
        }

        Self {
            old_path: old_p,
            new_path: new_p,
            status,
            hunks,
            old_lines: old_lines_ref.into_iter().map(str::to_owned).collect(),
            new_lines: new_lines_ref.into_iter().map(str::to_owned).collect(),
        }
    }
}

fn split_lines_strip_cr(s: &str) -> Vec<&str> {
    if s.is_empty() {
        return Vec::new();
    }
    s.lines()
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect()
}

#[cfg(test)]
mod tests;