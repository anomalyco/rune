//! Windows toast click-handler retention, cross-group displacement tracking, and bounded causal
//! post-sequence ledger.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{
    DEFAULT_CLICK_RETENTION, DEFAULT_GROUP, MAX_CLICK_RETENTION, clamp_click_retention, toast_key,
};

/// Tracks a WinRT event registration token (`i64` in `windows` 0.62) so `Activated` is detached at
/// most once across explicit cleanup and `Drop`.
#[derive(Debug)]
pub(crate) struct EventToken {
    token: Option<i64>,
}

impl EventToken {
    pub(crate) const fn new(token: i64) -> Self {
        Self { token: Some(token) }
    }

    /// Consumes the stored registration token once, passing it to `remove` if still attached.
    pub(crate) fn detach_with(&mut self, remove: impl FnOnce(i64)) {
        if let Some(token) = self.token.take() {
            remove(token);
        }
    }

    #[cfg(test)]
    pub(crate) const fn is_attached(&self) -> bool {
        self.token.is_some()
    }
}

/// Shared lock-free liveness flag paired with a Windows `ToastHandle` and its `Activated`
/// callback closure.
///
/// Removing, replacing, evicting, or failing a toast calls [`Self::cancel`] synchronously on the
/// caller thread before asynchronous `RemoveActivated` runs on the WinRT MTA worker, so any late
/// `Activated` callback arriving in that race window is silently suppressed instead of delivering
/// a click for an already-removed notification.
#[derive(Clone, Debug)]
pub(crate) struct ActivationGate {
    live: Arc<AtomicBool>,
}

impl ActivationGate {
    pub(crate) fn new() -> Self {
        Self {
            live: Arc::new(AtomicBool::new(true)),
        }
    }

    /// Marks the toast handle as inactive so any in-flight or late `Activated` callback is
    /// dropped immediately.
    pub(crate) fn cancel(&self) {
        self.live.store(false, Ordering::Release);
    }

    /// Returns `true` while this toast handle has not been removed, replaced, evicted, or failed.
    pub(crate) fn is_live(&self) -> bool {
        self.live.load(Ordering::Acquire)
    }
}

/// One tracked Windows toast handle paired with its notification id, tag, and group.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TrackedToast<T> {
    pub(crate) id: String,
    pub(crate) tag: String,
    pub(crate) group: String,
    pub(crate) handle: T,
}

/// Bounded causal sequence entry for `(tag, group)` retained independently of [`PostedTracker`]'s
/// click-handler cap (`set_click_retention`) so evicting a COM `ToastHandle` never loses the post
/// sequence that protects a newly shown toast against an older queued removal.
#[derive(Debug)]
struct PostLedgerEntry {
    tag: String,
    group: String,
    prev_seq: u64,
    seq: u64,
    reserved: bool,
}

/// Bounded FIFO store of active Windows toast handles kept alive for their `Activated` callbacks,
/// paired with a bounded `(tag, group) -> post_seq` ledger and displaced-group index.
///
/// Mutating operations return displaced [`TrackedToast`] values instead of dropping them in place
/// so callers release mutex locks before invoking WinRT `RemoveActivated` / COM release (avoiding
/// deadlocks with in-flight `Activated` callbacks).
#[derive(Debug)]
pub(crate) struct PostedTracker<T> {
    entries: VecDeque<TrackedToast<T>>,
    evicted_groups: VecDeque<(String, String)>,
    post_ledger: VecDeque<PostLedgerEntry>,
    limit: usize,
    next_seq: u64,
}

