//! Bounded per-window store of tracked [`super::panic_boundary`] latch and recovery entries.

use std::cell::Cell;
use std::rc::Rc;

use rune_core::FxHashMap;

use super::super::{REPEAT_WINDOW_SECS, RecoveryState};

/// Upper bound on tracked [`super::panic_boundary`] entries retained per window so unmounting many
/// distinct failing rows (or cached memos holding them) cannot leak memory unboundedly.
pub(super) const MAX_TRACKED_BOUNDARIES: usize = 256;

pub(super) struct BoundaryEntry {
    pub(super) reset_hash: u64,
    pub(super) state: RecoveryState,
    /// Bumped whenever this boundary transitions out of a latched state (or is evicted while an
    /// enclosing memo still references it) so any enclosing `memo` or `region` that cached its
    /// fallback invalidates without evicting sibling memos.
    pub(super) epoch: Rc<Cell<u64>>,
    /// `BoundaryStore::full_commit_seq` of the most recent committing pass that visited this
    /// boundary.
    pub(super) last_seen_commit: u64,
    /// Monotonic recency counter for evicting oldest-touched entries past
    /// [`MAX_TRACKED_BOUNDARIES`].
    pub(super) touch_seq: u64,
}

impl BoundaryEntry {
    pub(super) fn new(reset_hash: u64, commit_seq: u64, touch_seq: u64) -> Self {
        Self {
            reset_hash,
            state: RecoveryState::Healthy,
            epoch: Rc::new(Cell::new(0)),
            last_seen_commit: commit_seq,
            touch_seq,
        }
    }

    #[inline]
    pub(super) fn bump_epoch(&self) {
        self.epoch.set(self.epoch.get().wrapping_add(1));
    }

    pub(super) fn clone_isolated(&self) -> Self {
        Self {
            reset_hash: self.reset_hash,
            state: self.state.clone(),
            epoch: Rc::new(Cell::new(self.epoch.get())),
            last_seen_commit: self.last_seen_commit,
            touch_seq: self.touch_seq,
        }
    }
}

pub(super) struct BoundaryStore {
    pub(super) entries: FxHashMap<Rc<str>, BoundaryEntry>,
    pub(super) full_commit_seq: u64,
    pub(super) touch_counter: u64,
    pub(super) last_clock: f64,
    /// Latched once a committing panic overflows [`MAX_TRACKED_BOUNDARIES`] without an evictable
    /// slot so repeat renders do not keep queuing `on_panic` and dirtying every frame.
    pub(super) overflow_notified: bool,
    /// Lazily allocated generation cell shared by memos that cached an overflow fallback when all
    /// [`MAX_TRACKED_BOUNDARIES`] slots are active; bumped when capacity returns or explicit
    /// recovery targets an untracked key so those fallbacks do not stay cached indefinitely.
    pub(super) overflow_epoch: Option<Rc<Cell<u64>>>,
}

impl BoundaryStore {
    pub(super) fn new(full_commit_seq: u64, clock: f64) -> Self {
        Self {
            entries: FxHashMap::default(),
            full_commit_seq,
            touch_counter: 0,
            last_clock: clock,
            overflow_notified: false,
            overflow_epoch: None,
        }
    }

    /// Returns an isolated copy with fresh generation cells so non-committing probes can read
    /// latched boundaries without mutating live memo epochs or dropping committed state on unwind.
    pub(super) fn clone_isolated(&self) -> Self {
        Self {
            entries: self
                .entries
                .iter()
                .map(|(k, v)| (Rc::clone(k), v.clone_isolated()))
                .collect(),
            full_commit_seq: self.full_commit_seq,
            touch_counter: self.touch_counter,
            last_clock: self.last_clock,
            overflow_notified: self.overflow_notified,
            overflow_epoch: self
                .overflow_epoch
                .as_ref()
                .map(|e| Rc::new(Cell::new(e.get()))),
        }
    }

    #[inline]
    pub(super) fn next_touch(&mut self) -> u64 {
        self.touch_counter = self.touch_counter.saturating_add(1);
        self.touch_counter
    }

    #[inline]
    pub(super) fn overflow_epoch(&mut self) -> Rc<Cell<u64>> {
        Rc::clone(
            self.overflow_epoch
                .get_or_insert_with(|| Rc::new(Cell::new(0))),
        )
    }

    #[inline]
    pub(super) fn bump_overflow_epoch(&mut self) {
        if let Some(epoch) = &self.overflow_epoch {
            epoch.set(epoch.get().wrapping_add(1));
            if Rc::strong_count(epoch) == 1 {
                self.overflow_epoch = None;
            }
        }
    }

    /// Removes `Healthy` entries, `Recovering` entries whose repeat window has elapsed, and (when
    /// `sweep_unseen` is true) `Panicked` entries neither visited in the latest full committing
    /// pass nor referenced by a cached enclosing memo (`Rc::strong_count > 1`).
    pub(super) fn prune(&mut self, now: f64, sweep_unseen: bool, shrink: bool) {
        let current = self.full_commit_seq;
        let before = self.entries.len();
        self.entries.retain(|_, entry| match &entry.state {
            RecoveryState::Healthy => false,
            RecoveryState::Recovering { recovered_at, .. } => {
                now - *recovered_at < REPEAT_WINDOW_SECS
            }
            RecoveryState::Panicked { .. } => {
                !sweep_unseen
                    || entry.last_seen_commit >= current
                    || Rc::strong_count(&entry.epoch) > 1
            }
        });
        if self.entries.len() < MAX_TRACKED_BOUNDARIES {
            self.overflow_notified = false;
            self.bump_overflow_epoch();
        }
        if shrink && !self.entries.is_empty() && self.entries.len() < before {
            crate::runtime::rest::shrink_map(&mut self.entries, 0);
        }
    }

    /// Enforces `self.entries.len() <= limit` where possible, evicting expired entries first and
    /// then the lowest-priority, oldest-touched evictable entry. Active `Panicked` entries (touched
    /// in `current_commit` or still pinned by a cached enclosing memo) are never evicted so
    /// overflow cannot cause cyclic eviction, spurious `epoch` bumps, or endless `on_panic`
    /// retries; callers must check `self.entries.len()` before inserting.
    pub(super) fn evict_to(&mut self, limit: usize, now: f64, current_commit: u64) {
        if self.entries.len() <= limit {
            return;
        }
        self.entries.retain(|_, entry| match &entry.state {
            RecoveryState::Healthy => false,
            RecoveryState::Recovering { recovered_at, .. } => {
                now - *recovered_at < REPEAT_WINDOW_SECS
            }
            RecoveryState::Panicked { .. } => true,
        });
        while self.entries.len() > limit {
            let Some(victim_key) = self
                .entries
                .iter()
                .filter_map(|(k, entry)| {
                    let unseen = entry.last_seen_commit < current_commit;
                    let unpinned = Rc::strong_count(&entry.epoch) <= 1;
                    let tier: u8 = match &entry.state {
                        RecoveryState::Healthy => 0,
                        RecoveryState::Panicked { .. } if unseen && unpinned => 1,
                        RecoveryState::Recovering { .. } if unseen => 2,
                        RecoveryState::Recovering { .. } => 3,
                        RecoveryState::Panicked { .. } => return None,
                    };
                    Some(((tier, entry.touch_seq), k))
                })
                .min_by_key(|(rank, _)| *rank)
                .map(|(_, k)| Rc::clone(k))
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&victim_key)
                && !matches!(&removed.state, RecoveryState::Panicked { .. })
            {
                removed.bump_epoch();
            }
        }
    }
}
