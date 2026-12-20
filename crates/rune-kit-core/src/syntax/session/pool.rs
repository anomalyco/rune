#[cfg(test)]
#[path = "pool_deque_tests.rs"]
mod pool_deque_tests;

use std::collections::VecDeque;

use super::{SyntaxSession, SyntaxSessionPool};
use rune_highlights::SessionConfig;

impl<K: Eq> SyntaxSessionPool<K> {
    /// Default maximum number of active sessions kept simultaneously.
    pub const DEFAULT_MAX_SESSIONS: usize = 8;
    /// Default total heap ceiling across pooled sessions (16 MiB native, 3 MiB browser `wasm32`).
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub const DEFAULT_MAX_BYTES: usize = 3 << 20;
    /// Default total heap ceiling across pooled sessions (16 MiB native, 3 MiB browser `wasm32`).
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub const DEFAULT_MAX_BYTES: usize = 16 << 20;

    /// Creates a pool bounded to at least 1 session (`max_sessions.max(1)`) and `max_bytes`.
    /// When a single active MRU session exceeds `max_bytes`, all older sessions are evicted while
    /// keeping that active session usable; call [`clear`](Self::clear) or
    /// [`evict_oldest`](Self::evict_oldest) to drop it explicitly.
    pub fn new(max_sessions: usize, max_bytes: usize) -> Self {
        Self { entries: VecDeque::new(), max_sessions: max_sessions.max(1), max_bytes }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Allocated slot capacity of the internal LRU vector (for wrapper overhead accounting).
    pub fn capacity(&self) -> usize {
        self.entries.capacity()
    }

    pub fn max_sessions(&self) -> usize {
        self.max_sessions
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Aggregate heap bytes across all sessions currently held in the pool.
    pub fn total_bytes(&self) -> usize {
        self.entries.iter().map(|(_, s)| s.memory_bytes()).sum()
    }

    /// Whether `key` is currently present in the pool, without changing LRU order.
    pub fn contains(&self, key: &K) -> bool {
        self.entries.iter().any(|(k, _)| k == key)
    }

    /// Least-recently-used key currently in the pool, without changing LRU order.
    pub fn oldest_key(&self) -> Option<&K> {
        self.entries.front().map(|(k, _)| k)
    }

    /// Keys currently held in the pool, ordered from least-recently-used to most-recently-used.
    pub fn keys(&self) -> impl ExactSizeIterator<Item = &K> + DoubleEndedIterator {
        self.entries.iter().map(|(k, _)| k)
    }

    /// Shared iterator over pooled entries from least-recently-used to most-recently-used, without
    /// changing LRU order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&K, &SyntaxSession)> + DoubleEndedIterator {
        self.entries.iter().map(|(k, s)| (k, s))
    }

    /// Mutable iterator over pooled entries from least-recently-used to most-recently-used,
    /// without changing LRU order or enforcing budgets (useful for periodic scratch shrinking and
    /// compaction without cloning keys).
    pub fn iter_mut(&mut self) -> impl ExactSizeIterator<Item = (&K, &mut SyntaxSession)> + DoubleEndedIterator {
        self.entries.iter_mut().map(|(k, s)| (&*k, s))
    }

    /// Read-only lookup for `key` without promoting it to most-recently-used.
    pub fn peek(&self, key: &K) -> Option<&SyntaxSession> {
        self.entries.iter().find_map(|(k, s)| (k == key).then_some(s))
    }

    /// Mutable lookup for `key` without promoting it to most-recently-used or enforcing budgets.
    /// Call [`drain_evicted`](Self::drain_evicted) or [`enforce_budget`](Self::enforce_budget)
    /// afterward if the mutation can grow session memory.
    pub fn peek_mut(&mut self, key: &K) -> Option<&mut SyntaxSession> {
        self.entries.iter_mut().find_map(|(k, s)| (k == key).then_some(s))
    }

    /// Inserts or replaces the session for `key`, marks it most-recently-used, freezes settled
    /// non-MRU sessions into compact storage, evicts older sessions over budget, and returns a
    /// mutable borrow of the active session.
    pub fn open(&mut self, key: K, lang: Option<&str>, src: &str) -> &mut SyntaxSession {
        self.open_with_config(key, lang, src, SessionConfig::default())
    }

    /// Like [`open`](Self::open) with explicit [`SessionConfig`].
    pub fn open_with_config(
        &mut self,
        key: K,
        lang: Option<&str>,
        src: &str,
        config: SessionConfig,
    ) -> &mut SyntaxSession {
        if let Some(back) = self.promote_to_back(&key) {
            // Freeze settled non-MRU sessions before resetting `key` so demoted live `Wasm`
            // arenas (and browser `WebAssembly.Instance`s on `wasm32`) compact before allocation.
            self.freeze_settled_prefix(back);
            let session = &mut self.entries[back].1;
            session.set_config(config);
            session.reset_with_lang(lang, src);
        } else {
            // Freeze settled older sessions before opening a new one so their live `Wasm`
            // linear-memory arenas (and isolated `WebAssembly.Instance`s on browser `wasm32`)
            // drop immediately into compact storage instead of waiting for `trim_unused`.
            let len = self.entries.len();
            self.freeze_settled_prefix(len);
            let session = SyntaxSession::with_config(lang, src, config);
            self.evict_lru_with(Some(session.memory_bytes()), false, |_, _| {});
            self.entries.push_back((key, session));
        }
        self.enforce_budget();
        let last = self.entries.len() - 1;
        &mut self.entries[last].1
    }

    /// Checks out and removes the live session for `key` so a caller can step or edit it outside a
    /// lock without inserting a placeholder session. Preserves the relative LRU order of remaining
    /// entries. The returned [`SyntaxSession`] retains its own `procwatch::Lease`, so dropping it
    /// without calling [`put_session`](Self::put_session) releases `rune.kit.syntax` accurately
    /// with no underflow.
    pub fn take_session(&mut self, key: &K) -> Option<SyntaxSession> {
        self.remove(key)
    }

    /// Installs an owned [`SyntaxSession`] (built or stepped outside a lock) under `key` as the
    /// most-recently-used entry, transferring any replaced or evicted `(key, session)` pairs into
    /// `evicted` so heavy sessions can be dropped outside any mutex or off the UI thread.
    ///
    /// Any prior entry for `key` is appended to `evicted` first, followed by older entries evicted
    /// in LRU-to-MRU order before pushing `session` (including a lone oversized resident entry) so
    /// the backing vector does not grow past `max_sessions`. Callers syncing sidecar metadata
    /// keyed by `K` should remove every key in `evicted[before..]` before inserting metadata for
    /// `key`.
    ///
    /// When `session` itself becomes the lone entry and exceeds `max_bytes`, it is compacted via
    /// [`SyntaxSession::compact_if_bloated`] and kept usable as the active MRU entry (matching
    /// [`open`](Self::open) and [`enforce_budget`](Self::enforce_budget)). Call
    /// [`evict_over_budget_into`](Self::evict_over_budget_into) afterward for a strict hard cap
    /// that also transfers a lone oversized session into `evicted`.
    ///
    /// Returns how many entries were appended to `evicted`.
    pub fn put_session(&mut self, key: K, session: SyntaxSession, evicted: &mut Vec<(K, SyntaxSession)>) -> usize {
        let before = evicted.len();
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == key)
            && let Some(prev) = self.entries.remove(pos)
        {
            evicted.push(prev);
        }
        let incoming = session.memory_bytes();
        self.evict_lru_with(Some(incoming), false, |k, s| evicted.push((k, s)));
        self.entries.push_back((key, session));
        self.evict_lru_with(None, false, |k, s| evicted.push((k, s)));
        evicted.len() - before
    }

