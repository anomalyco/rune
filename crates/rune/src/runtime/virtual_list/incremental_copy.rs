//! Pull-based bounded incremental selection copy stepper (`Runtime::begin_selection_copy` /
//! `Runtime::step_selection_copy`), letting custom touch hosts copy large virtual selections
//! across frames without blocking the UI thread while preserving `CopyJoin`, `truncated()`, and
//! enclosing `El::selection_copy` / `El::selection_copy_html` hooks.
use std::hash::{Hash, Hasher};

use super::{EndRef, MAX_VIRTUAL_COPY_BYTES, MAX_VIRTUAL_COPY_ROWS, OffscreenText, offscreen_piece};
use crate::runtime::selectable::{CopyJoin, LazyVirtualSelection, SelectedText, TextSelection};
use crate::runtime::{RuntimeCore, ViewDriver};

/// Per-step work budget for [`Runtime::step_selection_copy`](crate::Runtime::step_selection_copy).
///
/// Yields [`SelectionCopyStep::Pending`] before starting the next virtual row once either
/// `max_rows` rows have been visited or `max_bytes` UTF-8 bytes have been appended in this step.
/// With both fields positive, at least one row is processed per step so a row larger than
/// `max_bytes` still makes progress. Passing `0` for either field yields without advancing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectionCopyBudget {
    /// Maximum virtual rows to visit in one step (`usize::MAX` for unlimited).
    pub max_rows: usize,
    /// Maximum UTF-8 bytes to append in one step (`usize::MAX` for unlimited).
    pub max_bytes: usize,
}

impl SelectionCopyBudget {
    /// Budget bounded by both row count and UTF-8 bytes per step.
    pub const fn new(max_rows: usize, max_bytes: usize) -> Self { Self { max_rows, max_bytes } }
    /// Budget bounded by row count per step (unlimited bytes per step).
    pub const fn rows(max_rows: usize) -> Self { Self { max_rows, max_bytes: usize::MAX } }
    /// Budget bounded by UTF-8 bytes per step (unlimited rows per step).
    pub const fn bytes(max_bytes: usize) -> Self { Self { max_rows: usize::MAX, max_bytes } }
}

impl Default for SelectionCopyBudget {
    fn default() -> Self { Self { max_rows: 64, max_bytes: 256 * 1024 } }
}

/// Progress reported by [`SelectionCopyStep::Pending`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectionCopyProgress {
    /// Virtual rows visited so far (mounted, pinned, and built on demand).
    pub rows_processed: usize,
    /// Total virtual rows in the selected span (`0` for non-virtual or single-text selections).
    pub total_rows: usize,
    /// Unmounted, unpinned virtual rows built on demand so far.
    pub unbuilt_rows_built: usize,
    /// UTF-8 bytes accumulated in the joined copy output so far.
    pub bytes_collected: usize,
}

/// Why an in-progress [`SelectionCopyJob`] could not continue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionCopyInvalidated {
    /// The selection was cleared or collapsed to empty.
    SelectionCleared,
    /// One or both selection endpoints moved to a different element, row, or byte offset.
    EndpointsMoved,
    /// The virtual list's row keys within the selected span changed, the list was removed, or an
    /// enclosing `El::virtual_document_copy` revision changed.
    VirtualKeysChanged,
    /// The job already completed or was invalidated on an earlier step.
    Finished,
}

/// Completed output of [`Runtime::step_selection_copy`](crate::Runtime::step_selection_copy).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionCopyResult {
    text: String,
    html: Option<String>,
    selection: TextSelection,
    row_limit_reached: bool,
    byte_limit_reached: bool,
}

