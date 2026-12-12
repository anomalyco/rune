//! Explicit state machines for the background Windows toast-removal worker: worker startup and
//! bounded queue coalescing and per-AUMID
//! pre-launch Action Center history reconciliation ([`PrebootHistoryTracker`]).

use super::removal::{push_unique_pair, push_unique_string};
use super::{DEFAULT_GROUP, MAX_CLICK_RETENTION};

/// Capacity of the bounded `mpsc::sync_channel` feeding the background toast-removal worker.
pub(crate) const REMOVAL_QUEUE_CAP: usize = 256;
/// Consecutive transient `ToastNotificationManager::History()` open failures retried before
/// dropping a wedged pending batch.
pub(crate) const HISTORY_OPEN_MAX_RETRIES: u8 = 3;
/// Calls skipped between OS thread-spawn retries when worker thread creation fails transiently.
#[cfg(test)]
pub(crate) const WORKER_SPAWN_COOLDOWN_CALLS: u16 = 64;
/// Maximum OS thread-spawn failures before permanently disabling background history removal.
#[cfg(test)]
pub(crate) const WORKER_SPAWN_MAX_FAILURES: u8 = 3;
/// Maximum distinct `AppUserModelID`s tracked concurrently in [`PrebootHistoryTracker`].
pub(crate) const MAX_TRACKED_AUMIDS: usize = 8;
/// Maximum `GetHistoryWithId` failures per `AppUserModelID` before transitioning to [`AppPrebootState::GiveUp`].
pub(crate) const PREBOOT_PROBE_MAX_RETRIES: u8 = 3;

/// Explicit lifecycle and backoff state machine for the background WinRT removal worker thread.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WorkerGateState {
    #[default]
    Unstarted,
    Active,
    Cooldown {
        remaining_skips: u16,
        failures: u8,
    },
    Disabled,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkerGateEvent {
    AcquireForSend,
    SpawnSucceeded,
    SpawnFailed { prior_failures: u8 },
    ChannelDisconnected { prior_failures: u8 },
    ApartmentFailed,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkerGateDecision {
    UseRunning,
    SpawnNow { prior_failures: u8 },
    DropDisabled,
}

#[cfg(test)]
pub(crate) fn step_worker_gate(
    state: &mut WorkerGateState,
    event: WorkerGateEvent,
) -> WorkerGateDecision {
    match (*state, event) {
        (WorkerGateState::Unstarted, WorkerGateEvent::AcquireForSend) => {
            WorkerGateDecision::SpawnNow { prior_failures: 0 }
        }
        (WorkerGateState::Active, WorkerGateEvent::AcquireForSend) => {
            WorkerGateDecision::UseRunning
        }
        (
            WorkerGateState::Cooldown {
                remaining_skips,
                failures,
            },
            WorkerGateEvent::AcquireForSend,
        ) => {
            if remaining_skips > 0 {
                *state = WorkerGateState::Cooldown {
                    remaining_skips: remaining_skips - 1,
                    failures,
                };
                WorkerGateDecision::DropDisabled
            } else {
                *state = WorkerGateState::Unstarted;
                WorkerGateDecision::SpawnNow {
                    prior_failures: failures,
                }
            }
        }
        (WorkerGateState::Disabled, WorkerGateEvent::AcquireForSend) => {
            WorkerGateDecision::DropDisabled
        }
        (_, WorkerGateEvent::SpawnSucceeded) => {
            *state = WorkerGateState::Active;
            WorkerGateDecision::UseRunning
        }
        (
            _,
            WorkerGateEvent::SpawnFailed { prior_failures }
            | WorkerGateEvent::ChannelDisconnected { prior_failures },
        ) => {
            let failures = prior_failures.saturating_add(1);
            if failures >= WORKER_SPAWN_MAX_FAILURES {
                *state = WorkerGateState::Disabled;
            } else {
                *state = WorkerGateState::Cooldown {
                    remaining_skips: WORKER_SPAWN_COOLDOWN_CALLS,
                    failures,
                };
            }
            WorkerGateDecision::DropDisabled
        }
        (_, WorkerGateEvent::ApartmentFailed) => {
            *state = WorkerGateState::Disabled;
            WorkerGateDecision::DropDisabled
        }
    }
}

/// Per-`AppUserModelID` explicit state machine for reconciling pre-launch Action Center history.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum AppPrebootState {
    /// Action Center history has not been queried yet for this `AppUserModelID`.
    #[default]
    Unprobed,
    /// `QueryHistory` is in flight for `pending_tags` and/or `pending_groups`.
    Probing {
        pending_tags: Vec<(String, u64)>,
        pending_groups: Vec<(String, u64)>,
        failures: u8,
    },
    /// Previous `GetHistoryWithId` failed transiently (`failures < PREBOOT_PROBE_MAX_RETRIES`);
    /// preserves `pending_tags` and `pending_groups` for the next removal retry.
    RetryWait {
        pending_tags: Vec<(String, u64)>,
        pending_groups: Vec<(String, u64)>,
        failures: u8,
    },
    /// Pre-launch `(tag, group)` entries remaining in Action Center for this `AppUserModelID`.
    Reconciled { entries: Vec<(String, String)> },
    /// `GetHistoryWithId` failed `PREBOOT_PROBE_MAX_RETRIES` times; stop re-probing history.
    GiveUp,
}

