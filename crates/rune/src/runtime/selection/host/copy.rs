//! On-demand and pull-based incremental copy for symbolic host-driven virtual selections
//! (`#4291`). Unmounted endpoints are never pinned into per-commit `populate_virtual_children`;
//! instead they are built on demand only when text is copied, clamping byte offsets to valid
//! UTF-8 character boundaries and failing cleanly when a `child_path` is gone.

mod incremental;

pub(crate) use incremental::HostCopyState;

use std::cmp::Ordering;

use crate::runtime::selectable::virtual_selection::{
    MAX_VIRTUAL_COPY_BYTES, MAX_VIRTUAL_COPY_ROWS, OffscreenText, offscreen_piece,
};
use crate::runtime::selectable::{CopyJoin, SelectedText, TextSelection, VirtualDocumentCopyRange};
use crate::runtime::{RuntimeCore, ViewDriver};

use super::types::VirtualSelectionEndpoint;

fn strip_base<'a>(path: &'a str, base: &str) -> &'a str {
    if path == base {
        ""
    } else {
        path.strip_prefix(base).and_then(|p| p.strip_prefix('/')).unwrap_or(path)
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
                    if len == 0 && let Some(spec) = self.tree.nodes[j].text() {
                        let beside = prev.is_some_and(|p| self.beside(p, j));
                        out.push_empty(spec, beside);
                        prev = Some(j);
                    }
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
                if len == 0 {
                    let beside = !first_in_row && t.tab_before;
                    out.push_empty(&t.spec, beside);
                    first_in_row = false;
                }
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