impl SelectionCopyResult {
    pub(in crate::runtime::selection) fn new(
        text: String,
        html: Option<String>,
        selection: TextSelection,
        row_limit_reached: bool,
        byte_limit_reached: bool,
    ) -> Self {
        Self { text, html, selection, row_limit_reached, byte_limit_reached }
    }
    /// Plain text to place on the clipboard (from an enclosing `El::selection_copy` hook or
    /// `El::virtual_document_copy` provider when one answered, else `self.selection().text()`).
    pub fn text(&self) -> &str { &self.text }
    /// Optional `text/html` from `El::selection_copy_html` when an enclosing `El::selection_copy`
    /// hook answered, else drawn selection HTML (`None` across unmounted rows unless
    /// `El::selection_copy_html` supplied it).
    pub fn html(&self) -> Option<&str> { self.html.as_deref() }
    /// Consumes this result and returns `(text, html)`.
    pub fn into_parts(self) -> (String, Option<String>) { (self.text, self.html) }
    /// Underlying [`TextSelection`] assembled with `CopyJoin` and `truncated()`. Paths are
    /// relative to the enclosing `El::selection_copy` provider when present, else full tree paths.
    pub fn selection(&self) -> &TextSelection { &self.selection }
    /// `true` when collection stopped early due to either the unbuilt-row cap or byte cap.
    pub fn truncated(&self) -> bool { self.selection.truncated() }
    /// `true` when collection stopped at the unbuilt virtual-row cap (default 10,000 rows).
    pub fn row_limit_reached(&self) -> bool { self.row_limit_reached }
    /// `true` when collection stopped at the UTF-8 byte cap (default 4 MiB).
    pub fn byte_limit_reached(&self) -> bool { self.byte_limit_reached }
}

/// Outcome of one [`Runtime::step_selection_copy`](crate::Runtime::step_selection_copy) call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectionCopyStep {
    /// More rows remain; the host may keep drawing or scrolling before calling again.
    Pending(SelectionCopyProgress),
    /// Collection finished and any enclosing `El::selection_copy` / `El::selection_copy_html`
    /// hooks ran.
    Complete(SelectionCopyResult),
    /// The selection or virtual list changed before collection finished.
    Invalidated(SelectionCopyInvalidated),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum EndpointId {
    Virtual { list_path: Box<str>, row_key: Box<str>, rel_path: Box<str>, byte: usize },
    Mounted { path: Box<str>, byte: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpanPhase { BeforeList, Rows, AfterList, Finishing }

struct VirtualSpanState {
    list_path: Box<str>,
    group_path: Box<str>,
    first_row_key: Box<str>,
    last_row_key: Box<str>,
    prev_mounted_path: Option<Box<str>>,
    total_rows: usize,
    keys_hash: u64,
    last_validated_commit: u64,
    cached_r0: usize,
    next_rel_row: usize,
    unbuilt_rows: usize,
    texts: Vec<SelectedText>,
    out: CopyJoin,
    phase: SpanPhase,
    flags: u8,
}

impl VirtualSpanState {
    const FLAG_FIRST_IN_LIST: u8 = 1 << 0;
    const FLAG_LAST_IN_LIST: u8 = 1 << 1;
    const FLAG_ROW_LIMIT: u8 = 1 << 2;
    const FLAG_BYTE_LIMIT: u8 = 1 << 3;
    #[inline] fn has(&self, bit: u8) -> bool { self.flags & bit != 0 }
    #[inline] fn set(&mut self, bit: u8) { self.flags |= bit; }
    fn progress(&self) -> SelectionCopyProgress {
        SelectionCopyProgress {
            rows_processed: self.next_rel_row,
            total_rows: self.total_rows,
            unbuilt_rows_built: self.unbuilt_rows,
            bytes_collected: self.out.text().len(),
        }
    }
}

enum JobMode { Immediate, VirtualSpan(Box<VirtualSpanState>), HostVirtual(Box<crate::runtime::selection::host::HostCopyState>), Done }

/// Opaque pull-based incremental copy job returned by
/// [`Runtime::begin_selection_copy`](crate::Runtime::begin_selection_copy).
///
/// Stays valid across frame commits and scroll movements while both selection endpoints and the
/// virtual list's row keys within the selected span remain unchanged. Drop to cancel.
pub struct SelectionCopyJob {
    first_id: EndpointId,
    last_id: EndpointId,
    doc_copy_revision: u64,
    max_unbuilt_rows: usize,
    max_bytes: usize,
    mode: JobMode,
    flags: u8,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<EndpointId>() <= 64);
    assert!(std::mem::size_of::<VirtualSpanState>() <= 208);
    assert!(std::mem::size_of::<JobMode>() <= 16);
    assert!(std::mem::size_of::<SelectionCopyJob>() <= 176);
};

impl SelectionCopyJob {
    const FLAG_HAS_DOC_COPY_REV: u8 = 1 << 0;
    const FLAG_CHECKED_DOC_COPY: u8 = 1 << 1;
    #[inline] fn doc_copy_revision(&self) -> Option<u64> { (self.flags & Self::FLAG_HAS_DOC_COPY_REV != 0).then_some(self.doc_copy_revision) }
    #[inline] fn checked_doc_copy(&self) -> bool { self.flags & Self::FLAG_CHECKED_DOC_COPY != 0 }
    #[inline] fn mark_checked_doc_copy(&mut self) { self.flags |= Self::FLAG_CHECKED_DOC_COPY; }
}

impl std::fmt::Debug for SelectionCopyJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SelectionCopyJob")
            .field("progress", &self.progress())
            .field("max_unbuilt_rows", &self.max_unbuilt_rows)
            .field("max_bytes", &self.max_bytes)
            .finish()
    }
}

