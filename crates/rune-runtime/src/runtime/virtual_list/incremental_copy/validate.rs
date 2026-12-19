use super::{
    EndRef, EndpointId, MultiVirtualSpanState, RuntimeCore, SelectionCopyInvalidated,
    SelectionCopyJob, VirtualSpanState,
};

type ValidEnds = (EndRef, EndRef, EndRef, usize, EndRef, usize);

impl RuntimeCore {
    #[doc(hidden)] pub fn endpoint_id(&self, end: EndRef, byte: usize) -> EndpointId {
        if let Some(ve) = self.virtual_end_of(end, byte) {
            EndpointId::Virtual { list_path: ve.list_path.into_boxed_str(), row_key: ve.row_key.into_boxed_str(), rel_path: ve.rel_path.into_boxed_str(), byte }
        } else {
            EndpointId::Mounted { path: self.end_path(end).into(), byte }
        }
    }

    #[doc(hidden)] pub fn validate_virtual_span_keys(
        &self,
        st: &mut VirtualSpanState,
        expected_doc_rev: Option<u64>,
        expected_update_gen: u32,
    ) -> Result<(), SelectionCopyInvalidated> {
        let Some(v) = self.commit.virtuals.get(st.list_path.as_ref()) else {
            return Err(SelectionCopyInvalidated::VirtualKeysChanged);
        };
        if self.commit.state_dirty
            && (self.commit.commits != st.last_validated_commit
                || self.commit.update_gen != expected_update_gen)
        {
            return Err(SelectionCopyInvalidated::VirtualKeysChanged);
        }
        let unhydrated = st.has(VirtualSpanState::FLAG_UNHYDRATED);
        if self.commit.commits == st.last_validated_commit {
            let ok = if unhydrated {
                v.keys_gen() == st.keys_hash && st.cached_r0 + st.total_rows <= v.logical_item_count()
            } else {
                st.cached_r0 + st.total_rows <= v.keys.len()
            };
            return ok.then_some(()).ok_or(SelectionCopyInvalidated::VirtualKeysChanged);
        }
        let (r0, r1) = if unhydrated {
            let Some(end) = st.cached_r0.checked_add(st.total_rows) else {
                return Err(SelectionCopyInvalidated::VirtualKeysChanged);
            };
            let Some(last) = end.checked_sub(1) else {
                return Err(SelectionCopyInvalidated::VirtualKeysChanged);
            };
            if v.keys_gen() != st.keys_hash || end > v.logical_item_count() {
                return Err(SelectionCopyInvalidated::VirtualKeysChanged);
            }
            (st.cached_r0, last)
        } else {
            let (Some(r0), Some(r1)) = (v.index_of(&st.first_row_key), v.index_of(&st.last_row_key)) else {
                return Err(SelectionCopyInvalidated::VirtualKeysChanged);
            };
            (r0, r1)
        };
        let first_in_list = st.has(VirtualSpanState::FLAG_FIRST_IN_LIST);
        let last_in_list = st.has(VirtualSpanState::FLAG_LAST_IN_LIST);
        if r0 > r1
            || r1 - r0 + 1 != st.total_rows
            || (!first_in_list && r0 != 0)
            || (!last_in_list && r1 + 1 != v.logical_item_count())
            || (!unhydrated && v.hash_keys_range(r0..=r1) != st.keys_hash)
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

    #[doc(hidden)] pub fn validate_multi_span_keys(
        &self,
        st: &mut MultiVirtualSpanState,
        expected_doc_rev: Option<u64>,
        expected_update_gen: u32,
    ) -> Result<(), SelectionCopyInvalidated> {
        if self.selection_live(&st.group_path).is_none() {
            return Err(SelectionCopyInvalidated::VirtualKeysChanged);
        }
        if self.commit.state_dirty
            && (self.commit.commits != st.last_validated_commit
                || self.commit.update_gen != expected_update_gen)
        {
            return Err(SelectionCopyInvalidated::VirtualKeysChanged);
        }
        if self.commit.commits == st.last_validated_commit {
            for seg in &st.segments {
                let Some(v) = self.commit.virtuals.get(seg.list_path.as_ref()) else {
                    return Err(SelectionCopyInvalidated::VirtualKeysChanged);
                };
                let ok = if seg.unhydrated {
                    v.keys_gen() == seg.keys_hash && seg.cached_r0 + seg.total_rows <= v.logical_item_count()
                } else {
                    seg.cached_r0 + seg.total_rows <= v.keys.len()
                };
                if !ok {
                    return Err(SelectionCopyInvalidated::VirtualKeysChanged);
                }
            }
            return Ok(());
        }
        let single_seg = st.segments.len() == 1;
        for seg in &mut st.segments {
            let Some(v) = self.commit.virtuals.get(seg.list_path.as_ref()) else {
                return Err(SelectionCopyInvalidated::VirtualKeysChanged);
            };
            let (r0, r1) = if seg.unhydrated {
                let Some(end) = seg.cached_r0.checked_add(seg.total_rows) else {
                    return Err(SelectionCopyInvalidated::VirtualKeysChanged);
                };
                let Some(last) = end.checked_sub(1) else {
                    return Err(SelectionCopyInvalidated::VirtualKeysChanged);
                };
                if v.keys_gen() != seg.keys_hash || end > v.logical_item_count() {
                    return Err(SelectionCopyInvalidated::VirtualKeysChanged);
                }
                (seg.cached_r0, last)
            } else {
                let (Some(r0), Some(r1)) = (v.index_of(&seg.first_row_key), v.index_of(&seg.last_row_key)) else {
                    return Err(SelectionCopyInvalidated::VirtualKeysChanged);
                };
                (r0, r1)
            };
            if r0 > r1
                || r1 - r0 + 1 != seg.total_rows
                || (!seg.first_in_list && r0 != 0)
                || (!seg.last_in_list && r1 + 1 != v.logical_item_count())
                || (!seg.unhydrated && v.hash_keys_range(r0..=r1) != seg.keys_hash)
            {
                return Err(SelectionCopyInvalidated::VirtualKeysChanged);
            }
            let Some(list_node) = self.selection_live(&seg.list_path) else {
                return Err(SelectionCopyInvalidated::VirtualKeysChanged);
            };
            if single_seg
                && seg.first_in_list
                && seg.last_in_list
                && self.tree.virtual_document_copy_provider(list_node).map(|(_, p)| p.revision) != expected_doc_rev
            {
                return Err(SelectionCopyInvalidated::VirtualKeysChanged);
            }
            seg.cached_r0 = r0;
        }
        st.last_validated_commit = self.commit.commits;
        Ok(())
    }

    #[doc(hidden)] pub fn validate_job_endpoints(&self, job: &SelectionCopyJob) -> Result<ValidEnds, SelectionCopyInvalidated> {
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
}