/// Bounded per-AUMID table of [`AppPrebootState`] machines so multiple `AppUserModelID`s never
/// clobber each other's `Probing` or `Reconciled` state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PrebootHistoryTracker {
    apps: Vec<(String, AppPrebootState)>,
}

impl PrebootHistoryTracker {
    pub(crate) const fn new() -> Self {
        Self { apps: Vec::new() }
    }

    fn state_mut(&mut self, app: &str) -> &mut AppPrebootState {
        if let Some(idx) = self.apps.iter().position(|(a, _)| a == app) {
            return &mut self.apps[idx].1;
        }
        if self.apps.len() >= MAX_TRACKED_AUMIDS {
            self.apps.remove(0);
        }
        self.apps.push((app.to_owned(), AppPrebootState::Unprobed));
        let last = self.apps.len() - 1;
        &mut self.apps[last].1
    }

    #[cfg(test)]
    pub(crate) fn state_for(&self, app: &str) -> Option<&AppPrebootState> {
        self.apps
            .iter()
            .find(|(a, _)| a == app)
            .map(|(_, state)| state)
    }
}

/// Events driving [`PrebootHistoryTracker`] via [`step_preboot_history`].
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
    /// Emitted when `RemoveGroup` is superseded by a newer `post()` in `group`, requiring preboot
    /// entries in `group` to be resolved and removed individually rather than via `RemoveGroupWithId`.
    ResolveSupersededGroup {
        app: String,
        seq: u64,
        group: String,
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

fn merge_pending_seq(list: &mut Vec<(String, u64)>, key: String, seq: u64) {
    if let Some((_, existing_seq)) = list.iter_mut().find(|(k, _)| *k == key) {
        *existing_seq = (*existing_seq).max(seq);
        return;
    }
    if list.len() >= MAX_CLICK_RETENTION {
        list.remove(0);
    }
    list.push((key, seq));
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

/// Pure state transition for [`PrebootHistoryTracker`], returning WinRT side effects without
/// performing any I/O or COM calls.
pub(crate) fn step_preboot_history(
    tracker: &mut PrebootHistoryTracker,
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
            let state = tracker.state_mut(&app);
            if let AppPrebootState::Reconciled { entries } = state {
                entries.retain(|(et, eg)| !known_pairs.iter().any(|(kt, kg)| kt == et && kg == eg));
            }
            for (tag, group) in known_pairs {
                push_remove_tag_effect(&mut effects, &app, seq, tag, group);
            }
            let mut unique_unresolved = Vec::with_capacity(unresolved_tags.len());
            for tag in unresolved_tags {
                push_unique_string(&mut unique_unresolved, tag);
            }
            if unique_unresolved.is_empty() {
                if let AppPrebootState::RetryWait {
                    pending_tags,
                    pending_groups,
                    failures,
                } = state
                {
                    let pt = std::mem::take(pending_tags);
                    let pg = std::mem::take(pending_groups);
                    let f = *failures;
                    *state = AppPrebootState::Probing {
                        pending_tags: pt,
                        pending_groups: pg,
                        failures: f,
                    };
                    effects.push(RemovalEffect::QueryHistory { app });
                }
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
                AppPrebootState::Reconciled { entries } => {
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
                AppPrebootState::Probing { pending_tags, .. } => {
                    for tag in unique_unresolved {
                        merge_pending_seq(pending_tags, tag, seq);
                    }
                }
                AppPrebootState::RetryWait {
                    pending_tags,
                    pending_groups,
                    failures,
                } => {
                    for tag in unique_unresolved {
                        merge_pending_seq(pending_tags, tag, seq);
                    }
                    let pt = std::mem::take(pending_tags);
                    let pg = std::mem::take(pending_groups);
                    let f = *failures;
                    *state = AppPrebootState::Probing {
                        pending_tags: pt,
                        pending_groups: pg,
                        failures: f,
                    };
                    effects.push(RemovalEffect::QueryHistory { app });
                }
                AppPrebootState::Unprobed => {
                    let mut pending_tags = Vec::with_capacity(unique_unresolved.len());
                    for tag in unique_unresolved {
                        merge_pending_seq(&mut pending_tags, tag, seq);
                    }
                    *state = AppPrebootState::Probing {
                        pending_tags,
                        pending_groups: Vec::new(),
                        failures: 0,
                    };
                    effects.push(RemovalEffect::QueryHistory { app });
                }
                AppPrebootState::GiveUp => {}
            }
        }
        RemovalEvent::RemoveGroup {
            app,
            seq,
            group,
            mut detached_tags,
        } => {
            let state = tracker.state_mut(&app);
            if let AppPrebootState::Reconciled { entries } = state {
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
        RemovalEvent::ResolveSupersededGroup { app, seq, group } => {
            let state = tracker.state_mut(&app);
            match state {
                AppPrebootState::Reconciled { entries } => {
                    let mut idx = 0;
                    while idx < entries.len() {
                        if entries[idx].1 == group {
                            let (tag, grp) = entries.remove(idx);
                            push_remove_tag_effect(&mut effects, &app, seq, tag, grp);
                        } else {
                            idx += 1;
                        }
                    }
                }
                AppPrebootState::Probing { pending_groups, .. } => {
                    merge_pending_seq(pending_groups, group, seq);
                }
                AppPrebootState::RetryWait {
                    pending_tags,
                    pending_groups,
                    failures,
                } => {
                    merge_pending_seq(pending_groups, group, seq);
                    let pt = std::mem::take(pending_tags);
                    let pg = std::mem::take(pending_groups);
                    let f = *failures;
                    *state = AppPrebootState::Probing {
                        pending_tags: pt,
                        pending_groups: pg,
                        failures: f,
                    };
                    effects.push(RemovalEffect::QueryHistory { app });
                }
                AppPrebootState::Unprobed => {
                    *state = AppPrebootState::Probing {
                        pending_tags: Vec::new(),
                        pending_groups: vec![(group, seq)],
                        failures: 0,
                    };
                    effects.push(RemovalEffect::QueryHistory { app });
                }
                AppPrebootState::GiveUp => {}
            }
        }
        RemovalEvent::HistoryLoaded { app, entries } => {
            let state = tracker.state_mut(&app);
            if let AppPrebootState::Probing {
                pending_tags,
                pending_groups,
                ..
            } = state
            {
                let pending_t = std::mem::take(pending_tags);
                let pending_g = std::mem::take(pending_groups);
                let mut remaining = Vec::new();
                for (tag, group) in entries {
                    if tag.is_empty() || group.is_empty() {
                        continue;
                    }
                    let tag_seq = pending_t.iter().find(|(t, _)| t == &tag).map(|&(_, s)| s);
                    let grp_seq = pending_g.iter().find(|(g, _)| g == &group).map(|&(_, s)| s);
                    let matched = match (tag_seq, grp_seq) {
                        (Some(a), Some(b)) => Some((a.max(b), true)),
                        (Some(a), None) => Some((a, false)),
                        (None, Some(b)) => Some((b, true)),
                        (None, None) => None,
                    };
                    if let Some((m_seq, from_group)) = matched {
                        if from_group || group != DEFAULT_GROUP {
                            push_remove_tag_effect(&mut effects, &app, m_seq, tag, group);
                        }
                    } else {
                        push_unique_pair(&mut remaining, tag, group);
                    }
                }
                *state = AppPrebootState::Reconciled { entries: remaining };
            }
        }
        RemovalEvent::HistoryLoadFailed { app } => {
            let state = tracker.state_mut(&app);
            if let AppPrebootState::Probing {
                pending_tags,
                pending_groups,
                failures,
            } = state
            {
                let next_failures = failures.saturating_add(1);
                if next_failures >= PREBOOT_PROBE_MAX_RETRIES {
                    *state = AppPrebootState::GiveUp;
                } else {
                    let pt = std::mem::take(pending_tags);
                    let pg = std::mem::take(pending_groups);
                    *state = AppPrebootState::RetryWait {
                        pending_tags: pt,
                        pending_groups: pg,
                        failures: next_failures,
                    };
                }
            }
        }
    }
    effects
}

/// Coalesces `incoming` into a bounded pending event buffer (`cap` entries max) when the bounded
/// `sync_channel` is full or while retrying a transient `ToastNotificationManager::History()` open
/// failure, ensuring non-blocking callers never leak unbounded memory or drop burst removals.
pub(crate) fn coalesce_queued_event(
    queue: &mut Vec<RemovalEvent>,
    incoming: RemovalEvent,
    cap: usize,
) {
    match incoming {
        RemovalEvent::Remove {
            app,
            seq,
            known_pairs,
            unresolved_tags,
        } => {
            for existing in queue.iter_mut() {
                if let RemovalEvent::Remove {
                    app: e_app,
                    seq: e_seq,
                    known_pairs: e_known,
                    unresolved_tags: e_unresolved,
                } = existing
                    && *e_app == app
                {
                    *e_seq = (*e_seq).max(seq);
                    for (tag, group) in known_pairs {
                        if e_known.len() < MAX_CLICK_RETENTION {
                            push_unique_pair(e_known, tag, group);
                        }
                    }
                    for tag in unresolved_tags {
                        if e_unresolved.len() < MAX_CLICK_RETENTION {
                            push_unique_string(e_unresolved, tag);
                        }
                    }
                    return;
                }
            }
            if queue.len() >= cap.max(1) {
                queue.remove(0);
            }
            queue.push(RemovalEvent::Remove {
                app,
                seq,
                known_pairs,
                unresolved_tags,
            });
        }
        RemovalEvent::RemoveGroup {
            app,
            seq,
            group,
            detached_tags,
        } => {
            for existing in queue.iter_mut() {
                if let RemovalEvent::RemoveGroup {
                    app: e_app,
                    seq: e_seq,
                    group: e_group,
                    detached_tags: e_tags,
                } = existing
                    && *e_app == app
                    && *e_group == group
                {
                    *e_seq = (*e_seq).max(seq);
                    for tag in detached_tags {
                        if e_tags.len() < MAX_CLICK_RETENTION {
                            push_unique_string(e_tags, tag);
                        }
                    }
                    return;
                }
            }
            if queue.len() >= cap.max(1) {
                queue.remove(0);
            }
            queue.push(RemovalEvent::RemoveGroup {
                app,
                seq,
                group,
                detached_tags,
            });
        }
        other => {
            if queue.len() >= cap.max(1) {
                queue.remove(0);
            }
            queue.push(other);
        }
    }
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