impl SelectionCopyJob {
    /// Overrides the overall unbuilt virtual-row cap (default `10_000`).
    pub fn with_max_unbuilt_rows(mut self, max_unbuilt_rows: usize) -> Self {
        self.max_unbuilt_rows = max_unbuilt_rows;
        self
    }
    /// Overrides the overall UTF-8 byte cap (default 4 MiB).
    pub fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes;
        self
    }
    /// Current collection progress snapshot.
    pub fn progress(&self) -> SelectionCopyProgress {
        match &self.mode {
            JobMode::VirtualSpan(st) => st.progress(),
            JobMode::HostVirtual(st) => st.progress(),
            JobMode::Immediate | JobMode::Done => SelectionCopyProgress {
                rows_processed: 0, total_rows: 0, unbuilt_rows_built: 0, bytes_collected: 0,
            },
        }
    }
}

type ValidEnds = (EndRef, EndRef, EndRef, usize, EndRef, usize);

fn hash_keys(keys: &[crate::el::virtual_list::RowKey]) -> u64 {
    let mut h = rustc_hash::FxHasher::default();
    keys.hash(&mut h);
    h.finish()
}

fn strip_base_in_place(path: &mut String, base: &str) {
    if path == base {
        path.clear();
    } else if path.as_bytes().get(base.len()) == Some(&b'/') && path.starts_with(base) {
        path.drain(..=base.len());
    }
}

#[allow(clippy::too_many_arguments)]
fn push_offscreen_texts<'a>(
    items: impl IntoIterator<Item = &'a OffscreenText>,
    group_path: &str,
    ord_of: impl Fn(&OffscreenText) -> (usize, usize, usize),
    first_ord: (usize, usize, usize),
    first_byte: usize,
    last_ord: (usize, usize, usize),
    last_byte: usize,
    suppress_first_tab: bool,
    max_bytes: usize,
    out: &mut CopyJoin,
    texts: &mut Vec<SelectedText>,
) -> bool {
    let mut first_in_row = true;
    for t in items {
        if t.group_path.as_deref() != Some(group_path) { continue; }
        let ord = ord_of(t);
        if ord < first_ord || ord > last_ord { continue; }
        let len = t.spec.content_str().len();
        let a = if ord == first_ord { first_byte.min(len) } else { 0 };
        let b = if ord == last_ord { last_byte.min(len) } else { len };
        if a >= b { continue; }
        let piece = offscreen_piece(t, a..b, None);
        let beside = (!suppress_first_tab || !first_in_row) && t.tab_before;
        let capped = out.push(&t.spec, a..b, piece.text(), beside, max_bytes);
        texts.push(piece);
        first_in_row = false;
        if capped { return true; }
    }
    false
}

impl RuntimeCore {
    fn endpoint_id(&self, end: EndRef, byte: usize) -> EndpointId {
        if let Some(ve) = self.virtual_end_of(end, byte) {
            EndpointId::Virtual { list_path: ve.list_path.into_boxed_str(), row_key: ve.row_key.into_boxed_str(), rel_path: ve.rel_path.into_boxed_str(), byte }
        } else {
            EndpointId::Mounted { path: self.end_path(end).into(), byte }
        }
    }

