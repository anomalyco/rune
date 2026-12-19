//! Pull-based bounded incremental selection copy stepper (`Runtime::begin_selection_copy` /
//! `Runtime::step_selection_copy`), letting custom touch hosts copy large virtual selections
//! across frames without blocking the UI thread while preserving `CopyJoin`, `truncated()`, and
//! enclosing `El::selection_copy` / `El::selection_copy_html` hooks.

#[path = "incremental_copy/collect.rs"]
#[doc(hidden)] pub mod collect;
#[path = "incremental_copy/validate.rs"]
#[doc(hidden)] pub mod validate;

use super::{EndRef, MAX_VIRTUAL_COPY_BYTES, MAX_VIRTUAL_COPY_ROWS};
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
    #[doc(hidden)] pub fn new(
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
    /// Optional `text/html` from an enclosing `El::selection_copy_html` hook (alone, or paired
    /// with an `El::selection_copy` hook that answered), else drawn selection HTML (`None` across
    /// unmounted rows unless `El::selection_copy_html` supplied it).
    pub fn html(&self) -> Option<&str> { self.html.as_deref() }
    /// Consumes this result and returns `(text, html)`.
    pub fn into_parts(self) -> (String, Option<String>) { (self.text, self.html) }
    /// Underlying [`TextSelection`] assembled with `CopyJoin` and `truncated()`. Paths are
    /// relative to the enclosing `El::selection_copy` / `El::selection_copy_html` provider when
    /// present, else full tree paths.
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
    const FLAG_UNHYDRATED: u8 = 1 << 4;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MultiPhase { BeforeSegment, SegmentRows, AfterLast, Finishing }

struct ListSpanSegment {
    list_path: Box<str>,
    first_row_key: Box<str>,
    last_row_key: Box<str>,
    total_rows: usize,
    keys_hash: u64,
    cached_r0: usize,
    first_in_list: bool,
    last_in_list: bool,
    unhydrated: bool,
}

struct MultiVirtualSpanState {
    group_path: Box<str>,
    segments: Vec<ListSpanSegment>,
    seg_idx: usize,
    next_rel_row: usize,
    rows_processed: usize,
    total_rows: usize,
    unbuilt_rows: usize,
    last_validated_commit: u64,
    prev_mounted_path: Option<Box<str>>,
    phase: MultiPhase,
    texts: Vec<SelectedText>,
    out: CopyJoin,
    flags: u8,
}

impl MultiVirtualSpanState {
    #[inline] fn has(&self, bit: u8) -> bool { self.flags & bit != 0 }
    #[inline] fn set(&mut self, bit: u8) { self.flags |= bit; }
    fn progress(&self) -> SelectionCopyProgress {
        SelectionCopyProgress {
            rows_processed: self.rows_processed,
            total_rows: self.total_rows,
            unbuilt_rows_built: self.unbuilt_rows,
            bytes_collected: self.out.text().len(),
        }
    }
}

enum JobMode {
    Immediate,
    VirtualSpan(Box<VirtualSpanState>),
    MultiVirtualSpan(Box<MultiVirtualSpanState>),
    HostVirtual(Box<crate::runtime::selection::host::HostCopyState>),
    Done,
}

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
    last_validated_update_gen: u32,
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
            JobMode::MultiVirtualSpan(st) => st.progress(),
            JobMode::HostVirtual(st) => st.progress(),
            JobMode::Immediate | JobMode::Done => SelectionCopyProgress {
                rows_processed: 0, total_rows: 0, unbuilt_rows_built: 0, bytes_collected: 0,
            },
        }
    }
}

