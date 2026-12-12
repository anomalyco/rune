use super::super::removal::PostedTracker;
use super::*;

#[test]
fn preboot_history_tracker_isolates_aumids_and_prunes_known_pairs_from_reconciled() {
    let app_a = "com.example.alpha".to_owned();
    let app_b = "com.example.beta".to_owned();
    let mut tracker = PrebootHistoryTracker::default();
    assert_eq!(HISTORY_OPEN_MAX_RETRIES, 3);

    // Known in-process removal before probing never queries Action Center history.
    let known_effects = step_preboot_history(
        &mut tracker,
        RemovalEvent::Remove {
            app: app_a.clone(),
            seq: 1,
            known_pairs: vec![("in-mem".to_owned(), "g:chat".to_owned())],
            unresolved_tags: Vec::new(),
        },
    );
    assert_eq!(tracker.state_for(&app_a), Some(&AppPrebootState::Unprobed));
    assert_eq!(
        known_effects,
        vec![RemovalEffect::RemoveGroupedTag {
            app: app_a.clone(),
            seq: 1,
            tag: "in-mem".to_owned(),
            group: "g:chat".to_owned(),
        }]
    );

    // First unknown-tag batch on `app_a` enters `Probing` without disturbing `app_b`.
    let first_a = step_preboot_history(
        &mut tracker,
        RemovalEvent::Remove {
            app: app_a.clone(),
            seq: 2,
            known_pairs: Vec::new(),
            unresolved_tags: vec![
                "tab-alpha".to_owned(),
                "tab-alpha".to_owned(),
                "preboot-1".to_owned(),
            ],
        },
    );
    assert_eq!(
        first_a,
        vec![
            RemovalEffect::RemoveGroupedTag {
                app: app_a.clone(),
                seq: 2,
                tag: "tab-alpha".to_owned(),
                group: DEFAULT_GROUP.to_owned(),
            },
            RemovalEffect::RemoveGroupedTag {
                app: app_a.clone(),
                seq: 2,
                tag: "preboot-1".to_owned(),
                group: DEFAULT_GROUP.to_owned(),
            },
            RemovalEffect::QueryHistory { app: app_a.clone() },
        ]
    );

    // Concurrent `app_b` probe does NOT overwrite `app_a`'s `Probing` state.
    let first_b = step_preboot_history(
        &mut tracker,
        RemovalEvent::Remove {
            app: app_b.clone(),
            seq: 3,
            known_pairs: Vec::new(),
            unresolved_tags: vec!["b-tag".to_owned()],
        },
    );
    assert!(first_b.contains(&RemovalEffect::QueryHistory { app: app_b.clone() }));
    assert!(matches!(
        tracker.state_for(&app_a),
        Some(AppPrebootState::Probing { .. })
    ));
    assert!(matches!(
        tracker.state_for(&app_b),
        Some(AppPrebootState::Probing { .. })
    ));

    // `HistoryLoaded` for `app_a` resolves `preboot-1` and retains `preboot-2`, `preboot-known`, and `preboot-grp`.
    let loaded_a = step_preboot_history(
        &mut tracker,
        RemovalEvent::HistoryLoaded {
            app: app_a.clone(),
            entries: vec![
                ("preboot-1".to_owned(), "g:alerts".to_owned()),
                ("preboot-2".to_owned(), "g:threads".to_owned()),
                ("preboot-known".to_owned(), "g:known".to_owned()),
                ("preboot-grp".to_owned(), "g:room-7".to_owned()),
            ],
        },
    );
    assert_eq!(
        loaded_a,
        vec![RemovalEffect::RemoveGroupedTag {
            app: app_a.clone(),
            seq: 2,
            tag: "preboot-1".to_owned(),
            group: "g:alerts".to_owned(),
        }]
    );
    // `app_b` is still `Probing` independently.
    assert!(matches!(
        tracker.state_for(&app_b),
        Some(AppPrebootState::Probing { .. })
    ));

    // Removing `preboot-known` via `known_pairs` (e.g. re-posted in-session then removed) prunes it
    // from `Reconciled.entries` so later unknown-tag calls don't re-emit a stale entry.
    let known_prune = step_preboot_history(
        &mut tracker,
        RemovalEvent::Remove {
            app: app_a.clone(),
            seq: 4,
            known_pairs: vec![("preboot-known".to_owned(), "g:known".to_owned())],
            unresolved_tags: Vec::new(),
        },
    );
    assert_eq!(known_prune.len(), 1);
    assert_eq!(
        tracker.state_for(&app_a),
        Some(&AppPrebootState::Reconciled {
            entries: vec![
                ("preboot-2".to_owned(), "g:threads".to_owned()),
                ("preboot-grp".to_owned(), "g:room-7".to_owned()),
            ],
        })
    );

    // Subsequent unknown-tag tab switches never emit `QueryHistory` again, while resolving `preboot-2`.
    let repeat = step_preboot_history(
        &mut tracker,
        RemovalEvent::Remove {
            app: app_a.clone(),
            seq: 5,
            known_pairs: Vec::new(),
            unresolved_tags: vec!["tab-gamma".to_owned(), "preboot-2".to_owned()],
        },
    );
    assert!(
        !repeat
            .iter()
            .any(|e| matches!(e, RemovalEffect::QueryHistory { .. }))
    );
    assert!(repeat.contains(&RemovalEffect::RemoveGroupedTag {
        app: app_a.clone(),
        seq: 5,
        tag: "preboot-2".to_owned(),
        group: "g:threads".to_owned(),
    }));

    // `RemoveGroup` drains matching preboot entries into `detached_tags`.
    let group_effects = step_preboot_history(
        &mut tracker,
        RemovalEvent::RemoveGroup {
            app: app_a.clone(),
            seq: 6,
            group: "g:room-7".to_owned(),
            detached_tags: vec!["live-in-room-7".to_owned()],
        },
    );
    assert_eq!(
        group_effects,
        vec![RemovalEffect::RemoveGroup {
            app: app_a.clone(),
            seq: 6,
            group: "g:room-7".to_owned(),
            detached_tags: vec!["live-in-room-7".to_owned(), "preboot-grp".to_owned()],
        }]
    );
    assert_eq!(
        tracker.state_for(&app_a),
        Some(&AppPrebootState::Reconciled {
            entries: Vec::new(),
        })
    );
}