    /// Starts an incremental copy job for the active non-empty `El::selectable` selection without
    /// building any unmounted virtual rows.
    pub(crate) fn begin_selection_copy(&self) -> Option<SelectionCopyJob> {
        if self.is_host_selection() {
            let st = self.begin_host_selection_copy()?;
            return Some(SelectionCopyJob {
                first_id: EndpointId::Mounted { path: Box::<str>::from(""), byte: 0 },
                last_id: EndpointId::Mounted { path: Box::<str>::from(""), byte: 0 },
                doc_copy_revision: 0,
                max_unbuilt_rows: MAX_VIRTUAL_COPY_ROWS,
                max_bytes: MAX_VIRTUAL_COPY_BYTES,
                mode: JobMode::HostVirtual(Box::new(st)),
                flags: 0,
            });
        }
        let h = self.selection_holder_end()?;
        let f = self.focus_holder_end(h)?;
        let sel = self.edit.selectable.phase.selection()?;
        let make = |first_id, last_id, doc_copy_revision: Option<u64>, mode| {
            let (doc_copy_revision, flags) = match doc_copy_revision {
                Some(rev) => (rev, SelectionCopyJob::FLAG_HAS_DOC_COPY_REV),
                None => (0, 0),
            };
            SelectionCopyJob {
                first_id,
                last_id,
                doc_copy_revision,
                max_unbuilt_rows: MAX_VIRTUAL_COPY_ROWS,
                max_bytes: MAX_VIRTUAL_COPY_BYTES,
                mode,
                flags,
            }
        };

        if h == f {
            let (a, b) = (sel.anchor.min(sel.focus), sel.anchor.max(sel.focus));
            if a >= b || b > self.end_content(h).len() { return None; }
            return Some(make(
                self.endpoint_id(h, a),
                self.endpoint_id(h, b),
                self.virtual_document_copy_revision_for(h, h),
                JobMode::Immediate,
            ));
        }

        let ((first_end, raw_first), (last_end, raw_last)) = if self.tree_order(h) < self.tree_order(f) {
            ((h, sel.anchor), (f, sel.focus))
        } else {
            ((f, sel.focus), (h, sel.anchor))
        };
        let (first_len, last_len) = (self.end_content(first_end).len(), self.end_content(last_end).len());
        let (first_byte, last_byte) = (raw_first.min(first_len), raw_last.min(last_len));
        if first_byte >= first_len && last_byte == 0 && !self.has_selectable_text_between(None, first_end, last_end) {
            return None;
        }
        let group_path = self.end_group_path(h)?.to_owned();
        let mode = if let Some((list_path, r0, r1)) = self.is_cross_row_virtual(first_end, last_end)
            && let Some(v) = self.commit.virtuals.get(&list_path)
            && r0 <= r1
            && r1 < v.keys.len()
        {
            let flags = (u8::from(self.virtual_end_of(first_end, 0).is_some_and(|e| e.list_path == list_path)) * VirtualSpanState::FLAG_FIRST_IN_LIST)
                | (u8::from(self.virtual_end_of(last_end, 0).is_some_and(|e| e.list_path == list_path)) * VirtualSpanState::FLAG_LAST_IN_LIST);
            JobMode::VirtualSpan(Box::new(VirtualSpanState {
                first_row_key: v.keys[r0].as_str().into(),
                last_row_key: v.keys[r1].as_str().into(),
                total_rows: r1 - r0 + 1,
                keys_hash: hash_keys(&v.keys[r0..=r1]),
                last_validated_commit: self.commit.commits,
                cached_r0: r0,
                phase: SpanPhase::BeforeList,
                next_rel_row: 0,
                unbuilt_rows: 0,
                prev_mounted_path: None,
                texts: Vec::new(),
                out: CopyJoin::default(),
                list_path: list_path.into_boxed_str(),
                group_path: group_path.into_boxed_str(),
                flags,
            }))
        } else {
            JobMode::Immediate
        };

        Some(make(
            self.endpoint_id(first_end, first_byte),
            self.endpoint_id(last_end, last_byte),
            self.virtual_document_copy_revision_for(first_end, last_end),
            mode,
        ))
    }

