//! Row-shared CPU flushing and unbacked-record eviction for pending atlas outline fills.

use std::cell::{Cell, RefCell};

use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};
use rune_core::tls::thread_local;

use super::outline_epoch::remove_gpu_key_inner;
use super::{OutlineEpochEvent, QueuedFill, Residency, ResidencyEvent};
use crate::atlas::MAX_OVERFLOW_PAGES;
use crate::{Atlas, GlyphKey, outline};

pub const SOFT_FILL_FLOOR: usize = 64;
pub const SOFT_GROUP_FLOOR: usize = 32;
pub const SOFT_MASK_SLOTS: usize = 8;
pub const SOFT_MASK_BYTES: usize = 4096;

#[derive(Default)]
pub struct CpuFlushScratch {
    pub pages: Vec<usize>,
    pub queued: Vec<QueuedFill>,
    pub evicted: Vec<GlyphKey>,
    pub groups: outline::RowGroupsScratch,
    /// Contiguous filled mask texels for the active row-sharing group.
    pub mask_bytes: Vec<u8>,
    /// CSR byte bounds (`group.len() + 1`) indexing `mask_bytes` for each mask in the group.
    pub mask_offs: Vec<usize>,
    /// Legacy slot vector retained only for `cpu_flush_tests` until migrated; unused during flushes.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub masks: Vec<Vec<u8>>,
}

impl CpuFlushScratch {
    fn clear(&mut self) {
        self.pages.clear();
        self.queued.clear();
        self.evicted.clear();
        self.groups.clear();
        self.mask_bytes.clear();
        self.mask_offs.clear();
        #[cfg(any(test, feature = "test-hooks"))]
        for mask in &mut self.masks {
            mask.clear();
        }
    }

    fn trim(&mut self, idle_rest: bool) {
        let floor = |soft: usize| if idle_rest { 0 } else { soft };
        shrink_clear(&mut self.pages, floor(SOFT_FILL_FLOOR));
        shrink_clear(&mut self.queued, floor(SOFT_FILL_FLOOR));
        shrink_clear(&mut self.evicted, floor(SOFT_GROUP_FLOOR));
        self.groups.shrink_to(floor(SOFT_FILL_FLOOR), floor(SOFT_GROUP_FLOOR));
        shrink_clear(&mut self.mask_bytes, floor(SOFT_MASK_SLOTS * SOFT_MASK_BYTES));
        shrink_clear(&mut self.mask_offs, floor(SOFT_MASK_SLOTS + 1));
        #[cfg(any(test, feature = "test-hooks"))]
        {
            let slots = floor(SOFT_MASK_SLOTS);
            self.masks.truncate(slots);
            if self.masks.capacity() > slots {
                self.masks.shrink_to(slots);
            }
            for mask in &mut self.masks {
                shrink_clear(mask, SOFT_MASK_BYTES);
            }
        }
    }

    pub fn retained_bytes(&self) -> usize {
        #[cfg(any(test, feature = "test-hooks"))]
        let legacy = self.masks.capacity() * std::mem::size_of::<Vec<u8>>()
            + self.masks.iter().map(Vec::capacity).sum::<usize>();
        #[cfg(not(any(test, feature = "test-hooks")))]
        let legacy = 0;
        self.pages.capacity() * std::mem::size_of::<usize>()
            + self.queued.capacity() * std::mem::size_of::<QueuedFill>()
            + self.evicted.capacity() * std::mem::size_of::<GlyphKey>()
            + self.groups.retained_bytes()
            + self.mask_bytes.capacity()
            + self.mask_offs.capacity() * std::mem::size_of::<usize>()
            + legacy
    }
}

thread_local! {
    pub static CPU_FLUSH_SCRATCH: RefCell<Option<CpuFlushScratch>> =
        const { RefCell::new(None) };
    static CPU_FLUSH_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static CPU_FLUSH_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn take_parked_scratch() -> Option<CpuFlushScratch> {
    CPU_FLUSH_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
}

fn bump_rest_epoch() -> Option<u64> {
    CPU_FLUSH_REST_EPOCH
        .try_with(|epoch| {
            let next = epoch.get().wrapping_add(1);
            epoch.set(next);
            next
        })
        .ok()
}

fn park_scratch(scratch: CpuFlushScratch, expected_epoch: u64) {
    let stale = expected_epoch.wrapping_add(1);
    let incoming_bytes = scratch.retained_bytes();
    let mut incoming = Some(scratch);
    let mut displaced = None;
    CPU_FLUSH_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && CPU_FLUSH_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) == expected_epoch
                && slot
                    .as_ref()
                    .is_none_or(|cur| incoming_bytes >= cur.retained_bytes())
                && let Some(candidate) = incoming.take()
            {
                displaced = slot.replace(candidate);
            }
        })
        .ok();
    drop(displaced);
    drop(incoming);
}

fn trim_cpu_flush_hook() {
    trim_scratch(false);
}

fn release_cpu_flush_hook() {
    trim_scratch(true);
}

#[cold]
#[inline(never)]
fn register_hooks() {
    register_thread_trim_hook(trim_cpu_flush_hook);
    register_thread_rest_hook(release_cpu_flush_hook);
}

pub(crate) struct ScratchGuard {
    pub(crate) scratch: CpuFlushScratch,
    rest_epoch: u64,
}