#[test]
fn preboot_history_preserves_pending_across_retries_caps_at_give_up_and_resolves_superseded_groups()
{
    let app = "com.example.superseded".to_owned();
    let mut tracker = PrebootHistoryTracker::default();

    // `ResolveSupersededGroup` before `Reconciled` triggers `QueryHistory` and records `pending_groups`.
    let sup_effects = step_preboot_history(
        &mut tracker,
        RemovalEvent::ResolveSupersededGroup {
            app: app.clone(),
            seq: 10,
            group: "g:chat".to_owned(),
        },
    );
    assert_eq!(
        sup_effects,
        vec![RemovalEffect::QueryHistory { app: app.clone() }]
    );

    // Also queue an unresolved tag while probing.
    let _ = step_preboot_history(
        &mut tracker,
        RemovalEvent::Remove {
            app: app.clone(),
            seq: 11,
            known_pairs: Vec::new(),
            unresolved_tags: vec!["missed-tag".to_owned()],
        },
    );

    // Failure #1 transitions to `RetryWait` while preserving BOTH `pending_tags` and `pending_groups`.
    assert!(
        step_preboot_history(
            &mut tracker,
            RemovalEvent::HistoryLoadFailed { app: app.clone() }
        )
        .is_empty()
    );
    assert_eq!(
        tracker.state_for(&app),
        Some(&AppPrebootState::RetryWait {
            pending_tags: vec![("missed-tag".to_owned(), 11)],
            pending_groups: vec![("g:chat".to_owned(), 10)],
            failures: 1,
        })
    );

    // Next removal promotes `RetryWait -> Probing` and re-emits `QueryHistory`; when `HistoryLoaded`
    // succeeds, BOTH the preserved `missed-tag` AND preboot entries in `g:chat` are emitted!
    let retry_effects = step_preboot_history(
        &mut tracker,
        RemovalEvent::Remove {
            app: app.clone(),
            seq: 12,
            known_pairs: vec![("known-only".to_owned(), DEFAULT_GROUP.to_owned())],
            unresolved_tags: Vec::new(),
        },
    );
    assert!(retry_effects.contains(&RemovalEffect::QueryHistory { app: app.clone() }));

    let resolved = step_preboot_history(
        &mut tracker,
        RemovalEvent::HistoryLoaded {
            app: app.clone(),
            entries: vec![
                ("missed-tag".to_owned(), "g:custom".to_owned()),
                ("preboot-chat-old".to_owned(), "g:chat".to_owned()),
                ("kept-other".to_owned(), "g:other".to_owned()),
            ],
        },
    );
    assert_eq!(
        resolved,
        vec![
            RemovalEffect::RemoveGroupedTag {
                app: app.clone(),
                seq: 11,
                tag: "missed-tag".to_owned(),
                group: "g:custom".to_owned(),
            },
            RemovalEffect::RemoveGroupedTag {
                app: app.clone(),
                seq: 10,
                tag: "preboot-chat-old".to_owned(),
                group: "g:chat".to_owned(),
            },
        ]
    );

    // Verify retry cap (`PREBOOT_PROBE_MAX_RETRIES = 3`) transitions permanently to `GiveUp`.
    let broken_app = "com.example.broken".to_owned();
    for attempt in 1..=PREBOOT_PROBE_MAX_RETRIES {
        let ev = step_preboot_history(
            &mut tracker,
            RemovalEvent::Remove {
                app: broken_app.clone(),
                seq: u64::from(attempt),
                known_pairs: Vec::new(),
                unresolved_tags: vec!["u".to_owned()],
            },
        );
        assert!(ev.contains(&RemovalEffect::QueryHistory {
            app: broken_app.clone()
        }));
        let _ = step_preboot_history(
            &mut tracker,
            RemovalEvent::HistoryLoadFailed {
                app: broken_app.clone(),
            },
        );
    }
    assert_eq!(
        tracker.state_for(&broken_app),
        Some(&AppPrebootState::GiveUp)
    );
    let after_give_up = step_preboot_history(
        &mut tracker,
        RemovalEvent::Remove {
            app: broken_app.clone(),
            seq: 99,
            known_pairs: Vec::new(),
            unresolved_tags: vec!["u2".to_owned()],
        },
    );
    assert!(
        !after_give_up
            .iter()
            .any(|e| matches!(e, RemovalEffect::QueryHistory { .. })),
        "GiveUp must stop re-querying GetHistoryWithId"
    );
}

