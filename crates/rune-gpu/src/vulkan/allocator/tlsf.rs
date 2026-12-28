//! Pure-Rust O(1) Two-Level Segregated Fit (TLSF) suballocator over a contiguous byte range.

use super::align_up;

const TLSF_MIN_BLOCK: u64 = 256;
const TLSF_SL_BITS: u32 = 4;
pub(super) const TLSF_SL_COUNT: usize = 1 << TLSF_SL_BITS;
const TLSF_FL_SHIFT: u32 = 8;
pub(super) const TLSF_FL_COUNT: usize = 24;

/// Returns `true` when an allocation of `(size, align)` is guaranteed to fit inside a freshly
/// created [`TlsfPool`] of `slab_cap` bytes without exceeding half of the slab's capacity.
#[inline]
#[must_use]
pub(super) fn fits_in_fresh_slab(size: u64, align: u64, slab_cap: u64) -> bool {
    if size > slab_cap / 2 {
        return false;
    }
    let Some(align) = align.max(TLSF_MIN_BLOCK).checked_next_power_of_two() else {
        return false;
    };
    let Some(req_size) = align_up(size.max(TLSF_MIN_BLOCK), TLSF_MIN_BLOCK) else {
        return false;
    };
    let Some(search_size) = req_size.checked_add(align - TLSF_MIN_BLOCK) else {
        return false;
    };
    search_size <= slab_cap
}

/// Pure-Rust O(1) Two-Level Segregated Fit (TLSF) suballocator over a contiguous byte range.
#[derive(Debug)]
pub struct TlsfPool {
    capacity: u64,
    used_bytes: u64,
    live_count: u32,
    pub(super) next_generation: u64,
    fl_bitmap: u32,
    sl_bitmaps: [u16; TLSF_FL_COUNT],
    heads: [[Option<u32>; TLSF_SL_COUNT]; TLSF_FL_COUNT],
    blocks: Vec<TlsfBlock>,
    free_slots: Vec<u32>,
}

#[derive(Clone, Copy, Debug)]
struct TlsfBlock {
    offset: u64,
    size: u64,
    generation: u64,
    free: bool,
    prev_phys: Option<u32>,
    next_phys: Option<u32>,
    prev_free: Option<u32>,
    next_free: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TlsfAlloc {
    pub block_index: u32,
    pub(crate) generation: u64,
    pub offset: u64,
    pub size: u64,
}

impl TlsfPool {
    #[must_use]
    pub fn new(capacity: u64) -> Self {
        let mut pool = Self {
            capacity,
            used_bytes: 0,
            live_count: 0,
            next_generation: 1,
            fl_bitmap: 0,
            sl_bitmaps: [0; TLSF_FL_COUNT],
            heads: [[None; TLSF_SL_COUNT]; TLSF_FL_COUNT],
            blocks: Vec::with_capacity(16),
            free_slots: Vec::new(),
        };
        if capacity >= TLSF_MIN_BLOCK {
            let idx = pool.alloc_slot(TlsfBlock {
                offset: 0,
                size: capacity,
                generation: 0,
                free: true,
                prev_phys: None,
                next_phys: None,
                prev_free: None,
                next_free: None,
            });
            pool.insert_free(idx);
        }
        pool
    }

    #[must_use] pub const fn capacity(&self) -> u64 { self.capacity }
    #[must_use] pub const fn used_bytes(&self) -> u64 { self.used_bytes }
    #[must_use] pub const fn is_empty(&self) -> bool { self.live_count == 0 }

