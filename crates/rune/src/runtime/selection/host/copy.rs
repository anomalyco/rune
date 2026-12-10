//! On-demand and pull-based incremental copy for symbolic host-driven virtual selections
//! (`#4291`). Unmounted endpoints are never pinned into per-commit `populate_virtual_children`;
//! instead they are built on demand only when text is copied, clamping byte offsets to valid
//! UTF-8 character boundaries and failing cleanly when a `child_path` is gone.

use std::cmp::Ordering;
use std::hash::{Hash, Hasher};

use crate::runtime::selectable::virtual_selection::incremental_copy::{
    SelectionCopyBudget, SelectionCopyInvalidated, SelectionCopyProgress, SelectionCopyResult,
    SelectionCopyStep,
};
use crate::runtime::selectable::virtual_selection::{
    MAX_VIRTUAL_COPY_BYTES, MAX_VIRTUAL_COPY_ROWS, OffscreenText, offscreen_piece,
};
use crate::runtime::selectable::{CopyJoin, SelectedText, TextSelection, VirtualDocumentCopyRange};
use crate::runtime::{RuntimeCore, ViewDriver};

use super::types::{VirtualSelectionEndpoint, VirtualSelectionQuery};

fn hash_keys(keys: &[crate::el::virtual_list::RowKey]) -> u64 {
    let mut h = rustc_hash::FxHasher::default();
    keys.hash(&mut h);
    h.finish()
}

fn strip_base<'a>(path: &'a str, base: &str) -> &'a str {
    if path == base {
        ""
    } else {
        path.strip_prefix(base).and_then(|p| p.strip_prefix('/')).unwrap_or(path)
    }
}

fn strip_base_in_place(path: &mut String, base: &str) {
    if path == base {
        path.clear();
    } else if path.as_bytes().get(base.len()) == Some(&b'/') && path.starts_with(base) {
        path.drain(..=base.len());
    }
}

fn relative_path<'a>(path: &'a str, base: Option<&str>) -> &'a str {
    match base {
        Some(b) => strip_base(path, b),
        None => path,
    }
}