impl<T> PostedTracker<T> {
    pub(crate) const fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            evicted_groups: VecDeque::new(),
            post_ledger: VecDeque::new(),
            limit: DEFAULT_CLICK_RETENTION,
            next_seq: 1,
        }
    }

    #[cfg(test)]
    pub(crate) const fn limit(&self) -> usize {
        self.limit
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    fn alloc_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        seq
    }

    fn record_displaced_group(&mut self, tag: &str, group: &str, include_default: bool) {
        if !include_default && group == DEFAULT_GROUP {
            return;
        }
        self.evicted_groups
            .retain(|(t, g)| !(t == tag && g == group));
        if self.evicted_groups.len() >= MAX_CLICK_RETENTION {
            self.evicted_groups.pop_front();
        }
        self.evicted_groups
            .push_back((tag.to_owned(), group.to_owned()));
    }

    fn take_evicted_groups(&mut self, tag: &str, out: &mut Vec<(String, String)>) -> bool {
        let mut matched = false;
        let mut idx = 0;
        while idx < self.evicted_groups.len() {
            if self.evicted_groups[idx].0 == tag {
                if let Some(pair) = self.evicted_groups.remove(idx) {
                    matched = true;
                    push_unique_pair(out, pair.0, pair.1);
                }
            } else {
                idx += 1;
            }
        }
        matched
    }

    /// Reserves a causal post sequence number for `(tag, group)` **before** `ToastNotifier::Show`
    /// runs so any removal queued before `Show` sees `has_tag_posted_after == true`.
    ///
    /// Pair with [`Self::commit_post`] on `Show` success or [`Self::cancel_reserved_post`] on
    /// `Show` failure.
    pub(crate) fn reserve_post_seq(&mut self, tag: &str, group: &str) -> u64 {
        let seq = self.alloc_seq();
        let mut prev_seq = 0;
        if let Some(pos) = self
            .post_ledger
            .iter()
            .position(|e| e.tag == tag && e.group == group)
        {
            if let Some(old) = self.post_ledger.remove(pos) {
                prev_seq = old.seq;
            }
        } else if self.post_ledger.len() >= MAX_CLICK_RETENTION {
            self.post_ledger.pop_front();
        }
        self.post_ledger.push_back(PostLedgerEntry {
            tag: tag.to_owned(),
            group: group.to_owned(),
            prev_seq,
            seq,
            reserved: true,
        });
        seq
    }

    /// Rolls back a [`Self::reserve_post_seq`] reservation when `ToastNotifier::Show` fails.
    pub(crate) fn cancel_reserved_post(&mut self, seq: u64, tag: &str, group: &str) {
        if let Some(pos) = self
            .post_ledger
            .iter()
            .position(|e| e.tag == tag && e.group == group && e.seq == seq && e.reserved)
        {
            let prev_seq = self.post_ledger[pos].prev_seq;
            if prev_seq == 0 {
                self.post_ledger.remove(pos);
            } else {
                self.post_ledger[pos].seq = prev_seq;
                self.post_ledger[pos].reserved = false;
            }
        }
    }

    /// Commits a shown toast under its pre-reserved `seq`, recording any cross-group displaced
    /// entries so subsequent `remove(&[id])` calls still remove older groups in Action Center.
    pub(crate) fn commit_post(
        &mut self,
        seq: u64,
        id: String,
        tag: String,
        group: String,
        handle: T,
    ) -> Vec<TrackedToast<T>> {
        if let Some(pos) = self
            .post_ledger
            .iter()
            .position(|e| e.tag == tag && e.group == group)
        {
            if let Some(mut entry) = self.post_ledger.remove(pos) {
                let applied = entry.seq.max(seq);
                entry.seq = applied;
                entry.prev_seq = applied;
                entry.reserved = false;
                self.post_ledger.push_back(entry);
            }
        } else {
            if self.post_ledger.len() >= MAX_CLICK_RETENTION {
                self.post_ledger.pop_front();
            }
            self.post_ledger.push_back(PostLedgerEntry {
                tag: tag.clone(),
                group: group.clone(),
                prev_seq: seq,
                seq,
                reserved: false,
            });
        }

        let mut displaced = self.remove_tag(&tag);
        for old in &displaced {
            if old.group != group {
                self.record_displaced_group(&old.tag, &old.group, true);
            }
        }
        self.evicted_groups
            .retain(|(t, g)| !(t == &tag && g == &group));
        while self.entries.len() >= self.limit {
            if let Some(old) = self.entries.pop_front() {
                self.record_displaced_group(&old.tag, &old.group, false);
                displaced.push(old);
            }
        }
        self.entries.push_back(TrackedToast {
            id,
            tag,
            group,
            handle,
        });
        displaced
    }

    /// Updates the retention cap (clamped to `1..=MAX_CLICK_RETENTION`) and returns any oldest
    /// entries evicted by shrinking the cap, in FIFO eviction order.
    pub(crate) fn set_limit(&mut self, limit: usize) -> (usize, Vec<TrackedToast<T>>) {
        let clamped = clamp_click_retention(limit);
        self.limit = clamped;
        let excess = self.entries.len().saturating_sub(clamped);
        let mut evicted = Vec::with_capacity(excess);
        for _ in 0..excess {
            if let Some(old) = self.entries.pop_front() {
                self.record_displaced_group(&old.tag, &old.group, false);
                evicted.push(old);
            }
        }
        (clamped, evicted)
    }

    /// Inserts a newly posted toast, replacing any existing entry with the same `tag` before
    /// enforcing the retention cap (so replacing a toast at capacity never evicts an unrelated
    /// older toast).
    ///
    /// Returns every displaced entry (replaced same-tag entries first, then oldest evicted
    /// entries) for post-lock detachment.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn insert(&mut self, id: String, tag: String, handle: T) -> Vec<TrackedToast<T>> {
        self.insert_grouped(id, tag, DEFAULT_GROUP.to_owned(), handle)
    }

    /// Inserts a newly posted toast with its Windows `group`, replacing any existing entry with
    /// the same `tag` before enforcing the retention cap.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn insert_grouped(
        &mut self,
        id: String,
        tag: String,
        group: String,
        handle: T,
    ) -> Vec<TrackedToast<T>> {
        let seq = self.reserve_post_seq(&tag, &group);
        self.commit_post(seq, id, tag, group, handle)
    }

    /// Removes and returns all tracked entries matching `tag`.
    pub(crate) fn remove_tag(&mut self, tag: &str) -> Vec<TrackedToast<T>> {
        let mut removed = Vec::new();
        let mut idx = 0;
        while idx < self.entries.len() {
            if self.entries[idx].tag == tag {
                if let Some(old) = self.entries.remove(idx) {
                    removed.push(old);
                }
            } else {
                idx += 1;
            }
        }
        removed
    }

    /// Removes and returns all tracked entries matching both `tag` and `group`.
    pub(crate) fn remove_tag_in_group(&mut self, tag: &str, group: &str) -> Vec<TrackedToast<T>> {
        let mut removed = Vec::new();
        let mut idx = 0;
        while idx < self.entries.len() {
            if self.entries[idx].tag == tag && self.entries[idx].group == group {
                if let Some(old) = self.entries.remove(idx) {
                    removed.push(old);
                }
            } else {
                idx += 1;
            }
        }
        removed
    }

    /// Removes and returns all tracked entries matching `group`.
    pub(crate) fn remove_group(&mut self, group: &str) -> Vec<TrackedToast<T>> {
        let mut removed = Vec::new();
        let mut idx = 0;
        while idx < self.entries.len() {
            if self.entries[idx].group == group {
                if let Some(old) = self.entries.remove(idx) {
                    removed.push(old);
                }
            } else {
                idx += 1;
            }
        }
        removed
    }

    /// Detaches tracked entries for `ids` in O(1) per entry and partitions target tags into
    /// known `(tag, group)` pairs vs unresolved tags for background WinRT history cleanup.
    pub(crate) fn plan_remove(
        &mut self,
        ids: &[&str],
    ) -> (
        u64,
        Vec<TrackedToast<T>>,
        Vec<(String, String)>,
        Vec<String>,
    ) {
        let seq = self.alloc_seq();
        let mut removed = Vec::new();
        let mut known_pairs = Vec::new();
        let mut unresolved_tags = Vec::new();
        let mut seen_tags: Vec<String> = Vec::with_capacity(ids.len());
        for id in ids {
            let tag = toast_key(id);
            if seen_tags.iter().any(|seen| seen == &tag) {
                continue;
            }
            seen_tags.push(tag.clone());
            let entries = self.remove_tag(&tag);
            let had_entries = !entries.is_empty();
            for entry in &entries {
                push_unique_pair(&mut known_pairs, entry.tag.clone(), entry.group.clone());
            }
            removed.extend(entries);
            let had_evicted = self.take_evicted_groups(&tag, &mut known_pairs);
            if !had_entries && !had_evicted {
                unresolved_tags.push(tag);
            }
        }
        (seq, removed, known_pairs, unresolved_tags)
    }

    /// Detaches all tracked entries in `group_key` and returns `(seq, removed, detached_tags)`.
    pub(crate) fn plan_remove_group(
        &mut self,
        group_key: &str,
    ) -> (u64, Vec<TrackedToast<T>>, Vec<String>) {
        let seq = self.alloc_seq();
        let removed = self.remove_group(group_key);
        let mut detached_tags = Vec::with_capacity(removed.len());
        for entry in &removed {
            push_unique_string(&mut detached_tags, entry.tag.clone());
        }
        let mut idx = 0;
        while idx < self.evicted_groups.len() {
            if self.evicted_groups[idx].1 == group_key {
                if let Some((tag, _)) = self.evicted_groups.remove(idx) {
                    push_unique_string(&mut detached_tags, tag);
                }
            } else {
                idx += 1;
            }
        }
        (seq, removed, detached_tags)
    }

    /// Whether a toast with `(tag, group)` reserved or committed a post sequence after `seq`,
    /// independent of click-handler retention eviction.
    pub(crate) fn has_tag_posted_after(&self, tag: &str, group: &str, seq: u64) -> bool {
        self.post_ledger
            .iter()
            .any(|e| e.seq > seq && e.tag == tag && e.group == group)
    }

    /// Whether any toast in `group` reserved or committed a post sequence after `seq`,
    /// independent of click-handler retention eviction.
    pub(crate) fn has_group_posted_after(&self, group: &str, seq: u64) -> bool {
        self.post_ledger
            .iter()
            .any(|e| e.seq > seq && e.group == group)
    }

    /// Resolves the original notification `id` for `tag`, if still tracked.
    pub(crate) fn id_for_tag(&self, tag: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|entry| entry.tag == tag)
            .map(|entry| entry.id.as_str())
    }
}

pub(super) fn push_unique_string(out: &mut Vec<String>, s: String) {
    if !out.iter().any(|existing| existing == &s) {
        out.push(s);
    }
}

pub(super) fn push_unique_pair(out: &mut Vec<(String, String)>, tag: String, group: String) {
    if !out.iter().any(|(t, g)| t == &tag && g == &group) {
        out.push((tag, group));
    }
}