#[test]
fn worker_gate_backoff_and_bounded_queue_coalescer_bound_failures_and_memory() {
    let mut gate = WorkerGateState::default();
    assert_eq!(
        step_worker_gate(&mut gate, WorkerGateEvent::AcquireForSend),
        WorkerGateDecision::SpawnNow { prior_failures: 0 }
    );
    step_worker_gate(
        &mut gate,
        WorkerGateEvent::SpawnFailed { prior_failures: 0 },
    );
    assert_eq!(
        gate,
        WorkerGateState::Cooldown {
            remaining_skips: WORKER_SPAWN_COOLDOWN_CALLS,
            failures: 1,
        }
    );
    for _ in 0..WORKER_SPAWN_COOLDOWN_CALLS {
        assert_eq!(
            step_worker_gate(&mut gate, WorkerGateEvent::AcquireForSend),
            WorkerGateDecision::DropDisabled
        );
    }
    assert_eq!(
        step_worker_gate(&mut gate, WorkerGateEvent::AcquireForSend),
        WorkerGateDecision::SpawnNow { prior_failures: 1 }
    );

    // Unexpected worker channel disconnect enters cooldown and disables at `WORKER_SPAWN_MAX_FAILURES`.
    step_worker_gate(&mut gate, WorkerGateEvent::SpawnSucceeded);
    step_worker_gate(
        &mut gate,
        WorkerGateEvent::ChannelDisconnected { prior_failures: 1 },
    );
    assert_eq!(
        gate,
        WorkerGateState::Cooldown {
            remaining_skips: WORKER_SPAWN_COOLDOWN_CALLS,
            failures: 2,
        }
    );

    // Apartment failure immediately marks `Disabled` so no further threads spawn.
    step_worker_gate(&mut gate, WorkerGateEvent::SpawnSucceeded);
    assert_eq!(gate, WorkerGateState::Active);
    step_worker_gate(&mut gate, WorkerGateEvent::ApartmentFailed);
    assert_eq!(gate, WorkerGateState::Disabled);
    assert_eq!(
        step_worker_gate(&mut gate, WorkerGateEvent::AcquireForSend),
        WorkerGateDecision::DropDisabled
    );

    // Queue & effect coalescers merge same-app bursts and bound length to `REMOVAL_QUEUE_CAP`.
    let mut overflow = Vec::new();
    for i in 0..(REMOVAL_QUEUE_CAP + 10) {
        coalesce_queued_event(
            &mut overflow,
            RemovalEvent::Remove {
                app: "com.example.app".to_owned(),
                seq: i as u64,
                known_pairs: Vec::new(),
                unresolved_tags: vec![format!("tab-{i}")],
            },
            4,
        );
    }
    assert_eq!(overflow.len(), 1);
    coalesce_queued_event(
        &mut overflow,
        RemovalEvent::RemoveGroup {
            app: "com.example.app".to_owned(),
            seq: 500,
            group: "g:one".to_owned(),
            detached_tags: vec!["a".to_owned()],
        },
        2,
    );
    coalesce_queued_event(
        &mut overflow,
        RemovalEvent::RemoveGroup {
            app: "com.example.app".to_owned(),
            seq: 501,
            group: "g:one".to_owned(),
            detached_tags: vec!["b".to_owned()],
        },
        2,
    );
    assert_eq!(overflow.len(), 2);

    let mut effects = Vec::new();
    coalesce_removal_effects(
        &mut effects,
        0,
        vec![
            RemovalEffect::RemoveGroup {
                app: "com.example.app".to_owned(),
                seq: 1,
                group: "g:one".to_owned(),
                detached_tags: vec!["a".to_owned()],
            },
            RemovalEffect::RemoveGroup {
                app: "com.example.app".to_owned(),
                seq: 3,
                group: "g:one".to_owned(),
                detached_tags: vec!["b".to_owned()],
            },
        ],
    );
    assert_eq!(
        effects,
        vec![RemovalEffect::RemoveGroup {
            app: "com.example.app".to_owned(),
            seq: 3,
            group: "g:one".to_owned(),
            detached_tags: vec!["a".to_owned(), "b".to_owned()],
        }]
    );
}