#[inline]
fn clamp_byte(text: &str, byte: usize) -> usize {
    text.floor_char_boundary(byte.min(text.len()))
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

enum RowStepOutcome {
    Continue,
    ByteCapped,
    MissingChild,
}

impl RuntimeCore {
    /// Reads/copies the text between any two endpoints in the same virtual list (forward or
    /// reversed) without modifying the active selection or keyboard focus.
    ///
    /// Consults an enclosing `El::virtual_document_copy` provider first when endpoint order is
    /// known and no closer mounted `El::selection_copy` covers both endpoints; otherwise builds
    /// unmounted rows on demand bounded by [`MAX_VIRTUAL_COPY_ROWS`] and
    /// [`MAX_VIRTUAL_COPY_BYTES`], clamping offsets to valid UTF-8 character boundaries.
    /// Returns `None` when a list, row key, or `child_path` is missing (or cross-element without a
    /// `selection_group`). Returns `Some("")` for a valid collapsed/empty range.
    pub(crate) fn virtual_selection_text(
        &self,
        app: &dyn ViewDriver,
        anchor: &VirtualSelectionEndpoint,
        focus: &VirtualSelectionEndpoint,
    ) -> Option<String> {
        if anchor.list_path() != focus.list_path() {
            return None;
        }
        let list_path = anchor.list_path();
        let list_node = self.selection_live(list_path)?;
        let v = self.commit.virtuals.get(list_path)?;
        if v.selection.scope.inert || v.selection.scope.selection_off {
            return None;
        }
        let ra = v.index_of(anchor.row_key())?;
        let rb = v.index_of(focus.row_key())?;
        let same_el = anchor.same_element(focus);
        if !same_el && v.selection.scope.group_path.is_none() {
            return None;
        }
        // Try `virtual_document_copy` without building rows when order is known.
        if let Some(text) = self.try_host_doc_copy_pair(list_node, anchor, focus, ra, rb) {
            return Some(text);
        }
        let sel = self.collect_host_pair_selection(app, anchor, focus, None)?;
        Some(sel.text)
    }

    fn try_host_doc_copy_pair(
        &self,
        list_node: usize,
        anchor: &VirtualSelectionEndpoint,
        focus: &VirtualSelectionEndpoint,
        ra: usize,
        rb: usize,
    ) -> Option<String> {
        let (p, provider) = self.tree.virtual_document_copy_provider(list_node)?;
        let ord = self.compare_virtual_endpoints(anchor, focus).ready()?;
        if ord == Ordering::Equal {
            return None;
        }
        let backward = ord == Ordering::Greater;
        let ((start_ep, r0), (end_ep, r1)) = if backward {
            ((focus, rb), (anchor, ra))
        } else {
            ((anchor, ra), (focus, rb))
        };
        let v = self.commit.virtuals.get(anchor.list_path())?;
        if v.is_mounted(r0) && v.is_mounted(r1) {
            let i0 = self.selection_live(&start_ep.full_path())?;
            let i1 = self.selection_live(&end_ep.full_path())?;
            let inner = std::iter::successors(Some(i0), |&x| self.tree.nodes[x].parent())
                .take_while(|&x| x != list_node)
                .any(|x| {
                    self.tree.nodes[x].handlers.selection_copy.is_some()
                        && self.tree.is_descendant(i1, x)
                });
            if inner {
                return None;
            }
        }
        let s_off = self.clamped_if_mounted(start_ep, r0);
        let e_off = self.clamped_if_mounted(end_ep, r1);
        let range = VirtualDocumentCopyRange {
            revision: provider.revision,
            start: start_ep.with_byte_offset_ref(s_off, r0),
            end: end_ep.with_byte_offset_ref(e_off, r1),
            backward,
            list_path: relative_path(anchor.list_path(), Some(self.tree.nodes[p].path.as_str()))
                .into(),
        };
        (provider.call)(&range)
    }

    /// Collects the full [`TextSelection`] for the active `host_owned` selection. Returns `None`
    /// when empty or when an endpoint's `child_path` is missing.
    pub(crate) fn collect_host_selection(
        &self,
        app: &dyn ViewDriver,
        base: Option<usize>,
    ) -> Option<TextSelection> {
        let (anchor, focus) = self.active_host_endpoints()?;
        let sel = self.collect_host_pair_selection(app, &anchor, &focus, base)?;
        (!sel.text.is_empty() || sel.truncated()).then_some(sel)
    }

    /// Collects `(text, html)` for the active `host_owned` selection, running any enclosing
    /// `El::virtual_document_copy` or `El::selection_copy` / `selection_copy_html` hook.
    pub(crate) fn copy_host_content(&self, app: &dyn ViewDriver) -> Option<(String, Option<String>)> {
        if let Some(text) = self.try_virtual_document_copy() {
            return Some((text, None));
        }
        let (anchor, focus) = self.active_host_endpoints()?;
        let list_node = self.selection_live(anchor.list_path())?;
        let provider = self.host_selection_copy_provider(list_node, &anchor, &focus);
        if let Some((p, copy_fn)) = provider {
            let sel = self.collect_host_pair_selection(app, &anchor, &focus, Some(p))?;
            if sel.text.is_empty() && !sel.truncated() {
                return None;
            }
            if let Some(text) = copy_fn(&sel) {
                let html = match self.tree.nodes[p].handlers.selection_copy_html.clone() {
                    Some(h) => h(&sel),
                    None => self.copy_html(),
                };
                return Some((text, html));
            }
            return Some((sel.text, self.copy_html()));
        }
        let sel = self.collect_host_pair_selection(app, &anchor, &focus, None)?;
        (!sel.text.is_empty() || sel.truncated()).then(|| (sel.text, self.copy_html()))
    }

    /// Returns `Some(TextSelection)` (possibly with empty `text` for a valid collapsed range),
    /// or `None` when a list, row key, or `child_path` is missing.
    fn collect_host_pair_selection(
        &self,
        app: &dyn ViewDriver,
        anchor: &VirtualSelectionEndpoint,
        focus: &VirtualSelectionEndpoint,
        base: Option<usize>,
    ) -> Option<TextSelection> {
        let list_path = anchor.list_path();
        let list_node = self.selection_live(list_path)?;
        let v = self.commit.virtuals.get(list_path)?;
        let ra = v.index_of(anchor.row_key())?;
        let rb = v.index_of(focus.row_key())?;
        let same_el = anchor.same_element(focus);
        let group_path = v.selection.scope.group_path.clone();
        if !same_el && group_path.is_none() {
            return None;
        }
        let (r0, r1) = (ra.min(rb), ra.max(rb));
        let mut backward = rb < ra;
        let mut texts = Vec::new();
        let mut out = CopyJoin::default();
        let mut unbuilt_rows = 0usize;
        let mut truncated = false;
        let base_str = base.map(|b| self.tree.nodes[b].path.as_str());

        for r in r0..=r1 {
            let outcome = self.append_host_row(
                app,
                list_node,
                list_path,
                group_path.as_deref(),
                r,
                r0,
                r1,
                anchor,
                focus,
                &mut backward,
                &mut unbuilt_rows,
                MAX_VIRTUAL_COPY_ROWS,
                MAX_VIRTUAL_COPY_BYTES,
                base,
                base_str,
                &mut out,
                &mut texts,
            );
            match outcome {
                Ok(RowStepOutcome::Continue) => {}
                Ok(RowStepOutcome::ByteCapped) => {
                    truncated = true;
                    break;
                }
                Ok(RowStepOutcome::MissingChild) => return None,
                Err(()) => {
                    truncated = true;
                    break;
                }
            }
        }
        Some(TextSelection { texts, text: out.finish(), backward, truncated })
    }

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

    fn host_selection_copy_provider(
        &self,
        list_node: usize,
        anchor: &VirtualSelectionEndpoint,
        focus: &VirtualSelectionEndpoint,
    ) -> Option<(usize, crate::el::SelectionCopy)> {
        let n0 = self.selection_live(&anchor.full_path()).unwrap_or(list_node);
        let n1 = self.selection_live(&focus.full_path()).unwrap_or(list_node);
        self.tree.selection_copy_provider(n0, n1)
    }

    /// Appends row `r`'s selected pieces into `out` / `texts`. Returns `Err(())` when `max_unbuilt`
    /// prevents building an unmounted row.
    #[allow(clippy::too_many_arguments)]
    fn append_host_row(
        &self,
        app: &dyn ViewDriver,
        list_node: usize,
        list_path: &str,
        group_path: Option<&str>,
        r: usize,
        r0: usize,
        r1: usize,
        anchor: &VirtualSelectionEndpoint,
        focus: &VirtualSelectionEndpoint,
        backward: &mut bool,
        unbuilt_rows: &mut usize,
        max_unbuilt: usize,
        max_bytes: usize,
        base: Option<usize>,
        base_str: Option<&str>,
        out: &mut CopyJoin,
        texts: &mut Vec<SelectedText>,
    ) -> Result<RowStepOutcome, ()> {
        let Some(v) = self.commit.virtuals.get(list_path) else {
            return Ok(RowStepOutcome::MissingChild);
        };
        let row_key = &v.keys[r];
        let same_row = r0 == r1;
        let is_start_row = r == r0;
        let is_end_row = r == r1;
        let (start_ep, end_ep) = if *backward { (focus, anchor) } else { (anchor, focus) };

        if v.is_mounted(r) {
            let list_end = self.tree.subtree_end(list_node);
            let row_path = crate::runtime::flatten::node_path(list_path, Some(row_key), 0);
            let Some(row_node) = self.tree.direct_child_by_path(list_node, list_end + 1, &row_path)
            else {
                return Ok(RowStepOutcome::MissingChild);
            };
            let g = group_path.and_then(|gp| self.selection_live(gp));
            let row_nodes: Vec<usize> = (row_node..=list_end)
                .take_while(|&j| self.tree.is_descendant(j, row_node))
                .filter(|&j| match g {
                    Some(g) => self.member(j, g),
                    None => self.is_selectable(j) && !self.subtree_exiting(j) && self.selection_allowed(j),
                })
                .collect();
            let find_node = |ep: &VirtualSelectionEndpoint| -> Option<usize> {
                let full = ep.full_path();
                row_nodes.iter().position(|&j| self.tree.nodes[j].path == full)
            };
            let (first_idx, first_byte, last_idx, last_byte) = if same_row {
                let Some(ia) = find_node(anchor) else { return Ok(RowStepOutcome::MissingChild); };
                let Some(ib) = find_node(focus) else { return Ok(RowStepOutcome::MissingChild); };
                if ia == ib {
                    let c = self.content_of(row_nodes[ia]);
                    let ba = clamp_byte(c, anchor.byte_offset());
                    let bb = clamp_byte(c, focus.byte_offset());
                    *backward = bb < ba;
                    (ia, ba.min(bb), ia, ba.max(bb))
                } else if ib < ia {
                    *backward = true;
                    (ib, clamp_byte(self.content_of(row_nodes[ib]), focus.byte_offset()),
                     ia, clamp_byte(self.content_of(row_nodes[ia]), anchor.byte_offset()))
                } else {
                    *backward = false;
                    (ia, clamp_byte(self.content_of(row_nodes[ia]), anchor.byte_offset()),
                     ib, clamp_byte(self.content_of(row_nodes[ib]), focus.byte_offset()))
                }
            } else {
                let (fi, fb) = if is_start_row {
                    let Some(k) = find_node(start_ep) else { return Ok(RowStepOutcome::MissingChild); };
                    (k, clamp_byte(self.content_of(row_nodes[k]), start_ep.byte_offset()))
                } else {
                    (0, 0)
                };
                let (li, lb) = if is_end_row {
                    let Some(k) = find_node(end_ep) else { return Ok(RowStepOutcome::MissingChild); };
                    (k, clamp_byte(self.content_of(row_nodes[k]), end_ep.byte_offset()))
                } else {
                    let Some(last) = row_nodes.len().checked_sub(1) else {
                        return Ok(RowStepOutcome::Continue);
                    };
                    (last, self.content_of(row_nodes[last]).len())
                };
                (fi, fb, li, lb)
            };
            let mut prev: Option<usize> = None;
            for (k, &j) in row_nodes.iter().enumerate() {
                if k < first_idx || k > last_idx {
                    continue;
                }
                let len = self.content_of(j).len();
                let a = if k == first_idx { first_byte.min(len) } else { 0 };
                let b = if k == last_idx { last_byte.min(len) } else { len };
                if a >= b {
                    continue;
                }
                let Some(spec) = self.tree.nodes[j].text() else { continue };
                let piece = self.selected_piece(j, a..b, base);
                let beside = prev.is_some_and(|p| self.beside(p, j));
                let capped = out.push(spec, a..b, piece.text(), beside, max_bytes);
                texts.push(piece);
                prev = Some(j);
                if capped {
                    return Ok(RowStepOutcome::ByteCapped);
                }
            }
            return Ok(RowStepOutcome::Continue);
        }

        if *unbuilt_rows >= max_unbuilt {
            return Err(());
        }
        if out.text().len() >= max_bytes {
            return Ok(RowStepOutcome::ByteCapped);
        }
        *unbuilt_rows += 1;
        let mut built = Vec::new();
        let mut ignored = Vec::new();
        self.build_unmounted_row(app, list_path, r, &mut built, &mut ignored);
        let row_texts: Vec<&OffscreenText> = built
            .iter()
            .filter(|t| match group_path {
                Some(gp) => t.group_path.as_deref() == Some(gp),
                None => true,
            })
            .collect();
        let find_off = |ep: &VirtualSelectionEndpoint| -> Option<usize> {
            row_texts.iter().position(|t| t.rel_path == ep.child_path())
        };
        let (first_idx, first_byte, last_idx, last_byte) = if same_row {
            let Some(ia) = find_off(anchor) else { return Ok(RowStepOutcome::MissingChild); };
            let Some(ib) = find_off(focus) else { return Ok(RowStepOutcome::MissingChild); };
            if ia == ib {
                let c = row_texts[ia].spec.content_str();
                let ba = clamp_byte(c, anchor.byte_offset());
                let bb = clamp_byte(c, focus.byte_offset());
                *backward = bb < ba;
                (ia, ba.min(bb), ia, ba.max(bb))
            } else if ib < ia {
                *backward = true;
                (ib, clamp_byte(row_texts[ib].spec.content_str(), focus.byte_offset()),
                 ia, clamp_byte(row_texts[ia].spec.content_str(), anchor.byte_offset()))
            } else {
                *backward = false;
                (ia, clamp_byte(row_texts[ia].spec.content_str(), anchor.byte_offset()),
                 ib, clamp_byte(row_texts[ib].spec.content_str(), focus.byte_offset()))
            }
        } else {
            let (fi, fb) = if is_start_row {
                let Some(k) = find_off(start_ep) else { return Ok(RowStepOutcome::MissingChild); };
                (k, clamp_byte(row_texts[k].spec.content_str(), start_ep.byte_offset()))
            } else {
                (0, 0)
            };
            let (li, lb) = if is_end_row {
                let Some(k) = find_off(end_ep) else { return Ok(RowStepOutcome::MissingChild); };
                (k, clamp_byte(row_texts[k].spec.content_str(), end_ep.byte_offset()))
            } else {
                let Some(last) = row_texts.len().checked_sub(1) else {
                    return Ok(RowStepOutcome::Continue);
                };
                (last, row_texts[last].spec.content_str().len())
            };
            (fi, fb, li, lb)
        };
        let mut first_in_row = true;
        for (k, t) in row_texts.iter().enumerate() {
            if k < first_idx || k > last_idx {
                continue;
            }
            let len = t.spec.content_str().len();
            let a = if k == first_idx { first_byte.min(len) } else { 0 };
            let b = if k == last_idx { last_byte.min(len) } else { len };
            if a >= b {
                continue;
            }
            let piece = offscreen_piece(t, a..b, base_str);
            let beside = !first_in_row && t.tab_before;
            let capped = out.push(&t.spec, a..b, piece.text(), beside, max_bytes);
            texts.push(piece);
            first_in_row = false;
            if capped {
                return Ok(RowStepOutcome::ByteCapped);
            }
        }
        Ok(RowStepOutcome::Continue)
    }

    pub(super) fn clamped_if_mounted(&self, ep: &VirtualSelectionEndpoint, row_index: usize) -> usize {
        let Some(v) = self.commit.virtuals.get(ep.list_path()) else {
            return ep.byte_offset();
        };
        if !v.is_mounted(row_index) {
            return ep.byte_offset();
        }
        self.selection_live(&ep.full_path())
            .filter(|&i| self.is_selectable(i))
            .map_or(ep.byte_offset(), |i| clamp_byte(self.content_of(i), ep.byte_offset()))
    }
}

impl VirtualSelectionEndpoint {
    pub(super) fn with_byte_offset_ref(
        &self,
        byte_offset: usize,
        row_index: usize,
    ) -> crate::runtime::selectable::VirtualDocumentEndpoint {
        crate::runtime::selectable::VirtualDocumentEndpoint::new(
            row_index,
            self.row_key().to_owned(),
            self.child_path().to_owned(),
            byte_offset,
        )
    }
}