//! Bounded 16-row copy-on-write chunk builder for [`super::FixedWrapCache`] (`Part of #7351`).

#![forbid(unsafe_code)]

use std::rc::Rc;

use super::FixedWrapRow;
use super::groups::{FlatGroups, GroupBlock, WrapLineage, group_block_bytes, lineage_box_bytes};
use super::rows::{
    CHUNK_ROWS, ChunkedRows, RowChunk, RowStorage, alloc_groups_box, alloc_groups_vec,
    row_chunk_box_bytes,
};
use super::stage::{StagedRows, StagedSlab, grow_cap_bounded, note_merge_peak, reserve_to};

/// Streaming builder for [`ChunkedRows`] that caps both steady-state group bytes and newly
/// allocated transient bytes (`lineage` + chunk vec + unshared `RowChunk`/`GroupBlock` + tail).
pub(super) struct ChunkBuilder {
    chunks: Vec<Rc<RowChunk>>,
    tail: [FixedWrapRow; CHUNK_ROWS],
    pub(super) tail_len: usize,
    tail_offs: [u16; CHUNK_ROWS + 1],
    tail_words: Vec<u16>,
    pub(super) len: usize,
    group_bytes: usize,
    group_budget: usize,
    new_base: usize,
    new_bytes: usize,
    peak_cap: usize,
    pub(super) full: bool,
    lineage: Rc<WrapLineage>,
}

impl ChunkBuilder {
    pub(super) fn new(
        lineage: Rc<WrapLineage>,
        shared_lineage: bool,
        max_chunks: usize,
        row_budget: usize,
        peak_cap: usize,
    ) -> Self {
        let mut chunks = Vec::new();
        chunks.reserve_exact(max_chunks);
        let ptr_b = chunks.capacity().saturating_mul(size_of::<Rc<RowChunk>>());
        let base = lineage_box_bytes()
            .saturating_add(ptr_b)
            .saturating_add(max_chunks.saturating_mul(row_chunk_box_bytes()));
        let new_base = ptr_b.saturating_add(if shared_lineage { 0 } else { lineage_box_bytes() });
        Self {
            chunks,
            tail: [FixedWrapRow::ZERO; CHUNK_ROWS],
            tail_len: 0,
            tail_offs: [0u16; CHUNK_ROWS + 1],
            tail_words: Vec::new(),
            len: 0,
            group_bytes: 0,
            group_budget: row_budget.saturating_sub(base),
            new_base,
            new_bytes: 0,
            peak_cap,
            full: false,
            lineage,
        }
    }

    #[inline]
    fn new_heap_bytes(&self) -> usize {
        self.new_base
            .saturating_add(self.new_bytes)
            .saturating_add(self.tail_words.capacity().saturating_mul(size_of::<u16>()))
    }

    #[inline]
    fn free_new(&self, limit: usize) -> usize {
        limit.saturating_sub(self.new_heap_bytes())
    }

    #[inline]
    pub(super) fn note(&self, limit: usize) {
        if self.peak_cap != 0 {
            note_merge_peak(self.peak_cap.saturating_sub(limit).saturating_add(self.new_heap_bytes()));
        }
    }

    #[inline]
    pub(super) fn push_row(&mut self, row: FixedWrapRow, words: &[u16], limit: usize) {
        if self.full { return; }
        if self.tail_len == 0 {
            if self.free_new(limit) < row_chunk_box_bytes() { self.full = true; return; }
            self.tail_offs[0] = 0;
            self.tail_words.clear();
        }
        self.tail[self.tail_len] = row;
        if !words.is_empty() {
            let used = self.new_base.saturating_add(self.new_bytes).saturating_add(row_chunk_box_bytes());
            let avail = self.group_budget
                .saturating_sub(self.group_bytes)
                .min(limit.saturating_sub(used))
                .saturating_sub(group_block_bytes(0));
            let needed = self.tail_words.len().saturating_add(words.len());
            if let Some(cap) = grow_cap_bounded(self.tail_words.capacity(), needed, 32, size_of::<u16>(), avail) {
                reserve_to(&mut self.tail_words, cap);
                self.tail_words.extend_from_slice(words);
                self.note(limit);
            }
        }
        self.tail_len += 1;
        self.tail_offs[self.tail_len] = self.tail_words.len() as u16;
        self.len += 1;
        if self.tail_len == CHUNK_ROWS { self.flush(limit); }
    }