    /// Looks up `key`, promoting it to most-recently-used and enforcing entry/byte budgets so
    /// earlier growth on other sessions is reclaimed immediately. Prefer
    /// [`with_session`](Self::with_session) or [`with_session_into`](Self::with_session_into) to
    /// enforce budgets immediately after mutating the borrowed session.
    pub fn get_mut(&mut self, key: &K) -> Option<&mut SyntaxSession> {
        self.promote_to_back(key)?;
        self.enforce_budget();
        let last = self.entries.len() - 1;
        Some(&mut self.entries[last].1)
    }

    /// Promotes `key` to most-recently-used, invokes `f` on its session, and enforces the pool's
    /// entry and byte budgets immediately afterward (catching linear-memory growth from edits or
    /// stepping).
    pub fn with_session<R>(&mut self, key: &K, f: impl FnOnce(&mut SyntaxSession) -> R) -> Option<R> {
        let back = self.promote_to_back(key)?;
        let out = f(&mut self.entries[back].1);
        self.enforce_budget();
        Some(out)
    }

    /// Like [`with_session`](Self::with_session), but appends any evicted `(key, session)` pairs
    /// in LRU-to-MRU order into `evicted` instead of dropping them inline.
    pub fn with_session_into<R>(
        &mut self,
        key: &K,
        evicted: &mut Vec<(K, SyntaxSession)>,
        f: impl FnOnce(&mut SyntaxSession) -> R,
    ) -> Option<R> {
        let back = self.promote_to_back(key)?;
        let out = f(&mut self.entries[back].1);
        self.drain_evicted(evicted);
        Some(out)
    }

