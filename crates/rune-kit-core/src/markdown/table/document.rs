//! Shared document inputs for rendering a complete document or one table at a time.
use super::*;

impl Markdown {
    pub(in crate::markdown) fn prepare_document(
        &self,
        src_ref: &str,
        need_copy_backing: bool,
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
                    let (doc, meta, snap) =
                        doc_cached_verified(src_ref, key, self.dialect, transform, need_copy_backing);
                    (doc, meta, None, snap)
                }
                (true, None) => {
                    let (doc, meta, chunks) = stream_cached_with_transform(src_ref, self.dialect, transform);
                    (doc, meta, Some(chunks), None)
                }
                (false, None) => {
                    let (doc, meta) = doc_cached_with_transform(src_ref, self.dialect, transform);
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
            let mut by_start = std::collections::HashMap::with_capacity(self.block_keys.len());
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
        Renderer {
            trailing_last_line: RefCell::default(),
            cfg: self,
            tail_para_closed: false,
            doc_blocks: None,
            doc_maps: None,
            doc_meta: None,
            s: style,
            sources,
            next_source: Cell::new(0),
            next_diff: Cell::new(0),
            tasks,
            next_task: Cell::new(0),
            current_block_key: RefCell::new("b0".into()),
            current_top_block: Cell::new(0),
            doc_id: None,
            fence_doc: None,
            code_frame,
            flow: Cell::default(),
            settled_greedy_tail: false,
        }
    }
}