impl ScratchGuard {
    pub(crate) fn take() -> Self {
        if !CPU_FLUSH_HOOKS_REGISTERED
            .try_with(|flag| flag.replace(true))
            .unwrap_or(true)
        {
            register_hooks();
        }
        let rest_epoch = CPU_FLUSH_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
        let mut scratch = take_parked_scratch().unwrap_or_default();
        scratch.clear();
        Self { scratch, rest_epoch }
    }
}

impl Drop for ScratchGuard {
    fn drop(&mut self) {
        let mut scratch = std::mem::take(&mut self.scratch);
        scratch.clear();
        if std::thread::panicking() || scratch.retained_bytes() == 0 {
            return;
        }
        let stale = self.rest_epoch.wrapping_add(1);
        if CPU_FLUSH_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != self.rest_epoch {
            return;
        }
        park_scratch(scratch, self.rest_epoch);
    }
}

fn shrink_clear<T>(v: &mut Vec<T>, floor: usize) {
    v.clear();
    if v.capacity() > floor {
        v.shrink_to(floor);
        if v.capacity() > floor {
            *v = Vec::new();
        }
    }
}

/// Clears and shrinks this thread's CPU pre-upload flush scratch (`0 B` on `idle_rest`, bounded
/// working floors on periodic soft trim).
#[doc(hidden)] pub fn trim_scratch(idle_rest: bool) {
    let epoch = bump_rest_epoch();
    let Some(mut scratch) = take_parked_scratch() else {
        return;
    };
    if idle_rest {
        drop(scratch);
        return;
    }
    scratch.trim(false);
    if let Some(epoch) = epoch
        && scratch.retained_bytes() > 0
    {
        park_scratch(scratch, epoch);
    }
}

impl Atlas {
    #[doc(hidden)] pub fn flush_fills_on_cpu(&mut self, all: bool) -> bool {
        if !self.has_pending_fills() {
            return false;
        }
        let mut guard = ScratchGuard::take();
        let s = &mut guard.scratch;
        let (fills, map, outlines, gpu_keys, gpu_key_index) = (
            &mut self.fills,
            &mut self.map,
            &self.outlines,
            &mut self.gpu_keys,
            &mut self.gpu_key_index,
        );
        for (page, keys) in fills.iter_mut().enumerate() {
            if keys.is_empty() {
                continue;
            }
            keys.retain(|&key| {
                let Some(entry) = map.get_mut(&key) else {
                    return !all;
                };
                if let Residency::Pending(g, fill) = *entry
                    && usize::from(g.page) == page
                    && (all || fill.is_lcd_bgr())
                {
                    if !outlines.has_cpu_record(fill.record, fill.hint) {
                        s.evicted.push(key);
                        return false;
                    }
                    let rect = [u32::from(g.x), u32::from(g.y), u32::from(g.w), u32::from(g.h)];
                    for _ in entry.step(ResidencyEvent::FilledOnCpu) {}
                    remove_gpu_key_inner(gpu_keys, gpu_key_index, page, key);
                    s.pages.push(page);
                    s.queued.push(QueuedFill { rect, fill });
                    false
                } else {
                    !all
                }
            });
        }
        if s.queued.is_empty() && s.evicted.is_empty() {
            if !self.has_pending_fills() {
                self.fills.clear();
            }
            return false;
        }
        if !s.pages.is_empty() {
            let flushed_count = u32::try_from(s.pages.len()).unwrap_or(u32::MAX);
            self.pending_fill_total = self.pending_fill_total.saturating_sub(flushed_count);
        }
        for &page in &s.pages {
            self.dec_gpu_only(page);
        }
        self.evict_pending_fills(&s.evicted);
        let flushed = !s.queued.is_empty();
        if flushed {
            outline::share_rows_into(&s.queued, &mut s.groups);
            for group in s.groups.iter() {
                s.mask_bytes.clear();
                outline::fill_shared_arena::<outline::F8>(
                    &self.outlines,
                    &s.queued,
                    group,
                    &mut s.mask_bytes,
                    &mut s.mask_offs,
                    None,
                );
                for (k, &i) in group.iter().enumerate() {
                    let idx = i as usize;
                    let mask = &s.mask_bytes[s.mask_offs[k]..s.mask_offs[k + 1]];
                    self.write_cpu_fill(s.pages[idx], s.queued[idx].rect, mask);
                }
            }
        }
        if !self.has_pending_fills() {
            self.fills.clear();
            self.step_outline_epoch(OutlineEpochEvent::FillsDrained {
                has_records: self.outlines.has_records(),
            });
        }
        flushed
    }

    #[doc(hidden)] pub fn evict_pending_fills(&mut self, evicted: &[GlyphKey]) {
        if evicted.is_empty() {
            return;
        }
        let mut evicted_mask = 0u32;
        for &key in evicted {
            if let Some(Residency::Pending(g, _)) = self.map.remove(&key) {
                let p = usize::from(g.page);
                self.shelf_mut(p).forget(g);
                self.pending_fill_total = self.pending_fill_total.saturating_sub(1);
                self.remove_gpu_key(p, key);
                self.dec_gpu_only(p);
                if p < MAX_OVERFLOW_PAGES {
                    evicted_mask |= 1u32 << p;
                }
            }
        }
        self.note_evicted_slots_on_pages(evicted_mask);
        self.clock += 1;
    }
}