#[test]
fn posted_tracker_reserves_pre_show_seq_survives_retention_eviction_and_tracks_cross_group_replace()
{
    let mut tracker = PostedTracker::new();
    let (applied, _) = tracker.set_limit(1);
    assert_eq!(applied, 1);

    // 1. Cross-group same-tag replacement: ungrouped `"same-tag"` replaced by `"g:team"` keeps
    //    `("same-tag", "rune")` in `known_pairs` when `plan_remove` later runs.
    tracker.insert("id-1".into(), "same-tag".into(), 1i64);
    let displaced =
        tracker.insert_grouped("id-1b".into(), "same-tag".into(), "g:team".into(), 2i64);
    assert_eq!(displaced.len(), 1);
    assert_eq!(displaced[0].group, DEFAULT_GROUP);

    let (remove_seq, removed, known_pairs, unresolved) = tracker.plan_remove(&["same-tag"]);
    assert_eq!(removed.len(), 1);
    assert!(unresolved.is_empty());
    assert!(known_pairs.contains(&("same-tag".to_owned(), "g:team".to_owned())));
    assert!(known_pairs.contains(&("same-tag".to_owned(), DEFAULT_GROUP.to_owned())));

    // 2. Pre-Show sequence reservation protects in-flight `Show` and rolls back cleanly on error.
    let failed_seq = tracker.reserve_post_seq("same-tag", "g:team");
    assert!(tracker.has_tag_posted_after("same-tag", "g:team", remove_seq));
    tracker.cancel_reserved_post(failed_seq, "same-tag", "g:team");
    assert!(!tracker.has_tag_posted_after("same-tag", "g:team", remove_seq));

    // 3. Committed post sequence survives `set_limit(1)` handle eviction (`post_ledger` is independent).
    let committed_seq = tracker.reserve_post_seq("same-tag", "g:team");
    let _ = tracker.commit_post(
        committed_seq,
        "id-2".into(),
        "same-tag".into(),
        "g:team".into(),
        3i64,
    );
    // Evict `"same-tag"` from `entries` by inserting another toast at `limit == 1`.
    let evicted = tracker.insert_grouped(
        "id-other".into(),
        "other-tag".into(),
        "g:other".into(),
        4i64,
    );
    assert_eq!(evicted.len(), 1);
    assert_eq!(evicted[0].tag, "same-tag");
    assert_eq!(tracker.id_for_tag("same-tag"), None);
    // Despite handle eviction from `entries`, `post_ledger` still protects `"same-tag"` > `remove_seq`!
    assert!(tracker.has_tag_posted_after("same-tag", "g:team", remove_seq));
    assert!(tracker.has_group_posted_after("g:team", remove_seq));

    let (grp_seq, _, detached_tags) = tracker.plan_remove_group("g:team");
    assert_eq!(detached_tags, vec!["same-tag".to_owned()]);
    assert!(!tracker.has_group_posted_after("g:team", grp_seq));
}

