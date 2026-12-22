//! Endpoint-based document copy (`El::virtual_document_copy`) and lazy virtual-list selection
//! snapshots (`Tx::virtual_document_selection`, `Tx::text_selection`, `El::on_selection_change`),
//! resolving logical `(row_index, row_key, child_path, byte_offset)` endpoints without building
//! intermediate offscreen rows.
use super::{EndRef, VirtualEnd, offscreen_piece};
use crate::el::VirtualDocumentCopy;
use crate::runtime::RuntimeCore;
use crate::runtime::selectable::{
    LazyVirtualSelection, SelectedText, VirtualDocumentCopyRange, VirtualDocumentEndpoint,
};
use crate::runtime::types::TreeState;

struct ResolvedVirtualEnds {
    list_node: usize,
    list_path: String,
    first_end: Option<EndRef>,
    first_byte: usize,
    last_end: Option<EndRef>,
    last_byte: usize,
    start: VirtualDocumentEndpoint,
    end: VirtualDocumentEndpoint,
    backward: bool,
    inner_selection_copy: bool,
}

fn strip_relative_path(mut path: String, base: Option<&str>) -> Box<str> {
    if let Some(b) = base {
        if path == b {
            path.clear();
        } else if path.as_bytes().get(b.len()) == Some(&b'/') && path.starts_with(b) {
            path.drain(..=b.len());
        }
    }
    path.into_boxed_str()
}

impl TreeState {
    /// Nearest `virtual_document_copy` provider on `list_node` or an ancestor wrapping it.
    #[doc(hidden)] pub fn virtual_document_copy_provider(&self, list_node: usize) -> Option<(usize, VirtualDocumentCopy)> {
        let p = std::iter::successors(Some(list_node), |&p| self.parent_of(p))
            .find(|&p| self.node(p).handlers.virtual_document_copy.is_some())?;
        Some((p, self.node(p).handlers.virtual_document_copy.clone()?))
    }
}

impl RuntimeCore {
    /// Enclosing virtual lists for `end`, ordered innermost-first, as `(list_node, VirtualEnd)`.
    fn virtual_ancestors(&self, end: EndRef, offset: usize) -> Vec<(usize, VirtualEnd)> {
        let mut out = Vec::new();
        match end {
            EndRef::Mounted(i) => {
                let mut cur = i;
                while let Some(p) = self.tree.node(cur).parent() {
                    if let Some(v) = self.commit.virtuals.get(self.tree.node(p).path.as_str())
                        && let Some(row_key) = self.tree.node(cur).key.as_deref()
                        && let Some(row_index) = v.index_of(row_key)
                    {
                        let row_path = self.tree.node(cur).path.as_str();
                        let rel_path = if i == cur {
                            Some(String::new())
                        } else {
                            self.tree.node(i)
                                .path
                                .strip_prefix(row_path)
                                .and_then(|r| r.strip_prefix('/'))
                                .map(str::to_owned)
                        };
                        if let Some(rel_path) = rel_path {
                            out.push((
                                p,
                                VirtualEnd {
                                    list_path: self.tree.node(p).path.to_string(),
                                    row_key: row_key.to_owned(),
                                    row_index,
                                    rel_path,
                                    offset,
                                },
                            ));
                        }
                    }
                    cur = p;
                }
            }
            EndRef::Offscreen(vi, ti) => {
                let t = self.offscreen_text(vi, ti);
                let Some(list_node) = self.selection_live(&t.list_path) else {
                    return out;
                };
                let row_index = self
                    .commit
                    .virtuals
                    .get(&t.list_path)
                    .and_then(|v| v.index_of(&t.row_key))
                    .unwrap_or(t.row_index);
                out.push((
                    list_node,
                    VirtualEnd {
                        list_path: t.list_path.clone(),
                        row_key: t.row_key.clone(),
                        row_index,
                        rel_path: t.rel_path.clone(),
                        offset,
                    },
                ));
                let mut cur = list_node;
                while let Some(p) = self.tree.node(cur).parent() {
                    if let Some(v) = self.commit.virtuals.get(self.tree.node(p).path.as_str())
                        && let Some(row_key) = self.tree.node(cur).key.as_deref()
                        && let Some(outer_row_index) = v.index_of(row_key)
                    {
                        let row_path = self.tree.node(cur).path.as_str();
                        if let Some(rel_path) = t
                            .path
                            .strip_prefix(row_path)
                            .and_then(|r| r.strip_prefix('/'))
                            .map(str::to_owned)
                        {
                            out.push((
                                p,
                                VirtualEnd {
                                    list_path: self.tree.node(p).path.to_string(),
                                    row_key: row_key.to_owned(),
                                    row_index: outer_row_index,
                                    rel_path,
                                    offset,
                                },
                            ));
                        }
                    }
                    cur = p;
                }
            }
        }
        out
    }

