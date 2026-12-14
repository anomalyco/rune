//! Native age expiry for proven-cold [`MemoCache`](super::MemoCache) entries.
//!
//! The commit grace window (`COLD_GRACE_COMMITS`) counts `keep_epoch`s, and a loop-only frame
//! (a spinner, a streaming caret) builds no view, so it never advances the epoch. During long
//! sustained drawing a cold tab's memos could then stay cached until the window finally rests.
//! This module bounds them by clock age instead:
//!
//! - `keep_since` stamps `Entry::cold_at_s` with one sampled `RuntimeCore::now_clock()` on an
//!   entry's **first** live -> cold transition and never restamps it while it stays cold.
//! - Every live, revive (`revive_entry`: memo hits, nested and partial/retained revival) and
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
pub(crate) const COLD_MAX_AGE_SECS: f64 = 120.0;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(crate) const COLD_MAX_AGE_SECS: f64 = 15.0;

/// The unset stamp of a live (or never-stamped) entry.
pub(super) const UNSET: f64 = f64::NAN;

/// Clears `e`'s cold stamp on a live, revive or insert path.
#[inline]
pub(super) fn clear(e: &mut super::Entry) {
    e.cold_at_s = UNSET;
}

/// Stamps `e` on its first live -> cold transition. A non-finite reading leaves it unstamped,
/// so the entry never age-expires (caps, the commit grace window and rest still bound it).
#[inline]
pub(super) fn stamp(e: &mut super::Entry, now_s: f64) {
    e.cold_at_s = if now_s.is_finite() { now_s } else { UNSET };
}

/// Whether a stamp taken at `cold_at_s` is at least `max_age_s` old at `now_s`. Unset stamps,
/// non-finite readings and a clock that reads earlier than the stamp are never aged.
#[inline]
pub(super) fn aged(cold_at_s: f64, now_s: f64, max_age_s: f64) -> bool {
    if !now_s.is_finite() || !cold_at_s.is_finite() {
        return false;
    }
    let elapsed = now_s - cold_at_s;
    elapsed.is_finite() && elapsed >= max_age_s
}

/// Unused by the last applied commit and already moved to the cold grace window.
#[inline]
fn proven_cold(e: &super::Entry, live_since: u64) -> bool {
    e.cold_since != 0 && e.pass < live_since
}

impl super::MemoCache {
    /// Seconds an unmounted cold memo or parked virtual table stays cached before age expiry drops
    /// it (120 s on desktop; 15 s on `wasm32`, `ios`, and `android`).
    pub(crate) const COLD_MAX_AGE_SECS: f64 = self::COLD_MAX_AGE_SECS;

    /// Whether a clock stamp `stamped_s` is at least `max_age_s` old at `now_s`.
    #[inline]
    pub(crate) fn cold_aged(stamped_s: f64, now_s: f64, max_age_s: f64) -> bool {
        aged(stamped_s, now_s, max_age_s)
    }

    /// Drops proven-cold entries whose stamp is at least `max_age_s` old at `now_s`, then every
    /// proven-cold parent whose `nested` references a dropped entry, to a fixed point. Never
    /// drops a live entry or one a live entry reaches through `nested`. Prunes orphaned
    /// `flattened` spans and resyncs the gauges when anything went. Returns how many went.
    pub(super) fn expire_aged_cold(&mut self, now_s: f64, max_age_s: f64) -> usize {
        self.parked.trim_unused(now_s, max_age_s);
        let since = self.last_since;
        if !now_s.is_finite()
            || since == 0
            || (self.entries.is_empty() && self.digest_entries.is_empty())
        {
            return 0;
        }
        let mut scratch = std::mem::take(&mut self.cold_evict_scratch);
        scratch.clear();
        scratch.extend(
            self.entries
                .values()
                .chain(self.digest_entries.values())
                .filter(|e| proven_cold(e, since) && aged(e.cold_at_s, now_s, max_age_s))
                .map(|e| super::ColdEvictItem {
                    cold_since: e.cold_since,
                    pass: e.pass,
                    depth: e.depth,
                    sort_len: e.id.sort_len(),
                    id: e.id.clone(),
                }),
        );
        if scratch.is_empty() {
            self.cold_evict_scratch = scratch;
            return 0;
        }
        let live = self.live_reachable(since);
        let mut dropped: crate::runtime::HashSet<super::EntryKey> =
            crate::runtime::HashSet::default();
        for item in scratch.drain(..) {
            if !live.contains(&item.id) && self.remove_entry(&item.id).is_some() {
                dropped.insert(item.id);
            }
        }
        // A cold parent's `Built` and reads cover the dropped child; drop the parent too, so a
        // later hit can't revive a parent whose nested memo is gone. Only cold parents cascade:
        // a live root (or anything it reaches) stops the walk.
        while !dropped.is_empty() {
            scratch.clear();
            scratch.extend(
                self.entries
                    .values()
                    .chain(self.digest_entries.values())
                    .filter(|e| {
                        proven_cold(e, since)
                            && !live.contains(&e.id)
                            && e.nested.iter().any(|nid| dropped.contains(nid))
                    })
                    .map(|e| super::ColdEvictItem {
                        cold_since: e.cold_since,
                        pass: e.pass,
                        depth: e.depth,
                        sort_len: e.id.sort_len(),
                        id: e.id.clone(),
                    }),
            );
            if scratch.is_empty() {
                break;
            }
            for item in scratch.drain(..) {
                if self.remove_entry(&item.id).is_some() {
                    dropped.insert(item.id);
                }
            }
        }
        scratch.clear();
        self.cold_evict_scratch = scratch;
        if dropped.is_empty() {
            return 0;
        }
        self.prune_flattened();
        self.sync_gauges();
        dropped.len()
    }

