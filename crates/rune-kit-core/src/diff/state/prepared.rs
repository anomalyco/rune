//! Worker-prepared (`Send`) diff layouts, attached full texts, non-blocking highlight provider,
//! explicit gap-fold transitions, and monotonic/fallback row lookup.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::hash::BuildHasherDefault;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use super::layout::{BuiltLayout, build_layout};
use super::{
    DiffMode, DiffState, EXPAND_STEP, Expand, FileUi, Gap, GapsCsr, Row, SharedFileDiffs, SideLinesCsr, digits,
    empty_shared_files, hunks_ordered,
};
use crate::diff::{FileDiff, LineKind, LineRef, Side};
use crate::search::eq_byte;
use crate::syntax::Paint;

/// Pre-computed or asynchronously settled syntax highlight runs for one diff line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProvidedHighlights {
    pub runs: Vec<(Range<usize>, Paint)>,
    pub pending: bool,
}

/// Non-blocking syntax highlight provider for [`DiffState`] and [`DiffView`](crate::diff::DiffView).
pub trait DiffHighlightProvider {
    fn line_version(&self, file: usize, at: LineRef) -> u64;
    fn line_highlights(&self, file: usize, at: LineRef, text: &str) -> ProvidedHighlights;
}

/// Kind of a virtual row reported in [`DiffRowMeta`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DiffRowKind {
    FileHeader,
    FileNote,
    Gap(usize),
    Line,
}

