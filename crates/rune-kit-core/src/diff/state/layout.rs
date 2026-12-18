//! Virtual row layout, row keying, line lookup, gap discovery, and chunked syntax highlighting.

use std::collections::{HashMap, HashSet};
use std::hash::BuildHasherDefault;
use std::rc::Rc;

use super::chunks::Chunk;
use super::prepared::{ProvidedHighlights, row_line_in};
use super::{DiffMode, DiffState, FileUi, Gap, Row};
use crate::diff::{FileDiff, LineKind, LineRef, Side, SplitRow};
use crate::syntax::Highlight;

/// Row-key category stored inline in [`CompactDiffKey`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum DiffKeyKind {
    File = 0,
    Note = 1,
    Gap = 2,
    Context = 3,
    Old = 4,
    New = 5,
    Edit = 6,
}

/// Lossless 16-byte inline representation of a diff virtual-row key (`df{f}`, `df{f}.note`,
/// `df{f}.g{n}`, `df{f}.c{n}`, `df{f}.o{n}`, `df{f}.n{n}`, `df{f}.edit`, plus full `u32` `#dup`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CompactDiffKey {
    file: u32,
    n: u32,
    dup: u32,
    kind: DiffKeyKind,
}

impl CompactDiffKey {
    #[inline]
    pub(crate) const fn new(file: u32, kind: DiffKeyKind, n: u32, dup: u32) -> Self {
        Self { file, n, dup, kind }
    }

    #[inline]
    pub(crate) const fn edit(file: usize) -> Self {
        Self::new(file as u32, DiffKeyKind::Edit, 0, 0)
    }

    #[inline]
    pub(crate) const fn file(self) -> u32 {
        self.file
    }

    #[inline]
    pub(crate) const fn n(self) -> u32 {
        self.n
    }

    #[inline]
    pub(crate) const fn kind(self) -> DiffKeyKind {
        self.kind
    }

    #[inline]
    pub(crate) const fn dup(self) -> u32 {
        self.dup
    }

    /// Formats this key into a stack-allocated UTF-8 buffer with zero heap allocations.
    pub(crate) fn format_buf(self) -> KeyBuf {
        let mut out = KeyBuf::new();
        out.push_bytes(b"df");
        out.push_u32(self.file);
        match self.kind() {
            DiffKeyKind::File => {}
            DiffKeyKind::Note => out.push_bytes(b".note"),
            DiffKeyKind::Gap => {
                out.push_bytes(b".g");
                out.push_u32(self.n);
            }
            DiffKeyKind::Context => {
                out.push_bytes(b".c");
                out.push_u32(self.n);
            }
            DiffKeyKind::Old => {
                out.push_bytes(b".o");
                out.push_u32(self.n);
            }
            DiffKeyKind::New => {
                out.push_bytes(b".n");
                out.push_u32(self.n);
            }
            DiffKeyKind::Edit => out.push_bytes(b".edit"),
        }
        let dup = self.dup();
        if dup > 0 {
            out.push_bytes(b"#");
            out.push_u32(dup);
        }
        out
    }

    #[inline]
    pub(crate) fn to_key_string(self) -> String {
        self.format_buf().as_str().to_owned()
    }
}

impl std::fmt::Display for CompactDiffKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.format_buf().as_str())
    }
}

/// Stack-allocated UTF-8 buffer large enough for any formatted [`CompactDiffKey`] (max 35 B).
pub(crate) struct KeyBuf {
    buf: [u8; 40],
    len: u8,
}

impl KeyBuf {
    #[inline]
    fn new() -> Self {
        Self { buf: [0; 40], len: 0 }
    }

    #[inline]
    fn push_bytes(&mut self, bytes: &[u8]) {
        let start = self.len as usize;
        let end = start + bytes.len();
        debug_assert!(end <= self.buf.len());
        self.buf[start..end].copy_from_slice(bytes);
        self.len = end as u8;
    }

    #[inline]
    fn push_u32(&mut self, mut v: u32) {
        let mut tmp = [0u8; 10];
        let mut i = tmp.len();
        loop {
            i -= 1;
            tmp[i] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        self.push_bytes(&tmp[i..]);
    }

    #[inline]
    pub(crate) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len as usize]).unwrap_or("")
    }
}

pub(super) struct BuiltLayout {
    pub(super) rows: Vec<Row>,
    pub(super) keys: Vec<CompactDiffKey>,
    pub(super) file_rows: Vec<u32>,
    pub(super) hunk_rows: Vec<u32>,
    pub(super) keys_rev: u64,
}