    /// Advances an active [`SelectionCopyJob`] by at most `budget`.
    pub(crate) fn step_selection_copy(
        &self,
        app: &dyn ViewDriver,
        job: &mut SelectionCopyJob,
        budget: SelectionCopyBudget,
    ) -> SelectionCopyStep {
        if matches!(job.mode, JobMode::Done) {
            return SelectionCopyStep::Invalidated(SelectionCopyInvalidated::Finished);
        }
        let (max_unbuilt_host, max_bytes_host) = (job.max_unbuilt_rows, job.max_bytes);
        if let JobMode::HostVirtual(st) = &mut job.mode {
            let (step, done) = self.step_host_selection_copy(app, st, budget, max_unbuilt_host, max_bytes_host);
            if done { job.mode = JobMode::Done; }
            return step;
        }
        // Check virtual keys and document-copy revision first so a mutation followed by
        // `prune_text_selection()` still reports `VirtualKeysChanged` instead of `SelectionCleared`.
        let expected_doc_rev = job.doc_copy_revision();
        if let JobMode::VirtualSpan(st) = &mut job.mode
            && let Err(why) = self.validate_virtual_span_keys(st, expected_doc_rev)
        {
            job.mode = JobMode::Done;
            return SelectionCopyStep::Invalidated(why);
        }
        let (h, f, first_end, first_byte, last_end, last_byte) = match self.validate_job_endpoints(job) {
            Ok(ends) => ends,
            Err(why) => {
                job.mode = JobMode::Done;
                return SelectionCopyStep::Invalidated(why);
            }
        };
        if budget.max_rows == 0 || budget.max_bytes == 0 {
            return SelectionCopyStep::Pending(job.progress());
        }
        if !job.checked_doc_copy() {
            job.mark_checked_doc_copy();
            if let Some(lazy) = self.lazy_virtual_selection().filter(LazyVirtualSelection::has_provider)
                && let Some(sel) = lazy.try_provider_selection()
            {
                let text = sel.text.clone();
                job.mode = JobMode::Done;
                return SelectionCopyStep::Complete(SelectionCopyResult {
                    text, html: None, selection: sel, row_limit_reached: false, byte_limit_reached: false,
                });
            }
        }
        let (max_unbuilt, max_bytes) = (job.max_unbuilt_rows, job.max_bytes);
        if matches!(job.mode, JobMode::Immediate) {
            job.mode = JobMode::Done;
            return match self.finish_immediate_copy(h, f, first_end, first_byte, last_end, last_byte, max_bytes) {
                Some(res) => SelectionCopyStep::Complete(res),
                None => SelectionCopyStep::Invalidated(SelectionCopyInvalidated::SelectionCleared),
            };
        }
        let finished = match &mut job.mode {
            JobMode::VirtualSpan(st) => match self.advance_virtual_span(
                app, st, first_end, first_byte, last_end, last_byte, budget, max_unbuilt, max_bytes,
            ) {
                Ok(done) => done,
                Err(why) => {
                    job.mode = JobMode::Done;
                    return SelectionCopyStep::Invalidated(why);
                }
            },
            JobMode::Immediate | JobMode::HostVirtual(_) | JobMode::Done => unreachable!(),
        };
        if !finished {
            return SelectionCopyStep::Pending(job.progress());
        }
        let JobMode::VirtualSpan(st) = std::mem::replace(&mut job.mode, JobMode::Done) else {
            unreachable!();
        };
        let st = *st;
        let row_limit_reached = st.has(VirtualSpanState::FLAG_ROW_LIMIT);
        let byte_limit_reached = st.has(VirtualSpanState::FLAG_BYTE_LIMIT);
        let drawn = st.out.finish();
        if drawn.is_empty() && !row_limit_reached && !byte_limit_reached {
            return SelectionCopyStep::Invalidated(SelectionCopyInvalidated::SelectionCleared);
        }
        let sel = TextSelection {
            texts: st.texts,
            text: drawn,
            backward: self.selection_backward(),
            truncated: row_limit_reached || byte_limit_reached,
        };
        SelectionCopyStep::Complete(self.apply_copy_hooks(h, f, sel, row_limit_reached, byte_limit_reached))
    }

    fn validate_virtual_span_keys(
        &self,
        st: &mut VirtualSpanState,
        expected_doc_rev: Option<u64>,
    ) -> Result<(), SelectionCopyInvalidated> {
        let Some(v) = self.commit.virtuals.get(st.list_path.as_ref()) else {
            return Err(SelectionCopyInvalidated::VirtualKeysChanged);
        };
        if self.commit.commits == st.last_validated_commit {
            return (st.cached_r0 + st.total_rows <= v.keys.len())
                .then_some(())
                .ok_or(SelectionCopyInvalidated::VirtualKeysChanged);
        }
        let (Some(r0), Some(r1)) = (v.index_of(&st.first_row_key), v.index_of(&st.last_row_key)) else {
            return Err(SelectionCopyInvalidated::VirtualKeysChanged);
        };
        let first_in_list = st.has(VirtualSpanState::FLAG_FIRST_IN_LIST);
        let last_in_list = st.has(VirtualSpanState::FLAG_LAST_IN_LIST);
        if r0 > r1
            || r1 - r0 + 1 != st.total_rows
            || (!first_in_list && r0 != 0)
            || (!last_in_list && r1 + 1 != v.keys.len())
            || hash_keys(&v.keys[r0..=r1]) != st.keys_hash
        {
            return Err(SelectionCopyInvalidated::VirtualKeysChanged);
        }
        let Some(list_node) = self.selection_live(&st.list_path) else {
            return Err(SelectionCopyInvalidated::VirtualKeysChanged);
        };
        if self.selection_live(&st.group_path).is_none() {
            return Err(SelectionCopyInvalidated::VirtualKeysChanged);
        }
        if first_in_list
            && last_in_list
            && self.tree.virtual_document_copy_provider(list_node).map(|(_, p)| p.revision) != expected_doc_rev
        {
            return Err(SelectionCopyInvalidated::VirtualKeysChanged);
        }
        st.cached_r0 = r0;
        st.last_validated_commit = self.commit.commits;
        Ok(())
    }

