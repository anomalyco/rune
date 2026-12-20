//! Native age expiry for proven-cold [`MemoCache`](super::MemoCache) entries.
//!
//! The commit grace window (`COLD_GRACE_COMMITS`) counts `keep_epoch`s, and a loop-only frame
//! (a spinner, a streaming caret) builds no view, so it never advances the epoch. During long
//! sustained drawing a cold tab's memos could then stay cached until the window finally rests.
//! This module bounds them by clock age instead:
//!
//! - `keep_since` stamps `Entry::cold_at_s` with one sampled `RuntimeCore::now_clock()` on an
//!   entry's **first** live -> cold transition and never restamps it while it stays cold.
//! - Every live, revive (`touch_and_revive`: memo hits, nested and partial/retained revival) and
//!   insert path clears the stamp back to `NaN`. `0.0` is a real reading (the clock starts at
//!   `0.0`), so "unset" is `NaN`, never `0.0`.
//! - The existing periodic native `RestEffect::TrimUnused` sweep (no new wake or timer) drops
//!   proven-cold entries aged `>= COLD_MAX_AGE_SECS`, then every cold parent that nests a
//!   dropped entry, to a fixed point. It never drops a live entry or anything a live entry
//!   reaches through `nested`.
//!
//! `wasm32` has no `TrimUnused` sweep, so there the stamp field doesn't exist and the helpers
//! are no-ops.

/// Seconds a proven-cold memo entry stays cached before the `TrimUnused` sweep drops it.
/// Desktop keeps recently visited tabs warm for 120 s across active 30 s sweeps; `wasm32` and
/// mobile (`ios`, `android`) keep the tighter 15 s ceiling.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub const COLD_MAX_AGE_SECS: f64 = 120.0;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
#[doc(hidden)] pub const COLD_MAX_AGE_SECS: f64 = 15.0;

/// The unset stamp of a live (or never-stamped) entry.
#[doc(hidden)] pub const UNSET: f64 = f64::NAN;

/// Clears `e`'s cold stamp on a live, revive or insert path without allocating `EntryCold`.
#[inline]
#[doc(hidden)] pub fn clear(e: &mut super::Entry) {
    if let Some(c) = e.cold.get_mut_if_some() {
        c.cold_at_s = UNSET;
    }
}

/// Stamps `e` on its first live -> cold transition. A non-finite reading leaves it unstamped,
/// so the entry never age-expires (caps, the commit grace window and rest still bound it).
#[inline]
#[doc(hidden)] pub fn stamp(e: &mut super::Entry, now_s: f64) {
    if now_s.is_finite() {
        e.cold.cold_at_s = now_s;
    } else if let Some(c) = e.cold.get_mut_if_some() {
        c.cold_at_s = UNSET;
    }
}

/// Whether a stamp taken at `cold_at_s` is at least `max_age_s` old at `now_s`. Unset stamps,
/// non-finite readings and a clock that reads earlier than the stamp are never aged.
#[inline]
#[doc(hidden)] pub fn aged(cold_at_s: f64, now_s: f64, max_age_s: f64) -> bool {
    if !now_s.is_finite() || !cold_at_s.is_finite() {
        return false;
    }
    let elapsed = now_s - cold_at_s;
    elapsed.is_finite() && elapsed >= max_age_s
}

/// Unused by the last applied commit and already moved to the cold grace window.
#[inline]
fn proven_cold(e: &super::Entry, live_since: u64) -> bool {
    e.cold.cold_since != 0 && e.pass < live_since
}

impl super::MemoCache {
    /// Seconds an unmounted cold memo or parked virtual table stays cached before age expiry drops
    /// it (120 s on desktop; 15 s on `wasm32`, `ios`, and `android`).
    #[doc(hidden)] pub const COLD_MAX_AGE_SECS: f64 = self::COLD_MAX_AGE_SECS;

