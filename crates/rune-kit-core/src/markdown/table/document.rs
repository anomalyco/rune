//! Shared document inputs for rendering a complete document or one table at a time.
use std::collections::HashMap;
use std::hash::BuildHasherDefault;

use super::*;

#[inline]
fn default_block_key() -> Rc<str> {
    rune_core::tls::thread_local! {
        static DEFAULT_BLOCK_KEY: Rc<str> = Rc::from("b0");
    }
    DEFAULT_BLOCK_KEY.try_with(Rc::clone).unwrap_or_else(|_| Rc::from("b0"))
}

impl Markdown {
    pub(in crate::markdown) fn prepare_document(
        &self,
        src_ref: &str,
        need_copy_backing: bool,
        need_meta: bool,
    ) -> (cache::Doc, cache::Meta, Option<cache::Chunks>, Option<CopySourceOwner>, Vec<String>) {
        let transform = self.input_transform.as_ref();
        let ((blocks, sources, tasks, starts, maps), orig_meta, orig_chunks, copy_snap) =
            match (self.streaming, self.stream_key) {
                (true, Some(key)) => {
                    let (doc, meta, chunks, snap) =
                        stream_cached_verified(src_ref, key, self.dialect, transform, need_copy_backing);
                    (doc, meta, Some(chunks), snap)
                }
                (false, Some(key)) => {
                    let (doc, meta, chunks, snap) =
                        doc_cached_verified(src_ref, key, self.dialect, transform, need_copy_backing);
                    (doc, meta, Some(chunks), snap)
                }
                (true, None) => {
                    let (doc, meta, chunks) = stream_cached_with_transform(src_ref, self.dialect, transform);
                    (doc, meta, Some(chunks), None)
                }
                (false, None) => {
                    let (doc, meta) = doc_cached_for_render(src_ref, self.dialect, transform, need_meta);
                    (doc, meta, None, None)
                }
            };
        let (blocks, maps, meta) = match &self.text_links {
            Some(wire) => text_links::apply(&blocks, &maps, &orig_meta, wire),
            None => (blocks, maps, orig_meta.clone()),
        };
        let chunks = orig_chunks.filter(|_| Rc::ptr_eq(&meta, &orig_meta) && meta.len() == blocks.len());
        let keys = if self.block_keys.is_empty() {
            Vec::new()
        } else {
            let mut by_start: HashMap<usize, &str, BuildHasherDefault<rune_motion::Fx>> =
                HashMap::with_capacity_and_hasher(self.block_keys.len(), BuildHasherDefault::default());
            for (offset, key) in &self.block_keys {
                by_start.entry(*offset).or_insert(key.as_str());
            }
            starts.iter().map(|at| by_start.get(at).map_or_else(String::new, |&k| k.to_owned())).collect()
        };

        ((blocks, sources, tasks, starts, maps), meta, chunks, copy_snap.map(CopySourceOwner::Epoch), keys)
    }

    pub(in crate::markdown) fn renderer<'a>(
        &'a self,
        style: &'a MarkdownStyle,
        sources: Rc<Vec<Source>>,
        tasks: Rc<Vec<Option<(TaskState, usize)>>>,
    ) -> Renderer<'a> {
        let code_frame = (self.code_frame.is_some() || self.code_wrap.is_some() || self.wrap_code).then(|| CodeWire {
            frame: self.code_frame.clone(),
            frame_key: self.code_frame_key,
            wrap: self.code_wrap.clone(),
            wrap_key: self.code_wrap_key,
            wrap_default: self.wrap_code,
        });
        let table_wire = (self.table_frame.is_some()
            || self.table_header_cell.is_some()
            || self.table_collapsed.is_some()
            || self.table_column_hidden.is_some())
        .then(|| crate::markdown::frames::TableWire {
            frame: self.table_frame.clone(),
            header_cell: self.table_header_cell.clone(),
            frame_key: self.table_frame_key,
            collapsed: self.table_collapsed.clone(),
            column_hidden: self.table_column_hidden.clone(),
            state_key: self.table_state_key,
        });
        Renderer {
            trailing_last_line: RefCell::default(),
            cfg: self,
            tail_para_closed: false,
            s: style,
            sources,
            source_base: 0,
            next_source: Cell::new(0),
            next_diff: Cell::new(0),
            tasks,
            task_base: 0,
            next_task: Cell::new(0),
            list_numbers: None,
            current_block_key: RefCell::new(default_block_key()),
            current_top_block: Cell::new(0),
            doc_id: None,
            fence_doc: None,
            verified_stream: None,
            code_frame,
            block_tables: Cell::new(0),
            table_wire,
            active_table: RefCell::new(None),
            flow: Cell::default(),
            settled_greedy_tail: false,
            allow_inner_memo: true,
            pad_cache: Default::default(),
            code_cell_tpl: Default::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_block_key_reuses_thread_local_rc() {
        let a = default_block_key();
        let b = default_block_key();
        assert_eq!(&*a, "b0");
        assert!(Rc::ptr_eq(&a, &b));
    }
}
