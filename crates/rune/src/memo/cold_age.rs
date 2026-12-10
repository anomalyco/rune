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

/// Seconds a proven-cold memo entry stays cached before the native `TrimUnused` sweep drops it.
/// The sweep runs every 30 s of sustained drawing, so an entry can reach ~45 s before it goes.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const COLD_MAX_AGE_SECS: f64 = 15.0;

/// The unset stamp of a live (or never-stamped) entry.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const UNSET: f64 = f64::NAN;

/// Clears `e`'s cold stamp on a live, revive or insert path.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn clear(e: &mut super::Entry) {
    e.cold_at_s = UNSET;
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(super) fn clear(_: &mut super::Entry) {}

/// Stamps `e` on its first live -> cold transition. A non-finite reading leaves it unstamped,
/// so the entry never age-expires (caps, the commit grace window and rest still bound it).
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn stamp(e: &mut super::Entry, now_s: f64) {
    e.cold_at_s = if now_s.is_finite() { now_s } else { UNSET };
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(super) fn stamp(_: &mut super::Entry, _: f64) {}

/// Whether a stamp taken at `cold_at_s` is at least `max_age_s` old at `now_s`. Unset stamps,
/// non-finite readings and a clock that reads earlier than the stamp are never aged.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn aged(cold_at_s: f64, now_s: f64, max_age_s: f64) -> bool {
    if !now_s.is_finite() || !cold_at_s.is_finite() {
        return false;
    }
    let elapsed = now_s - cold_at_s;
    elapsed.is_finite() && elapsed >= max_age_s
}

/// Unused by the last applied commit and already moved to the cold grace window.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn proven_cold(e: &super::Entry, live_since: u64) -> bool {
    e.cold_since != 0 && e.pass < live_since
}

#[cfg(not(target_arch = "wasm32"))]
impl super::MemoCache {
    /// Drops proven-cold entries whose stamp is at least `max_age_s` old at `now_s`, then every
    /// proven-cold parent whose `nested` references a dropped entry, to a fixed point. Never
    /// drops a live entry or one a live entry reaches through `nested`. Prunes orphaned
    /// `flattened` spans and resyncs the gauges when anything went. Returns how many went.
    pub(super) fn expire_aged_cold(&mut self, now_s: f64, max_age_s: f64) -> usize {
        let since = self.last_since;
        if !now_s.is_finite() || since == 0 || self.entries.is_empty() {
            return 0;
        }
        self.cold_evict_scratch.clear();
        self.cold_evict_scratch.extend(
            self.entries
                .values()
                .filter(|e| proven_cold(e, since) && aged(e.cold_at_s, now_s, max_age_s))
                .map(|e| (e.cold_since, e.pass, e.id.clone())),
        );
        if self.cold_evict_scratch.is_empty() {
            return 0;
        }
        let live = self.live_reachable(since);
        let mut dropped: crate::runtime::HashSet<std::rc::Rc<str>> =
            crate::runtime::HashSet::default();
        for (_, _, id) in self.cold_evict_scratch.drain(..) {
            if !live.contains(&id) && self.entries.remove(&id).is_some() {
                dropped.insert(id);
            }
        }
        // A cold parent's `Built` and reads cover the dropped child; drop the parent too, so a
        // later hit can't revive a parent whose nested memo is gone. Only cold parents cascade:
        // a live root (or anything it reaches) stops the walk.
        while !dropped.is_empty() {
            self.cold_evict_scratch.clear();
            self.cold_evict_scratch.extend(
                self.entries
                    .values()
                    .filter(|e| {
                        proven_cold(e, since)
                            && !live.contains(&e.id)
                            && e.nested.iter().any(|nid| dropped.contains(nid))
                    })
                    .map(|e| (e.cold_since, e.pass, e.id.clone())),
            );
            if self.cold_evict_scratch.is_empty() {
                break;
            }
            for (_, _, id) in self.cold_evict_scratch.drain(..) {
                if self.entries.remove(&id).is_some() {
                    dropped.insert(id);
                }
            }
        }
        self.cold_evict_scratch.clear();
        if dropped.is_empty() {
            return 0;
        }
        self.prune_flattened();
        self.sync_gauges();
        dropped.len()
    }

    /// Every memo id a live entry reaches through `nested`, transitively. Live entries
    /// themselves fail `proven_cold`, so only their nested closure needs recording.
    fn live_reachable(&self, since: u64) -> crate::runtime::HashSet<std::rc::Rc<str>> {
        let mut reached: crate::runtime::HashSet<std::rc::Rc<str>> =
            crate::runtime::HashSet::default();
        let mut stack: Vec<std::rc::Rc<str>> = Vec::new();
        for e in self.entries.values().filter(|e| !proven_cold(e, since)) {
            stack.extend(e.nested.iter().cloned());
        }
        while let Some(id) = stack.pop() {
            if let Some(e) = self.entries.get(&id)
                && reached.insert(id)
            {
                stack.extend(e.nested.iter().cloned());
            }
        }
        reached
    }
}