    /// Removes and returns the session for `key` so the caller can reuse it or drop it outside a
    /// lock. Preserves the relative LRU order of remaining entries.
    pub fn remove(&mut self, key: &K) -> Option<SyntaxSession> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        self.entries.remove(pos).map(|(_, s)| s)
    }

    /// Removes every entry whose key satisfies `pred`, appending the removed `(key, session)`
    /// pairs in LRU-to-MRU order into `evicted` without dropping sessions inline. Preserves the
    /// relative LRU order of retained entries and returns how many entries were removed.
    pub fn remove_matching_into(
        &mut self,
        mut pred: impl FnMut(&K) -> bool,
        evicted: &mut Vec<(K, SyntaxSession)>,
    ) -> usize {
        let before = evicted.len();
        let mut i = 0;
        while i < self.entries.len() {
            if pred(&self.entries[i].0) {
                if let Some(entry) = self.entries.remove(i) {
                    evicted.push(entry);
                }
            } else {
                i += 1;
            }
        }
        evicted.len() - before
    }

    /// Evicts least-recently-used entries until entry and byte budgets are met, compacting a lone
    /// remaining bloated entry if it still exceeds `max_bytes` (keeping that active MRU entry
    /// alive). Use [`evict_over_budget`](Self::evict_over_budget) for a hard cap that also drops
    /// a single oversized session. Returns how many sessions were dropped.
    pub fn enforce_budget(&mut self) -> usize {
        self.evict_lru_with(None, false, |_, _| {})
    }

    /// Like [`enforce_budget`](Self::enforce_budget), but appends evicted `(key, session)` pairs
    /// in LRU-to-MRU order into `evicted` instead of dropping them inline.
    pub fn drain_evicted(&mut self, evicted: &mut Vec<(K, SyntaxSession)>) -> usize {
        self.evict_lru_with(None, false, |k, s| evicted.push((k, s)))
    }

    /// Like [`enforce_budget`](Self::enforce_budget), but also drops the final remaining session
    /// when it still exceeds `max_bytes` after compaction.
    pub fn evict_over_budget(&mut self) -> usize {
        self.evict_lru_with(None, true, |_, _| {})
    }

    /// Like [`evict_over_budget`](Self::evict_over_budget), but appends evicted `(key, session)`
    /// pairs (including a lone oversized session after compaction) in LRU-to-MRU order into
    /// `evicted` instead of dropping them inline.
    pub fn evict_over_budget_into(&mut self, evicted: &mut Vec<(K, SyntaxSession)>) -> usize {
        self.evict_lru_with(None, true, |k, s| evicted.push((k, s)))
    }

    /// Drops the single least-recently-used session, returning its key if any.
    pub fn evict_oldest(&mut self) -> Option<K> {
        self.pop_oldest().map(|(k, _)| k)
    }

    /// Removes and returns the single least-recently-used `(key, session)` pair without dropping
    /// the session inline.
    pub fn pop_oldest(&mut self) -> Option<(K, SyntaxSession)> {
        self.entries.pop_front()
    }

    /// Drops every pooled session and shrinks the backing vector.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
    }

    /// Moves every pooled `(key, session)` pair in LRU-to-MRU order into `evicted`, shrinks the
    /// backing vector to zero capacity, and returns how many sessions were removed.
    pub fn clear_into(&mut self, evicted: &mut Vec<(K, SyntaxSession)>) -> usize {
        let count = self.entries.len();
        evicted.extend(self.entries.drain(..));
        self.entries.shrink_to_fit();
        count
    }

    /// Soft-trims every pooled session's temporary token-decoding scratch buffer, freezes settled
    /// non-MRU sessions into compact read-only storage (keeping the MRU session warm for live
    /// editing), compacts any remaining bloated linear memory via
    /// [`SyntaxSession::compact_if_bloated`], and releases excess backing-vector capacity with
    /// hysteresis.
    pub fn trim_unused(&mut self) {
        let last = self.entries.len().saturating_sub(1);
        for (idx, (_, session)) in self.entries.iter_mut().enumerate() {
            if idx < last {
                if !session.freeze_if_ready() {
                    session.shrink_scratch();
                    session.compact_if_bloated();
                }
            } else {
                // Keep the active MRU session warm during soft trim so the next keystroke in an
                // editable buffer never pays a synchronous full re-lex.
                session.shrink_scratch();
                session.compact_if_bloated();
            }
        }
        self.compact_capacity();
    }

    /// Releases excess backing-vector capacity with hysteresis to avoid reallocation churn.
    ///
    /// When empty, releases the allocation completely (`capacity() == 0`). When non-empty, shrinks
    /// to `min(len * 2, max_sessions)` once capacity exceeds that target by more than 4 slots.
    pub fn compact_capacity(&mut self) {
        let len = self.entries.len();
        if len == 0 {
            if self.entries.capacity() > 0 {
                self.entries.shrink_to_fit();
            }
        } else {
            let target = len.saturating_mul(2).min(self.max_sessions);
            if self.entries.capacity() > target.saturating_add(4) {
                self.entries.shrink_to(target);
            }
        }
    }

    fn freeze_settled_prefix(&mut self, count: usize) {
        for (_, existing) in self.entries.iter_mut().take(count) {
            let _ = existing.freeze_if_ready();
        }
    }

    fn promote_to_back(&mut self, key: &K) -> Option<usize> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let back = self.entries.len() - 1;
        if pos != back
            && let Some(entry) = self.entries.remove(pos)
        {
            self.entries.push_back(entry);
        }
        Some(back)
    }

    /// Single internal budget-enforcement algorithm shared by insert, access, and sweep methods.
    ///
    /// When `incoming_bytes` is `Some(bytes)`, reserves room for one about-to-be-pushed MRU entry
    /// so `self.entries` does not grow past `max_sessions` and any excess entries (including a
    /// lone oversized resident entry) are evicted before insertion.
    fn evict_lru_with(
        &mut self,
        incoming_bytes: Option<usize>,
        drop_lone_oversized: bool,
        mut on_evict: impl FnMut(K, SyntaxSession),
    ) -> usize {
        let mut bytes = self.total_bytes();
        let (max_len, min_keep, extra) = match incoming_bytes {
            Some(inc) => (self.max_sessions.saturating_sub(1), 0usize, inc),
            None => (self.max_sessions, 1usize, 0usize),
        };
        let mut evict_n = 0usize;
        while let Some((_, session)) = self.entries.get(evict_n) {
            let remaining = self.entries.len() - evict_n;
            if remaining <= max_len && (remaining <= min_keep || bytes.saturating_add(extra) <= self.max_bytes) {
                break;
            }
            bytes = bytes.saturating_sub(session.memory_bytes());
            evict_n += 1;
        }
        if evict_n > 0 {
            for (key, session) in self.entries.drain(..evict_n) {
                on_evict(key, session);
            }
        }
        let mut evicted = evict_n;
        if incoming_bytes.is_none() && self.entries.len() == 1 && bytes > self.max_bytes {
            if self.entries[0].1.compact_if_bloated() {
                bytes = self.entries[0].1.memory_bytes();
            }
            if drop_lone_oversized
                && bytes > self.max_bytes
                && let Some((key, session)) = self.entries.pop_back()
            {
                on_evict(key, session);
                evicted += 1;
            }
        }
        if evicted > 0 && incoming_bytes.is_none() {
            self.compact_capacity();
        }
        evicted
    }
}