    /// Resolves `first_end` and `last_end` against their nearest common enclosing virtual list.
    fn common_virtual_ends(
        &self,
        first_end: EndRef,
        first_byte: usize,
        last_end: EndRef,
        last_byte: usize,
    ) -> Option<(usize, VirtualEnd, VirtualEnd)> {
        let anc_a = self.virtual_ancestors(first_end, first_byte);
        if anc_a.is_empty() {
            return None;
        }
        let anc_b = self.virtual_ancestors(last_end, last_byte);
        if anc_b.is_empty() {
            return None;
        }
        for (ln, va) in anc_a {
            if let Some((_, vb)) = anc_b.iter().find(|(ln_b, _)| *ln_b == ln) {
                return Some((ln, va, vb.clone()));
            }
        }
        None
    }

    /// Resolves the active non-empty selection's ordered logical endpoints against the nearest
    /// common enclosing virtual list, without building any unmounted rows.
    fn resolve_virtual_document_ends(&self) -> Option<ResolvedVirtualEnds> {
        if self.commit.virtuals.is_empty() {
            return None;
        }
        let sel = self.edit.selectable.phase.selection()?;
        if sel.host_owned {
            let (
                list_node, list_path, first_end, first_byte, last_end, last_byte,
                start, end, backward, inner_selection_copy,
            ) = self.resolve_host_document_ends()?;
            return Some(ResolvedVirtualEnds {
                list_node, list_path, first_end, first_byte, last_end, last_byte,
                start, end, backward, inner_selection_copy,
            });
        }
        let h = self.selection_holder_end()?;
        let f = self.focus_holder_end(h)?;
        if h == f {
            let len = self.end_content(h).len();
            let (a, b) = (sel.anchor.min(sel.focus), sel.anchor.max(sel.focus));
            if a >= b || b > len {
                return None;
            }
            let va = self.virtual_end_of(h, a)?;
            let list_node = self.selection_live(&va.list_path)?;
            let inner_selection_copy = matches!(h, EndRef::Mounted(i)
                if std::iter::successors(Some(i), |&p| self.tree.node(p).parent())
                    .take_while(|&p| p != list_node)
                    .any(|p| self.tree.has_selection_copy_hook(p)));
            let start = VirtualDocumentEndpoint {
                row_index: va.row_index,
                row_key: va.row_key.as_str().into(),
                child_path: va.rel_path.as_str().into(),
                byte_offset: a,
            };
            let end = VirtualDocumentEndpoint {
                row_index: va.row_index,
                row_key: va.row_key.into_boxed_str(),
                child_path: va.rel_path.into_boxed_str(),
                byte_offset: b,
            };
            return Some(ResolvedVirtualEnds {
                list_node,
                list_path: va.list_path,
                first_end: Some(h),
                first_byte: a,
                last_end: Some(h),
                last_byte: b,
                start,
                end,
                backward: sel.focus < sel.anchor,
                inner_selection_copy,
            });
        }

        let backward = self.tree_order(f) < self.tree_order(h);
        let ((first_end, raw_first), (last_end, raw_last)) = if backward {
            ((f, sel.focus), (h, sel.anchor))
        } else {
            ((h, sel.anchor), (f, sel.focus))
        };
        let first_byte = raw_first.min(self.end_content(first_end).len());
        let last_byte = raw_last.min(self.end_content(last_end).len());
        let (list_node, va, vb) = self.common_virtual_ends(first_end, first_byte, last_end, last_byte)?;
        let inner_selection_copy = matches!((first_end, last_end), (EndRef::Mounted(i0), EndRef::Mounted(i1))
            if std::iter::successors(Some(i0), |&p| self.tree.node(p).parent())
                .take_while(|&p| p != list_node)
                .any(|p| self.tree.has_selection_copy_hook(p) && self.tree.contains_descendant(p, i1)));
        let start = VirtualDocumentEndpoint {
            row_index: va.row_index,
            row_key: va.row_key.into_boxed_str(),
            child_path: va.rel_path.into_boxed_str(),
            byte_offset: first_byte,
        };
        let end = VirtualDocumentEndpoint {
            row_index: vb.row_index,
            row_key: vb.row_key.into_boxed_str(),
            child_path: vb.rel_path.into_boxed_str(),
            byte_offset: last_byte,
        };
        Some(ResolvedVirtualEnds {
            list_node,
            list_path: va.list_path,
            first_end: Some(first_end),
            first_byte,
            last_end: Some(last_end),
            last_byte,
            start,
            end,
            backward,
            inner_selection_copy,
        })
    }