    fn validate_job_endpoints(&self, job: &SelectionCopyJob) -> Result<ValidEnds, SelectionCopyInvalidated> {
        let Some(h) = self.selection_holder_end() else { return Err(SelectionCopyInvalidated::SelectionCleared); };
        let Some(f) = self.focus_holder_end(h) else { return Err(SelectionCopyInvalidated::SelectionCleared); };
        let Some(sel) = self.edit.selectable.phase.selection() else {
            return Err(SelectionCopyInvalidated::SelectionCleared);
        };
        let (first_end, first_byte, last_end, last_byte) = if h == f {
            let (a, b) = (sel.anchor.min(sel.focus), sel.anchor.max(sel.focus));
            if a >= b || b > self.end_content(h).len() {
                return Err(SelectionCopyInvalidated::SelectionCleared);
            }
            (h, a, h, b)
        } else if self.tree_order(h) < self.tree_order(f) {
            (h, sel.anchor.min(self.end_content(h).len()), f, sel.focus.min(self.end_content(f).len()))
        } else {
            (f, sel.focus.min(self.end_content(f).len()), h, sel.anchor.min(self.end_content(h).len()))
        };
        if self.endpoint_id(first_end, first_byte) != job.first_id
            || self.endpoint_id(last_end, last_byte) != job.last_id
        {
            return Err(SelectionCopyInvalidated::EndpointsMoved);
        }
        if self.virtual_document_copy_revision_for(first_end, last_end) != job.doc_copy_revision() {
            return Err(SelectionCopyInvalidated::VirtualKeysChanged);
        }
        Ok((h, f, first_end, first_byte, last_end, last_byte))
    }