    /// Whether a clock stamp `stamped_s` is at least `max_age_s` old at `now_s`.
    #[inline]
    #[doc(hidden)] pub fn cold_aged(stamped_s: f64, now_s: f64, max_age_s: f64) -> bool {
        aged(stamped_s, now_s, max_age_s)
    }

    /// Drops proven-cold entries whose stamp is at least `max_age_s` old at `now_s`, then every
    /// proven-cold parent whose `nested` references a dropped entry, to a fixed point. Never
    /// drops a live entry or one a live entry reaches through `nested`. Resyncs the gauges when
    /// anything went. Returns how many went.
    #[doc(hidden)] pub fn expire_aged_cold(&mut self, now_s: f64, max_age_s: f64) -> usize {
        let since = self.last_since;
        if !now_s.is_finite()
            || since == 0
            || (self.entries.is_empty() && self.digest_entries.is_empty())
        {
            return 0;
        }
        let has_aged = self
            .entries
            .values()
            .chain(self.digest_entries.values())
            .any(|e| proven_cold(e, since) && aged(e.cold.cold_at_s, now_s, max_age_s));
        if !has_aged {
            return 0;
        }
        let evict_keys = self.collect_expired_cold_keys(since, now_s, max_age_s);
        let mut removed = 0;
        for id in evict_keys {
            if self.remove_entry(&id).is_some() {
                removed += 1;
            }
        }
        if removed == 0 {
            return 0;
        }
        self.sync_gauges();
        removed
    }

    /// Collects the owned keys of all non-live proven-cold entries that are aged or transitively
    /// nest an evicted entry, borrowing `&EntryKey` until the final evicted set is materialized.
    fn collect_expired_cold_keys(
        &self,
        since: u64,
        now_s: f64,
        max_age_s: f64,
    ) -> Vec<super::EntryKey> {
        let live = self.live_reachable(since);
        let mut candidates: Vec<&super::Entry> = Vec::new();
        let mut evicted: Vec<bool> = Vec::new();
        let mut queue: Vec<u32> = Vec::new();
        let mut has_non_aged_nested = false;
        for e in self.entries.values().chain(self.digest_entries.values()) {
            if !proven_cold(e, since) || live.contains(&e.id) {
                continue;
            }
            let is_aged = aged(e.cold.cold_at_s, now_s, max_age_s);
            let idx = u32::try_from(candidates.len())
                .expect("cold memo candidate count fits in u32");
            candidates.push(e);
            evicted.push(is_aged);
            if is_aged {
                queue.push(idx);
            } else if e.cold.get().is_some_and(|c| !c.nested.is_empty()) {
                has_non_aged_nested = true;
            }
        }
        drop(live);
        let count = candidates.len();
        if queue.is_empty() {
            return Vec::new();
        }
        if queue.len() == count {
            return candidates.into_iter().map(|e| e.id.clone()).collect();
        }
        if has_non_aged_nested {
            // A cold parent's `Built` and reads cover the dropped child; drop the parent too, so a
            // later hit can't revive a parent whose nested memo is gone. Only non-live proven-cold
            // candidates enter this graph: a live root (or anything it reaches) stops the walk.
            cascade_cold_parents(&candidates, &mut evicted, &mut queue);
        }
        queue
            .into_iter()
            .map(|idx| candidates[idx as usize].id.clone())
            .collect()
    }

    /// Every memo id a live entry reaches through `nested`, transitively. Live entries
    /// themselves fail `proven_cold`, so only their nested closure needs recording.
    fn live_reachable(&self, since: u64) -> rune_core::HashSet<&super::EntryKey> {
        let mut reached: rune_core::HashSet<&super::EntryKey> = rune_core::HashSet::default();
        let mut stack: Vec<&super::EntryKey> = Vec::new();
        for e in self
            .entries
            .values()
            .chain(self.digest_entries.values())
            .filter(|e| !proven_cold(e, since))
        {
            if let Some(c) = e.cold.get() {
                stack.extend(&c.nested);
            }
        }
        while let Some(id) = stack.pop() {
            let entry = match id {
                super::EntryKey::Named(name) => self.entries.get(name),
                super::EntryKey::Digest(dk) => self.digest_entries.get(dk),
            };
            if let Some(e) = entry
                && reached.insert(id)
                && let Some(c) = e.cold.get()
            {
                stack.extend(&c.nested);
            }
        }
        reached
    }

    /// Seeds `seen` with every shared `Rc` address already accounted inside this `MemoCache`'s
    /// entries (`entries` and `digest_entries`, both live and cold) — keys, `Handlers`,
    /// `HandlersRare`, captured handler closures, `VisualCold` / `VisualRare` / `VisualRareExtra`, `TextSpec`
    /// (including `TextCold` / `TextRare` / `TextExtra` / `copy_prefix`), `ElCold::focus`, and
    /// `ElCold::a11y.more`.
    ///
    /// Used by `TreeState::retained_bytes` and `ParkedSubtrees` snapshots so `Rc` boxes shared
    /// with any cached `memo(...)` / `region(...)` / digest `cached(...)` entry are never
    /// double-counted across `rune.runtime.nodes`, `rune.runtime.memo.live`, and
    /// `rune.runtime.memo.cold`, while `Rc`s shared solely with non-memo owners (such as
    /// `FrozenMap`, `ParkedKey::List`, or sibling clones) remain accurately counted once.
    #[doc(hidden)] pub fn seed_owned_rc_addrs(&self, seen: &mut rune_core::HashSet<usize>) {
        for e in self.entries.values().chain(self.digest_entries.values()) {
            seed_entry_rc_addrs(e, seen);
        }
    }

    /// Seeds `seen` with every shared `Rc` address already accounted inside the `MemoCache`
    /// entries whose `Built::id` is in `built_ids` (`entries` and `digest_entries`, live and
    /// cold).
    ///
    /// Unmatched entries are skipped without traversing their `El` trees, keeping parked-subtree
    /// byte accounting strictly conservative for unrelated memos while stopping early once every
    /// requested unique `Built::id` has been visited.
    #[doc(hidden)] pub fn seed_built_rc_addrs(
        &self,
        built_ids: &rune_core::HashSet<u64>,
        seen: &mut rune_core::HashSet<usize>,
    ) {
        let mut remaining = built_ids.len();
        if remaining == 0 || self.is_empty() {
            return;
        }
        for e in self.entries.values().chain(self.digest_entries.values()) {
            if built_ids.contains(&e.built.id) {
                seed_entry_rc_addrs(e, seen);
                remaining -= 1;
                if remaining == 0 {
                    break;
                }
            }
        }
    }
}