    fn endpoint_piece(&self, end: EndRef, range: std::ops::Range<usize>) -> Option<SelectedText> {
        if range.is_empty() {
            return None;
        }
        Some(match end {
            EndRef::Mounted(i) => self.selected_piece(i, range, None),
            EndRef::Offscreen(vi, ti) => offscreen_piece(self.offscreen_text(vi, ti), range, None),
        })
    }

    /// True when the already-mounted or pinned endpoint rows contain any non-empty selectable
    /// group text strictly between `first_end` and `last_end`. Never builds unmounted rows.
    fn has_group_text_between_endpoints(&self, list_node: usize, first_end: EndRef, last_end: EndRef) -> bool {
        let list_path = self.tree.node(list_node).path.as_str();
        let nested_offscreen = [first_end, last_end].into_iter().any(|e| match e {
            EndRef::Offscreen(vi, ti) => self.offscreen_text(vi, ti).list_path != list_path,
            EndRef::Mounted(_) => false,
        });
        if nested_offscreen {
            return self.has_selectable_text_between(None, first_end, last_end);
        }
        let Some(g_path) = self.end_group_path(first_end) else {
            return false;
        };
        let (first_ord, last_ord) = (self.tree_order(first_end), self.tree_order(last_end));
        let check = |end: EndRef| -> bool {
            match end {
                EndRef::Mounted(i) => {
                    let Some(g) = self.selection_live(g_path) else { return false };
                    let mut row_node = i;
                    while let Some(p) = self.tree.node(row_node).parent() {
                        if p == list_node {
                            break;
                        }
                        row_node = p;
                    }
                    self.tree.walk_preorder(row_node).any(|j| {
                        self.member(j, g)
                            && !self.content_of(j).is_empty()
                            && {
                                let ord = self.tree_order(EndRef::Mounted(j));
                                ord > first_ord && ord < last_ord
                            }
                    })
                }
                EndRef::Offscreen(vi, ti) => {
                    let Some((_, v)) = self.commit.virtuals.iter().nth(vi) else { return false };
                    let texts = v.selection.pins.texts();
                    let Some(anchor_t) = texts.get(ti) else { return false };
                    let row_key = &anchor_t.row_key;
                    texts.iter().enumerate().any(|(k, t)| {
                        &t.row_key == row_key
                            && t.group_path.as_deref() == Some(g_path)
                            && !t.spec.content_str().is_empty()
                            && {
                                let ord = self.tree_order(EndRef::Offscreen(vi, k));
                                ord > first_ord && ord < last_ord
                            }
                    })
                }
            }
        };
        check(first_end) || check(last_end)
    }