impl BuiltLayout {
    pub(super) fn allocated_bytes(&self) -> usize {
        self.rows
            .capacity()
            .saturating_mul(std::mem::size_of::<Row>())
            .saturating_add(self.keys.capacity().saturating_mul(std::mem::size_of::<CompactDiffKey>()))
            .saturating_add(self.file_rows.capacity().saturating_mul(std::mem::size_of::<u32>()))
            .saturating_add(self.hunk_rows.capacity().saturating_mul(std::mem::size_of::<u32>()))
    }

    fn min_bytes(&self) -> usize {
        self.rows
            .len()
            .saturating_mul(std::mem::size_of::<Row>())
            .saturating_add(self.keys.len().saturating_mul(std::mem::size_of::<CompactDiffKey>()))
            .saturating_add(self.file_rows.len().saturating_mul(std::mem::size_of::<u32>()))
            .saturating_add(self.hunk_rows.len().saturating_mul(std::mem::size_of::<u32>()))
    }

    fn shrink_to_fit(&mut self) {
        self.rows.shrink_to_fit();
        self.keys.shrink_to_fit();
        self.file_rows.shrink_to_fit();
        self.hunk_rows.shrink_to_fit();
    }
}

pub(super) const CHUNK: u32 = 128;

/// Maximum allocated heap bytes retained in `DiffState::alt_layout` for O(1) `Split <-> Unified`
/// toggles (64 MiB), bounding actual capacity across `rows`, `keys`, `file_rows`, and `hunk_rows`
/// while easily covering multi-hundred-thousand-line diffs.
const MAX_ALT_LAYOUT_BYTES: usize = 64 * 1024 * 1024;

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

    /// Colour-only highlights of line `n` of `side` of file `f` into `out`, clearing it first.
    fn highlights_into(&self, f: usize, side: Side, n: u32, out: &mut Vec<Highlight>) {
        out.clear();
        let Some(file) = self.files.get(f) else { return };
        if n == 0 {
            return;
        }
        let lang = crate::syntax::lang_for_path(file.path());
        if self.highlighter.is_builtin() && !lang.is_some_and(crate::syntax::known) {
            return;
        }
        let c = (n - 1) / CHUNK;
        let key = (f as u32, side, c);
        let chunk = self.chunks.borrow().get(&key);
        let chunk = chunk.unwrap_or_else(|| {
            let mut text = String::with_capacity(CHUNK as usize * 48);
            let mut starts = Vec::with_capacity(CHUNK as usize + 1);
            let base = c * CHUNK + 1;
            for i in 0..CHUNK {
                starts.push(u32::try_from(text.len()).unwrap_or(u32::MAX));
                if let Some(m) = base.checked_add(i) {
                    text.push_str(self.side_line(f, side, m).unwrap_or(""));
                }
                text.push('\n');
            }
            starts.push(u32::try_from(text.len()).unwrap_or(u32::MAX));
            let chunk = Rc::new(Chunk::build(starts.into_boxed_slice(), lang, &text, &self.highlighter));
            // Do not pin temporary browser `Lang::AUTO` chunks into `self.chunks` while
            // `highlights.wasm` or its off-thread Web Worker job is still in flight.
            let provisional = self.highlighter.is_builtin()
                && crate::syntax::Highlighter::last_builtin_provisional();
            if !provisional {
                self.chunks.borrow_mut().insert(key, chunk.clone());
            }
            chunk
        });
        chunk.line_highlights_into(((n - 1) % CHUNK) as usize, out);
    }

    #[cfg(test)]
    pub(crate) fn highlights(&self, f: usize, side: Side, n: u32) -> Vec<Highlight> {
        let mut out = Vec::new();
        self.highlights_into(f, side, n, &mut out);
        out
    }

    /// Resolved syntax highlights for `text` at `(file, at)` (delegates to the non-blocking
    /// [`DiffHighlightProvider`](super::DiffHighlightProvider) when installed).
    pub fn line_highlights(&self, file: usize, at: LineRef, text: &str) -> ProvidedHighlights {
        if let Some(provider) = &self.highlight_provider {
            return if at.line > 0 { provider.line_highlights(file, at, text) } else { ProvidedHighlights::default() };
        }
        let mut runs = Vec::new();
        self.sync_highlights_for_into(file, at.side, at.line, text, &mut runs);
        ProvidedHighlights { runs, pending: false }
    }

    /// Allocation-free memo fingerprint for row `r`'s provider-supplied highlights (`0` when unused).
    pub(crate) fn syntax_version(&self, r: Row) -> u64 {
        let Some(provider) = &self.highlight_provider else { return 0 };
        let f = r.file();
        let old = self.row_line(r, Side::Old).map_or(0, |n| provider.line_version(f, LineRef::new(Side::Old, n)));
        let new = self.row_line(r, Side::New).map_or(0, |n| provider.line_version(f, LineRef::new(Side::New, n)));
        old.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ new.rotate_left(17)
    }

    pub(crate) fn highlights_for(&self, f: usize, side: Side, n: u32, text: &str) -> Vec<Highlight> {
        let mut out = Vec::new();
        self.highlights_for_into(f, side, n, text, &mut out);
        out
    }

    /// Writes resolved syntax highlights for `text` at `(f, side, n)` into `out`, clearing it
    /// first and reusing its backing capacity when possible.
    pub(crate) fn highlights_for_into(&self, f: usize, side: Side, n: u32, text: &str, out: &mut Vec<Highlight>) {
        if let Some(provider) = &self.highlight_provider {
            out.clear();
            if n > 0 {
                let runs = provider.line_highlights(f, LineRef::new(side, n), text).runs;
                if runs.len() > out.capacity() {
                    *out = runs;
                } else {
                    out.extend(runs);
                }
            }
            return;
        }
        self.sync_highlights_for_into(f, side, n, text, out);
    }

    fn sync_highlights_for_into(&self, f: usize, side: Side, n: u32, text: &str, out: &mut Vec<Highlight>) {
        if n > 0 && self.side_line(f, side, n) == Some(text) {
            self.highlights_into(f, side, n, out);
            return;
        }
        out.clear();
        let Some(file) = self.files.get(f) else { return };
        let lang = crate::syntax::lang_for_path(file.path());
        if self.highlighter.is_builtin() && !lang.is_some_and(crate::syntax::known) {
            return;
        }
        out.extend_from_slice(&self.highlighter.highlight(lang, text));
    }

    /// Row `r`'s line number on `side`.
    pub(crate) fn row_line(&self, r: Row, side: Side) -> Option<u32> {
        row_line_in(&self.files, r, side)
    }

    /// Retains cached syntax-highlight chunks overlapping [`Self::visible_rows`] plus a `±1` chunk
    /// overscan around each visible `(file, side, chunk)` (so scrolling across a 128-line chunk
    /// boundary stays warm), shrinks sparse backing storage on the chunk cache, and releases any
    /// cached opposite-[`DiffMode`] layout.
    ///
    /// Returns without clearing chunks when [`Self::visible_rows`] is empty (for example in
    /// [`DiffView::whole`](super::super::DiffView::whole) mode or before the virtual list reports
    /// its first visible range). Hosts should invoke this from `App::on_active_trim` during
    /// sustained scrolling and invoke [`Self::rest`] from `App::on_rest` when the window goes idle.
    pub fn trim_chunks_to_visible(&self) {
        self.clear_alt_layout();
        if self.visible_rows.is_empty() {
            return;
        }
        let Ok(mut cache) = self.chunks.try_borrow_mut() else { return };
        if cache.is_empty() {
            cache.clear();
            return;
        }
        let end = self.visible_rows.end.min(self.rows.len());
        let start = self.visible_rows.start.min(end);
        if start >= end {
            return;
        }
        let mut keep: HashSet<super::chunks::ChunkKey, BuildHasherDefault<rune_motion::Fx>> = HashSet::default();
        let mut mark = |f: u32, side: Side, line: u32| {
            let chunk = (line - 1) / CHUNK;
            for c in chunk.saturating_sub(1)..=chunk.saturating_add(1) {
                keep.insert((f, side, c));
            }
        };
        for &r in &self.rows[start..end] {
            let f = r.file() as u32;
            if let Some(old) = self.row_line(r, Side::Old).filter(|&n| n > 0) {
                mark(f, Side::Old, old);
            }
            if let Some(new) = self.row_line(r, Side::New).filter(|&n| n > 0) {
                mark(f, Side::New, new);
            }
        }
        if keep.is_empty() {
            cache.clear();
        } else {
            cache.retain(|k| keep.contains(k));
        }
    }

    /// Releases any cached opposite-[`DiffMode`] layout without disturbing the active layout or
    /// syntax-highlight chunks.
    pub fn clear_alt_layout(&self) {
        if let Ok(mut alt) = self.alt_layout.try_borrow_mut() {
            *alt = None;
        }
    }

    #[cfg(test)]
    pub(super) fn has_alt_layout(&self, mode: DiffMode) -> bool {
        self.alt_layout.borrow().as_ref().is_some_and(|(m, _)| *m == mode)
    }

    #[cfg(test)]
    pub(super) fn alt_layout_allocated_bytes(&self) -> Option<usize> {
        self.alt_layout.borrow().as_ref().map(|(_, l)| l.allocated_bytes())
    }

    /// Clears all cached syntax-highlight chunks and cached opposite-mode layout, releasing
    /// backing storage.
    ///
    /// Hosts should invoke this from `App::on_rest` when a window or diff view becomes idle; for
    /// periodic active soft trims while scrolling, prefer [`Self::trim_chunks_to_visible`].
    pub fn rest(&self) {
        if let Ok(mut cache) = self.chunks.try_borrow_mut() {
            cache.clear();
        }
        self.clear_alt_layout();
    }

    /// Lay the rows out again from the files, modes and expanded ranges.
    pub(super) fn rebuild(&mut self) {
        *self.alt_layout.get_mut() = None;
        self.rev += 1;
        self.nav = None;
        let top = self.visible_anchor_key();
        let edit_info = self.edit.as_ref().map(|e| (e.file, e.line, e.line_count()));
        let mut built = build_layout(&self.files, &self.ui, &self.gaps, self.mode, self.only, edit_info);
        self.rows = built.rows;
        self.file_rows = built.file_rows;
        self.hunk_rows = built.hunk_rows;
        if let Some((file, line, _)) = edit_info
            && let Some(r) = self.row_of_line(file, Side::New, line)
        {
            built.keys[r] = CompactDiffKey::edit(file);
        }
        if self.keys_rev == 0 || self.keys != built.keys {
            self.keys_rev = built.keys_rev;
        }
        self.keys = built.keys;
        self.remap_visible_rows(top);
        self.prune_cursor();
    }

    /// Switches to `mode`, swapping in the cached opposite-mode layout in O(1) when warm or
    /// building it once and caching the previous mode's layout for instant round-trip toggles.
    pub(super) fn switch_mode(&mut self, mode: DiffMode) {
        let prev_mode = self.mode;
        if prev_mode == mode {
            return;
        }
        self.mode = mode;
        self.rev += 1;
        self.nav = None;
        let top = self.visible_anchor_key();

        let cached = self.alt_layout.get_mut().take().filter(|(m, _)| *m == mode).map(|(_, l)| l);
        if let Some(cached) = cached {
            let prev_layout = BuiltLayout {
                rows: std::mem::replace(&mut self.rows, cached.rows),
                keys: std::mem::replace(&mut self.keys, cached.keys),
                file_rows: std::mem::replace(&mut self.file_rows, cached.file_rows),
                hunk_rows: std::mem::replace(&mut self.hunk_rows, cached.hunk_rows),
                keys_rev: std::mem::replace(&mut self.keys_rev, cached.keys_rev),
            };
            self.stash_alt_layout(prev_mode, prev_layout);
            self.remap_visible_rows(top);
            self.prune_cursor();
            return;
        }

        let edit_info = self.edit.as_ref().map(|e| (e.file, e.line, e.line_count()));
        let mut built = build_layout(&self.files, &self.ui, &self.gaps, self.mode, self.only, edit_info);
        let prev_rows = std::mem::replace(&mut self.rows, built.rows);
        let prev_file_rows = std::mem::replace(&mut self.file_rows, built.file_rows);
        let prev_hunk_rows = std::mem::replace(&mut self.hunk_rows, built.hunk_rows);
        if let Some((file, line, _)) = edit_info
            && let Some(r) = self.row_of_line(file, Side::New, line)
        {
            built.keys[r] = CompactDiffKey::edit(file);
        }
        let next_keys_rev = if self.keys_rev == 0 || self.keys != built.keys {
            built.keys_rev
        } else {
            self.keys_rev
        };
        let prev_keys = std::mem::replace(&mut self.keys, built.keys);
        let prev_keys_rev = std::mem::replace(&mut self.keys_rev, next_keys_rev);
        self.stash_alt_layout(
            prev_mode,
            BuiltLayout {
                rows: prev_rows,
                keys: prev_keys,
                file_rows: prev_file_rows,
                hunk_rows: prev_hunk_rows,
                keys_rev: prev_keys_rev,
            },
        );
        self.remap_visible_rows(top);
        self.prune_cursor();
    }

    fn stash_alt_layout(&mut self, mode: DiffMode, mut layout: BuiltLayout) {
        if layout.keys_rev == 0 || layout.min_bytes() > MAX_ALT_LAYOUT_BYTES {
            return;
        }
        layout.shrink_to_fit();
        if layout.allocated_bytes() <= MAX_ALT_LAYOUT_BYTES {
            *self.alt_layout.get_mut() = Some((mode, layout));
        }
    }

    fn visible_anchor_key(&self) -> Option<CompactDiffKey> {
        (!self.visible_rows.is_empty())
            .then(|| self.keys.get(self.visible_rows.start).copied())
            .flatten()
    }

    fn remap_visible_rows(&mut self, top: Option<CompactDiffKey>) {
        if self.visible_rows.is_empty() {
            return;
        }
        if let Some(top) = top
            && let Some(start) = self.find_key_row(top)
        {
            let len = self.visible_rows.len();
            self.visible_rows = start..start.saturating_add(len).min(self.rows.len());
        } else {
            self.visible_rows = 0..0;
        }
    }

    /// Resolves `target` in `O(1)` / `O(log R)` on monotonic files (using `file_rows`,
    /// `row_of_line`, and binary search over gap/hunk order), falling back to a per-file scan
    /// only for duplicate keys (`dup > 0`) or non-monotonic/malformed hunks.
    pub(super) fn find_key_row(&self, target: CompactDiffKey) -> Option<usize> {
        let f = target.file() as usize;
        let start = (*self.file_rows.get(f)? as usize).min(self.keys.len());
        let end = self.file_rows.get(f + 1).map_or(self.keys.len(), |&r| (r as usize).min(self.keys.len()));
        if start >= end {
            return None;
        }
        let non_zero_line = !matches!(target.kind(), DiffKeyKind::Context | DiffKeyKind::Old | DiffKeyKind::New)
            || target.n() > 0;
        if target.dup() == 0 && non_zero_line && self.monotonic.get(f).copied().unwrap_or(false) {
            let hit = match target.kind() {
                DiffKeyKind::File => Some(start),
                DiffKeyKind::Note => (start + 1 < end).then_some(start + 1),
                DiffKeyKind::Edit => self
                    .edit
                    .as_ref()
                    .filter(|e| e.file == f)
                    .and_then(|e| self.row_of_line(f, Side::New, e.line)),
                DiffKeyKind::Context | DiffKeyKind::Old => self.row_of_line(f, Side::Old, target.n()),
                DiffKeyKind::New => self.row_of_line(f, Side::New, target.n()),
                DiffKeyKind::Gap => self.gap_row_in_slice(f, target.n(), start, end),
            };
            return hit.filter(|&r| self.keys.get(r) == Some(&target));
        }
        self.keys.get(start..end)?.iter().position(|&k| k == target).map(|off| start + off)
    }

    fn gap_row_in_slice(&self, file: usize, gap_u: u32, start: usize, end: usize) -> Option<usize> {
        let &g = self.gaps.get(file)?.get(gap_u as usize)?;
        let len = g.len?;
        let top = self.ui.get(file)?.folds.get(gap_u as usize)?.shown(Some(len)).0.min(len);
        let split = g.old.saturating_add(top);
        let slice = self.rows.get(start..end)?;
        slice
            .binary_search_by(|&r| match r {
                Row::File(_) | Row::Note(_) => std::cmp::Ordering::Less,
                Row::EditTail { .. } => std::cmp::Ordering::Greater,
                Row::Gap { gap, .. } => gap.cmp(&gap_u),
                Row::Line { h, .. } | Row::Pair { h, .. } => {
                    if h < gap_u {
                        std::cmp::Ordering::Less
                    } else {
                        std::cmp::Ordering::Greater
                    }
                }
                Row::Ctx { old, .. } => {
                    if old < split {
                        std::cmp::Ordering::Less
                    } else {
                        std::cmp::Ordering::Greater
                    }
                }
            })
            .ok()
            .map(|off| start + off)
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
            let editing_here = edit.filter(|&(ef, _, _)| ef == f);
            if file.hunks.is_empty() {
                if let Some((_, _, total)) = editing_here {
                    let n = file.new_len().unwrap_or(0).min(file.old_len().unwrap_or(u32::MAX));
                    est_rows += n.max(total) as usize;
                } else {
                    est_rows += 1;
                }
            } else {
                let mut last_new = 0u32;
                for (gap, &g) in gaps[f].iter().enumerate() {
                    let (top, bottom) = ui[f].folds[gap].shown(g.len);
                    let top = g.len.map_or(top, |n| top.min(n));
                    let bottom = g.len.map_or(0, |n| bottom.min(n.saturating_sub(top)));
                    let hidden = g.len.map(|n| n.saturating_sub(top.saturating_add(bottom)));
                    est_rows += top as usize + bottom as usize + usize::from(hidden.is_some_and(|n| n > 0));
                    if editing_here.is_some() {
                        if top > 0 {
                            last_new = last_new.max(g.new.saturating_add(top - 1));
                        }
                        if bottom > 0
                            && let Some(n) = g.len
                        {
                            last_new = last_new.max(g.new.saturating_add(n - 1));
                        }
                        if let Some(h) = file.hunks.get(gap) {
                            last_new = last_new.max(
                                h.lines.iter().filter_map(|l| l.number(Side::New)).max().unwrap_or(0),
                            );
                        }
                    }
                }
                est_rows += file.hunks.iter().map(|h| h.lines.len()).sum::<usize>();
                if let Some((_, _, total)) = editing_here {
                    est_rows += total.saturating_sub(last_new) as usize;
                }
            }
        }
    }
    let mut rows = Vec::with_capacity(est_rows);
    let mut keys = Vec::with_capacity(est_rows);
    let mut file_rows = Vec::with_capacity(files.len());
    let mut hunk_rows = Vec::with_capacity(est_hunks);
    let mut seen: HashMap<(u8, u32), u32, BuildHasherDefault<rune_motion::Fx>> = HashMap::default();
    for (f, file) in files.iter().enumerate() {
        let fu = f as u32;
        file_rows.push(rows.len() as u32);
        if only.is_some_and(|o| o != f) {
            continue;
        }
        let file_start = rows.len();
        rows.push(Row::File(fu));
        if !ui[f].collapsed {
            let editing_here = edit.filter(|&(ef, _, _)| ef == f);
            if file.hunks.is_empty() {
                if editing_here.is_some() {
                    let n = file.new_len().unwrap_or(0).min(file.old_len().unwrap_or(u32::MAX));
                    rows.extend((1..=n).map(|k| Row::Ctx { f: fu, old: k, new: k }));
                } else {
                    rows.push(Row::Note(fu));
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
        let file_slice = &rows[file_start..];
        keys.reserve(file_slice.len());
        if file_slice.len() == 1 {
            let (kind, n) = key_kind_n(files, file_slice[0]);
            keys.push(CompactDiffKey::new(fu, kind, n, 0));
        } else {
            if seen.capacity() > file_slice.len().saturating_mul(4).max(64) {
                seen = HashMap::default();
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
    }
    static KEYS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let keys_rev = KEYS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    BuiltLayout { rows, keys, file_rows, hunk_rows, keys_rev }
}

fn key_kind_n(files: &[FileDiff], r: Row) -> (DiffKeyKind, u32) {
    match r {
        Row::File(_) => (DiffKeyKind::File, 0),
        Row::Note(_) => (DiffKeyKind::Note, 0),
        Row::Gap { gap, .. } => (DiffKeyKind::Gap, gap),
        Row::Ctx { old, .. } => (DiffKeyKind::Context, old),
        Row::Line { f, h, i } => {
            let l = &files[f as usize].hunks[h as usize].lines[i as usize];
            match l.kind {
                LineKind::Context => (DiffKeyKind::Context, l.old.unwrap_or(0)),
                LineKind::Removed => (DiffKeyKind::Old, l.old.unwrap_or(0)),
                LineKind::Added => (DiffKeyKind::New, l.new.unwrap_or(0)),
            }
        }
        Row::Pair { f, h, del, .. } => {
            (DiffKeyKind::Old, files[f as usize].hunks[h as usize].lines[del as usize].old.unwrap_or(0))
        }
        Row::EditTail { new, .. } => (DiffKeyKind::New, new),
    }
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
