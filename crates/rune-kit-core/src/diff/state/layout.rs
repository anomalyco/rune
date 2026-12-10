//! Virtual row layout, row keying, line lookup, gap discovery, and chunked syntax highlighting.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::rc::Rc;

use super::prepared::{ProvidedHighlights, row_line_in};
use super::{DiffMode, DiffState, FileUi, Gap, Row};
use crate::diff::{FileDiff, LineKind, LineRef, Side, SplitRow};
use crate::syntax::Highlight;

pub(super) struct BuiltLayout {
    pub(super) rows: Vec<Row>,
    pub(super) keys: Vec<String>,
    pub(super) file_rows: Vec<u32>,
    pub(super) hunk_rows: Vec<u32>,
    pub(super) keys_rev: u64,
}

/// Highlights of 128 lines of one side, by line number.
pub(super) struct Chunk {
    /// Byte offset of each line in the chunk's text, and one past the last.
    starts: Vec<usize>,
    hl: Rc<[Highlight]>,
}

impl Chunk {
    /// The bytes this chunk holds: its line offsets and its highlights.
    pub(super) fn bytes(&self) -> usize {
        size_of::<Chunk>() + self.starts.capacity() * size_of::<usize>() + self.hl.len() * size_of::<Highlight>()
    }
}

pub(super) const CHUNK: u32 = 128;

impl DiffState {
    /// Line `n` of `side` of file `f`, from its whole text, its hunks or an unchanged range.
    pub(crate) fn side_line(&self, f: usize, side: Side, n: u32) -> Option<&str> {
        let file = self.files.get(f)?;
        if let Some(text) = file.side_text_line(side, n) {
            return Some(text);
        }
        let hunks = &file.hunks;
        let line_in = |h: usize| -> Option<&str> {
            let hunk = hunks.get(h)?;
            let off = u64::from(n).checked_sub(hunk.first_u64(side))?;
            let &i = self.side_lines[f][h][side as usize].get(usize::try_from(off).ok()?)?;
            hunk.lines.get(i as usize).map(|l| l.text.as_str())
        };
        let n64 = u64::from(n);
        let h = hunks.partition_point(|h| h.end_u64(side) <= n64);
        if let Some(text) = line_in(h) {
            return Some(text);
        }
        if !self.hunks_ordered[f][side as usize] {
            for idx in 0..hunks.len() {
                if let Some(text) = line_in(idx) {
                    return Some(text);
                }
            }
        }
        let g = self.gaps[f].get(h)?;
        let start = if side == Side::Old { g.old } else { g.new };
        let off = n.checked_sub(start)?;
        if g.len.is_some_and(|len| off >= len) {
            return None;
        }
        file.context_line(g.old.checked_add(off)?, g.new.checked_add(off)?)
            .or_else(|| self.attached_texts.get(&f)?.line(g.new.checked_add(off)?))
    }

    /// Colour-only highlights of line `n` of `side` of file `f`, relative to the line.
    pub(crate) fn highlights(
        &self,
        f: usize,
        side: Side,
        n: u32,
    ) -> Vec<(std::ops::Range<usize>, crate::syntax::Paint)> {
        let Some(file) = self.files.get(f) else { return Vec::new() };
        if n == 0 {
            return Vec::new();
        }
        let lang = crate::syntax::lang_for_path(file.path());
        if self.highlighter.is_builtin() && !lang.is_some_and(crate::syntax::known) {
            return Vec::new();
        }
        let c = (n - 1) / CHUNK;
        let key = (f as u32, side, c);
        let chunk = self.chunks.borrow().get(&key);
        let chunk = chunk.unwrap_or_else(|| {
            let mut text = String::with_capacity(CHUNK as usize * 48);
            let mut starts = Vec::with_capacity(CHUNK as usize + 1);
            let base = c * CHUNK + 1;
            for i in 0..CHUNK {
                starts.push(text.len());
                if let Some(m) = base.checked_add(i) {
                    text.push_str(self.side_line(f, side, m).unwrap_or(""));
                }
                text.push('\n');
            }
            starts.push(text.len());
            let hl = self.highlighter.highlight(lang, &text);
            let chunk = Rc::new(Chunk { starts, hl });
            self.chunks.borrow_mut().insert(key, chunk.clone());
            chunk
        });
        let k = ((n - 1) % CHUNK) as usize;
        let (a, b) = (chunk.starts[k], chunk.starts[k + 1] - 1);
        let first = chunk.hl.partition_point(|(r, _)| r.end <= a);
        chunk.hl[first..]
            .iter()
            .take_while(|(r, _)| r.start < b)
            .map(|(r, p)| (r.start.max(a).saturating_sub(a)..r.end.min(b).saturating_sub(a), *p))
            .filter(|(r, _)| !r.is_empty())
            .collect()
    }