    /// Every memo id a live entry reaches through `nested`, transitively. Live entries
    /// themselves fail `proven_cold`, so only their nested closure needs recording.
    fn live_reachable(&self, since: u64) -> crate::runtime::HashSet<super::EntryKey> {
        let mut reached: crate::runtime::HashSet<super::EntryKey> =
            crate::runtime::HashSet::default();
        let mut stack: Vec<super::EntryKey> = Vec::new();
        for e in self
            .entries
            .values()
            .chain(self.digest_entries.values())
            .filter(|e| !proven_cold(e, since))
        {
            stack.extend_from_slice(&e.nested);
        }
        while let Some(id) = stack.pop() {
            let entry = match &id {
                super::EntryKey::Named(name) => self.entries.get(name),
                super::EntryKey::Digest(dk) => self.digest_entries.get(dk),
            };
            if let Some(e) = entry
                && reached.insert(id)
            {
                stack.extend_from_slice(&e.nested);
            }
        }
        reached
    }

    /// Seeds `seen` with every shared `Rc` address already accounted inside this `MemoCache`'s
    /// entries (`entries` and `digest_entries`, both live and cold) — keys, `Handlers`,
    /// `HandlersRare`, captured handler closures, `VisualCold` / `VisualRare`, `TextSpec`
    /// (including `TextCold` / `TextRare` / `copy_prefix`), and `ElCold::focus`.
    ///
    /// Used by `TreeState::retained_bytes` and `ParkedSubtrees` snapshots so `Rc` boxes shared
    /// with any cached `memo(...)` / `region(...)` / digest `cached(...)` entry are never
    /// double-counted across `rune.runtime.nodes`, `rune.runtime.memo.live`, and
    /// `rune.runtime.memo.cold`, while `Rc`s shared solely with non-memo owners (such as
    /// `FrozenMap`, `ParkedKey::List`, or sibling clones) remain accurately counted once.
    pub(crate) fn seed_owned_rc_addrs(&self, seen: &mut crate::runtime::HashSet<usize>) {
        fn visit_el(el: &crate::El, seen: &mut crate::runtime::HashSet<usize>) {
            if let Some(k) = el.key.shared_str() {
                seen.insert(std::ptr::from_ref(k).cast::<u8>().addr());
            }
            if let Some(h) = el.handlers.get()
                && seen.insert(std::ptr::from_ref(h).addr())
            {
                let _ = h.inline_closure_heap_bytes_dedup(seen);
                if let Some(r) = h.rare.get()
                    && seen.insert(std::ptr::from_ref(r).addr())
                {
                    let _ = r.closure_heap_bytes_dedup(seen);
                }
            }
            if let Some(ex) = el.vis.cold.extra_get()
                && seen.insert(std::ptr::from_ref(ex).addr())
                && let Some(vc) = ex.cold.get()
                && seen.insert(std::ptr::from_ref(vc).addr())
                && let Some(vr) = vc.rare.get()
            {
                seen.insert(std::ptr::from_ref(vr).addr());
            }
            if let Some(spec) = el.text.as_deref()
                && seen.insert(std::ptr::from_ref(spec).addr())
            {
                let _ = spec.retained_bytes(seen);
            }
            if let Some(c) = el.cold.get()
                && let Some(f) = c.focus.get()
            {
                seen.insert(std::ptr::from_ref(f).addr());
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

        for e in self.entries.values().chain(self.digest_entries.values()) {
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
    }
}