    pub fn allocate(&mut self, size: u64, align: u64) -> Option<TlsfAlloc> {
        let align = align.max(TLSF_MIN_BLOCK).checked_next_power_of_two()?;
        let req_size = align_up(size.max(TLSF_MIN_BLOCK), TLSF_MIN_BLOCK)?;
        let search_size = if align > TLSF_MIN_BLOCK {
            req_size.checked_add(align - TLSF_MIN_BLOCK)?
        } else {
            req_size
        };

        let block_idx = self.find_suitable_block(search_size)?;
        let orig_offset = self.blocks[block_idx as usize].offset;
        let orig_size = self.blocks[block_idx as usize].size;
        let aligned_offset = align_up(orig_offset, align)?;
        let prefix = aligned_offset.checked_sub(orig_offset)?;
        orig_size.checked_sub(prefix)?.checked_sub(req_size)?;
        self.remove_free(block_idx);

        let target_idx = if prefix >= TLSF_MIN_BLOCK {
            let next_phys = self.blocks[block_idx as usize].next_phys;
            let body_idx = self.alloc_slot(TlsfBlock {
                offset: aligned_offset,
                size: orig_size - prefix,
                generation: 0,
                free: false,
                prev_phys: Some(block_idx),
                next_phys,
                prev_free: None,
                next_free: None,
            });
            if let Some(np) = next_phys {
                self.blocks[np as usize].prev_phys = Some(body_idx);
            }
            self.blocks[block_idx as usize].size = prefix;
            self.blocks[block_idx as usize].next_phys = Some(body_idx);
            self.blocks[block_idx as usize].free = true;
            self.insert_free(block_idx);
            body_idx
        } else {
            self.blocks[block_idx as usize].free = false;
            block_idx
        };

        let body_size = self.blocks[target_idx as usize].size;
        let body_offset = self.blocks[target_idx as usize].offset;
        let remainder = body_size.checked_sub(req_size)?;
        if remainder >= TLSF_MIN_BLOCK {
            let next_phys = self.blocks[target_idx as usize].next_phys;
            let rem_idx = self.alloc_slot(TlsfBlock {
                offset: body_offset + req_size,
                size: remainder,
                generation: 0,
                free: true,
                prev_phys: Some(target_idx),
                next_phys,
                prev_free: None,
                next_free: None,
            });
            if let Some(np) = next_phys {
                self.blocks[np as usize].prev_phys = Some(rem_idx);
            }
            self.blocks[target_idx as usize].size = req_size;
            self.blocks[target_idx as usize].next_phys = Some(rem_idx);
            self.insert_free(rem_idx);
        }

        let final_size = self.blocks[target_idx as usize].size;
        let generation = self.next_generation;
        self.next_generation = generation.wrapping_add(1).max(1);
        self.blocks[target_idx as usize].generation = generation;
        self.used_bytes += final_size;
        self.live_count += 1;
        Some(TlsfAlloc { block_index: target_idx, generation, offset: body_offset, size: final_size })
    }

    /// Frees a previously allocated block, ignoring out-of-bounds, stale, or mismatched handles.
    pub fn free(&mut self, alloc: TlsfAlloc) {
        let mut idx = alloc.block_index;
        let Some(b) = self.blocks.get_mut(idx as usize) else { return; };
        if b.free || b.generation != alloc.generation || b.offset != alloc.offset || b.size != alloc.size {
            return;
        }
        let size = b.size;
        b.free = true;
        b.generation = 0;
        self.used_bytes = self.used_bytes.saturating_sub(size);
        self.live_count = self.live_count.saturating_sub(1);

        if let Some(ni) = self.blocks[idx as usize].next_phys.filter(|&n| self.blocks[n as usize].free) {
            self.remove_free(ni);
            let nn = self.blocks[ni as usize].next_phys;
            self.blocks[idx as usize].size += self.blocks[ni as usize].size;
            self.blocks[idx as usize].next_phys = nn;
            if let Some(n) = nn { self.blocks[n as usize].prev_phys = Some(idx); }
            self.free_slots.push(ni);
        }
        if let Some(pi) = self.blocks[idx as usize].prev_phys.filter(|&p| self.blocks[p as usize].free) {
            self.remove_free(pi);
            let cn = self.blocks[idx as usize].next_phys;
            self.blocks[pi as usize].size += self.blocks[idx as usize].size;
            self.blocks[pi as usize].next_phys = cn;
            if let Some(n) = cn { self.blocks[n as usize].prev_phys = Some(pi); }
            self.free_slots.push(idx);
            idx = pi;
        }
        self.blocks[idx as usize].free = true;
        self.insert_free(idx);
    }