    fn push_slab(&mut self, slab: StagedSlab, take: usize, limit: usize) {
        if self.full || self.free_new(limit) < row_chunk_box_bytes() { self.full = true; return; }
        let StagedSlab { rows, mut offs, mut words, .. } = slab;
        let end = usize::from(offs[take]);
        if end == 0 {
            words = Box::default();
        } else if end < words.len() {
            let mut v = words.into_vec();
            v.truncate(end);
            v.shrink_to_fit();
            words = v.into_boxed_slice();
        }
        for slot in &mut offs[take + 1..] { *slot = end as u16; }
        let gb_cap = self.group_budget
            .saturating_sub(self.group_bytes)
            .min(self.free_new(limit) - row_chunk_box_bytes());
        let (gb, added) = alloc_groups_box(offs, words, gb_cap, &self.lineage);
        self.group_bytes = self.group_bytes.saturating_add(added);
        self.new_bytes = self.new_bytes.saturating_add(added).saturating_add(row_chunk_box_bytes());
        self.chunks.push(RowChunk::alloc(rows, take as u8, gb, &self.lineage));
        self.len += take;
        self.note(limit);
    }

    #[inline]
    pub(super) fn push_whole_chunk(&mut self, chunk: &Rc<RowChunk>, limit: usize) {
        debug_assert_eq!(self.tail_len, 0);
        if self.full { return; }
        if let Some(gb) = chunk.groups.as_ref() {
            let need = gb.heap_bytes();
            if self.group_bytes.saturating_add(need) <= self.group_budget {
                self.group_bytes = self.group_bytes.saturating_add(need);
                self.chunks.push(Rc::clone(chunk));
            } else {
                if self.free_new(limit) < row_chunk_box_bytes() { self.full = true; return; }
                self.new_bytes = self.new_bytes.saturating_add(row_chunk_box_bytes());
                self.chunks.push(RowChunk::alloc(chunk.rows, chunk.len, None, &self.lineage));
            }
        } else {
            self.chunks.push(Rc::clone(chunk));
        }
        self.len += chunk.len as usize;
        self.note(limit);
    }

    #[inline]
    pub(super) fn push_replaced_chunk(
        &mut self,
        rows: [FixedWrapRow; CHUNK_ROWS],
        len: u8,
        groups: Option<&Rc<GroupBlock>>,
        limit: usize,
    ) {
        debug_assert_eq!(self.tail_len, 0);
        if self.full || self.free_new(limit) < row_chunk_box_bytes() { self.full = true; return; }
        let kept = groups.and_then(|gb| {
            let need = gb.heap_bytes();
            (self.group_bytes.saturating_add(need) <= self.group_budget).then(|| {
                self.group_bytes = self.group_bytes.saturating_add(need);
                Rc::clone(gb)
            })
        });
        self.new_bytes = self.new_bytes.saturating_add(row_chunk_box_bytes());
        self.chunks.push(RowChunk::alloc(rows, len, kept, &self.lineage));
        self.len += len as usize;
        self.note(limit);
    }

    fn push_plain_slice(&mut self, mut slice: &[FixedWrapRow], limit: usize) {
        while !self.full && !slice.is_empty() {
            if self.tail_len == 0 && slice.len() >= CHUNK_ROWS {
                if self.free_new(limit) < row_chunk_box_bytes() { self.full = true; return; }
                self.new_bytes = self.new_bytes.saturating_add(row_chunk_box_bytes());
                self.chunks.push(RowChunk::from_slice(&slice[..CHUNK_ROWS], None, &self.lineage));
                self.len += CHUNK_ROWS;
                self.note(limit);
                slice = &slice[CHUNK_ROWS..];
            } else {
                self.push_row(slice[0], &[], limit);
                slice = &slice[1..];
            }
        }
    }

    pub(super) fn push_flat_range(&mut self, rows: &[FixedWrapRow], groups: &FlatGroups, lo: usize, hi: usize, limit: usize) {
        if groups.is_empty() { self.push_plain_slice(&rows[lo..hi], limit); return; }
        for i in lo..hi {
            if self.full { break; }
            self.push_row(rows[i], groups.row_words(i), limit);
        }
    }

