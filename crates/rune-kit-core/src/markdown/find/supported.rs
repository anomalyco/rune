//! The per-thread memo of whether a Mermaid fence draws, so [`find`](super::find) parses each
//! diagram once rather than once per keystroke.

use std::cell::RefCell;
use std::collections::HashMap;

/// Bytes of Mermaid sources [`mermaid_supported`] remembers, and so the most a thread keeps.
pub(super) const SUPPORTED_BYTES: usize = 64 << 10;

struct SupportedSlot {
    draws: bool,
    bytes: usize,
    used: u64,
}

struct SupportedMemo {
    map: HashMap<String, SupportedSlot>,
    bytes: usize,
    clock: u64,
    web_gen: u64,
}

impl SupportedMemo {
    fn new() -> Self {
        rune::register_thread_rest_hook(rest_supported);
        Self {
            map: HashMap::new(),
            bytes: 0,
            clock: 0,
            web_gen: crate::mermaid::web_ready_generation(),
        }
    }

    fn sync_web_generation(&mut self) {
        let ready_gen = crate::mermaid::web_ready_generation();
        if ready_gen != self.web_gen {
            self.web_gen = ready_gen;
            self.clear();
        }
    }

    fn get(&mut self, src: &str) -> Option<bool> {
        self.sync_web_generation();
        let slot = self.map.get_mut(src)?;
        self.clock += 1;
        slot.used = self.clock;
        Some(slot.draws)
    }

    fn insert(&mut self, src: &str, draws: bool) {
        self.sync_web_generation();
        let bytes = src.len().saturating_add(64);
        if bytes > SUPPORTED_BYTES {
            return;
        }
        self.clock += 1;
        let used = self.clock;
        if let Some(slot) = self.map.get_mut(src) {
            slot.draws = draws;
            slot.used = used;
            return;
        }
        let max_existing = SUPPORTED_BYTES - bytes;
        if self.bytes > max_existing {
            self.evict_to(max_existing);
        }
        self.map.insert(src.to_owned(), SupportedSlot { draws, bytes, used });
        self.bytes += bytes;
    }

    fn shrink_sparse(&mut self) {
        let cap = self.map.len().saturating_mul(2).max(8);
        if self.map.is_empty() && self.map.capacity() > 16 { self.map.shrink_to_fit(); }
        else if self.map.capacity() > cap.saturating_mul(2) { self.map.shrink_to(cap); }
    }

    fn evict_to(&mut self, max_bytes: usize) {
        if let Some((oldest_used, oldest_bytes)) = self
            .map
            .values()
            .map(|s| (s.used, s.bytes))
            .min_by_key(|&(u, _)| u)
            && self.bytes.saturating_sub(oldest_bytes) <= max_bytes
        {
            self.map.retain(|_, s| s.used != oldest_used);
            self.bytes = self.bytes.saturating_sub(oldest_bytes);
            self.shrink_sparse();
            return;
        }
        let mut order: Vec<(u64, usize)> = self.map.values().map(|s| (s.used, s.bytes)).collect();
        rune_core::sort::small_sort_unstable_by(&mut order, |a, b| a.0 < b.0);
        let mut rem = self.bytes;
        let mut cutoff = 0u64;
        for (u, b) in order {
            if rem <= max_bytes {
                break;
            }
            rem = rem.saturating_sub(b);
            cutoff = u;
        }
        self.map.retain(|_, s| s.used > cutoff);
        self.bytes = rem;
        self.shrink_sparse();
    }

    fn clear(&mut self) {
        self.map.clear();
        if self.map.capacity() > 0 {
            self.map.shrink_to_fit();
        }
        self.bytes = 0;
    }
}

fn rest_supported() {
    SUPPORTED
        .try_with(|c| {
            if let Ok(mut c) = c.try_borrow_mut() {
                c.clear();
            }
        })
        .ok();
}

rune_core::tls::thread_local! {
    // Pure font-independent Mermaid support memo shared across windows and keystroke search; rested when all runtimes rest.
    static SUPPORTED: RefCell<SupportedMemo> = RefCell::new(SupportedMemo::new());
}

/// Whether `src` draws, memoised per thread within [`SUPPORTED_BYTES`]. A diagram bigger than
/// the whole memo is asked every time instead of emptying it for every fence that follows.
pub(super) fn mermaid_supported(src: &str) -> bool {
    if let Some(draws) = SUPPORTED.with_borrow_mut(|c| c.get(src)) {
        return draws;
    }
    #[cfg(test)]
    SUPPORTED_PARSES.with(|n| n.set(n.get() + 1));
    let draws = crate::mermaid::supported(src);
    SUPPORTED.with_borrow_mut(|c| c.insert(src, draws));
    draws
}

#[cfg(test)]
thread_local! {
    /// Diagrams parsed through [`mermaid_supported`] (for tests that count a search's cost).
    static SUPPORTED_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn supported_parses() -> usize {
    SUPPORTED_PARSES.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn supported_bytes() -> usize {
    SUPPORTED.with_borrow(|c| c.bytes)
}

#[cfg(test)]
pub(super) fn reset_supported() {
    SUPPORTED.with_borrow_mut(SupportedMemo::clear);
    SUPPORTED_PARSES.with(|n| n.set(0));
}
