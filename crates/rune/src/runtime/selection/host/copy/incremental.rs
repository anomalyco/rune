//! Budgeted copy and commit-to-commit validation for a host selection.

use std::cmp::Ordering;
use std::hash::{Hash, Hasher};

use crate::runtime::selectable::virtual_selection::incremental_copy::{
    SelectionCopyBudget, SelectionCopyInvalidated, SelectionCopyProgress, SelectionCopyResult,
    SelectionCopyStep,
};
use crate::runtime::selectable::{CopyJoin, SelectedText, TextSelection};
use crate::runtime::{RuntimeCore, ViewDriver};

use super::super::types::{VirtualSelectionEndpoint, VirtualSelectionQuery};
use super::RowStepOutcome;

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

/// Incremental copy state for a `host_owned` virtual selection (including symbolic unmounted
/// endpoints and same-row distinct `child_path` pairs).
pub(crate) struct HostCopyState {
    anchor: VirtualSelectionEndpoint,
    focus: VirtualSelectionEndpoint,
    first_row_key: Box<str>,
    last_row_key: Box<str>,
    group_path: Option<Box<str>>,
    total_rows: usize,
    keys_hash: u64,
    doc_copy_revision: u64,
    last_validated_commit: u64,
    cached_r0: usize,
    next_rel_row: usize,
    unbuilt_rows: usize,
    texts: Vec<SelectedText>,
    out: CopyJoin,
    flags: u8,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<HostCopyState>() <= 296);

impl HostCopyState {
    const FLAG_HAS_DOC_COPY_REV: u8 = 1 << 0;
    const FLAG_CHECKED_DOC_COPY: u8 = 1 << 1;
    const FLAG_BACKWARD: u8 = 1 << 2;
    const FLAG_ROW_LIMIT: u8 = 1 << 3;
    const FLAG_BYTE_LIMIT: u8 = 1 << 4;

    #[inline]
    fn doc_copy_revision(&self) -> Option<u64> {
        (self.flags & Self::FLAG_HAS_DOC_COPY_REV != 0).then_some(self.doc_copy_revision)
    }

    #[inline]
    fn has(&self, bit: u8) -> bool {
        self.flags & bit != 0
    }

    #[inline]
    fn set_flag(flags: &mut u8, bit: u8, on: bool) {
        if on {
            *flags |= bit;
        } else {
            *flags &= !bit;
        }
    }

    pub(crate) fn progress(&self) -> SelectionCopyProgress {
        SelectionCopyProgress {
            rows_processed: self.next_rel_row,
            total_rows: self.total_rows,
            unbuilt_rows_built: self.unbuilt_rows,
            bytes_collected: self.out.text().len(),
        }
    }
}

