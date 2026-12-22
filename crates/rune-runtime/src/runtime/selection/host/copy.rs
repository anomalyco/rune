//! On-demand and pull-based incremental copy for symbolic host-driven virtual selections
//! (`#4291`). Unmounted endpoints are never pinned into per-commit `populate_virtual_children`;
//! instead they are built on demand only when text is copied, clamping byte offsets to valid
//! UTF-8 character boundaries and failing cleanly when a `child_path` is gone.

#[doc(hidden)] pub mod incremental;

#[doc(hidden)] pub use incremental::HostCopyState;

use std::cmp::Ordering;

use crate::runtime::selectable::virtual_selection::{
    MAX_VIRTUAL_COPY_BYTES, MAX_VIRTUAL_COPY_ROWS, OffscreenText, offscreen_piece,
};
use crate::runtime::selectable::{CopyJoin, SelectedText, TextSelection, VirtualDocumentCopyRange, copy_slice_aligned};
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
    #[doc(hidden)] pub fn virtual_selection_text(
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
        let state = app.states_ref();
        let ra = v.index_of_with_source(anchor.row_key(), state)?;
        let rb = v.index_of_with_source(focus.row_key(), state)?;
        let same_el = anchor.same_element(focus);
        if !same_el && v.selection.scope.group_path.is_none() {
            return None;
        }
        // Try `virtual_document_copy` without building rows when order is known.
        if let Some(text) = self.try_host_doc_copy_pair(list_node, anchor, focus, ra, rb, Some(state)) {
            return Some(text);
        }
        let sel = self.collect_host_pair_selection(app, anchor, focus, None, false)?;
        Some(sel.text)
    }

    fn try_host_doc_copy_pair(
        &self,
        list_node: usize,
        anchor: &VirtualSelectionEndpoint,
        focus: &VirtualSelectionEndpoint,
        ra: usize,
        rb: usize,
        state: Option<crate::states::StatesRef<'_>>,
    ) -> Option<String> {
        let (p, provider) = self.tree.virtual_document_copy_provider(list_node)?;
        let ord = self.compare_virtual_endpoints_with_state(anchor, focus, state).ready()?;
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
            let inner = std::iter::successors(Some(i0), |&x| self.tree.node(x).parent())
                .take_while(|&x| x != list_node)
                .any(|x| self.tree.has_selection_copy_hook(x) && self.tree.contains_descendant(x, i1));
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
            list_path: relative_path(anchor.list_path(), Some(self.tree.node(p).path.as_str()))
                .into(),
        };
        (provider.call)(&range)
    }

    /// Collects the active `host_owned` selection across already-mounted virtual rows without a
    /// `ViewDriver`, matching [`Self::collect_host_selection`] byte-for-byte (including the 4 MiB
    /// [`MAX_VIRTUAL_COPY_BYTES`] cap, `truncated` flag, and per-item `prev` reset). Returns
    /// `None` when any endpoint, row, or child is unmounted or missing.
    pub(crate) fn collect_mounted_host_selection(&self) -> Option<(Vec<SelectedText>, String, bool)> {
        let (anchor, focus) = self.active_host_endpoints()?;
        let list_path = anchor.list_path();
        let list_node = self.selection_live(list_path)?;
        let v = self.commit.virtuals.get(list_path)?;
        let ra = v.index_of(anchor.row_key())?;
        let rb = v.index_of(focus.row_key())?;
        let same_el = anchor.same_element(&focus);
        let group_path = v.selection.scope.group_path.clone();
        if !same_el && group_path.is_none() {
            return None;
        }
        let (r0, r1) = (ra.min(rb), ra.max(rb));
        if v.is_col_windowed() && r0 / v.grid_cols != r1 / v.grid_cols {
            return None;
        }
        let mut backward = rb < ra;
        let mut texts = Vec::new();
        let mut out = CopyJoin::default();
        let mut truncated = false;
        for r in r0..=r1 {
            if !v.is_mounted(r) {
                return None;
            }
            let row_key = v.keys.get(r)?;
            match self.append_mounted_host_row(
                list_node,
                list_path,
                group_path.as_deref(),
                row_key,
                r,
                r0,
                r1,
                &anchor,
                &focus,
                &mut backward,
                MAX_VIRTUAL_COPY_BYTES,
                None,
                &mut out,
                Some(&mut texts),
            ) {
                RowStepOutcome::Continue => {}
                RowStepOutcome::ByteCapped => {
                    truncated = true;
                    break;
                }
                RowStepOutcome::MissingChild => return None,
            }
        }
        Some((texts, out.finish(), truncated))
    }

    /// Collects the full [`TextSelection`] for the active `host_owned` selection. Returns `None`
    /// when empty or when an endpoint's `child_path` is missing.
    #[doc(hidden)] pub fn collect_host_selection(
        &self,
        app: &dyn ViewDriver,
        base: Option<usize>,
    ) -> Option<TextSelection> {
        let (anchor, focus) = self.active_host_endpoints()?;
        let sel = self.collect_host_pair_selection(app, &anchor, &focus, base, true)?;
        (!sel.text.is_empty() || sel.truncated()).then_some(sel)
    }

    /// Collects only the joined plain text for the active `host_owned` selection, skipping
    /// per-piece [`SelectedText`] allocations and strictly interior unmounted row builds when a
    /// plain-text reader is attached. Returns `None` when empty and untruncated, or when an
    /// endpoint's `child_path` is missing.
    #[doc(hidden)] pub fn collect_host_selection_text(&self, app: &dyn ViewDriver) -> Option<String> {
        let (anchor, focus) = self.active_host_endpoints()?;
        let sel = self.collect_host_pair_selection(app, &anchor, &focus, None, false)?;
        (!sel.text.is_empty() || sel.truncated()).then_some(sel.text)
    }

    /// Collects `(text, html)` for the active `host_owned` selection, running any enclosing
    /// `El::virtual_document_copy` or `El::selection_copy` / `selection_copy_html` hook.
    #[doc(hidden)] pub fn copy_host_content(&self, app: &dyn ViewDriver) -> Option<(String, Option<String>)> {
        if let Some(text) = self.try_virtual_document_copy() {
            return Some((text, None));
        }
        let (anchor, focus) = self.active_host_endpoints()?;
        let list_node = self.selection_live(anchor.list_path())?;
        if let Some(p) = self.host_selection_copy_provider(list_node, &anchor, &focus) {
            let sel = self.collect_host_pair_selection(app, &anchor, &focus, Some(p), true)?;
            if sel.text.is_empty() && !sel.truncated() {
                return None;
            }
            return Some(
                self.run_selection_copy_hooks(p, &sel)
                    .unwrap_or_else(|| (sel.text, self.copy_html())),
            );
        }
        let sel = self.collect_host_pair_selection(app, &anchor, &focus, None, false)?;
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
        need_pieces: bool,
    ) -> Option<TextSelection> {
        let list_path = anchor.list_path();
        let list_node = self.selection_live(list_path)?;
        let v = self.commit.virtuals.get(list_path)?;
        let state = app.states_ref();
        let ra = v.index_of_with_source(anchor.row_key(), state)?;
        let rb = v.index_of_with_source(focus.row_key(), state)?;
        let same_el = anchor.same_element(focus);
        let group_path = v.selection.scope.group_path.clone();
        if !same_el && group_path.is_none() {
            return None;
        }
        let (r0, r1) = (ra.min(rb), ra.max(rb));
        let mut backward = rb < ra;
        let mut texts = need_pieces.then(Vec::new);
        let mut out = CopyJoin::default();
        let mut unbuilt_rows = 0usize;
        let mut truncated = false;
        let base_str = base.map(|b| self.tree.node(b).path.as_str());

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
                texts.as_mut(),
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
        Some(TextSelection { texts: texts.unwrap_or_default(), text: out.finish(), backward, truncated })
    }

    fn host_selection_copy_provider(
        &self,
        list_node: usize,
        anchor: &VirtualSelectionEndpoint,
        focus: &VirtualSelectionEndpoint,
    ) -> Option<usize> {
        let n0 = self.selection_live(&anchor.full_path()).unwrap_or(list_node);
        let n1 = self.selection_live(&focus.full_path()).unwrap_or(list_node);
        self.tree.selection_copy_provider(n0, n1)
    }

    /// Appends already-mounted row `r`'s selected pieces into `out` / `texts`, resetting `prev`
    /// per virtual item so adjacent horizontal virtual items separate with `\n` while cells inside
    /// a single virtual item still separate with `\t`.
    #[allow(clippy::too_many_arguments)]
    fn append_mounted_host_row(
        &self,
        list_node: usize,
        list_path: &str,
        group_path: Option<&str>,
        row_key: &str,
        r: usize,
        r0: usize,
        r1: usize,
        anchor: &VirtualSelectionEndpoint,
        focus: &VirtualSelectionEndpoint,
        backward: &mut bool,
        max_bytes: usize,
        base: Option<usize>,
        out: &mut CopyJoin,
        mut texts: Option<&mut Vec<SelectedText>>,
    ) -> RowStepOutcome {
        let same_row = r0 == r1;
        let is_start_row = r == r0;
        let is_end_row = r == r1;
        let (start_ep, end_ep) = if *backward { (focus, anchor) } else { (anchor, focus) };
        let row_path = crate::runtime::flatten::node_path(list_path, Some(row_key), 0);
        let Some(row_node) = self.tree.children(list_node).find(|&c| self.tree.node(c).path == row_path && !self.subtree_exiting(c))
        else {
            return RowStepOutcome::MissingChild;
        };
        let g = group_path.and_then(|gp| self.selection_live(gp));
        let row_nodes: Vec<usize> = self.tree
            .walk_preorder(row_node)
            .filter(|&j| match g {
                Some(g) => self.member(j, g),
                None => self.is_selectable(j) && !self.subtree_exiting(j) && self.selection_allowed(j),
            })
            .collect();
        let find_node = |ep: &VirtualSelectionEndpoint| -> Option<usize> {
            let full = ep.full_path();
            row_nodes.iter().position(|&j| self.tree.node(j).path == full)
        };
        let (first_idx, first_byte, last_idx, last_byte) = if same_row {
            let Some(ia) = find_node(anchor) else { return RowStepOutcome::MissingChild; };
            let Some(ib) = find_node(focus) else { return RowStepOutcome::MissingChild; };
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
                let Some(k) = find_node(start_ep) else { return RowStepOutcome::MissingChild; };
                (k, clamp_byte(self.content_of(row_nodes[k]), start_ep.byte_offset()))
            } else {
                (0, 0)
            };
            let (li, lb) = if is_end_row {
                let Some(k) = find_node(end_ep) else { return RowStepOutcome::MissingChild; };
                (k, clamp_byte(self.content_of(row_nodes[k]), end_ep.byte_offset()))
            } else {
                let Some(last) = row_nodes.len().checked_sub(1) else {
                    return RowStepOutcome::Continue;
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
                if len == 0 && let Some(spec) = self.tree.node(j).text() {
                    let beside = prev.is_some_and(|p| self.beside(p, j));
                    out.push_empty(spec, beside);
                    prev = Some(j);
                }
                continue;
            }
            let Some(spec) = self.tree.node(j).text() else { continue };
            let beside = prev.is_some_and(|p| self.beside(p, j));
            let capped = if let Some(dst) = texts.as_deref_mut() {
                let piece = self.selected_piece(j, a..b, base);
                let capped = out.push(spec, a..b, piece.text(), beside, max_bytes);
                dst.push(piece);
                capped
            } else {
                let slice = copy_slice_aligned(spec, a, b).unwrap_or_default();
                out.push(spec, a..b, &slice, beside, max_bytes)
            };
            prev = Some(j);
            if capped {
                return RowStepOutcome::ByteCapped;
            }
        }
        RowStepOutcome::Continue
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
        mut texts: Option<&mut Vec<SelectedText>>,
    ) -> Result<RowStepOutcome, ()> {
        let Some(v) = self.commit.virtuals.get(list_path) else {
            return Ok(RowStepOutcome::MissingChild);
        };
        if v.is_mounted(r) {
            return Ok(self.append_mounted_host_row(
                list_node, list_path, group_path, &v.keys[r], r, r0, r1,
                anchor, focus, backward, max_bytes, base, out, texts,
            ));
        }
        let same_row = r0 == r1;
        let is_start_row = r == r0;
        let is_end_row = r == r1;
        let (start_ep, end_ep) = if *backward { (focus, anchor) } else { (anchor, focus) };

        if *unbuilt_rows >= max_unbuilt {
            return Err(());
        }
        if out.text().len() >= max_bytes {
            return Ok(RowStepOutcome::ByteCapped);
        }
        *unbuilt_rows += 1;
        if !is_start_row
            && !is_end_row
            && let Some(gp) = group_path
            && let Some(capped) = self.try_append_plain_unmounted_row(
                v,
                app.states_ref(),
                list_path,
                gp,
                r,
                base,
                max_bytes,
                out,
                texts.as_deref_mut(),
            )
        {
            return Ok(if capped {
                RowStepOutcome::ByteCapped
            } else {
                RowStepOutcome::Continue
            });
        }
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
            let beside = !first_in_row && t.tab_before;
            let capped = if let Some(dst) = texts.as_deref_mut() {
                let piece = offscreen_piece(t, a..b, base_str);
                let capped = out.push(&t.spec, a..b, piece.text(), beside, max_bytes);
                dst.push(piece);
                capped
            } else {
                let slice = t.spec.copy_slice(a as u32, b as u32).unwrap_or_default();
                out.push(&t.spec, a..b, &slice, beside, max_bytes)
            };
            first_in_row = false;
            if capped {
                return Ok(RowStepOutcome::ByteCapped);
            }
        }
        Ok(RowStepOutcome::Continue)
    }

    #[doc(hidden)] pub fn clamped_if_mounted(&self, ep: &VirtualSelectionEndpoint, row_index: usize) -> usize {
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
