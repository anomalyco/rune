//! Per-file virtual-row layout emission, localized single-file splicing, and in-place edit-key
//! updates on caret movement (`O(log R_f)` from a visible line; bounded `O(R_f)` scan within file
//! `f` when moving from a hidden or collapsed line).

use std::collections::HashMap;
use std::hash::BuildHasherDefault;

use super::super::prepared::row_line_in;
use super::super::{DiffMode, DiffState, FileUi, Gap, Row};
use super::{CompactDiffKey, DiffKeyKind, key_kind_n, next_keys_rev};
use crate::diff::{FileDiff, FileStatus, Side, SplitRow};

#[inline]
fn shows_gap_row(file: &FileDiff, hidden: Option<u32>, show_unknown_tail: bool) -> bool {
    match hidden {
        Some(n) => n > 0,
        None => show_unknown_tail && !matches!(file.status, FileStatus::Added | FileStatus::Deleted),
    }
}

/// Upper-bound row and hunk-anchor counts for one file (exact in unified mode).
pub(super) fn estimate_file_rows(
    file: &FileDiff,
    ui: &FileUi,
    file_gaps: &[Gap],
    editing_total: Option<u32>,
    show_unknown_tail: bool,
) -> (usize, usize) {
    let mut est_rows = 1usize;
    let mut est_hunks = 0usize;
    if ui.collapsed {
        return (est_rows, est_hunks);
    }
    est_hunks += file.hunks.len();
    if file.hunks.is_empty() {
        if let Some(total) = editing_total {
            let n = file.new_len().unwrap_or(0).min(file.old_len().unwrap_or(u32::MAX));
            est_rows += n.max(total) as usize;
        } else {
            est_rows += 1;
        }
        return (est_rows, est_hunks);
    }
    let mut last_new = 0u32;
    for (gap, &g) in file_gaps.iter().enumerate() {
        let (top, bottom) = ui.folds[gap].shown(g.len);
        let top = g.len.map_or(top, |n| top.min(n));
        let bottom = g.len.map_or(0, |n| bottom.min(n.saturating_sub(top)));
        let hidden = g.len.map(|n| n.saturating_sub(top.saturating_add(bottom)));
        est_rows += top as usize + bottom as usize + usize::from(shows_gap_row(file, hidden, show_unknown_tail));
        if editing_total.is_some() {
            if top > 0 {
                last_new = last_new.max(g.new.saturating_add(top - 1));
            }
            if bottom > 0
                && let Some(n) = g.len
            {
                last_new = last_new.max(g.new.saturating_add(n - 1));
            }
            if let Some(h) = file.hunks.get(gap) {
                last_new = last_new.max(h.lines.iter().filter_map(|l| l.number(Side::New)).max().unwrap_or(0));
            }
        }
    }
    est_rows += file.hunks.iter().map(|h| h.lines.len()).sum::<usize>();
    if let Some(total) = editing_total {
        est_rows += total.saturating_sub(last_new) as usize;
    }
    (est_rows, est_hunks)
}

/// Appends file `f`'s rows, duplicate-disambiguated base keys (before stamping
/// [`CompactDiffKey::edit`]), and global hunk-anchor indices anchored at `base_row`.
pub(super) fn build_file_layout_into(
    files: &[FileDiff],
    f: usize,
    ui: &FileUi,
    file_gaps: &[Gap],
    mode: DiffMode,
    editing_total: Option<u32>,
    show_unknown_tail: bool,
    base_row: usize,
    rows: &mut Vec<Row>,
    keys: &mut Vec<CompactDiffKey>,
    hunk_rows: &mut Vec<u32>,
    seen: &mut HashMap<(u8, u32), u32, BuildHasherDefault<rune_motion::Fx>>,
) {
    let file = &files[f];
    let fu = f as u32;
    let file_start = rows.len();
    rows.push(Row::File(fu));
    if !ui.collapsed {
        if file.hunks.is_empty() {
            if editing_total.is_some() {
                let n = file.new_len().unwrap_or(0).min(file.old_len().unwrap_or(u32::MAX));
                rows.extend((1..=n).map(|k| Row::Ctx { f: fu, old: k, new: k }));
            } else {
                rows.push(Row::Note(fu));
            }
        } else {
            for (gap, &g) in file_gaps.iter().enumerate() {
                let (top, bottom) = ui.folds[gap].shown(g.len);
                let top = g.len.map_or(top, |n| top.min(n));
                let bottom = g.len.map_or(0, |n| bottom.min(n.saturating_sub(top)));
                let ctx = |k: u32| Row::Ctx { f: fu, old: g.old.saturating_add(k), new: g.new.saturating_add(k) };
                rows.extend((0..top).map(ctx));
                let hidden = g.len.map(|n| n.saturating_sub(top.saturating_add(bottom)));
                let first_rel = rows.len();
                if shows_gap_row(file, hidden, show_unknown_tail) {
                    rows.push(Row::Gap { f: fu, gap: gap as u32 });
                }
                if let Some(n) = g.len {
                    rows.extend((n - bottom..n).map(ctx));
                }
                let Some(h) = file.hunks.get(gap) else { break };
                let hu = gap as u32;
                match mode {
                    DiffMode::Split => rows.extend(h.split_rows().map(|r| match r {
                        SplitRow::Pair { del, add } => Row::Pair { f: fu, h: hu, del: del as u32, add: add as u32 },
                        SplitRow::Line(i) => Row::Line { f: fu, h: hu, i: i as u32 },
                    })),
                    DiffMode::Unified => rows.extend((0..h.lines.len() as u32).map(|i| Row::Line { f: fu, h: hu, i })),
                }
                if rows.len() > first_rel {
                    hunk_rows.push((base_row + (first_rel - file_start)) as u32);
                }
            }
        }
        if let Some(total) = editing_total {
            let last_new = rows[file_start..].iter().filter_map(|&r| row_line_in(files, r, Side::New)).max().unwrap_or(0);
            if last_new < total {
                rows.extend((last_new + 1..=total).map(|new| Row::EditTail { f: fu, new }));
            }
        }
    }
    let file_slice = &rows[file_start..];
    keys.reserve(file_slice.len());
    if file_slice.len() == 1 {
        let (kind, n) = key_kind_n(files, file_slice[0]);
        keys.push(CompactDiffKey::new(fu, kind, n, 0));
        return;
    }
    if seen.capacity() > file_slice.len().saturating_mul(4).max(64) {
        *seen = HashMap::default();
    } else {
        seen.clear();
    }
    for &r in file_slice {
        let (kind, n) = key_kind_n(files, r);
        let dup = seen.entry((kind as u8, n)).or_insert(0);
        keys.push(CompactDiffKey::new(fu, kind, n, *dup));
        *dup = dup.saturating_add(1);
    }
}