impl RuntimeCore {
    /// Starts a [`HostCopyState`] for `Runtime::begin_selection_copy` when the active selection is
    /// `host_owned`, without building any unmounted rows.
    pub(crate) fn begin_host_selection_copy(&self) -> Option<HostCopyState> {
        let (anchor, focus) = self.active_host_endpoints()?;
        let list_path = anchor.list_path();
        let list_node = self.selection_live(list_path)?;
        let v = self.commit.virtuals.get(list_path)?;
        if v.selection.scope.inert || v.selection.scope.selection_off {
            return None;
        }
        let ra = v.index_of(anchor.row_key())?;
        let rb = v.index_of(focus.row_key())?;
        let same_el = anchor.same_element(&focus);
        if same_el {
            let a = self.clamped_if_mounted(&anchor, ra);
            let b = self.clamped_if_mounted(&focus, rb);
            if a == b {
                return None;
            }
        } else if v.selection.scope.group_path.is_none() {
            return None;
        }
        let (r0, r1) = (ra.min(rb), ra.max(rb));
        let backward = match self.compare_virtual_endpoints(&anchor, &focus) {
            VirtualSelectionQuery::Ready(Ordering::Greater) => true,
            VirtualSelectionQuery::Ready(Ordering::Equal) => return None,
            VirtualSelectionQuery::Ready(Ordering::Less) | VirtualSelectionQuery::Unmounted => {
                false
            }
            VirtualSelectionQuery::Missing => return None,
        };
        let doc_copy_revision = self
            .tree
            .virtual_document_copy_provider(list_node)
            .map(|(_, p)| p.revision);
        let mut flags = if backward { HostCopyState::FLAG_BACKWARD } else { 0 };
        let doc_copy_revision = match doc_copy_revision {
            Some(rev) => {
                flags |= HostCopyState::FLAG_HAS_DOC_COPY_REV;
                rev
            }
            None => 0,
        };
        Some(HostCopyState {
            first_row_key: v.keys[r0].as_str().into(),
            last_row_key: v.keys[r1].as_str().into(),
            group_path: v.selection.scope.group_path.as_deref().map(Box::<str>::from),
            total_rows: r1 - r0 + 1,
            keys_hash: hash_keys(&v.keys[r0..=r1]),
            doc_copy_revision,
            last_validated_commit: self.commit.commits,
            cached_r0: r0,
            next_rel_row: 0,
            unbuilt_rows: 0,
            texts: Vec::new(),
            out: CopyJoin::default(),
            flags,
            anchor,
            focus,
        })
    }

