//! Bounded tracking and reconciliation of cached entries whose `reads_heap_bytes` depends on
//! `Rc::strong_count` (`Read::{Caret, Layout, LayoutWith, AnchorPlacement, Selection,
//! FieldSelection}`).
//!
//! When an ancestor or sibling entry is replaced, expires from the cold wheel, or an external
//! `Rc<[[f32; 4]]>` handle drops between commits, surviving entries sharing those `Rc`s change
//! their reported `entry_cold_bytes` silently. Tracking the last byte count folded into
//! `view_cold_bytes` / `vrow_cold_bytes` / `gauges.live` lets removals subtract their exact prior
//! contribution and lets `keep_since_fast` reconcile the remaining tracked entries in
//! `O(|shared_rc|)`. If more than [`SHARED_RC_ENTRIES_CAP`] entries are tracked simultaneously,
//! retention tracking invalidates and falls back to the full `retain` pass.

use super::super::{Entry, EntryKey, MemoCache};
#[cfg(debug_assertions)]
use super::COLD_GRACE_COMMITS;
use super::wheel::RetentionTrack;
use super::{COLD_MAX_BYTES, entry_cold_bytes};

pub(super) const SHARED_RC_ENTRIES_CAP: usize = 256;

#[derive(Clone, Copy)]
pub(in crate::memo) struct SharedRcAccount {
    pub(super) bytes: u64,
    pub(super) is_cold: bool,
    pub(super) virtual_row: u64,
}

#[inline]
pub(super) fn entry_has_shared_rc(e: &Entry) -> bool {
    e.reads
        .get()
        .is_some_and(super::super::reads::reads_has_shared_rc)
}

#[inline]
pub(super) fn take_cleared_shared_rc(
    map: &mut rune_core::HashMap<EntryKey, SharedRcAccount>,
) -> rune_core::HashMap<EntryKey, SharedRcAccount> {
    let mut m = std::mem::take(map);
    m.clear();
    m
}

pub(super) fn record_shared_rc_map(
    map: &mut rune_core::HashMap<EntryKey, SharedRcAccount>,
    key: EntryKey,
    bytes: u64,
    is_cold: bool,
    virtual_row: u64,
) -> bool {
    if let Some(acc) = map.get_mut(&key) {
        acc.bytes = bytes;
        acc.is_cold = is_cold;
        acc.virtual_row = virtual_row;
        return true;
    }
    if map.len() >= SHARED_RC_ENTRIES_CAP {
        return false;
    }
    map.insert(
        key,
        SharedRcAccount {
            bytes,
            is_cold,
            virtual_row,
        },
    );
    true
}

impl RetentionTrack {
    #[inline]
    pub(super) fn replace_cold_bytes(&mut self, virtual_row: u64, prev: u64, next: u64) {
        if virtual_row != 0 {
            self.vrow_cold_bytes = self
                .vrow_cold_bytes
                .saturating_sub(prev)
                .saturating_add(next);
        } else {
            self.view_cold_bytes = self
                .view_cold_bytes
                .saturating_sub(prev)
                .saturating_add(next);
        }
    }

    #[inline]
    pub(super) fn take_shared_rc_bytes(&mut self, key: &EntryKey, entry: &Entry) -> u64 {
        if !self.shared_rc.is_empty()
            && entry_has_shared_rc(entry)
            && let Some(acc) = self.shared_rc.remove(key)
        {
            return acc.bytes;
        }
        entry_cold_bytes(entry)
    }

    #[inline]
    pub(super) fn record_shared_rc(
        &mut self,
        key: EntryKey,
        bytes: u64,
        is_cold: bool,
        virtual_row: u64,
    ) -> bool {
        record_shared_rc_map(&mut self.shared_rc, key, bytes, is_cold, virtual_row)
    }
}