impl DiffState {
    /// Rebuilds only file `f`'s slice of `rows`, `keys`, `file_rows`, and `hunk_rows`, falling
    /// back to a full [`Self::rebuild`] when filtered via `show_only` or when layout indices do
    /// not cover every file.
    pub(in super::super) fn rebuild_file(&mut self, f: usize) {
        self.rebuild_file_set(&[f]);
    }

    /// Rebuilds files `a` and `b` in one layout transaction: `alt_layout` and `nav` clear once,
    /// `rev` bumps once, `keys_rev` bumps at most once, and `visible_rows` is anchored on the
    /// pre-switch layout and remapped once after both files splice (preventing an intermediate
    /// collapse from prematurely clamping `visible_rows`). Deduplicates `a == b` and falls back to
    /// a single [`Self::rebuild`] when `show_only` is active or layout indices cannot splice both.
    pub(in super::super) fn rebuild_two_files(&mut self, a: usize, b: usize) {
        if a == b {
            self.rebuild_file_set(&[a]);
            return;
        }
        let (lo, hi) = if a < b { (a, b) } else { (b, a) };
        if let Some((_, r1_lo)) = self.file_range(lo)
            && let Some((r0_hi, _)) = self.file_range(hi)
            && r1_lo <= r0_hi
        {
            self.rebuild_file_set(&[lo, hi]);
        } else {
            self.rebuild();
        }
    }

    fn file_range(&self, f: usize) -> Option<(usize, usize)> {
        let r0 = *self.file_rows.get(f)? as usize;
        let r1 = self.file_rows.get(f + 1).map_or(self.rows.len(), |&r| r as usize);
        (r0 <= r1 && r1 <= self.rows.len()).then_some((r0, r1))
    }

    fn rebuild_file_set(&mut self, targets: &[usize]) {
        if self.only.is_some()
            || self.file_rows.len() != self.files.len()
            || self.rows.len() != self.keys.len()
            || targets.iter().any(|&f| f >= self.files.len() || self.file_range(f).is_none())
        {
            self.rebuild();
            return;
        }
        *self.alt_layout.get_mut() = None;
        self.rev += 1;
        self.nav = None;
        let top = self.visible_anchor_key();
        let mut keys_changed = self.keys_rev == 0;
        let mut seen: HashMap<(u8, u32), u32, BuildHasherDefault<rune_motion::Fx>> = HashMap::default();
        for &f in targets {
            let Some((r0, r1)) = self.file_range(f) else { continue };
            keys_changed |= self.splice_file_in_place(f, r0, r1, &mut seen);
        }
        if keys_changed {
            self.keys_rev = next_keys_rev();
        }
        self.remap_visible_rows(top);
        self.prune_cursor();
    }