impl RuntimeCore {
    /// Starts an incremental copy job for the active non-empty `El::selectable` selection without
    /// building any unmounted virtual rows.
    #[doc(hidden)] pub fn begin_selection_copy(&self) -> Option<SelectionCopyJob> {
        if self.is_host_selection() {
            let st = self.begin_host_selection_copy()?;
            return Some(SelectionCopyJob {
                first_id: EndpointId::Mounted { path: Box::<str>::from(""), byte: 0 },
                last_id: EndpointId::Mounted { path: Box::<str>::from(""), byte: 0 },
                doc_copy_revision: 0,
                max_unbuilt_rows: MAX_VIRTUAL_COPY_ROWS,
                max_bytes: MAX_VIRTUAL_COPY_BYTES,
                mode: JobMode::HostVirtual(Box::new(st)),
                last_validated_update_gen: self.commit.update_gen,
                flags: 0,
            });
        }
        let h = self.selection_holder_end()?;
        let f = self.focus_holder_end(h)?;
        let sel = self.edit.selectable.phase.selection()?;
        let update_gen = self.commit.update_gen;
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
                last_validated_update_gen: update_gen,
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
        let (first_ord, last_ord) = (self.tree_order(first_end), self.tree_order(last_end));
        let crossed = self.top_level_crossed_virtuals(&first_ord, &last_ord);
        let single_flat = crossed.len() == 1 && {
            let (ref lp, ln, _, _) = crossed[0];
            !self.commit.virtuals.keys().any(|other| {
                other != lp && self.selection_live(other).is_some_and(|on| self.tree.is_descendant(on, ln))
            })
        };
        let mode = if single_flat {
            let (list_path, _, r0, r1) = crossed.into_iter().next().unwrap();
            if let Some(v) = self.commit.virtuals.get(&list_path)
                && r0 <= r1
                && r1 < v.logical_item_count()
            {
                let unhydrated = r1 >= v.keys.len();
                let (first_row_key, last_row_key, keys_hash) = if unhydrated {
                    (Box::default(), Box::default(), v.keys_gen())
                } else {
                    (v.keys[r0].as_str().into(), v.keys[r1].as_str().into(), v.hash_keys_range(r0..=r1))
                };
                let flags = (u8::from(self.virtual_end_of(first_end, 0).is_some_and(|e| e.list_path == list_path)) * VirtualSpanState::FLAG_FIRST_IN_LIST)
                    | (u8::from(self.virtual_end_of(last_end, 0).is_some_and(|e| e.list_path == list_path)) * VirtualSpanState::FLAG_LAST_IN_LIST)
                    | (u8::from(unhydrated) * VirtualSpanState::FLAG_UNHYDRATED);
                JobMode::VirtualSpan(Box::new(VirtualSpanState {
                    first_row_key,
                    last_row_key,
                    total_rows: r1 - r0 + 1,
                    keys_hash,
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
            }
        } else if !crossed.is_empty() {
            let mut segments = Vec::with_capacity(crossed.len());
            let mut total_rows = 0usize;
            for (list_path, ln, r0, r1) in crossed {
                let Some(v) = self.commit.virtuals.get(&list_path) else { continue };
                if r0 > r1 || r1 >= v.logical_item_count() { continue; }
                let unhydrated = r1 >= v.keys.len();
                let (first_row_key, last_row_key, keys_hash) = if unhydrated {
                    (Box::default(), Box::default(), v.keys_gen())
                } else {
                    (v.keys[r0].as_str().into(), v.keys[r1].as_str().into(), v.hash_keys_range(r0..=r1))
                };
                let seg_rows = r1 - r0 + 1;
                total_rows = total_rows.saturating_add(seg_rows);
                segments.push(ListSpanSegment {
                    list_path: list_path.into_boxed_str(),
                    first_row_key,
                    last_row_key,
                    total_rows: seg_rows,
                    keys_hash,
                    cached_r0: r0,
                    first_in_list: self.ord_in_list(&first_ord, ln),
                    last_in_list: self.ord_in_list(&last_ord, ln),
                    unhydrated,
                });
            }
            if segments.is_empty() {
                JobMode::Immediate
            } else {
                JobMode::MultiVirtualSpan(Box::new(MultiVirtualSpanState {
                    group_path: group_path.into_boxed_str(),
                    segments,
                    seg_idx: 0,
                    next_rel_row: 0,
                    rows_processed: 0,
                    total_rows,
                    unbuilt_rows: 0,
                    last_validated_commit: self.commit.commits,
                    prev_mounted_path: None,
                    phase: MultiPhase::BeforeSegment,
                    texts: Vec::new(),
                    out: CopyJoin::default(),
                    flags: 0,
                }))
            }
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
    #[doc(hidden)] pub fn step_selection_copy(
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
        let expected_update_gen = job.last_validated_update_gen;
        match &mut job.mode {
            JobMode::VirtualSpan(st) => {
                if let Err(why) = self.validate_virtual_span_keys(st, expected_doc_rev, expected_update_gen) {
                    job.mode = JobMode::Done;
                    return SelectionCopyStep::Invalidated(why);
                }
            }
            JobMode::MultiVirtualSpan(st) => {
                if let Err(why) = self.validate_multi_span_keys(st, expected_doc_rev, expected_update_gen) {
                    job.mode = JobMode::Done;
                    return SelectionCopyStep::Invalidated(why);
                }
            }
            JobMode::Immediate | JobMode::HostVirtual(_) | JobMode::Done => {}
        }
        job.last_validated_update_gen = self.commit.update_gen;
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
            JobMode::MultiVirtualSpan(st) => match self.advance_multi_virtual_span(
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
        let (out, texts, row_limit_reached, byte_limit_reached) = match std::mem::replace(&mut job.mode, JobMode::Done) {
            JobMode::VirtualSpan(st) => {
                let st = *st;
                let row_lim = st.has(VirtualSpanState::FLAG_ROW_LIMIT);
                let byte_lim = st.has(VirtualSpanState::FLAG_BYTE_LIMIT);
                (st.out, st.texts, row_lim, byte_lim)
            }
            JobMode::MultiVirtualSpan(st) => {
                let st = *st;
                let row_lim = st.has(VirtualSpanState::FLAG_ROW_LIMIT);
                let byte_lim = st.has(VirtualSpanState::FLAG_BYTE_LIMIT);
                (st.out, st.texts, row_lim, byte_lim)
            }
            _ => unreachable!(),
        };
        let drawn = out.finish();
        if drawn.is_empty() && !row_limit_reached && !byte_limit_reached {
            return SelectionCopyStep::Invalidated(SelectionCopyInvalidated::SelectionCleared);
        }
        let sel = TextSelection {
            texts,
            text: drawn,
            backward: self.selection_backward(),
            truncated: row_limit_reached || byte_limit_reached,
        };
        SelectionCopyStep::Complete(self.apply_copy_hooks(h, f, sel, row_limit_reached, byte_limit_reached))
    }
}