    /// Resolved syntax highlights for `text` at `(file, at)` (delegates to the non-blocking
    /// [`DiffHighlightProvider`](super::DiffHighlightProvider) when installed).
    pub fn line_highlights(&self, file: usize, at: LineRef, text: &str) -> ProvidedHighlights {
        if let Some(provider) = &self.highlight_provider {
            return if at.line > 0 { provider.line_highlights(file, at, text) } else { ProvidedHighlights::default() };
        }
        ProvidedHighlights { runs: self.sync_highlights_for(file, at.side, at.line, text), pending: false }
    }

    /// Allocation-free memo fingerprint for row `r`'s provider-supplied highlights (`0` when unused).
    pub(crate) fn syntax_version(&self, r: Row) -> u64 {
        let Some(provider) = &self.highlight_provider else { return 0 };
        let f = r.file();
        let old = self.row_line(r, Side::Old).map_or(0, |n| provider.line_version(f, LineRef::new(Side::Old, n)));
        let new = self.row_line(r, Side::New).map_or(0, |n| provider.line_version(f, LineRef::new(Side::New, n)));
        old.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ new.rotate_left(17)
    }

    pub(crate) fn highlights_for(
        &self,
        f: usize,
        side: Side,
        n: u32,
        text: &str,
    ) -> Vec<(std::ops::Range<usize>, crate::syntax::Paint)> {
        if let Some(provider) = &self.highlight_provider {
            return if n > 0 { provider.line_highlights(f, LineRef::new(side, n), text).runs } else { Vec::new() };
        }
        self.sync_highlights_for(f, side, n, text)
    }

    fn sync_highlights_for(
        &self,
        f: usize,
        side: Side,
        n: u32,
        text: &str,
    ) -> Vec<(std::ops::Range<usize>, crate::syntax::Paint)> {
        if n > 0 && self.side_line(f, side, n) == Some(text) {
            return self.highlights(f, side, n);
        }
        let Some(file) = self.files.get(f) else { return Vec::new() };
        let lang = crate::syntax::lang_for_path(file.path());
        if self.highlighter.is_builtin() && !lang.is_some_and(crate::syntax::known) {
            return Vec::new();
        }
        self.highlighter.highlight(lang, text).iter().cloned().collect()
    }

    /// Row `r`'s line number on `side`.
    pub(crate) fn row_line(&self, r: Row, side: Side) -> Option<u32> {
        row_line_in(&self.files, r, side)
    }

    /// Lay the rows out again from the files, modes and expanded ranges.
    pub(super) fn rebuild(&mut self) {
        self.rev += 1;
        self.nav = None;
        let edit_info = self.edit.as_ref().map(|e| (e.file, e.line, e.line_count()));
        let mut built = build_layout(&self.files, &self.ui, &self.gaps, self.mode, self.only, edit_info);
        if !self.visible_rows.is_empty() {
            if let Some(top) = self.keys.get(self.visible_rows.start)
                && let Some(start) = built.keys.iter().position(|k| k == top)
            {
                let len = self.visible_rows.len();
                self.visible_rows = start..start.saturating_add(len).min(built.rows.len());
            } else {
                self.visible_rows = 0..0;
            }
        }
        self.rows = built.rows;
        self.file_rows = built.file_rows;
        self.hunk_rows = built.hunk_rows;
        if let Some((file, line, _)) = edit_info
            && let Some(r) = self.row_of_line(file, Side::New, line)
        {
            built.keys[r] = super::edit::edit_row_key(file);
        }
        if self.keys_rev == 0 || self.keys != built.keys {
            self.keys_rev = built.keys_rev;
        }
        self.keys = built.keys;
        self.prune_cursor();
    }
}