#[test]
fn activation_gate_suppresses_late_clicks_and_remove_tag_in_group_targets_exact_group() {
    use super::super::removal::ActivationGate;

    let tracker_init = PrebootHistoryTracker::new();
    assert_eq!(tracker_init, PrebootHistoryTracker::default());

    let gate_a = ActivationGate::new();
    let callback_gate_a = gate_a.clone();
    let gate_b = ActivationGate::new();
    let callback_gate_b = gate_b.clone();

    let mut posted = PostedTracker::new();
    posted.insert_grouped("long-id-a".into(), "tag-a".into(), "g:one".into(), gate_a);
    posted.insert_grouped("long-id-b".into(), "tag-b".into(), "g:two".into(), gate_b);

    assert!(callback_gate_a.is_live());
    assert!(callback_gate_b.is_live());

    // Removing `tag-a` from `g:two` must not touch `tag-a` in `g:one`.
    assert!(posted.remove_tag_in_group("tag-a", "g:two").is_empty());
    assert!(callback_gate_a.is_live());

    // Removing `tag-a` from `g:one` returns its handle and cancelling it immediately suppresses
    // any late activation callback before async `RemoveActivated` runs.
    let removed = posted.remove_tag_in_group("tag-a", "g:one");
    assert_eq!(removed.len(), 1);
    removed[0].handle.cancel();
    assert!(!callback_gate_a.is_live());
    assert!(callback_gate_b.is_live());
}
