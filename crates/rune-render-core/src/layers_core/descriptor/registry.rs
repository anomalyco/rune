//! Per-encoder descriptor guard registry with inline-first storage and overflow `VecDeque` recycling.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

use super::{BatchGuard, TrackedDescriptorTable};

#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Tracked,
    Raw,
}

/// RAII guard incremented when `flush_uploads` records into an encoder and decremented once
/// that encoder submits (`submit_tracked` / `submit` / `on_submitted_work_done`) or drops.
pub struct OutstandingEncoderGuard {
    counter: Option<Arc<AtomicUsize>>,
}

impl OutstandingEncoderGuard {
    #[inline]
    pub fn acquire(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self { counter: Some(Arc::clone(counter)) }
    }

    #[inline]
    pub fn release(&mut self) {
        if let Some(counter) = self.counter.take() {
            counter.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for OutstandingEncoderGuard {
    #[inline]
    fn drop(&mut self) {
        self.release();
    }
}

pub enum ParkedGuard {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Owned(BatchGuard),
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Shared(Weak<Mutex<BatchGuard>>),
    Outstanding(OutstandingEncoderGuard),
    SharedOutstanding(Weak<Mutex<OutstandingEncoderGuard>>),
}

impl ParkedGuard {
    #[inline]
    pub fn complete(&mut self) {
        match self {
            Self::Owned(guard) => guard.complete(),
            Self::Shared(weak) => {
                if let Some(arc) = weak.upgrade() {
                    arc.lock().unwrap_or_else(|e| e.into_inner()).complete();
                }
            }
            Self::Outstanding(guard) => guard.release(),
            Self::SharedOutstanding(weak) => {
                if let Some(arc) = weak.upgrade() {
                    arc.lock().unwrap_or_else(|e| e.into_inner()).release();
                }
            }
        }
    }

    #[inline]
    fn is_live(&self) -> bool {
        match self {
            Self::Owned(_) | Self::Outstanding(_) => true,
            Self::Shared(weak) => weak.strong_count() > 0,
            Self::SharedOutstanding(weak) => weak.strong_count() > 0,
        }
    }
}

/// Inline-first container for an encoder's parked descriptor guards: stores up to 2 guards
/// inline (covering the steady-state `Outstanding` + optional `BatchGuard` path with zero heap
/// allocations) and spills larger batches into a recycled overflow `VecDeque`.
#[derive(Default)]
pub struct ParkedGuards {
    inline: [Option<ParkedGuard>; 2],
    overflow: VecDeque<ParkedGuard>,
}

impl ParkedGuards {
    #[inline]
    fn single(guard: ParkedGuard) -> Self {
        Self { inline: [Some(guard), None], overflow: VecDeque::new() }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.inline[0].is_none() && self.inline[1].is_none() && self.overflow.is_empty()
    }

    #[inline]
    fn push(&mut self, guard: ParkedGuard, spare: &mut Vec<VecDeque<ParkedGuard>>) {
        if self.inline[0].is_none() {
            self.inline[0] = Some(guard);
            return;
        }
        if self.inline[1].is_none() {
            self.inline[1] = Some(guard);
            return;
        }
        if self.overflow.capacity() == 0
            && let Some(buf) = spare.pop()
        {
            self.overflow = buf;
        }
        self.overflow.push_back(guard);
    }

    #[inline]
    fn any(&self, mut pred: impl FnMut(&ParkedGuard) -> bool) -> bool {
        self.inline.iter().flatten().any(&mut pred) || self.overflow.iter().any(pred)
    }

    fn compact(&mut self) {
        if self.inline[0].is_none() {
            self.inline[0] = self.inline[1].take();
        }
        if self.inline[0].is_none() {
            self.inline[0] = self.overflow.pop_front();
        }
        if self.inline[1].is_none() {
            self.inline[1] = self.overflow.pop_front();
        }
    }

    fn retain(&mut self, mut pred: impl FnMut(&ParkedGuard) -> bool) {
        for slot in &mut self.inline {
            if slot.as_ref().is_some_and(|g| !pred(g)) {
                *slot = None;
            }
        }
        self.overflow.retain(pred);
        self.compact();
    }

    #[inline]
    pub fn complete_all(&mut self) {
        for slot in &mut self.inline {
            if let Some(mut guard) = slot.take() {
                guard.complete();
            }
        }
        for mut guard in self.overflow.drain(..) {
            guard.complete();
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.inline = [None, None];
        self.overflow.clear();
    }

    #[inline]
    pub fn into_overflow(self) -> VecDeque<ParkedGuard> {
        self.overflow
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn overflow_capacity(&self) -> usize {
        self.overflow.capacity()
    }
}

pub struct ParkedGuardsIter {
    inline: std::array::IntoIter<Option<ParkedGuard>, 2>,
    overflow: std::collections::vec_deque::IntoIter<ParkedGuard>,
}

impl Iterator for ParkedGuardsIter {
    type Item = ParkedGuard;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inline.by_ref().flatten().next().or_else(|| self.overflow.next())
    }
}

impl IntoIterator for ParkedGuards {
    type Item = ParkedGuard;
    type IntoIter = ParkedGuardsIter;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        ParkedGuardsIter {
            inline: self.inline.into_iter(),
            overflow: self.overflow.into_iter(),
        }
    }
}

/// Per-encoder table parking native [`BatchGuard`]s and cross-platform
/// [`OutstandingEncoderGuard`]s for live `TrackedEncoder` instances (and weak handles for
/// unregistered raw `wgpu::CommandEncoder`s) so `Renderer::submit_tracked` / `Renderer::submit`
/// confirms them synchronously after `Queue::submit` (and `TrackedEncoder::drop` or raw encoder
/// drop settles them immediately on unwind or abandonment).
pub struct TrackedDescriptorRegistry<K> {
    entries: Vec<(K, EntryKind, ParkedGuards)>,
    spare_overflow: Vec<VecDeque<ParkedGuard>>,
}

impl<K> Default for TrackedDescriptorRegistry<K> {
    #[inline]
    fn default() -> Self {
        Self { entries: Vec::new(), spare_overflow: Vec::new() }
    }
}

impl<K: Eq> TrackedDescriptorRegistry<K> {
    const MAX_SPARE_OVERFLOW: usize = 4;
    const MAX_RECYCLED_CAP: usize = 64;

    #[inline]
    pub fn recycle_overflow(&mut self, mut buf: VecDeque<ParkedGuard>) {
        buf.clear();
        if buf.capacity() > 0
            && buf.capacity() <= Self::MAX_RECYCLED_CAP
            && self.spare_overflow.len() < Self::MAX_SPARE_OVERFLOW
        {
            self.spare_overflow.push(buf);
        }
    }

    fn prune_dead_raw(&mut self) {
        let mut idx = 0;
        while idx < self.entries.len() {
            if self.entries[idx].1 == EntryKind::Raw {
                self.entries[idx].2.retain(ParkedGuard::is_live);
                if self.entries[idx].2.is_empty() {
                    let removed = self.entries.swap_remove(idx).2;
                    self.recycle_overflow(removed.overflow);
                    continue;
                }
            }
            idx += 1;
        }
    }

    #[inline]
    pub fn register(&mut self, key: K) {
        self.prune_dead_raw();
        if let Some((_, kind, _)) = self.entries.iter_mut().find(|(k, _, _)| *k == key) {
            *kind = EntryKind::Tracked;
        } else {
            self.entries.push((key, EntryKind::Tracked, ParkedGuards::default()));
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub fn try_park(&mut self, key: &K, guard: BatchGuard) -> Result<(), BatchGuard> {
        let spare = &mut self.spare_overflow;
        if let Some((_, EntryKind::Tracked, guards)) =
            self.entries.iter_mut().find(|(k, _, _)| k == key)
        {
            guards.push(ParkedGuard::Owned(guard), spare);
            Ok(())
        } else {
            Err(guard)
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub fn park_raw(&mut self, key: K, guard: BatchGuard) -> Arc<Mutex<BatchGuard>> {
        self.prune_dead_raw();
        let arc = Arc::new(Mutex::new(guard));
        let weak = Arc::downgrade(&arc);
        let spare = &mut self.spare_overflow;
        if let Some((_, _, guards)) = self.entries.iter_mut().find(|(k, _, _)| *k == key) {
            guards.push(ParkedGuard::Shared(weak), spare);
        } else {
            self.entries.push((key, EntryKind::Raw, ParkedGuards::single(ParkedGuard::Shared(weak))));
        }
        arc
    }

    #[inline]
    pub fn try_park_outstanding(&mut self, key: &K, counter: &Arc<AtomicUsize>) -> bool {
        let spare = &mut self.spare_overflow;
        if let Some((_, EntryKind::Tracked, guards)) =
            self.entries.iter_mut().find(|(k, _, _)| k == key)
        {
            if !guards.any(|g| {
                g.is_live()
                    && matches!(g, ParkedGuard::Outstanding(_) | ParkedGuard::SharedOutstanding(_))
            }) {
                guards.push(
                    ParkedGuard::Outstanding(OutstandingEncoderGuard::acquire(counter)),
                    spare,
                );
            }
            true
        } else {
            false
        }
    }

    #[inline]
    pub fn park_raw_outstanding(
        &mut self,
        key: K,
        counter: &Arc<AtomicUsize>,
    ) -> Option<Arc<Mutex<OutstandingEncoderGuard>>> {
        self.prune_dead_raw();
        let spare = &mut self.spare_overflow;
        if let Some((_, _, guards)) = self.entries.iter_mut().find(|(k, _, _)| *k == key) {
            if guards
                .any(|g| matches!(g, ParkedGuard::SharedOutstanding(w) if w.strong_count() > 0))
            {
                return None;
            }
            let arc = Arc::new(Mutex::new(OutstandingEncoderGuard::acquire(counter)));
            guards.push(ParkedGuard::SharedOutstanding(Arc::downgrade(&arc)), spare);
            return Some(arc);
        }
        let arc = Arc::new(Mutex::new(OutstandingEncoderGuard::acquire(counter)));
        self.entries.push((
            key,
            EntryKind::Raw,
            ParkedGuards::single(ParkedGuard::SharedOutstanding(Arc::downgrade(&arc))),
        ));
        Some(arc)
    }

    #[inline]
    pub fn take(&mut self, key: &K) -> ParkedGuards {
        if let Some(pos) = self.entries.iter().position(|(k, _, _)| k == key) {
            self.entries.swap_remove(pos).2
        } else {
            ParkedGuards::default()
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[allow(clippy::len_without_is_empty)]
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn spare_overflow_len(&self) -> usize {
        self.spare_overflow.len()
    }
}

#[inline]
pub fn register_tracked_encoder(
    table: &TrackedDescriptorTable,
    key: crate::layers_core::encode_tracker::EncoderKey,
) {
    let mut reg = table.lock().unwrap_or_else(|e| e.into_inner());
    reg.register(key);
}

#[inline]
pub fn confirm_tracked_encoder(
    table: &TrackedDescriptorTable,
    key: &crate::layers_core::encode_tracker::EncoderKey,
) {
    let mut guards = {
        let mut reg = table.lock().unwrap_or_else(|e| e.into_inner());
        reg.take(key)
    };
    guards.complete_all();
    if guards.overflow.capacity() > 0 {
        let mut reg = table.lock().unwrap_or_else(|e| e.into_inner());
        reg.recycle_overflow(guards.into_overflow());
    }
}

#[inline]
pub fn drop_tracked_encoder(
    table: &TrackedDescriptorTable,
    key: &crate::layers_core::encode_tracker::EncoderKey,
) {
    let mut guards = {
        let mut reg = table.lock().unwrap_or_else(|e| e.into_inner());
        reg.take(key)
    };
    guards.clear();
    if guards.overflow.capacity() > 0 {
        let mut reg = table.lock().unwrap_or_else(|e| e.into_inner());
        reg.recycle_overflow(guards.into_overflow());
    }
}

#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;