pub(super) fn build_layout(
    files: &[FileDiff],
    ui: &[FileUi],
    gaps: &[Vec<Gap>],
    mode: DiffMode,
    only: Option<usize>,
    edit: Option<(usize, u32, u32)>,
) -> BuiltLayout {
    let (mut est_rows, mut est_hunks) = (0usize, 0usize);
    for (f, file) in files.iter().enumerate() {
        if only.is_some_and(|o| o != f) {
            continue;
        }
        est_rows += 1;
        if !ui[f].collapsed {
            est_hunks += file.hunks.len();
            if file.hunks.is_empty() {
                est_rows += 1;
            } else {
                est_rows += file.hunks.iter().map(|h| h.lines.len()).sum::<usize>();
            }
        }
    }
    let mut rows = Vec::with_capacity(est_rows);
    let mut file_rows = Vec::with_capacity(files.len());
    let mut hunk_rows = Vec::with_capacity(est_hunks);
    for (f, file) in files.iter().enumerate() {
        let fu = f as u32;
        file_rows.push(rows.len() as u32);
        if only.is_some_and(|o| o != f) {
            continue;
        }
        rows.push(Row::File(fu));
        if ui[f].collapsed {
            continue;
        }
        let editing_here = edit.filter(|&(ef, _, _)| ef == f);
        if file.hunks.is_empty() {
            if editing_here.is_some() {
                let n = file.new_len().unwrap_or(0).min(file.old_len().unwrap_or(u32::MAX));
                rows.extend((1..=n).map(|k| Row::Ctx { f: fu, old: k, new: k }));
            } else {
                rows.push(Row::Note(fu));
                continue;
            }
        } else {
            for (gap, &g) in gaps[f].iter().enumerate() {
                let (top, bottom) = ui[f].folds[gap].shown(g.len);
                let top = g.len.map_or(top, |n| top.min(n));
                let bottom = g.len.map_or(0, |n| bottom.min(n.saturating_sub(top)));
                let ctx = |k: u32| Row::Ctx { f: fu, old: g.old.saturating_add(k), new: g.new.saturating_add(k) };
                rows.extend((0..top).map(ctx));
                let hidden = g.len.map(|n| n.saturating_sub(top.saturating_add(bottom)));
                let first_row = rows.len() as u32;
                if hidden.is_some_and(|n| n > 0) {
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
                if rows.len() > first_row as usize {
                    hunk_rows.push(first_row);
                }
            }
        }
        if let Some((_, _, total)) = editing_here {
            let last_new = rows
                .iter()
                .rev()
                .take_while(|r| r.file() == f)
                .filter_map(|&r| row_line_in(files, r, Side::New))
                .max()
                .unwrap_or(0);
            if last_new < total {
                rows.extend((last_new + 1..=total).map(|new| Row::EditTail { f: fu, new }));
            }
        }
    }
    let mut seen: HashMap<(u32, u8, u32), u32> = HashMap::with_capacity(rows.len());
    let keys: Vec<String> = rows
        .iter()
        .map(|&r| {
            let slot = key_slot(files, r);
            let count = seen.entry(slot).or_insert(0);
            *count += 1;
            key_from_slot(slot, *count)
        })
        .collect();
    static KEYS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let keys_rev = KEYS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    BuiltLayout { rows, keys, file_rows, hunk_rows, keys_rev }
}

fn key_slot(files: &[FileDiff], r: Row) -> (u32, u8, u32) {
    match r {
        Row::File(f) => (f, 0, 0),
        Row::Note(f) => (f, 1, 0),
        Row::Gap { f, gap } => (f, 2, gap),
        Row::Ctx { f, old, .. } => (f, 3, old),
        Row::Line { f, h, i } => {
            let l = &files[f as usize].hunks[h as usize].lines[i as usize];
            match l.kind {
                LineKind::Context => (f, 3, l.old.unwrap_or(0)),
                LineKind::Removed => (f, 4, l.old.unwrap_or(0)),
                LineKind::Added => (f, 5, l.new.unwrap_or(0)),
            }
        }
        Row::Pair { f, h, del, .. } => (f, 4, files[f as usize].hunks[h as usize].lines[del as usize].old.unwrap_or(0)),
        Row::EditTail { f, new } => (f, 5, new),
    }
}

fn key_from_slot((f, kind, n): (u32, u8, u32), count: u32) -> String {
    let mut out = String::with_capacity(16);
    match kind {
        0 => {
            write!(out, "df{f}").ok();
        }
        1 => {
            write!(out, "df{f}.note").ok();
        }
        2 => {
            write!(out, "df{f}.g{n}").ok();
        }
        3 => {
            write!(out, "df{f}.c{n}").ok();
        }
        4 => {
            write!(out, "df{f}.o{n}").ok();
        }
        _ => {
            write!(out, "df{f}.n{n}").ok();
        }
    }
    if count > 1 {
        write!(out, "#{}", count - 1).ok();
    }
    out
}

/// The unchanged ranges before each hunk of `f` and after its last (incorporating `ext_new_len`
/// when external whole-file text is attached to a patch-only diff).
pub(super) fn gaps_with_len(f: &FileDiff, ext_new_len: Option<u32>) -> Vec<Gap> {
    let mut out = Vec::with_capacity(f.hunks.len() + 1);
    let max_end = f.old_len().map(|n| u64::from(n) + 1);
    let clamp = |v: u64| v.min(u64::from(u32::MAX)) as u32;
    let (mut old, mut new) = (1u64, 1u64);
    for h in &f.hunks {
        let first = h.first_u64(Side::Old);
        let target = max_end.map_or(first, |limit| first.min(limit));
        out.push(Gap { old: clamp(old), new: clamp(new), len: Some(clamp(target.saturating_sub(old))) });
        old = h.end_u64(Side::Old);
        new = h.end_u64(Side::New);
    }
    let tail = max_end
        .map(|limit| clamp(limit.saturating_sub(old)))
        .or_else(|| ext_new_len.map(|n| clamp((u64::from(n) + 1).saturating_sub(new))));
    out.push(Gap { old: clamp(old), new: clamp(new), len: if f.hunks.is_empty() { Some(0) } else { tail } });
    out
}
