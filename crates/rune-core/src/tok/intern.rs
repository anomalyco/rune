//! Bounded, lock-poison-safe interning pool for dynamic typography strings (`Family::Named`,
//! `TextStyle::features`, and `TextStyle::variations`).

use std::sync::{OnceLock, RwLock};

use crate::fx::FxHashSet;

/// Hard upper bound on distinct strings retained in the global typography intern pool so
/// unbounded dynamic font family names or OpenType setting strings can never leak.
pub const MAX_INTERNED_STRINGS: usize = 512;

/// Hard upper bound on total UTF-8 bytes retained in the global typography intern pool so
/// oversized strings can never cause unbounded permanent heap growth within
/// [`MAX_INTERNED_STRINGS`].
pub const MAX_INTERNED_BYTES: usize = 32 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InternCap {
    Entries,
    Bytes,
}

#[derive(Default)]
struct InternTable {
    set: FxHashSet<&'static str>,
    bytes: usize,
}

pub(super) struct InternPool {
    table: RwLock<InternTable>,
    max_entries: usize,
    max_bytes: usize,
}

impl InternPool {
    pub(super) fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            table: RwLock::new(InternTable::default()),
            max_entries,
            max_bytes,
        }
    }

    pub(super) fn try_intern(&self, s: &str) -> Result<&'static str, InternCap> {
        self.try_intern_with(s, leak_str)
    }

    pub(super) fn try_intern_with(
        &self,
        s: &str,
        alloc: impl FnOnce(&str) -> &'static str,
    ) -> Result<&'static str, InternCap> {
        if s.is_empty() {
            return Ok("");
        }
        if s.len() > self.max_bytes {
            return Err(InternCap::Bytes);
        }
        {
            let read = self.table.read().unwrap_or_else(|e| e.into_inner());
            if let Some(&existing) = read.set.get(s) {
                return Ok(existing);
            }
        }
        let mut write = self.table.write().unwrap_or_else(|e| e.into_inner());
        if let Some(&existing) = write.set.get(s) {
            return Ok(existing);
        }
        if write.set.len() >= self.max_entries {
            return Err(InternCap::Entries);
        }
        let Some(next_bytes) = write.bytes.checked_add(s.len()) else {
            return Err(InternCap::Bytes);
        };
        if next_bytes > self.max_bytes {
            return Err(InternCap::Bytes);
        }
        let leaked = alloc(s);
        write.set.insert(leaked);
        write.bytes = next_bytes;
        Ok(leaked)
    }

    pub(super) fn retained_bytes(&self) -> usize {
        let read = self.table.read().unwrap_or_else(|e| e.into_inner());
        let cap = read.set.capacity();
        if read.set.is_empty() && cap == 0 {
            return 0;
        }
        read.bytes
            .saturating_add(cap.saturating_mul(std::mem::size_of::<&'static str>() + 1))
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.table.read().unwrap_or_else(|e| e.into_inner()).set.len()
    }

    #[cfg(test)]
    pub(super) fn utf8_bytes(&self) -> usize {
        self.table.read().unwrap_or_else(|e| e.into_inner()).bytes
    }

    #[cfg(test)]
    pub(super) fn capacity(&self) -> usize {
        self.table.read().unwrap_or_else(|e| e.into_inner()).set.capacity()
    }

    #[cfg(test)]
    pub(super) fn set_bytes_for_test(&self, bytes: usize) {
        self.table.write().unwrap_or_else(|e| e.into_inner()).bytes = bytes;
    }
}

fn leak_str(s: &str) -> &'static str {
    Box::leak(s.to_owned().into_boxed_str())
}

static POOL: OnceLock<InternPool> = OnceLock::new();

fn pool() -> &'static InternPool {
    POOL.get_or_init(|| InternPool::new(MAX_INTERNED_STRINGS, MAX_INTERNED_BYTES))
}

pub(super) fn try_intern(s: &str) -> Result<&'static str, InternCap> {
    if s.is_empty() {
        return Ok("");
    }
    if s.len() > MAX_INTERNED_BYTES {
        return Err(InternCap::Bytes);
    }
    pool().try_intern(s)
}

/// Approximate Rust-heap bytes permanently retained by the global typography string intern pool
/// (interned UTF-8 font family names and OpenType feature/variation strings plus hash-table
/// buckets). Returns `0` until the pool is initialized.
#[must_use]
pub fn interned_bytes() -> usize {
    POOL.get().map_or(0, InternPool::retained_bytes)
}