impl MemoCache {
    /// Reconciles every entry currently in `retention.shared_rc` against its live
    /// `entry_cold_bytes`, updating `view_cold_bytes`, `vrow_cold_bytes`, and `live_bytes` in
    /// place with zero heap allocation unless a cold entry grew past `cap_bytes`.
    ///
    /// Returns `true` when at least one cold entry crossed `cap_bytes` and was moved into
    /// `oversized_ids`, signaling the caller to recount and invalidate `counters_exact`.
    pub(super) fn reconcile_shared_rc(
        &mut self,
        vrow_max_bytes: u64,
        gauges_on: bool,
        live_bytes: &mut u64,
        cold_closures: &mut usize,
        oversized_ids: &mut Option<rune_core::HashSet<EntryKey>>,
    ) -> bool {
        let mut rc_map = std::mem::take(&mut self.retention.shared_rc);
        let mut to_drop: Vec<(EntryKey, u64, u64)> = Vec::new();
        let entries = &self.entries;
        let digest_entries = &self.digest_entries;
        let retention = &mut self.retention;
        rc_map.retain(|key, acc| {
            let entry = match key {
                EntryKey::Named(name) => entries.get(name),
                EntryKey::Digest(dk) => digest_entries.get(dk),
            };
            let Some(e) = entry else {
                return false;
            };
            let now_bytes = entry_cold_bytes(e);
            if acc.is_cold {
                let cap_bytes = if e.virtual_row != 0 {
                    vrow_max_bytes
                } else {
                    COLD_MAX_BYTES
                };
                if now_bytes > cap_bytes || (e.built.max_subtree_bytes as u64) > cap_bytes {
                    to_drop.push((key.clone(), acc.virtual_row, acc.bytes));
                    return false;
                }
                if now_bytes != acc.bytes {
                    retention.replace_cold_bytes(acc.virtual_row, acc.bytes, now_bytes);
                    acc.bytes = now_bytes;
                }
            } else if gauges_on && now_bytes != acc.bytes {
                *live_bytes = live_bytes
                    .saturating_sub(acc.bytes)
                    .saturating_add(now_bytes);
                acc.bytes = now_bytes;
            }
            true
        });
        self.retention.shared_rc = rc_map;
        if to_drop.is_empty() {
            return false;
        }
        for (key, vrow, prev_bytes) in to_drop {
            if let Some(removed) = self.remove_entry_untracked(&key) {
                self.retention.sub_cold(vrow, prev_bytes);
                if gauges_on {
                    *cold_closures =
                        cold_closures.saturating_sub(removed.built.closure_extra_bytes);
                }
                oversized_ids
                    .get_or_insert_with(Default::default)
                    .insert(key);
            }
        }
        true
    }

    /// Fallback recount used when `shared_rc` overflows [`SHARED_RC_ENTRIES_CAP`] mid-fast-path or
    /// when a cold shared-`Rc` entry crosses `cap_bytes` during reconciliation. Invalidates
    /// retention tracking so the next default commit rebuilds fresh counters and wheel state.
    pub(super) fn recount_after_rc_overflow(
        &mut self,
        vrow_max_bytes: u64,
        gauges_on: bool,
        oversized_ids: &mut Option<rune_core::HashSet<EntryKey>>,
    ) -> (u64, usize, usize, usize, u64, usize, u64) {
        let mut to_drop = Vec::new();
        let (mut live_bytes, mut live_closures, mut cold_closures) = (0u64, 0usize, 0usize);
        let (mut view_cold_count, mut view_cold_bytes) = (0usize, 0u64);
        let (mut vrow_cold_count, mut vrow_cold_bytes) = (0usize, 0u64);
        for e in self.entries.values().chain(self.digest_entries.values()) {
            let b = entry_cold_bytes(e);
            if e.cold.cold_since == 0 {
                if gauges_on {
                    live_bytes = live_bytes.saturating_add(b);
                    live_closures = live_closures.saturating_add(e.built.closure_extra_bytes);
                }
                continue;
            }
            let cap_bytes = if e.virtual_row != 0 {
                vrow_max_bytes
            } else {
                COLD_MAX_BYTES
            };
            if b > cap_bytes || (e.built.max_subtree_bytes as u64) > cap_bytes {
                to_drop.push(e.id.clone());
                continue;
            }
            if e.virtual_row != 0 {
                vrow_cold_count += 1;
                vrow_cold_bytes = vrow_cold_bytes.saturating_add(b);
            } else {
                view_cold_count += 1;
                view_cold_bytes = view_cold_bytes.saturating_add(b);
            }
            if gauges_on {
                cold_closures = cold_closures.saturating_add(e.built.closure_extra_bytes);
            }
        }
        for key in to_drop {
            let _ = self.remove_entry_untracked(&key);
            oversized_ids
                .get_or_insert_with(Default::default)
                .insert(key);
        }
        self.retention.invalidate();
        (
            live_bytes,
            live_closures,
            cold_closures,
            view_cold_count,
            view_cold_bytes,
            vrow_cold_count,
            vrow_cold_bytes,
        )
    }