    fn splice_file_in_place(
        &mut self,
        f: usize,
        r0: usize,
        r1: usize,
        seen: &mut HashMap<(u8, u32), u32, BuildHasherDefault<rune_motion::Fx>>,
    ) -> bool {
        let editing_here = self.edit.as_ref().filter(|e| e.file == f).map(|e| (e.line, e.line_count()));
        let editing_total = editing_here.map(|(_, total)| total);
        let (est_rows, est_hunks) =
            estimate_file_rows(&self.files[f], &self.ui[f], &self.gaps[f], editing_total, self.show_unknown_tail);
        let mut rows_f = Vec::with_capacity(est_rows);
        let mut keys_f = Vec::with_capacity(est_rows);
        let mut hunk_rows_f = Vec::with_capacity(est_hunks);
        build_file_layout_into(
            &self.files,
            f,
            &self.ui[f],
            &self.gaps[f],
            self.mode,
            editing_total,
            self.show_unknown_tail,
            r0,
            &mut rows_f,
            &mut keys_f,
            &mut hunk_rows_f,
            seen,
        );
        let delta = rows_f.len() as isize - (r1 - r0) as isize;
        if delta == 0 {
            self.rows[r0..r1].copy_from_slice(&rows_f);
        } else {
            self.rows.splice(r0..r1, rows_f);
            for start in &mut self.file_rows[f + 1..] {
                *start = (*start as usize).wrapping_add_signed(delta) as u32;
            }
        }
        let (r0_u, r1_u) = (r0 as u32, r1 as u32);
        let h0 = self.hunk_rows.partition_point(|&hr| hr < r0_u);
        let h1 = h0 + self.hunk_rows[h0..].partition_point(|&hr| hr < r1_u);
        let new_hunks = hunk_rows_f.len();
        if h1 - h0 == new_hunks {
            self.hunk_rows[h0..h1].copy_from_slice(&hunk_rows_f);
        } else {
            self.hunk_rows.splice(h0..h1, hunk_rows_f);
        }
        if delta != 0 {
            for hr in &mut self.hunk_rows[h0 + new_hunks..] {
                *hr = (*hr as usize).wrapping_add_signed(delta) as u32;
            }
        }
        if let Some((line, _)) = editing_here
            && let Some(r) = self.row_of_line(f, Side::New, line)
            && r >= r0
            && r - r0 < keys_f.len()
        {
            keys_f[r - r0] = CompactDiffKey::edit(f);
        }
        let keys_changed = delta != 0 || &self.keys[r0..r1] != keys_f.as_slice();
        if delta == 0 {
            if keys_changed {
                self.keys[r0..r1].copy_from_slice(&keys_f);
            }
        } else {
            self.keys.splice(r0..r1, keys_f);
        }
        keys_changed
    }

    /// Moves `CompactDiffKey::edit(f)` in place from `old_line` to the active caret line in
    /// `O(log R_f)` when file `f` has non-empty monotonic hunks and `old_line` is visible (or a
    /// bounded `O(R_f)` scan of file `f`'s keys when moving from a hidden or collapsed line,
    /// falling back to `rebuild_file` otherwise). Leaves `rows` untouched and skips `keys` and
    /// `keys_rev` updates when the caret stays on the same row while still bumping `rev`.
    pub(in super::super) fn move_edit_key(&mut self, old_line: u32) {
        let Some((f, new_line)) = self.edit.as_ref().map(|e| (e.file, e.line)) else {
            self.rebuild();
            return;
        };
        if self.only.is_some()
            || self.keys_rev == 0
            || self.file_rows.len() != self.files.len()
            || self.rows.len() != self.keys.len()
            || f >= self.files.len()
            || self.files[f].hunks.is_empty()
        {
            self.rebuild_file(f);
            return;
        }
        let Some((r0, r1)) = self.file_range(f) else {
            self.rebuild();
            return;
        };
        let edit_key = CompactDiffKey::edit(f);
        let old_row = self.row_of_line(f, Side::New, old_line);
        if let Some(old) = old_row
            && (old < r0 || old >= r1 || self.keys[old] != edit_key)
        {
            self.rebuild_file(f);
            return;
        }
        if old_row.is_none() && self.keys[r0..r1].contains(&edit_key) {
            self.rebuild_file(f);
            return;
        }
        let new_row = if new_line == old_line { old_row } else { self.row_of_line(f, Side::New, new_line) };
        if let Some(new) = new_row
            && (new < r0 || new >= r1)
        {
            self.rebuild_file(f);
            return;
        }
        *self.alt_layout.get_mut() = None;
        self.rev += 1;
        self.nav = None;
        let top = self.visible_anchor_key();
        if old_row != new_row {
            let monotonic = self.monotonic.get(f).copied().unwrap_or(false);
            if let Some(old) = old_row {
                self.keys[old] = row_key_in_file(&self.files, &self.rows, f, r0, old, monotonic);
            }
            if let Some(new) = new_row {
                self.keys[new] = edit_key;
            }
            self.keys_rev = next_keys_rev();
        }
        self.remap_visible_rows(top);
        self.prune_cursor();
    }
}

fn row_key_in_file(
    files: &[FileDiff],
    rows: &[Row],
    f: usize,
    r0: usize,
    row: usize,
    monotonic: bool,
) -> CompactDiffKey {
    let (kind, n) = key_kind_n(files, rows[row]);
    let non_zero_line = !matches!(kind, DiffKeyKind::Context | DiffKeyKind::Old | DiffKeyKind::New) || n > 0;
    let dup = if monotonic && non_zero_line {
        0
    } else {
        rows[r0..row].iter().filter(|&&r| key_kind_n(files, r) == (kind, n)).count() as u32
    };
    CompactDiffKey::new(f as u32, kind, n, dup)
}
