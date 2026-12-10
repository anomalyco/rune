//! The highlighted chunks a diff keeps, bounded in entries and bytes, oldest dropped first.

use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use super::layout::Chunk;
use crate::diff::Side;

/// File, side and chunk index.
pub(super) type ChunkKey = (u32, Side, u32);

static DIFF_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.kit.diff");

const MAX_ENTRIES: usize = 512;
const MAX_BYTES: usize = 4 << 20;

pub(super) struct ChunkCache {
    map: HashMap<ChunkKey, Rc<Chunk>>,
    /// Keys in insertion order; the front is dropped first.
    order: VecDeque<ChunkKey>,
    bytes: usize,
    max_entries: usize,
    max_bytes: usize,
    gauge: procwatch::Lease,
}

impl Default for ChunkCache {
    fn default() -> ChunkCache {
        ChunkCache::with_limits(MAX_ENTRIES, MAX_BYTES)
    }
}

impl ChunkCache {
    pub(super) fn with_limits(max_entries: usize, max_bytes: usize) -> ChunkCache {
        ChunkCache {
            map: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            max_entries: max_entries.max(1),
            max_bytes,
            gauge: procwatch::Lease::empty(&DIFF_GAUGE),
        }
    }

    pub(super) fn get(&self, key: &ChunkKey) -> Option<Rc<Chunk>> {
        self.map.get(key).cloned()
    }

    /// Keep `chunk`, dropping the oldest chunks until both bounds hold again. The newest
    /// chunk always stays, even when it alone is over the byte bound.
    pub(super) fn insert(&mut self, key: ChunkKey, chunk: Rc<Chunk>) {
        if let Some(old) = self.map.remove(&key) {
            self.bytes -= old.bytes();
            self.order.retain(|k| *k != key);
        }
        self.bytes += chunk.bytes();
        self.map.insert(key, chunk);
        self.order.push_back(key);
        while self.order.len() > 1 && (self.order.len() > self.max_entries || self.bytes > self.max_bytes) {
            let Some(k) = self.order.pop_front() else { break };
            if let Some(old) = self.map.remove(&k) {
                self.bytes -= old.bytes();
            }
        }
        self.gauge.set(self.bytes);
    }

    pub(super) fn remove_file_side(&mut self, file: u32, side: Side) {
        self.map.retain(|k, chunk| {
            let keep = !(k.0 == file && k.1 == side);
            if !keep {
                self.bytes -= chunk.bytes();
            }
            keep
        });
        self.order.retain(|k| !(k.0 == file && k.1 == side));
        self.gauge.set(self.bytes);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Retains only cached chunks matching `keep`, updating byte accounting and shrinking sparse
    /// backing storage on both `map` and `order`.
    pub(super) fn retain(&mut self, mut keep: impl FnMut(&ChunkKey) -> bool) {
        if self.map.is_empty() {
            if self.map.capacity() > 0 {
                self.map.shrink_to_fit();
            }
            if self.order.capacity() > 0 {
                self.order.shrink_to_fit();
            }
            return;
        }
        let bytes = &mut self.bytes;
        self.map.retain(|k, chunk| {
            if keep(k) {
                true
            } else {
                *bytes -= chunk.bytes();
                false
            }
        });
        let map = &self.map;
        self.order.retain(|k| map.contains_key(k));
        if self.map.is_empty() {
            self.map.shrink_to_fit();
            self.order.shrink_to_fit();
        } else {
            let map_cap = self.map.len().saturating_mul(2).max(8);
            if self.map.capacity() > map_cap {
                self.map.shrink_to(map_cap);
            }
            let order_cap = self.order.len().saturating_mul(2).max(8);
            if self.order.capacity() > order_cap {
                self.order.shrink_to(order_cap);
            }
        }
        self.gauge.set(self.bytes);
    }

    pub(super) fn clear(&mut self) {
        self.map.clear();
        self.map.shrink_to_fit();
        self.order.clear();
        self.order.shrink_to_fit();
        self.bytes = 0;
        self.gauge.set(0);
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.map.len()
    }

    #[cfg(test)]
    pub(super) fn capacities(&self) -> (usize, usize) {
        (self.map.capacity(), self.order.capacity())
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    #[cfg(test)]
    pub(super) fn contains(&self, key: &ChunkKey) -> bool {
        self.map.contains_key(key)
    }
}