impl<K: Eq> Default for SyntaxSessionPool<K> {
    fn default() -> Self {
        Self::new(Self::DEFAULT_MAX_SESSIONS, Self::DEFAULT_MAX_BYTES)
    }
}

#[cfg(test)]
mod freeze_tests {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[test]
    fn open_freezes_settled_non_mru_while_preserving_highlights_and_edit_rehydration() {
        use super::super::{SyntaxSession, SyntaxSessionPool};

        let mut src_a = String::new();
        let mut src_b = String::new();
        let mut src_c = String::new();
        for i in 0..32 {
            src_a.push_str(&format!("fn alpha_{i}(x: usize) -> usize {{ x + {i} }}\n"));
            src_b.push_str(&format!("fn beta_{i}(x: usize) -> usize {{ x * {i} }}\n"));
            src_c.push_str(&format!("fn gamma_{i}(x: usize) -> usize {{ x ^ {i} }}\n"));
        }

        let mut pool = SyntaxSessionPool::new(4, 16 << 20);
        let a = pool.open("a.rs", Some("rust"), &src_a);
        a.flush();
        let want_a0 = a.line_highlights(0).unwrap();
        let live_a_bytes = a.memory_bytes();
        assert!(!a.is_compact(), "active MRU session stays live");

        // Opening a new session freezes settled non-MRU `a.rs` and keeps `b.rs` live.
        let b = pool.open("b.rs", Some("rust"), &src_b);
        assert!(!b.is_compact() && b.is_pending());
        let frozen_a = pool.peek(&"a.rs").unwrap();
        let compact_a_bytes = frozen_a.memory_bytes();
        assert!(frozen_a.is_compact(), "open must freeze settled non-MRU session");
        assert!(compact_a_bytes * 5 < live_a_bytes);
        assert_eq!(frozen_a.leased_bytes(), compact_a_bytes);

        // Opening `c.rs` while `b.rs` is still pending leaves unsettled `b.rs` untouched.
        pool.open("c.rs", Some("rust"), &src_c).flush();
        let pending_b = pool.peek(&"b.rs").unwrap();
        assert!(!pending_b.is_compact() && pending_b.is_pending());
        assert!(!pool.peek(&"c.rs").unwrap().is_compact(), "flushed MRU session stays live");

        // Re-opening an existing non-MRU key freezes the demoted settled MRU session `c.rs`.
        pool.open("b.rs", Some("rust"), &src_b).flush();
        assert!(pool.peek(&"c.rs").unwrap().is_compact(), "re-opening must freeze demoted settled MRU");
        assert!(!pool.peek(&"b.rs").unwrap().is_compact());

        // Reading a frozen session via `line_highlights_into` returns identical highlights without re-hydrating.
        let mut buf = Vec::new();
        let status = pool.peek_mut(&"a.rs").unwrap().line_highlights_into(0, &mut buf).unwrap();
        assert_eq!(status, want_a0.status);
        assert_eq!(buf, want_a0.highlights);
        assert!(pool.peek(&"a.rs").unwrap().is_compact());

        // Editing a frozen session transparently re-hydrates with identical tokens while leaving
        // active `b.rs` warm across `with_session` until `trim_unused`.
        let edited_a0 = pool
            .with_session(&"a.rs", |s| {
                s.apply_byte_edit(0..2, "pub fn").unwrap();
                s.flush();
                s.line_highlights(0).unwrap()
            })
            .unwrap();
        assert!(!pool.peek(&"a.rs").unwrap().is_compact());
        assert!(!pool.peek(&"b.rs").unwrap().is_compact());
        let mut fresh = SyntaxSession::new(Some("rust"), &src_a.replacen("fn", "pub fn", 1));
        fresh.flush();
        assert_eq!(edited_a0.highlights, fresh.line_highlights(0).unwrap().highlights);

        // Compaction before budget check retains settled `a.rs` under a tight byte budget.
        let live_b_unflushed = SyntaxSession::new(Some("rust"), &src_b).memory_bytes();
        let mut tight = SyntaxSessionPool::new(4, (live_a_bytes / 2) + live_b_unflushed);
        tight.open("a.rs", Some("rust"), &src_a).flush();
        let _ = tight.open("b.rs", Some("rust"), &src_b);
        assert_eq!(tight.len(), 2);
        assert!(tight.peek(&"a.rs").unwrap().is_compact());
        assert!(!tight.peek(&"b.rs").unwrap().is_compact());
    }
}