    #[cfg(debug_assertions)]
    pub(super) fn debug_assert_retention_exact(&self, epoch: u64, gauges_on: bool) {
        let mut live_count = 0usize;
        let mut live_bytes = 0u64;
        let mut live_closures = 0usize;
        let mut view_cold_count = 0usize;
        let mut view_cold_bytes = 0u64;
        let mut vrow_cold_count = 0usize;
        let mut vrow_cold_bytes = 0u64;
        let mut cold_closures = 0usize;
        let mut shared_rc_expected = 0usize;
        for e in self.entries.values().chain(self.digest_entries.values()) {
            let b = entry_cold_bytes(e);
            let is_cold = e.cold.cold_since != 0;
            if (gauges_on || is_cold) && entry_has_shared_rc(e) {
                shared_rc_expected += 1;
                let acc = self
                    .retention
                    .shared_rc
                    .get(&e.id)
                    .expect("shared-Rc entry missing from shared_rc");
                debug_assert_eq!(acc.bytes, b, "shared_rc bytes mismatch");
                debug_assert_eq!(acc.is_cold, is_cold, "shared_rc is_cold mismatch");
                if is_cold {
                    debug_assert_eq!(
                        acc.virtual_row, e.virtual_row,
                        "shared_rc virtual_row mismatch"
                    );
                }
            }
            if !is_cold {
                debug_assert!(e.pass >= self.last_since, "live entry below last_since");
                debug_assert!(e.cold.cold_at_s.is_nan(), "live entry kept cold_at_s");
                live_count += 1;
                live_bytes = live_bytes.saturating_add(b);
                live_closures = live_closures.saturating_add(e.built.closure_extra_bytes);
            } else {
                debug_assert!(e.pass < self.last_since, "cold entry at/above last_since");
                debug_assert!(
                    e.cold.cold_since <= epoch,
                    "cold entry cold_since ahead of epoch"
                );
                debug_assert!(
                    epoch.saturating_sub(e.cold.cold_since) < COLD_GRACE_COMMITS,
                    "expired cold entry survived fast path"
                );
                if e.virtual_row != 0 {
                    vrow_cold_count += 1;
                    vrow_cold_bytes = vrow_cold_bytes.saturating_add(b);
                } else {
                    view_cold_count += 1;
                    view_cold_bytes = view_cold_bytes.saturating_add(b);
                }
                cold_closures = cold_closures.saturating_add(e.built.closure_extra_bytes);
            }
        }
        let t = &self.retention;
        debug_assert!(t.counters_exact, "fast path left counters_exact false");
        debug_assert_eq!(t.live_count, live_count, "live_count mismatch");
        debug_assert_eq!(
            t.view_cold_count, view_cold_count,
            "view_cold_count mismatch"
        );
        debug_assert_eq!(
            t.view_cold_bytes, view_cold_bytes,
            "view_cold_bytes mismatch"
        );
        debug_assert_eq!(
            t.vrow_cold_count, vrow_cold_count,
            "vrow_cold_count mismatch"
        );
        debug_assert_eq!(
            t.vrow_cold_bytes, vrow_cold_bytes,
            "vrow_cold_bytes mismatch"
        );
        debug_assert_eq!(t.wheel_last_epoch, epoch, "wheel_last_epoch mismatch");
        debug_assert_eq!(t.touched_since, 0, "touched_since not reset");
        debug_assert_eq!(t.touched_count, 0, "touched_count not reset");
        debug_assert_eq!(
            t.shared_rc.len(),
            shared_rc_expected,
            "shared_rc len mismatch"
        );
        if view_cold_count + vrow_cold_count > 0 {
            debug_assert!(t.cold_wheel.is_some(), "cold entries without cold_wheel");
        }
        if gauges_on {
            debug_assert_eq!(
                self.gauges.live.bytes(),
                live_bytes.min(usize::MAX as u64) as usize
            );
            let total_cold = view_cold_bytes.saturating_add(vrow_cold_bytes);
            debug_assert_eq!(
                self.gauges.cold.bytes(),
                total_cold.min(usize::MAX as u64) as usize
            );
            debug_assert_eq!(self.gauges.live_closures, live_closures);
            debug_assert_eq!(self.gauges.cold_closures, cold_closures);
        }
    }
}