    /// Enclosing `El::virtual_document_copy` revision when `first` and `last` share a common
    /// enclosing virtual list under one.
    #[doc(hidden)] pub fn virtual_document_copy_revision_for(&self, first: EndRef, last: EndRef) -> Option<u64> {
        if self.commit.virtuals.is_empty() {
            return None;
        }
        let (list_node, _, _) = self.common_virtual_ends(first, 0, last, 0)?;
        let (_, provider) = self.tree.virtual_document_copy_provider(list_node)?;
        Some(provider.revision)
    }

    /// Enclosing `El::virtual_document_copy` revision for the active selection, if any.
    #[cfg_attr(not(any(target_os = "linux", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn virtual_document_copy_revision(&self) -> Option<u64> {
        let resolved = self.resolve_virtual_document_ends()?;
        if resolved.inner_selection_copy {
            return None;
        }
        self.tree
            .virtual_document_copy_provider(resolved.list_node)
            .map(|(_, p)| p.revision)
    }

    /// True when the active non-empty selection is covered by an `El::virtual_document_copy`
    /// provider (not shadowed by a closer inside-row `El::selection_copy`).
    #[cfg_attr(not(any(target_os = "linux", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn has_virtual_document_copy_selection(&self) -> bool {
        self.virtual_document_copy_revision().is_some()
    }

    /// Ordered logical endpoints of the active selection inside a virtual list, without building
    /// intermediate offscreen rows or invoking any copy callback.
    #[doc(hidden)] pub fn virtual_document_selection(&self) -> Option<VirtualDocumentCopyRange> {
        let resolved = self.resolve_virtual_document_ends()?;
        let (revision, base_path) = if resolved.inner_selection_copy {
            (0, None)
        } else {
            match self.tree.virtual_document_copy_provider(resolved.list_node) {
                Some((p, provider)) => (provider.revision, Some(self.tree.node(p).path.as_str())),
                None => (0, None),
            }
        };
        Some(VirtualDocumentCopyRange {
            revision,
            start: resolved.start,
            end: resolved.end,
            backward: resolved.backward,
            list_path: strip_relative_path(resolved.list_path, base_path),
        })
    }

    /// Invokes the nearest enclosing `El::virtual_document_copy` provider with the active
    /// selection's ordered logical endpoints without building any unmounted intermediate rows.
    /// Returns `None` when no provider applies, when an inner mounted `El::selection_copy` covers
    /// both endpoints inside one row, or when the provider itself returns `None`.
    #[doc(hidden)] pub fn try_virtual_document_copy(&self) -> Option<String> {
        let resolved = self.resolve_virtual_document_ends()?;
        if resolved.inner_selection_copy {
            return None;
        }
        let (p, provider) = self.tree.virtual_document_copy_provider(resolved.list_node)?;
        let range = VirtualDocumentCopyRange {
            revision: provider.revision,
            start: resolved.start,
            end: resolved.end,
            backward: resolved.backward,
            list_path: strip_relative_path(resolved.list_path, Some(self.tree.node(p).path.as_str())),
        };
        (provider.call)(&range)
    }

    /// Builds a cached [`LazyVirtualSelection`] for `Tx` and `El::on_selection_change`. When an
    /// `El::virtual_document_copy` provider covers the selection, keeps the provider lazy until a
    /// handler calls `Tx::text_selection` / `SelectionChange::selection`. When every selected text
    /// is already mounted (or both endpoints lie in the same pinned offscreen row), captures the
    /// full `CopyJoin` fallback without building unmounted rows so a declining (`None`) provider
    /// preserves middle pieces and `truncated() == false`; otherwise captures only the 1–2 mounted
    /// or pinned endpoint pieces.
    #[doc(hidden)] pub fn lazy_virtual_selection(&self) -> Option<LazyVirtualSelection> {
        let resolved = self.resolve_virtual_document_ends()?;
        if !resolved.inner_selection_copy
            && let Some((p, provider)) = self.tree.virtual_document_copy_provider(resolved.list_node)
        {
            let range = VirtualDocumentCopyRange {
                revision: provider.revision,
                start: resolved.start,
                end: resolved.end,
                backward: resolved.backward,
                list_path: strip_relative_path(resolved.list_path, Some(self.tree.node(p).path.as_str())),
            };
            if !self.selection_spans_unmounted() {
                if self.is_host_selection() {
                    if let Some((texts, text, truncated)) = self.collect_mounted_host_selection() {
                        return Some(LazyVirtualSelection::with_provider_collected(
                            range, provider, texts, text, truncated,
                        ));
                    }
                } else {
                    let ranges = self.selection_ranges_impl();
                    let texts = ranges.iter().map(|&(i, a, b)| self.selected_piece(i, a..b, None)).collect();
                    let (text, _) = self.join_mounted_ranges(&ranges, usize::MAX, |_, _, _| {});
                    return Some(LazyVirtualSelection::with_provider_collected(range, provider, texts, text, false));
                }
            }
            if let (Some(EndRef::Offscreen(vi0, ti0)), Some(EndRef::Offscreen(vi1, ti1))) =
                (resolved.first_end, resolved.last_end)
                && vi0 == vi1
                && ti0 != ti1
                && let Some(g_path) = self.end_group_path(EndRef::Offscreen(vi0, ti0))
                && let Some((texts, text, truncated)) =
                    self.collect_same_pinned_row(vi0, ti0, resolved.first_byte, ti1, resolved.last_byte, g_path, None)
            {
                return Some(LazyVirtualSelection::with_provider_collected(range, provider, texts, text, truncated));
            }
            let same_end = range.start.row_key == range.end.row_key
                && range.start.child_path == range.end.child_path;
            let has_middle = if same_end {
                false
            } else if range.start.row_index + 1 < range.end.row_index {
                true
            } else if let (Some(fe), Some(le)) = (resolved.first_end, resolved.last_end) {
                self.has_group_text_between_endpoints(resolved.list_node, fe, le)
            } else {
                true
            };
            let mut endpoints = Vec::with_capacity(if same_end { 1 } else { 2 });
            if same_end {
                if let Some(fe) = resolved.first_end
                    && let Some(piece) = self.endpoint_piece(fe, resolved.first_byte..resolved.last_byte)
                {
                    endpoints.push(piece);
                }
            } else {
                if let Some(fe) = resolved.first_end {
                    let first_len = self.end_content(fe).len();
                    if let Some(piece) = self.endpoint_piece(fe, resolved.first_byte..first_len) {
                        endpoints.push(piece);
                    }
                }
                if let Some(le) = resolved.last_end
                    && let Some(piece) = self.endpoint_piece(le, 0..resolved.last_byte)
                {
                    endpoints.push(piece);
                }
            }
            return Some(LazyVirtualSelection::with_provider(range, provider, endpoints, has_middle));
        }
        Some(LazyVirtualSelection::range_only(VirtualDocumentCopyRange {
            revision: 0,
            start: resolved.start,
            end: resolved.end,
            backward: resolved.backward,
            list_path: resolved.list_path.into_boxed_str(),
        }))
    }
}