/// Expands `queue` and `evicted` upward across non-aged `candidates` whose `nested` references an
/// evicted candidate, using a flat CSR reverse-adjacency graph for `O(C + |nested|)` traversal.
fn cascade_cold_parents(
    candidates: &[&super::Entry],
    evicted: &mut [bool],
    queue: &mut Vec<u32>,
) {
    let count = candidates.len();
    let mut index: rune_core::HashMap<&super::EntryKey, u32> =
        rune_core::HashMap::with_capacity_and_hasher(count, Default::default());
    for (idx, e) in candidates.iter().enumerate() {
        let idx_u32 = u32::try_from(idx).expect("cold memo candidate index fits in u32");
        index.insert(&e.id, idx_u32);
    }
    let mut rev_offs = vec![0u32; count + 1];
    for (parent_idx, parent) in candidates.iter().enumerate() {
        if evicted[parent_idx] {
            continue;
        }
        let Some(c) = parent.cold.get() else {
            continue;
        };
        for nid in &c.nested {
            if let Some(&child_idx) = index.get(nid) {
                let slot = &mut rev_offs[child_idx as usize + 1];
                *slot = slot.checked_add(1).expect("reverse nested edge count fits in u32");
            }
        }
    }
    let mut total = 0u32;
    for off in &mut rev_offs {
        total = total.checked_add(*off).expect("reverse nested edge count fits in u32");
        *off = total;
    }
    if total == 0 {
        return;
    }
    let mut cursor = rev_offs[..count].to_vec();
    let mut rev_parents = vec![0u32; total as usize];
    for (parent_idx, parent) in candidates.iter().enumerate() {
        if evicted[parent_idx] {
            continue;
        }
        let Some(c) = parent.cold.get() else {
            continue;
        };
        let parent_u32 =
            u32::try_from(parent_idx).expect("cold memo candidate index fits in u32");
        for nid in &c.nested {
            if let Some(&child_idx) = index.get(nid) {
                let pos = &mut cursor[child_idx as usize];
                rev_parents[*pos as usize] = parent_u32;
                *pos += 1;
            }
        }
    }
    drop(index);
    drop(cursor);
    let mut head = 0;
    while head < queue.len() {
        let child = queue[head] as usize;
        head += 1;
        let start = rev_offs[child] as usize;
        let end = rev_offs[child + 1] as usize;
        for &parent in &rev_parents[start..end] {
            let slot = &mut evicted[parent as usize];
            if !*slot {
                *slot = true;
                queue.push(parent);
            }
        }
    }
}

fn seed_entry_rc_addrs(e: &super::Entry, seen: &mut rune_core::HashSet<usize>) {
    fn visit_el(el: &crate::El, seen: &mut rune_core::HashSet<usize>) {
        if let Some(k) = el.key.shared_str() {
            seen.insert(std::ptr::from_ref(k).cast::<u8>().addr());
        }
        if let Some(h) = el.handlers.get() {
            h.seed_rc_addrs(seen);
        }
        if let Some(ex) = el.vis.cold.extra_get()
            && seen.insert(std::ptr::from_ref(ex).addr())
            && let Some(vc) = ex.cold.get()
            && seen.insert(std::ptr::from_ref(vc).addr())
            && let Some(vr) = vc.rare.get()
            && seen.insert(std::ptr::from_ref(vr).addr())
            && let Some(vre) = vr.extra.get()
        {
            seen.insert(std::ptr::from_ref(vre).addr());
        }
        if let Some(spec) = el.text.as_deref()
            && seen.insert(std::ptr::from_ref(spec).addr())
        {
            let _ = spec.retained_bytes(seen);
        }
        if let Some(c) = el.cold.get() {
            if let Some(f) = c.focus.get() {
                seen.insert(std::ptr::from_ref(f).addr());
            }
            if let Some(m) = c.a11y.more.as_ref() {
                seen.insert(m.rc_addr());
            }
        }
        if let Some(shared) = el.memo_children()
            && seen.insert(std::ptr::from_ref(shared.as_ref()).addr())
        {
            for child in &shared.children {
                visit_el(child, seen);
            }
        }
        for child in &el.children {
            visit_el(child, seen);
        }
    }

    if let Some(k) = e.key.as_ref() {
        seen.insert(std::ptr::from_ref(k.as_ref()).cast::<u8>().addr());
    }
    visit_el(&e.built.root, seen);
    if seen.insert(std::ptr::from_ref(e.built.children.as_ref()).addr()) {
        for child in &e.built.children.children {
            visit_el(child, seen);
        }
    }
}