    fn alloc_slot(&mut self, block: TlsfBlock) -> u32 {
        if let Some(slot) = self.free_slots.pop() {
            self.blocks[slot as usize] = block;
            slot
        } else {
            let slot = self.blocks.len() as u32;
            self.blocks.push(block);
            slot
        }
    }

    #[inline]
    pub(super) fn mapping_insert(size: u64) -> (usize, usize) {
        let clamped = size.max(TLSF_MIN_BLOCK);
        let fl_raw = (63 - clamped.leading_zeros()).saturating_sub(TLSF_FL_SHIFT) as usize;
        if fl_raw >= TLSF_FL_COUNT {
            return (TLSF_FL_COUNT - 1, TLSF_SL_COUNT - 1);
        }
        let shift = (fl_raw as u32 + TLSF_FL_SHIFT).saturating_sub(TLSF_SL_BITS);
        let sl = ((clamped >> shift) as usize) & (TLSF_SL_COUNT - 1);
        (fl_raw, sl)
    }

    #[inline]
    fn mapping_search(size: u64) -> (usize, usize) {
        let clamped = size.max(TLSF_MIN_BLOCK);
        let fl_raw = (63 - clamped.leading_zeros()).saturating_sub(TLSF_FL_SHIFT);
        let round = (1u64 << (fl_raw + TLSF_FL_SHIFT).saturating_sub(TLSF_SL_BITS)).saturating_sub(1);
        Self::mapping_insert(clamped.saturating_add(round))
    }

    fn find_suitable_block(&self, size: u64) -> Option<u32> {
        const TOP_FL: usize = TLSF_FL_COUNT - 1;
        const TOP_SL: usize = TLSF_SL_COUNT - 1;
        let (mut fl, sl) = Self::mapping_search(size);
        let sl_map = self.sl_bitmaps[fl] & (!0u16 << sl);
        if sl_map != 0 {
            let chosen_sl = sl_map.trailing_zeros() as usize;
            return if fl == TOP_FL && chosen_sl == TOP_SL {
                self.find_in_bucket(TOP_FL, TOP_SL, size)
            } else {
                self.heads[fl][chosen_sl]
            };
        }
        let fl_map = self.fl_bitmap & (!0u32).checked_shl((fl + 1) as u32).unwrap_or(0);
        if fl_map == 0 {
            let (efl, esl) = Self::mapping_insert(size);
            return self.find_in_bucket(efl, esl, size);
        }
        fl = fl_map.trailing_zeros() as usize;
        self.heads[fl][self.sl_bitmaps[fl].trailing_zeros() as usize]
    }

    fn find_in_bucket(&self, fl: usize, sl: usize, min_size: u64) -> Option<u32> {
        let mut cur = self.heads[fl][sl];
        while let Some(idx) = cur {
            let block = &self.blocks[idx as usize];
            if block.size >= min_size {
                return Some(idx);
            }
            cur = block.next_free;
        }
        None
    }

    fn insert_free(&mut self, idx: u32) {
        let (fl, sl) = Self::mapping_insert(self.blocks[idx as usize].size);
        let head = self.heads[fl][sl];
        self.blocks[idx as usize].prev_free = None;
        self.blocks[idx as usize].next_free = head;
        if let Some(h) = head { self.blocks[h as usize].prev_free = Some(idx); }
        self.heads[fl][sl] = Some(idx);
        self.fl_bitmap |= 1u32 << fl;
        self.sl_bitmaps[fl] |= 1u16 << sl;
    }

    fn remove_free(&mut self, idx: u32) {
        let (fl, sl) = Self::mapping_insert(self.blocks[idx as usize].size);
        let (prev, next) = (self.blocks[idx as usize].prev_free, self.blocks[idx as usize].next_free);
        if let Some(p) = prev { self.blocks[p as usize].next_free = next; } else { self.heads[fl][sl] = next; }
        if let Some(n) = next { self.blocks[n as usize].prev_free = prev; }
        self.blocks[idx as usize].prev_free = None;
        self.blocks[idx as usize].next_free = None;
        if self.heads[fl][sl].is_none() {
            self.sl_bitmaps[fl] &= !(1u16 << sl);
            if self.sl_bitmaps[fl] == 0 { self.fl_bitmap &= !(1u32 << fl); }
        }
    }
}