/// Summary of one virtual row in [`DiffState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DiffRowMeta {
    pub index: usize,
    pub file: usize,
    pub kind: DiffRowKind,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GapReveal {
    Step(Expand),
    Around,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GapFold {
    Folded { top: u32, bottom: u32 },
    Pending { top: u32, bottom: u32, how: GapReveal },
    Expanded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GapEvent {
    Reveal(GapReveal),
    TextArrived,
    TextFailed,
    CollapseAll,
    ExpandAll,
}

impl GapFold {
    pub(super) fn shown(self, len: Option<u32>) -> (u32, u32) {
        match self {
            Self::Folded { top, bottom } | Self::Pending { top, bottom, .. } => match len {
                Some(n) if top.saturating_add(bottom) >= n => (n, 0),
                Some(_) => (top, bottom),
                None => (0, 0),
            },
            Self::Expanded => (len.unwrap_or(0), 0),
        }
    }

    pub(super) fn hidden(self, len: Option<u32>) -> Option<u32> {
        let (t, b) = self.shown(len);
        len.map(|n| n.saturating_sub(t.saturating_add(b)))
    }

    pub(super) fn clamped(self, len: Option<u32>) -> Self {
        let Some(n) = len else { return Self::Folded { top: 0, bottom: 0 } };
        match self {
            Self::Folded { top: 0, bottom: 0 } | Self::Pending { top: 0, bottom: 0, .. } => {
                Self::Folded { top: 0, bottom: 0 }
            }
            Self::Folded { top, bottom } | Self::Pending { top, bottom, .. } => {
                if top.saturating_add(bottom) >= n { Self::Expanded } else { Self::Folded { top, bottom } }
            }
            Self::Expanded => Self::Expanded,
        }
    }

    pub(super) fn step(self, ev: GapEvent, len: Option<u32>, has_text: bool, first: bool, last: bool) -> (Self, bool) {
        let reveal = |mut top: u32, mut bottom: u32, how: GapReveal| {
            let Some(n) = len else { return Self::Folded { top, bottom } };
            let hidden = n.saturating_sub(top.saturating_add(bottom));
            let step = hidden.min(EXPAND_STEP);
            match how {
                _ if hidden == 0 => return Self::Expanded,
                GapReveal::Step(Expand::All) => return Self::Expanded,
                GapReveal::Step(Expand::Up) if last => top = top.saturating_add(step),
                GapReveal::Step(Expand::Up) => bottom = bottom.saturating_add(step),
                GapReveal::Step(Expand::Down) => top = top.saturating_add(step),
                GapReveal::Around if first => bottom = bottom.saturating_add(step),
                GapReveal::Around if last => top = top.saturating_add(step),
                GapReveal::Around if hidden <= 2 * EXPAND_STEP => return Self::Expanded,
                GapReveal::Around => {
                    (top, bottom) = (top.saturating_add(EXPAND_STEP), bottom.saturating_add(EXPAND_STEP))
                }
            }
            if top.saturating_add(bottom) >= n { Self::Expanded } else { Self::Folded { top, bottom } }
        };
        match (self, ev) {
            (Self::Folded { top, bottom }, GapEvent::Reveal(how)) if !has_text => {
                (Self::Pending { top, bottom, how }, true)
            }
            (Self::Folded { top, bottom }, GapEvent::Reveal(how)) => (reveal(top, bottom, how), false),
            (Self::Pending { top, bottom, how }, GapEvent::TextArrived) if has_text => {
                (reveal(top, bottom, how), false)
            }
            (Self::Folded { top, bottom }, GapEvent::TextArrived)
                if has_text && len.is_some_and(|n| top.saturating_add(bottom) >= n) =>
            {
                (Self::Expanded, false)
            }
            (Self::Pending { top, bottom, .. }, GapEvent::TextFailed) => (Self::Folded { top, bottom }, false),
            (_, GapEvent::CollapseAll) => (Self::Folded { top: 0, bottom: 0 }, false),
            (Self::Folded { .. } | Self::Pending { .. }, GapEvent::ExpandAll) if has_text && len.is_some() => {
                (Self::Expanded, false)
            }
            (s, _) => (s, false),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct AttachedText(Arc<str>, Vec<u32>);

impl AttachedText {
    pub(super) fn new(text: Arc<str>) -> Self {
        let bytes = text.as_bytes();
        if bytes.is_empty() {
            return Self(text, Vec::new());
        }
        if bytes.len() == 1 {
            return Self(text, vec![0]);
        }
        let mut starts = Vec::with_capacity(bytes.len() / 40 + 1);
        starts.push(0);
        // Exclude the final byte so a trailing `\n` never starts an empty extra line.
        let (chunks, tail) = bytes[..bytes.len() - 1].as_chunks::<8>();
        for (chunk_idx, chunk) in chunks.iter().enumerate() {
            let mut mask = eq_byte(u64::from_le_bytes(*chunk), b'\n');
            let base = chunk_idx * 8;
            while mask != 0 {
                starts.push((base + (mask.trailing_zeros() >> 3) as usize + 1) as u32);
                mask &= mask - 1;
            }
        }
        let base = chunks.len() * 8;
        for (offset, &b) in tail.iter().enumerate() {
            if b == b'\n' {
                starts.push((base + offset + 1) as u32);
            }
        }
        Self(text, starts)
    }

    pub(super) fn line(&self, n: u32) -> Option<&str> {
        let idx = (n as usize).checked_sub(1)?;
        let a = *self.1.get(idx)? as usize;
        let b = self.1.get(idx + 1).map_or(self.0.len(), |&next| next as usize);
        Some(self.0[a..b].trim_end_matches(['\r', '\n']))
    }
}

pub(super) struct FileMetrics {
    pub(super) sole_sides: Vec<Option<Side>>,
    pub(super) ui: Vec<FileUi>,
    pub(super) side_lines: SideLinesCsr,
    pub(super) hunks_ordered: Vec<[bool; 2]>,
    pub(super) gaps: GapsCsr,
    pub(super) monotonic: Vec<bool>,
    pub(super) digits: Vec<u32>,
}

impl FileMetrics {
    pub(super) fn compute(files: &[FileDiff]) -> Self {
        let sl = SideLinesCsr::from_files(files);
        let gaps = GapsCsr::from_files(files);
        Self {
            sole_sides: files.iter().map(FileDiff::sole_side).collect(),
            ui: files
                .iter()
                .map(|f| FileUi {
                    collapsed: false,
                    folds: vec![GapFold::Folded { top: 0, bottom: 0 }; f.hunks.len() + 1],
                })
                .collect(),
            hunks_ordered: files.iter().enumerate().map(|(i, f)| hunks_ordered(f, &sl, i)).collect(),
            monotonic: files.iter().enumerate().map(|(i, f)| is_file_monotonic(f, &sl, i, &gaps[i])).collect(),
            digits: files.iter().map(|f| digits(f, None)).collect(),
            side_lines: sl,
            gaps,
        }
    }
}

pub(super) fn is_file_monotonic(file: &FileDiff, sl: &SideLinesCsr, file_idx: usize, file_gaps: &[Gap]) -> bool {
    if file_gaps.len() != file.hunks.len() + 1 {
        return false;
    }
    let (mut old_cur, mut new_cur) = (1u32, 1u32);
    for (hi, h) in file.hunks.iter().enumerate() {
        let ((of, nf), g) = ((h.first(Side::Old), h.first(Side::New)), file_gaps[hi]);
        if u64::from(of) != h.first_u64(Side::Old)
            || u64::from(nf) != h.first_u64(Side::New)
            || of < old_cur
            || nf < new_cur
            || (of - old_cur) != (nf - new_cur)
            || g.old != old_cur
            || g.new != new_cur
            || g.len != Some(of - old_cur)
        {
            return false;
        }
        let (Some(oe), Some(ne)) = (of.checked_add(h.old_count), nf.checked_add(h.new_count)) else { return false };
        for (side, first, count) in [(Side::Old, of, h.old_count), (Side::New, nf, h.new_count)] {
            let lines = sl.hunk(file_idx, hi, side as usize);
            if lines.len() != count as usize
                || !lines.iter().enumerate().all(|(k, &li)| h.lines[li as usize].number(side) == Some(first + k as u32))
            {
                return false;
            }
        }
        let len = h.lines.len();
        if !h.lines.iter().enumerate().all(|(i, l)| match (l.kind, l.pair) {
            (LineKind::Added, Some(d)) => d < len && h.lines[d].kind == LineKind::Removed && h.lines[d].pair == Some(i),
            (LineKind::Removed, Some(a)) => a < len && h.lines[a].kind == LineKind::Added && h.lines[a].pair == Some(i),
            _ => true,
        }) {
            return false;
        }
        (old_cur, new_cur) = (oe, ne);
    }
    let tail = file_gaps[file.hunks.len()];
    tail.old == old_cur && tail.new == new_cur
}

pub(super) fn row_line_in(files: &[FileDiff], r: Row, side: Side) -> Option<u32> {
    match r {
        Row::Ctx { old, new, .. } => Some(if side == Side::Old { old } else { new }),
        Row::Line { f, h, i } => files[f as usize].hunks[h as usize].lines[i as usize].number(side),
        Row::Pair { f, h, del, add } => {
            files[f as usize].hunks[h as usize].lines[(if side == Side::Old { del } else { add }) as usize].number(side)
        }
        Row::EditTail { new, .. } => (side == Side::New).then_some(new),
        _ => None,
    }
}

/// Worker-prepared (`Send + 'static`) diff layout ready to install into [`DiffState`] in O(1).
pub struct PreparedDiff {
    files: Vec<FileDiff>,
    attached_texts: HashMap<usize, AttachedText, BuildHasherDefault<rune_motion::Fx>>,
    metrics: FileMetrics,
    mode: DiffMode,
    wrap: bool,
    only: Option<usize>,
    layout: BuiltLayout,
    visible: usize,
}

const _: fn() = || {
    fn assert_send<T: Send + 'static>() {}
    assert_send::<PreparedDiff>();
};

impl std::fmt::Debug for PreparedDiff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedDiff")
            .field("files", &self.files.len())
            .field("rows", &self.layout.rows.len())
            .field("mode", &self.mode)
            .finish()
    }
}

impl PreparedDiff {
    pub fn new(files: Vec<FileDiff>) -> Self {
        Self::with_options(files, DiffMode::Unified, false, None)
    }

    pub fn with_options(files: Vec<FileDiff>, mode: DiffMode, wrap: bool, only: Option<usize>) -> Self {
        let only = only.filter(|&f| f < files.len());
        let metrics = FileMetrics::compute(&files);
        let layout = build_layout(&files, &metrics.ui, &metrics.gaps, mode, only, None, false);
        Self { files, attached_texts: HashMap::default(), metrics, mode, wrap, only, layout, visible: only.unwrap_or(0) }
    }
    pub fn attach_file_text(&mut self, file: usize, text: impl Into<Arc<str>>) -> bool {
        self.attach_batch(std::iter::once((file, text))) > 0
    }
    pub fn with_attached_texts(mut self, texts: impl IntoIterator<Item = (usize, impl Into<Arc<str>>)>) -> Self {
        self.attach_batch(texts);
        self
    }
    fn attach_batch(&mut self, texts: impl IntoIterator<Item = (usize, impl Into<Arc<str>>)>) -> usize {
        let (mut n, max) = (0, self.files.len());
        for (f, text) in texts.into_iter().filter(|(f, _)| *f < max) {
            let (att, m, fd) = (AttachedText::new(text.into()), &mut self.metrics, &self.files[f]);
            let len = Some(att.1.len() as u32);
            self.attached_texts.insert(f, att);
            m.gaps.replace_file(f, fd, len);
            m.digits[f] = digits(fd, len);
            m.monotonic[f] = is_file_monotonic(fd, &m.side_lines, f, &m.gaps[f]);
            n += 1;
        }
        if n > 0 {
            self.layout =
                build_layout(&self.files, &self.metrics.ui, &self.metrics.gaps, self.mode, self.only, None, false);
        }
        n
    }

    pub fn strip_sources(&mut self) {
        self.files.iter_mut().for_each(FileDiff::strip_sources);
    }

    pub fn files(&self) -> &[FileDiff] {
        &self.files
    }

    pub fn into_files(self) -> Vec<FileDiff> {
        self.files
    }

    pub fn into_state(self) -> DiffState {
        DiffState::from_prepared(self)
    }

    pub fn into_state_reusing(self, shared: Option<&SharedFileDiffs>) -> (DiffState, Option<Vec<FileDiff>>) {
        let mut s = DiffState::empty();
        let discarded = s.adopt_prepared_reusing(self, shared);
        (s, discarded)
    }
}

impl DiffState {
    pub fn from_prepared(prepared: PreparedDiff) -> DiffState {
        let mut s = DiffState::empty();
        let _ = s.adopt_prepared(prepared);
        s
    }

    pub fn adopt_prepared(&mut self, prepared: PreparedDiff) -> Option<Vec<FileDiff>> {
        self.adopt_prepared_reusing(prepared, None)
    }

    pub fn adopt_prepared_reusing(
        &mut self,
        prepared: PreparedDiff,
        shared: Option<&SharedFileDiffs>,
    ) -> Option<Vec<FileDiff>> {
        let reuse = (!prepared.files.is_empty())
            .then(|| {
                shared.filter(|e| e.as_slice() == prepared.files.as_slice()).or_else(|| {
                    (!self.files.is_empty()
                        && shared.is_none_or(|e| !Rc::ptr_eq(e, &self.files))
                        && self.files.as_slice() == prepared.files.as_slice())
                    .then_some(&self.files)
                })
            })
            .flatten();
        let (next_files, discarded_prepared) = match reuse {
            Some(existing) => (Rc::clone(existing), Some(prepared.files)),
            None if prepared.files.is_empty() => (empty_shared_files(), None),
            None => (Rc::new(prepared.files), None),
        };
        let discarded_old =
            Rc::try_unwrap(std::mem::replace(&mut self.files, next_files)).ok().filter(|v| !v.is_empty());
        let l = prepared.layout;
        let keys_rev = if self.keys_rev != 0 && self.keys == l.keys { self.keys_rev } else { l.keys_rev };
        self.apply_metrics(prepared.metrics);
        (self.mode, self.wrap, self.only) = (prepared.mode, prepared.wrap, prepared.only);
        (self.rows, self.keys, self.file_rows, self.hunk_rows, self.keys_rev) =
            (l.rows, l.keys, l.file_rows, l.hunk_rows, keys_rev);
        self.rev = self.rev.wrapping_add(1);
        self.edit = None;
        self.reset_transient(prepared.visible);
        self.attached_texts = prepared.attached_texts;
        if self.show_unknown_tail {
            self.rebuild();
        }
        match (discarded_prepared, discarded_old) {
            (Some(mut a), Some(b)) => {
                a.extend(b);
                Some(a)
            }
            (a, b) => a.or(b),
        }
    }

    /// Resolves `(file, side, line)` via O(log R) binary search for monotonic files and backward
    /// scan (`rposition`) fallback for malformed, overlapping, or nonmonotonic hunks.
    pub fn row_of_line(&self, file: usize, side: Side, line: u32) -> Option<usize> {
        let start = (*self.file_rows.get(file)? as usize).min(self.rows.len());
        let end =
            (self.file_rows.get(file + 1).copied().unwrap_or(self.rows.len() as u32) as usize).min(self.rows.len());
        if start >= end {
            return None;
        }
        let (slice, f) = (&self.rows[start..end], self.files.get(file)?);
        if !self.monotonic.get(file).copied().unwrap_or(false) || (self.editing() == Some(file) && f.hunks.is_empty()) {
            return slice.iter().rposition(|&r| row_line_in(&self.files, r, side) == Some(line)).map(|o| start + o);
        }
        let n64 = u64::from(line);
        let h = f.hunks.partition_point(|hk| hk.end_u64(side) <= n64);
        if let Some(hunk) = f.hunks.get(h).filter(|hk| hk.first_u64(side) <= n64) {
            let j = *self.side_lines.hunk(file, h, side as usize).get((line - hunk.first(side)) as usize)? as usize;
            let want_i = match (self.mode, hunk.lines[j].kind, hunk.lines[j].pair) {
                (DiffMode::Split, LineKind::Added, Some(d)) if d < hunk.lines.len() => d as u32,
                _ => j as u32,
            };
            let (hu, h_old) = (h as u32, hunk.first(Side::Old));
            let off = slice
                .binary_search_by(|&r| match r {
                    Row::File(_) | Row::Note(_) => Ordering::Less,
                    Row::EditTail { .. } => Ordering::Greater,
                    Row::Gap { gap, .. } => {
                        if gap <= hu {
                            Ordering::Less
                        } else {
                            Ordering::Greater
                        }
                    }
                    Row::Ctx { old, .. } => {
                        if old < h_old {
                            Ordering::Less
                        } else {
                            Ordering::Greater
                        }
                    }
                    Row::Line { h: rh, i, .. } => (rh, i).cmp(&(hu, want_i)),
                    Row::Pair { h: rh, del, .. } => (rh, del).cmp(&(hu, want_i)),
                })
                .ok()?;
            let idx = start + off;
            return (row_line_in(&self.files, self.rows[idx], side) == Some(line)).then_some(idx);
        }
        if let Some(&g) = self.gaps.get(file).and_then(|gs| gs.get(h))
            && let Some(g_len) = g.len
        {
            let g_first = if side == Side::Old { g.old } else { g.new };
            if line >= g_first && n64 < u64::from(g_first) + u64::from(g_len) {
                let (gap_u, split) = (h as u32, g_first.saturating_add(self.ui[file].folds[h].shown(g.len).0));
                if let Ok(off) = slice.binary_search_by(|&r| match r {
                    Row::File(_) | Row::Note(_) => Ordering::Less,
                    Row::EditTail { .. } => Ordering::Greater,
                    Row::Line { h: rh, .. } | Row::Pair { h: rh, .. } => {
                        if rh < gap_u {
                            Ordering::Less
                        } else {
                            Ordering::Greater
                        }
                    }
                    Row::Gap { gap: rg, .. } => match rg.cmp(&gap_u) {
                        Ordering::Equal => {
                            if line < split {
                                Ordering::Greater
                            } else {
                                Ordering::Less
                            }
                        }
                        ord => ord,
                    },
                    Row::Ctx { old, new, .. } => (if side == Side::Old { old } else { new }).cmp(&line),
                }) {
                    return Some(start + off);
                }
            }
        }
        if side == Side::New
            && let Some(Row::EditTail { new: last, .. }) = slice.last().copied()
            && line <= last
            && let Ok(off) = slice.binary_search_by(|&r| match r {
                Row::EditTail { new, .. } => new.cmp(&line),
                _ => Ordering::Less,
            })
        {
            return Some(start + off);
        }
        None
    }

    pub fn is_file_monotonic(&self, file: usize) -> bool {
        self.monotonic.get(file).copied().unwrap_or(false)
    }

    /// Consumes `self`, moving heavy owned allocations (including `edit`; `Rc<Chunk>` syntax cache stays on the caller thread) into a `Send + 'static` drop payload.
    pub fn into_send_drop(self) -> impl Send + 'static {
        let f = Rc::try_unwrap(self.files).ok().filter(|v| !v.is_empty());
        let a = (self.sole_sides, self.ui, self.side_lines, self.hunks_ordered, self.monotonic, self.gaps, self.digits);
        let b = (self.rows, self.keys, self.file_rows, self.hunk_rows, self.annotations, self.by_line, self.edit);
        (f, self.attached_texts, self.file_widths.into_inner(), self.alt_layout.into_inner(), a, b)
    }
    pub fn attached_text(&self, file: usize) -> Option<&Arc<str>> {
        self.attached_texts.get(&file).map(|t| &t.0)
    }
    pub fn attach_file_text(&mut self, file: usize, text: impl Into<Arc<str>>) -> bool {
        self.attach_file_texts(std::iter::once((file, text))) > 0
    }
    pub fn attach_file_texts(&mut self, texts: impl IntoIterator<Item = (usize, impl Into<Arc<str>>)>) -> usize {
        let (mut n, mut last, max) = (0, 0, self.files.len());
        for (f, text) in texts.into_iter().filter(|(f, _)| *f < max) {
            let att = AttachedText::new(text.into());
            let len = att.1.len() as u32;
            self.attached_texts.insert(f, att);
            self.refresh_file_metrics(f, Some(len));
            if self.highlight_provider.is_none() {
                let mut c = self.chunks.borrow_mut();
                c.remove_file_side(f as u32, Side::Old);
                c.remove_file_side(f as u32, Side::New);
            }
            self.step_file_gaps(f, GapEvent::TextArrived);
            n += 1;
            last = f;
        }
        match n {
            0 => {}
            1 => self.rebuild_file(last),
            _ => self.rebuild(),
        }
        n
    }

    pub fn fail_file_text(&mut self, file: usize) {
        if file < self.files.len() && self.step_file_gaps(file, GapEvent::TextFailed) {
            self.rebuild_file(file);
        }
    }

    pub fn detach_file_text(&mut self, file: usize) -> Option<Arc<str>> {
        let removed = self.attached_texts.remove(&file)?;
        if file < self.files.len() {
            self.reset_detached_file(file);
            self.rebuild_file(file);
        }
        Some(removed.0)
    }

    pub fn clear_attached_texts(&mut self) -> Vec<Arc<str>> {
        if self.attached_texts.is_empty() {
            return Vec::new();
        }
        let attached = std::mem::take(&mut self.attached_texts);
        let mut out = Vec::with_capacity(attached.len());
        for (f, t) in attached {
            if f < self.files.len() {
                self.reset_detached_file(f);
            }
            out.push(t.0);
        }
        self.rebuild();
        out
    }

    pub(super) fn step_file_gaps(&mut self, file: usize, ev: GapEvent) -> bool {
        let (mut changed, n, has_text) = (false, self.gaps[file].len(), self.can_expand(file));
        for gap in 0..n {
            let prev = self.ui[file].folds[gap];
            let (next, _) = prev.step(ev, self.gaps[file][gap].len, has_text, gap == 0, gap + 1 == n);
            if next != prev {
                self.ui[file].folds[gap] = next;
                changed = true;
            }
        }
        changed
    }

    fn refresh_file_metrics(&mut self, file: usize, ext_len: Option<u32>) {
        self.gaps.replace_file(file, &self.files[file], ext_len);
        self.digits[file] = digits(&self.files[file], ext_len);
        self.monotonic[file] = is_file_monotonic(&self.files[file], &self.side_lines, file, &self.gaps[file]);
        *self.file_widths.borrow_mut() = None;
    }

    fn reset_detached_file(&mut self, file: usize) {
        self.refresh_file_metrics(file, None);
        if !self.files[file].expandable() {
            self.ui[file].folds.fill(GapFold::Folded { top: 0, bottom: 0 });
        }
    }
}