    #[allow(clippy::too_many_arguments)]
    fn advance_virtual_span(
        &self,
        app: &dyn ViewDriver,
        st: &mut VirtualSpanState,
        first_end: EndRef,
        first_byte: usize,
        last_end: EndRef,
        last_byte: usize,
        budget: SelectionCopyBudget,
        max_unbuilt: usize,
        max_bytes: usize,
    ) -> Result<bool, SelectionCopyInvalidated> {
        let (Some(list_node), Some(g), Some(v)) = (
            self.selection_live(&st.list_path),
            self.selection_live(&st.group_path),
            self.commit.virtuals.get(st.list_path.as_ref()),
        ) else {
            return Err(SelectionCopyInvalidated::VirtualKeysChanged);
        };
        let list_end = self.tree.subtree_end(list_node);
        let (first_ord, last_ord) = (self.tree_order(first_end), self.tree_order(last_end));
        let mut prev_mounted = st.prev_mounted_path.as_deref().and_then(|p| self.selection_live(p));

        let append_mounted = |j: usize, out: &mut CopyJoin, texts: &mut Vec<SelectedText>, prev: &mut Option<usize>| {
            let end_ref = EndRef::Mounted(j);
            let ord = self.tree_order(end_ref);
            if ord < first_ord || ord > last_ord { return false; }
            let len = self.content_of(j).len();
            let a = if end_ref == first_end { first_byte.min(len) } else { 0 };
            let b = if end_ref == last_end { last_byte.min(len) } else { len };
            if a >= b { return false; }
            let Some(spec) = self.tree.nodes[j].text() else { return false };
            let piece = self.selected_piece(j, a..b, None);
            let capped = out.push(spec, a..b, piece.text(), prev.is_some_and(|p| self.beside(p, j)), max_bytes);
            texts.push(piece);
            *prev = Some(j);
            capped
        };

        if st.phase == SpanPhase::BeforeList {
            for j in (g + 1..list_node).filter(|&j| self.tree.is_descendant(j, g) && self.member(j, g)) {
                if append_mounted(j, &mut st.out, &mut st.texts, &mut prev_mounted) {
                    st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                    st.phase = SpanPhase::Finishing;
                    break;
                }
            }
            if st.phase == SpanPhase::BeforeList { st.phase = SpanPhase::Rows; }
        }

        let (mut step_rows, step_bytes_start) = (0usize, st.out.text().len());
        let mut built = Vec::new();
        let mut ignored = Vec::new();
        while st.phase == SpanPhase::Rows {
            if st.next_rel_row >= st.total_rows {
                st.phase = SpanPhase::AfterList;
                break;
            }
            if step_rows > 0
                && (step_rows >= budget.max_rows
                    || st.out.text().len().saturating_sub(step_bytes_start) >= budget.max_bytes)
            {
                st.prev_mounted_path = prev_mounted.map(|i| Box::<str>::from(self.tree.nodes[i].path.as_str()));
                return Ok(false);
            }
            let r = st.cached_r0 + st.next_rel_row;
            if v.is_mounted(r) {
                let row_path = crate::runtime::flatten::node_path(&st.list_path, Some(&v.keys[r]), 0);
                if let Some(row_node) = self.tree.direct_child_by_path(list_node, list_end + 1, &row_path) {
                    for j in (row_node..=list_end)
                        .take_while(|&j| self.tree.is_descendant(j, row_node))
                        .filter(|&j| self.member(j, g))
                    {
                        if append_mounted(j, &mut st.out, &mut st.texts, &mut prev_mounted) {
                            st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                            st.phase = SpanPhase::Finishing;
                            break;
                        }
                    }
                }
            } else {
                prev_mounted = None;
                let row_key = &v.keys[r];
                let capped = if v.selection.pins.has_text_row(row_key) {
                    push_offscreen_texts(
                        v.selection.pins.texts().iter().filter(|t| &t.row_key == row_key),
                        &st.group_path,
                        |t| (list_node * 2 + 1, r, t.order_in_row),
                        first_ord, first_byte, last_ord, last_byte, true, max_bytes,
                        &mut st.out, &mut st.texts,
                    )
                } else if st.unbuilt_rows >= max_unbuilt {
                    st.set(VirtualSpanState::FLAG_ROW_LIMIT);
                    st.phase = SpanPhase::Finishing;
                    false
                } else if st.out.text().len() >= max_bytes {
                    st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                    st.phase = SpanPhase::Finishing;
                    false
                } else {
                    st.unbuilt_rows += 1;
                    built.clear();
                    ignored.clear();
                    self.build_unmounted_row(app, &st.list_path, r, &mut built, &mut ignored);
                    push_offscreen_texts(
                        built.iter(),
                        &st.group_path,
                        |t| (list_node * 2 + 1, r, t.order_in_row),
                        first_ord, first_byte, last_ord, last_byte, true, max_bytes,
                        &mut st.out, &mut st.texts,
                    )
                };
                if capped {
                    st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                    st.phase = SpanPhase::Finishing;
                }
            }
            if st.phase == SpanPhase::Finishing { break; }
            st.next_rel_row += 1;
            step_rows += 1;
        }

        if st.phase == SpanPhase::AfterList {
            for j in (list_end + 1..self.tree.nodes.len())
                .take_while(|&j| self.tree.is_descendant(j, g))
                .filter(|&j| self.member(j, g))
            {
                if append_mounted(j, &mut st.out, &mut st.texts, &mut prev_mounted) {
                    st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                    break;
                }
            }
            st.phase = SpanPhase::Finishing;
        }

        st.prev_mounted_path = prev_mounted.map(|i| Box::<str>::from(self.tree.nodes[i].path.as_str()));
        Ok(st.phase == SpanPhase::Finishing)
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_immediate_copy(
        &self,
        h: EndRef,
        f: EndRef,
        first_end: EndRef,
        first_byte: usize,
        last_end: EndRef,
        last_byte: usize,
        max_bytes: usize,
    ) -> Option<SelectionCopyResult> {
        let (mut texts, mut out, mut byte_limit_reached) = (Vec::new(), CopyJoin::default(), false);
        let mut mounted_provider_ranges: Option<Vec<(usize, usize, usize)>> = None;

        if first_end == last_end {
            match first_end {
                EndRef::Mounted(i) => {
                    let piece = self.selected_piece(i, first_byte..last_byte, None);
                    byte_limit_reached = out.push(self.tree.nodes[i].text()?, first_byte..last_byte, piece.text(), false, max_bytes);
                    texts.push(piece);
                }
                EndRef::Offscreen(vi, ti) => {
                    let t = self.offscreen_text(vi, ti);
                    let piece = offscreen_piece(t, first_byte..last_byte, None);
                    byte_limit_reached = out.push(&t.spec, first_byte..last_byte, piece.text(), false, max_bytes);
                    texts.push(piece);
                }
            }
        } else if let (EndRef::Offscreen(vi0, ti0), EndRef::Offscreen(vi1, _)) = (first_end, last_end)
            && vi0 == vi1
        {
            let g_path = self.end_group_path(h)?;
            let (_, v) = self.commit.virtuals.iter().nth(vi0)?;
            let kept = v.selection.pins.texts();
            let row_key = &kept[ti0].row_key;
            let (first_ord, last_ord) = (self.tree_order(first_end), self.tree_order(last_end));
            let base_slot = first_ord.0;
            let base_row = first_ord.1;
            byte_limit_reached = push_offscreen_texts(
                kept.iter().filter(|t| &t.row_key == row_key),
                g_path,
                |t| (base_slot, base_row, t.order_in_row),
                first_ord, first_byte, last_ord, last_byte, false, max_bytes,
                &mut out, &mut texts,
            );
        } else {
            let ranges = self.selection_ranges();
            let mut prev = None;
            for &(i, a, b) in &ranges {
                let Some(spec) = self.tree.nodes[i].text() else { continue };
                let piece = self.selected_piece(i, a..b, None);
                let capped = out.push(spec, a..b, piece.text(), prev.is_some_and(|p| self.beside(p, i)), max_bytes);
                texts.push(piece);
                prev = Some(i);
                if capped { byte_limit_reached = true; break; }
            }
            if !self.selection_spans_unmounted() {
                mounted_provider_ranges = Some(ranges);
            }
        }

        let drawn = out.finish();
        if drawn.is_empty() && !byte_limit_reached { return None; }
        if let Some(ranges) = mounted_provider_ranges
            && let (Some(&(first_i, ..)), Some(&(last_i, ..))) = (ranges.first(), ranges.last())
            && let Some((p, _)) = self.tree.selection_copy_provider(first_i, last_i)
        {
            let g = self.group_of(first_i);
            texts = (p..self.tree.nodes.len())
                .take_while(|&j| self.tree.is_descendant(j, p))
                .filter(|&j| self.is_selectable(j) && !self.subtree_exiting(j) && self.selection_allowed(j))
                .filter(|&j| match g { Some(g) => self.group_of(j) == Some(g), None => j == first_i })
                .map(|j| {
                    let r = ranges.iter().find(|&&(k, _, _)| k == j).map_or(0..0, |&(_, a, b)| a..b);
                    self.selected_piece(j, r, None)
                })
                .collect();
        }
        let sel = TextSelection { texts, text: drawn, backward: self.selection_backward(), truncated: byte_limit_reached };
        Some(self.apply_copy_hooks(h, f, sel, false, byte_limit_reached))
    }

    fn apply_copy_hooks(
        &self,
        h: EndRef,
        f: EndRef,
        mut sel: TextSelection,
        row_limit_reached: bool,
        byte_limit_reached: bool,
    ) -> SelectionCopyResult {
        let node_for = |e: EndRef| match e {
            EndRef::Mounted(i) => Some(i),
            EndRef::Offscreen(vi, ti) => self.selection_live(&self.offscreen_text(vi, ti).list_path),
        };
        let (text, html) = if let (Some(n0), Some(n1)) = (node_for(h), node_for(f))
            && let Some((p, copy_fn)) = self.tree.selection_copy_provider(n0, n1)
        {
            let base = self.tree.nodes[p].path.as_str();
            for piece in &mut sel.texts {
                strip_base_in_place(&mut piece.path, base);
            }
            if let Some(custom_text) = copy_fn(&sel) {
                let html = match self.tree.nodes[p].handlers.selection_copy_html.clone() {
                    Some(h_fn) => h_fn(&sel),
                    None => self.copy_html(),
                };
                (custom_text, html)
            } else {
                (sel.text.clone(), self.copy_html())
            }
        } else {
            (sel.text.clone(), self.copy_html())
        };
        SelectionCopyResult { text, html, selection: sel, row_limit_reached, byte_limit_reached }
    }
}