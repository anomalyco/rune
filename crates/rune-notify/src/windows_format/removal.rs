//! Windows toast click-handler retention, causal removal sequencing, and background pre-boot
//! Action Center history reconciliation state machine.

use std::collections::VecDeque;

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

/// One tracked Windows toast handle paired with its notification id, tag, and group.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TrackedToast<T> {
    pub(crate) id: String,
    pub(crate) tag: String,
    pub(crate) group: String,
    pub(crate) handle: T,
}

/// Bounded FIFO store of active Windows toast handles kept alive for their `Activated` callbacks.
///
/// Mutating operations return displaced [`TrackedToast`] values instead of dropping them in place
/// so callers release mutex locks before invoking WinRT `RemoveActivated` / COM release (avoiding
/// deadlocks with in-flight `Activated` callbacks).
#[derive(Debug)]
pub(crate) struct PostedTracker<T> {
    entries: VecDeque<(u64, TrackedToast<T>)>,
    evicted_groups: VecDeque<(String, String)>,
    limit: usize,
    next_seq: u64,
}

impl<T> PostedTracker<T> {
    pub(crate) const fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            evicted_groups: VecDeque::new(),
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

    fn record_evicted_group(&mut self, tag: &str, group: &str) {
        if group == DEFAULT_GROUP {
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

    /// Updates the retention cap (clamped to `1..=MAX_CLICK_RETENTION`) and returns any oldest
    /// entries evicted by shrinking the cap, in FIFO eviction order.
    pub(crate) fn set_limit(&mut self, limit: usize) -> (usize, Vec<TrackedToast<T>>) {
        let clamped = clamp_click_retention(limit);
        self.limit = clamped;
        // The oldest entries past the cap, front first, collected into an exact-size `Vec`.
        let excess = self.entries.len().saturating_sub(clamped);
        let mut evicted = Vec::with_capacity(excess);
        for _ in 0..excess {
            if let Some((_, old)) = self.entries.pop_front() {
                self.record_evicted_group(&old.tag, &old.group);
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
    pub(crate) fn insert_grouped(
        &mut self,
        id: String,
        tag: String,
        group: String,
        handle: T,
    ) -> Vec<TrackedToast<T>> {
        let mut displaced = self.remove_tag(&tag);
        self.evicted_groups
            .retain(|(t, g)| !(t == &tag && g == &group));
        while self.entries.len() >= self.limit {
            if let Some((_, old)) = self.entries.pop_front() {
                self.record_evicted_group(&old.tag, &old.group);
                displaced.push(old);
            }
        }
        let seq = self.alloc_seq();
        self.entries.push_back((
            seq,
            TrackedToast {
                id,
                tag,
                group,
                handle,
            },
        ));
        displaced
    }

    /// Removes and returns all tracked entries matching `tag`.
    pub(crate) fn remove_tag(&mut self, tag: &str) -> Vec<TrackedToast<T>> {
        let mut removed = Vec::new();
        let mut idx = 0;
        while idx < self.entries.len() {
            if self.entries[idx].1.tag == tag {
                if let Some((_, old)) = self.entries.remove(idx) {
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
            if self.entries[idx].1.group == group {
                if let Some((_, old)) = self.entries.remove(idx) {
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

    /// Whether a toast with `(tag, group)` was posted after causal sequence `seq`.
    pub(crate) fn has_tag_posted_after(&self, tag: &str, group: &str, seq: u64) -> bool {
        self.entries
            .iter()
            .any(|(entry_seq, entry)| *entry_seq > seq && entry.tag == tag && entry.group == group)
    }

    /// Whether any toast in `group` was posted after causal sequence `seq`.
    pub(crate) fn has_group_posted_after(&self, group: &str, seq: u64) -> bool {
        self.entries
            .iter()
            .any(|(entry_seq, entry)| *entry_seq > seq && entry.group == group)
    }

    /// Resolves the original notification `id` for `tag`, if still tracked.
    pub(crate) fn id_for_tag(&self, tag: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(_, entry)| entry.tag == tag)
            .map(|(_, entry)| entry.id.as_str())
    }
}

fn push_unique_string(out: &mut Vec<String>, s: String) {
    if !out.iter().any(|existing| existing == &s) {
        out.push(s);
    }
}

fn push_unique_pair(out: &mut Vec<(String, String)>, tag: String, group: String) {
    if !out.iter().any(|(t, g)| t == &tag && g == &group) {
        out.push((tag, group));
    }
}

/// Explicit state machine tracking pre-launch Windows Action Center toast history on the
/// background removal worker so `ToastNotificationHistory::GetHistoryWithId` runs at most once per
/// `AppUserModelID`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum PrebootHistoryState {
    /// Action Center history has not been queried yet for any `AppUserModelID`.
    #[default]
    Unprobed,
    /// Waiting for the one-time `GetHistoryWithId` snapshot for `app` to resolve `pending_tags`.
    Probing {
        app: String,
        pending_tags: Vec<(String, u64)>,
    },
    /// Pre-launch `(tag, group)` entries remaining in Action Center for `app`.
    Reconciled {
        app: String,
        entries: Vec<(String, String)>,
    },
}

/// Events driving [`PrebootHistoryState`] via [`step_preboot_history`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RemovalEvent {
    Remove {
        app: String,
        seq: u64,
        known_pairs: Vec<(String, String)>,
        unresolved_tags: Vec<String>,
    },
    RemoveGroup {
        app: String,
        seq: u64,
        group: String,
        detached_tags: Vec<String>,
    },
    HistoryLoaded {
        app: String,
        entries: Vec<(String, String)>,
    },
    HistoryLoadFailed {
        app: String,
    },
}

/// Side effects returned by [`step_preboot_history`] for the background WinRT worker to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RemovalEffect {
    RemoveGroupedTag {
        app: String,
        seq: u64,
        tag: String,
        group: String,
    },
    RemoveGroup {
        app: String,
        seq: u64,
        group: String,
        detached_tags: Vec<String>,
    },
    QueryHistory {
        app: String,
    },
}

fn push_remove_tag_effect(
    effects: &mut Vec<RemovalEffect>,
    app: &str,
    seq: u64,
    tag: String,
    group: String,
) {
    for effect in effects.iter_mut() {
        if let RemovalEffect::RemoveGroupedTag {
            app: e_app,
            seq: e_seq,
            tag: e_tag,
            group: e_group,
        } = effect
            && e_app == app
            && e_tag == &tag
            && e_group == &group
        {
            *e_seq = (*e_seq).max(seq);
            return;
        }
    }
    effects.push(RemovalEffect::RemoveGroupedTag {
        app: app.to_owned(),
        seq,
        tag,
        group,
    });
}

/// Pure state transition for [`PrebootHistoryState`], returning WinRT side effects without
/// performing any I/O or COM calls.
pub(crate) fn step_preboot_history(
    state: &mut PrebootHistoryState,
    event: RemovalEvent,
) -> Vec<RemovalEffect> {
    let mut effects = Vec::new();
    match event {
        RemovalEvent::Remove {
            app,
            seq,
            known_pairs,
            unresolved_tags,
        } => {
            for (tag, group) in known_pairs {
                push_remove_tag_effect(&mut effects, &app, seq, tag, group);
            }
            let mut unique_unresolved = Vec::with_capacity(unresolved_tags.len());
            for tag in unresolved_tags {
                push_unique_string(&mut unique_unresolved, tag);
            }
            if unique_unresolved.is_empty() {
                return effects;
            }
            for tag in &unique_unresolved {
                push_remove_tag_effect(
                    &mut effects,
                    &app,
                    seq,
                    tag.clone(),
                    DEFAULT_GROUP.to_owned(),
                );
            }
            match state {
                PrebootHistoryState::Reconciled {
                    app: cur_app,
                    entries,
                } if *cur_app == app => {
                    let mut idx = 0;
                    while idx < entries.len() {
                        if unique_unresolved.iter().any(|t| t == &entries[idx].0) {
                            let (tag, group) = entries.remove(idx);
                            if group != DEFAULT_GROUP {
                                push_remove_tag_effect(&mut effects, &app, seq, tag, group);
                            }
                        } else {
                            idx += 1;
                        }
                    }
                }
                PrebootHistoryState::Probing {
                    app: cur_app,
                    pending_tags,
                } if *cur_app == app => {
                    for tag in unique_unresolved {
                        if let Some((_, existing_seq)) =
                            pending_tags.iter_mut().find(|(t, _)| t == &tag)
                        {
                            *existing_seq = (*existing_seq).max(seq);
                        } else {
                            pending_tags.push((tag, seq));
                        }
                    }
                }
                PrebootHistoryState::Unprobed
                | PrebootHistoryState::Probing { .. }
                | PrebootHistoryState::Reconciled { .. } => {
                    let pending_tags = unique_unresolved
                        .into_iter()
                        .map(|tag| (tag, seq))
                        .collect();
                    *state = PrebootHistoryState::Probing {
                        app: app.clone(),
                        pending_tags,
                    };
                    effects.push(RemovalEffect::QueryHistory { app });
                }
            }
        }
        RemovalEvent::RemoveGroup {
            app,
            seq,
            group,
            mut detached_tags,
        } => {
            if let PrebootHistoryState::Reconciled {
                app: cur_app,
                entries,
            } = state
                && *cur_app == app
            {
                let mut idx = 0;
                while idx < entries.len() {
                    if entries[idx].1 == group {
                        let (tag, _) = entries.remove(idx);
                        push_unique_string(&mut detached_tags, tag);
                    } else {
                        idx += 1;
                    }
                }
            }
            effects.push(RemovalEffect::RemoveGroup {
                app,
                seq,
                group,
                detached_tags,
            });
        }
        RemovalEvent::HistoryLoaded { app, entries } => {
            if let PrebootHistoryState::Probing {
                app: cur_app,
                pending_tags,
            } = state
                && *cur_app == app
            {
                let pending = std::mem::take(pending_tags);
                let mut remaining = Vec::new();
                for (tag, group) in entries {
                    if tag.is_empty() || group.is_empty() {
                        continue;
                    }
                    if let Some(&(_, seq)) = pending.iter().find(|(t, _)| t == &tag) {
                        if group != DEFAULT_GROUP {
                            push_remove_tag_effect(&mut effects, &app, seq, tag, group);
                        }
                    } else {
                        push_unique_pair(&mut remaining, tag, group);
                    }
                }
                *state = PrebootHistoryState::Reconciled {
                    app,
                    entries: remaining,
                };
            }
        }
        RemovalEvent::HistoryLoadFailed { app } => {
            if matches!(
                state,
                PrebootHistoryState::Probing { app: cur_app, .. } if *cur_app == app
            ) {
                *state = PrebootHistoryState::Unprobed;
            }
        }
    }
    effects
}

/// Appends `incoming` onto `out`, deduplicating unprocessed effects in `out[from_idx..]` so rapid
/// tab-switch bursts issue at most one WinRT removal RPC per `(app, tag, group)`.
pub(crate) fn coalesce_removal_effects(
    out: &mut Vec<RemovalEffect>,
    from_idx: usize,
    incoming: Vec<RemovalEffect>,
) {
    for next in incoming {
        match next {
            RemovalEffect::RemoveGroupedTag {
                app,
                seq,
                tag,
                group,
            } => {
                let mut merged = false;
                for existing in &mut out[from_idx..] {
                    if let RemovalEffect::RemoveGroupedTag {
                        app: e_app,
                        seq: e_seq,
                        tag: e_tag,
                        group: e_group,
                    } = existing
                        && *e_app == app
                        && *e_tag == tag
                        && *e_group == group
                    {
                        *e_seq = (*e_seq).max(seq);
                        merged = true;
                        break;
                    }
                }
                if !merged {
                    out.push(RemovalEffect::RemoveGroupedTag {
                        app,
                        seq,
                        tag,
                        group,
                    });
                }
            }
            RemovalEffect::RemoveGroup {
                app,
                seq,
                group,
                mut detached_tags,
            } => {
                let mut merged = false;
                for existing in &mut out[from_idx..] {
                    if let RemovalEffect::RemoveGroup {
                        app: e_app,
                        seq: e_seq,
                        group: e_group,
                        detached_tags: e_tags,
                    } = existing
                        && *e_app == app
                        && *e_group == group
                    {
                        *e_seq = (*e_seq).max(seq);
                        for tag in std::mem::take(&mut detached_tags) {
                            push_unique_string(e_tags, tag);
                        }
                        merged = true;
                        break;
                    }
                }
                if !merged {
                    out.push(RemovalEffect::RemoveGroup {
                        app,
                        seq,
                        group,
                        detached_tags,
                    });
                }
            }
            RemovalEffect::QueryHistory { app } => {
                let already_queued = out[from_idx..].iter().any(|existing| {
                    matches!(existing, RemovalEffect::QueryHistory { app: e_app } if *e_app == app)
                });
                if !already_queued {
                    out.push(RemovalEffect::QueryHistory { app });
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "removal_tests.rs"]
mod tests;