    pub(super) fn push_staged_range(&mut self, staged: &mut StagedRows, mut lo: usize, hi: usize, is_final: bool, base_limit: usize) {
        match staged {
            StagedRows::Flat(rows, groups) => {
                let lim = base_limit.saturating_sub(
                    rows.capacity().saturating_mul(size_of::<FixedWrapRow>()).saturating_add(groups.allocated_bytes()),
                );
                if groups.words.is_empty() {
                    self.push_plain_slice(&rows[lo..hi], lim);
                } else {
                    for j in lo..hi {
                        if self.full { break; }
                        self.push_row(rows[j], groups.row_words(j), lim);
                    }
                }
            }
            StagedRows::Slabs(sb) => while !self.full && lo < hi {
                let (ci, ri) = (lo / CHUNK_ROWS, lo % CHUNK_ROWS);
                let slen = sb.slabs[ci].as_deref().expect("staged slab").len as usize;
                let take = (slen - ri).min(hi - lo);
                if ri == 0 && self.tail_len == 0 && (take == CHUNK_ROWS || (is_final && lo + take == hi)) {
                    let slab = *sb.take_slab(ci);
                    let lim = base_limit.saturating_sub(sb.allocated_bytes());
                    self.push_slab(slab, take, lim);
                } else if ri + take == slen {
                    let StagedSlab { rows, offs, words, .. } = *sb.take_slab(ci);
                    let wb = words.len().saturating_mul(size_of::<u16>());
                    let lim = base_limit.saturating_sub(sb.allocated_bytes()).saturating_sub(wb);
                    for off in ri..slen {
                        if self.full { break; }
                        self.push_row(rows[off], &words[usize::from(offs[off])..usize::from(offs[off + 1])], lim);
                    }
                } else {
                    let lim = base_limit.saturating_sub(sb.allocated_bytes());
                    for off in ri..ri + take {
                        if self.full { break; }
                        let s = sb.slabs[ci].as_deref().expect("staged slab");
                        self.push_row(s.rows[off], s.row_words(off), lim);
                    }
                }
                lo += take;
            },
        }
    }

    pub(super) fn push_chunked_range(&mut self, src: &ChunkedRows, mut lo: usize, hi: usize, is_final: bool, limit: usize) {
        while !self.full && lo < hi {
            let (ci, off) = (lo / CHUNK_ROWS, lo % CHUNK_ROWS);
            let chunk = &src.chunks[ci];
            let clen = chunk.len as usize;
            let take = (clen - off).min(hi - lo);
            if off == 0 && take == clen && self.tail_len == 0 && (clen == CHUNK_ROWS || is_final) {
                self.push_whole_chunk(chunk, limit);
            } else if chunk.groups.is_none() {
                self.push_plain_slice(&chunk.rows[off..off + take], limit);
            } else {
                for ri in off..off + take {
                    if self.full { break; }
                    self.push_row(chunk.rows[ri], chunk.row_groups(ri), limit);
                }
            }
            lo += take;
        }
    }

    fn flush(&mut self, limit: usize) {
        if self.tail_len == 0 { return; }
        let tw = std::mem::take(&mut self.tail_words);
        let free = limit.saturating_sub(self.new_base).saturating_sub(self.new_bytes);
        if free < row_chunk_box_bytes() {
            self.len -= self.tail_len;
            self.tail_len = 0;
            self.full = true;
            return;
        }
        let gb_cap = self.group_budget.saturating_sub(self.group_bytes).min(free - row_chunk_box_bytes());
        let (groups, gb) = alloc_groups_vec(self.tail_offs, self.tail_len, tw, gb_cap, &self.lineage);
        self.group_bytes = self.group_bytes.saturating_add(gb);
        self.new_bytes = self.new_bytes.saturating_add(gb).saturating_add(row_chunk_box_bytes());
        self.chunks.push(RowChunk::from_slice(&self.tail[..self.tail_len], groups, &self.lineage));
        self.tail_len = 0;
        self.note(limit);
    }

    pub(super) fn finish(mut self, limit: usize) -> RowStorage {
        self.flush(limit);
        if self.len == 0 { return RowStorage::empty(); }
        if self.chunks.capacity() > self.chunks.len() { self.chunks.shrink_to_fit(); }
        debug_assert_eq!(self.group_bytes, self.chunks.iter().map(|c| c.group_bytes()).sum::<usize>());
        RowStorage::Chunked(ChunkedRows {
            chunks: self.chunks,
            len: self.len,
            group_bytes: self.group_bytes,
            lineage: self.lineage,
            accounted_own: 0,
        })
    }
}