    /// Advances an in-progress [`HostCopyState`] by at most `budget`. Returns `Some(step)` with
    /// `Complete` or `Invalidated` when finished, or `Pending`.
    pub(crate) fn step_host_selection_copy(
        &self,
        app: &dyn ViewDriver,
        st: &mut HostCopyState,
        budget: SelectionCopyBudget,
        max_unbuilt: usize,
        max_bytes: usize,
    ) -> (SelectionCopyStep, bool) {
        let list_path = st.anchor.list_path();
        let Some(v) = self.commit.virtuals.get(list_path) else {
            return (SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged), true);
        };
        let Some(list_node) = self.selection_live(list_path) else {
            return (SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged), true);
        };
        if self.commit.commits != st.last_validated_commit {
            let (Some(r0), Some(r1)) = (v.index_of(&st.first_row_key), v.index_of(&st.last_row_key))
            else {
                return (
                    SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged),
                    true,
                );
            };
            if r0 > r1
                || r1 - r0 + 1 != st.total_rows
                || hash_keys(&v.keys[r0..=r1]) != st.keys_hash
                || self
                    .tree
                    .virtual_document_copy_provider(list_node)
                    .map(|(_, p)| p.revision)
                    != st.doc_copy_revision()
            {
                return (
                    SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged),
                    true,
                );
            }
            if let Some(gp) = st.group_path.as_deref()
                && self.selection_live(gp).is_none()
            {
                return (
                    SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged),
                    true,
                );
            }
            st.cached_r0 = r0;
            st.last_validated_commit = self.commit.commits;
        } else if st.cached_r0 + st.total_rows > v.keys.len() {
            return (
                SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged),
                true,
            );
        }

        let Some((cur_anchor, cur_focus)) = self.active_host_endpoints() else {
            return (
                SelectionCopyStep::Invalidated(SelectionCopyInvalidated::SelectionCleared),
                true,
            );
        };
        if cur_anchor != st.anchor || cur_focus != st.focus {
            return (
                SelectionCopyStep::Invalidated(SelectionCopyInvalidated::EndpointsMoved),
                true,
            );
        }
        if budget.max_rows == 0 || budget.max_bytes == 0 {
            return (SelectionCopyStep::Pending(st.progress()), false);
        }
        if !st.has(HostCopyState::FLAG_CHECKED_DOC_COPY) {
            HostCopyState::set_flag(&mut st.flags, HostCopyState::FLAG_CHECKED_DOC_COPY, true);
            if let Some(ra) = v.index_of(st.anchor.row_key())
                && let Some(rb) = v.index_of(st.focus.row_key())
                && let Some(text) =
                    self.try_host_doc_copy_pair(list_node, &st.anchor, &st.focus, ra, rb)
            {
                let sel = TextSelection {
                    texts: Vec::new(),
                    text: text.clone(),
                    backward: st.has(HostCopyState::FLAG_BACKWARD),
                    truncated: false,
                };
                return (
                    SelectionCopyStep::Complete(SelectionCopyResult::new(
                        text, None, sel, false, false,
                    )),
                    true,
                );
            }
        }

        let r0 = st.cached_r0;
        let r1 = r0 + st.total_rows - 1;
        let (mut step_rows, step_bytes_start) = (0usize, st.out.text().len());
        let mut backward = st.has(HostCopyState::FLAG_BACKWARD);
        while st.next_rel_row < st.total_rows {
            if step_rows > 0
                && (step_rows >= budget.max_rows
                    || st.out.text().len().saturating_sub(step_bytes_start) >= budget.max_bytes)
            {
                HostCopyState::set_flag(&mut st.flags, HostCopyState::FLAG_BACKWARD, backward);
                return (SelectionCopyStep::Pending(st.progress()), false);
            }
            let r = r0 + st.next_rel_row;
            let outcome = self.append_host_row(
                app,
                list_node,
                list_path,
                st.group_path.as_deref(),
                r,
                r0,
                r1,
                &st.anchor,
                &st.focus,
                &mut backward,
                &mut st.unbuilt_rows,
                max_unbuilt,
                max_bytes,
                None,
                None,
                &mut st.out,
                &mut st.texts,
            );
            match outcome {
                Ok(RowStepOutcome::Continue) => {
                    st.next_rel_row += 1;
                    step_rows += 1;
                }
                Ok(RowStepOutcome::ByteCapped) => {
                    HostCopyState::set_flag(&mut st.flags, HostCopyState::FLAG_BYTE_LIMIT, true);
                    break;
                }
                Ok(RowStepOutcome::MissingChild) => {
                    return (
                        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::SelectionCleared),
                        true,
                    );
                }
                Err(()) => {
                    HostCopyState::set_flag(&mut st.flags, HostCopyState::FLAG_ROW_LIMIT, true);
                    break;
                }
            }
        }
        HostCopyState::set_flag(&mut st.flags, HostCopyState::FLAG_BACKWARD, backward);

        let row_limit_reached = st.has(HostCopyState::FLAG_ROW_LIMIT);
        let byte_limit_reached = st.has(HostCopyState::FLAG_BYTE_LIMIT);
        let drawn = std::mem::take(&mut st.out).finish();
        if drawn.is_empty() && !row_limit_reached && !byte_limit_reached {
            return (
                SelectionCopyStep::Invalidated(SelectionCopyInvalidated::SelectionCleared),
                true,
            );
        }
        let mut sel = TextSelection {
            texts: std::mem::take(&mut st.texts),
            text: drawn,
            backward,
            truncated: row_limit_reached || byte_limit_reached,
        };
        let (text, html) =
            if let Some((p, copy_fn)) = self.host_selection_copy_provider(list_node, &st.anchor, &st.focus) {
                let base = self.tree.nodes[p].path.as_str();
                for piece in &mut sel.texts {
                    strip_base_in_place(&mut piece.path, base);
                }
                if let Some(custom) = copy_fn(&sel) {
                    let html = match self.tree.nodes[p].handlers.selection_copy_html.clone() {
                        Some(h_fn) => h_fn(&sel),
                        None => self.copy_html(),
                    };
                    (custom, html)
                } else {
                    (sel.text.clone(), self.copy_html())
                }
            } else {
                (sel.text.clone(), self.copy_html())
            };
        (
            SelectionCopyStep::Complete(SelectionCopyResult::new(
                text,
                html,
                sel,
                row_limit_reached,
                byte_limit_reached,
            )),
            true,
        )
    }
}
