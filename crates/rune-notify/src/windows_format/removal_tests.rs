use super::*;

#[test]
fn preboot_history_state_queries_action_center_once_and_reuses_reconciled_groups() {
    let app = "com.example.app".to_owned();
    let mut state = PrebootHistoryState::default();
    assert_eq!(state, PrebootHistoryState::Unprobed);

    // Known in-process removal never queries Action Center history.
    let known_effects = step_preboot_history(
        &mut state,
        RemovalEvent::Remove {
            app: app.clone(),
            seq: 1,
            known_pairs: vec![("in-mem".to_owned(), "g:chat".to_owned())],
            unresolved_tags: Vec::new(),
        },
    );
    assert_eq!(state, PrebootHistoryState::Unprobed);
    assert_eq!(
        known_effects,
        vec![RemovalEffect::RemoveGroupedTag {
            app: app.clone(),
            seq: 1,
            tag: "in-mem".to_owned(),
            group: "g:chat".to_owned(),
        }]
    );

    // First unknown-tag batch transitions to `Probing` and requests a single `QueryHistory`.
    let first_unknown = step_preboot_history(
        &mut state,
        RemovalEvent::Remove {
            app: app.clone(),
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
        state,
        PrebootHistoryState::Probing {
            app: app.clone(),
            pending_tags: vec![("tab-alpha".to_owned(), 2), ("preboot-1".to_owned(), 2)],
        }
    );
    assert_eq!(
        first_unknown,
        vec![
            RemovalEffect::RemoveGroupedTag {
                app: app.clone(),
                seq: 2,
                tag: "tab-alpha".to_owned(),
                group: DEFAULT_GROUP.to_owned(),
            },
            RemovalEffect::RemoveGroupedTag {
                app: app.clone(),
                seq: 2,
                tag: "preboot-1".to_owned(),
                group: DEFAULT_GROUP.to_owned(),
            },
            RemovalEffect::QueryHistory { app: app.clone() },
        ]
    );

    // A second unknown-tag event arriving before `HistoryLoaded` coalesces into `pending_tags`
    // without issuing a second `QueryHistory`.
    let queued_while_probing = step_preboot_history(
        &mut state,
        RemovalEvent::Remove {
            app: app.clone(),
            seq: 3,
            known_pairs: Vec::new(),
            unresolved_tags: vec!["tab-beta".to_owned()],
        },
    );
    assert_eq!(
        queued_while_probing,
        vec![RemovalEffect::RemoveGroupedTag {
            app: app.clone(),
            seq: 3,
            tag: "tab-beta".to_owned(),
            group: DEFAULT_GROUP.to_owned(),
        }]
    );

    // `HistoryLoaded` resolves `preboot-1`'s custom group immediately and retains `preboot-2`
    // and `preboot-group-only` for future removals.
    let loaded_effects = step_preboot_history(
        &mut state,
        RemovalEvent::HistoryLoaded {
            app: app.clone(),
            entries: vec![
                ("preboot-1".to_owned(), "g:alerts".to_owned()),
                ("preboot-2".to_owned(), "g:threads".to_owned()),
                ("preboot-group-only".to_owned(), "g:room-7".to_owned()),
                ("tab-alpha".to_owned(), DEFAULT_GROUP.to_owned()),
            ],
        },
    );
    assert_eq!(
        loaded_effects,
        vec![RemovalEffect::RemoveGroupedTag {
            app: app.clone(),
            seq: 2,
            tag: "preboot-1".to_owned(),
            group: "g:alerts".to_owned(),
        }]
    );
    assert_eq!(
        state,
        PrebootHistoryState::Reconciled {
            app: app.clone(),
            entries: vec![
                ("preboot-2".to_owned(), "g:threads".to_owned()),
                ("preboot-group-only".to_owned(), "g:room-7".to_owned()),
            ],
        }
    );

    // Subsequent unknown-tag tab switches never emit `QueryHistory` again, while still resolving
    // remaining preboot custom groups in O(1).
    let repeat_tab_switch = step_preboot_history(
        &mut state,
        RemovalEvent::Remove {
            app: app.clone(),
            seq: 4,
            known_pairs: Vec::new(),
            unresolved_tags: vec!["tab-gamma".to_owned(), "preboot-2".to_owned()],
        },
    );
    assert!(
        !repeat_tab_switch
            .iter()
            .any(|e| matches!(e, RemovalEffect::QueryHistory { .. })),
        "reconciled worker must never re-scan GetHistoryWithId"
    );
    assert_eq!(
        repeat_tab_switch,
        vec![
            RemovalEffect::RemoveGroupedTag {
                app: app.clone(),
                seq: 4,
                tag: "tab-gamma".to_owned(),
                group: DEFAULT_GROUP.to_owned(),
            },
            RemovalEffect::RemoveGroupedTag {
                app: app.clone(),
                seq: 4,
                tag: "preboot-2".to_owned(),
                group: DEFAULT_GROUP.to_owned(),
            },
            RemovalEffect::RemoveGroupedTag {
                app: app.clone(),
                seq: 4,
                tag: "preboot-2".to_owned(),
                group: "g:threads".to_owned(),
            },
        ]
    );

    // `RemoveGroup` drains matching preboot entries into `detached_tags`.
    let group_effects = step_preboot_history(
        &mut state,
        RemovalEvent::RemoveGroup {
            app: app.clone(),
            seq: 5,
            group: "g:room-7".to_owned(),
            detached_tags: vec!["live-in-room-7".to_owned()],
        },
    );
    assert_eq!(
        group_effects,
        vec![RemovalEffect::RemoveGroup {
            app: app.clone(),
            seq: 5,
            group: "g:room-7".to_owned(),
            detached_tags: vec!["live-in-room-7".to_owned(), "preboot-group-only".to_owned(),],
        }]
    );
    assert_eq!(
        state,
        PrebootHistoryState::Reconciled {
            app,
            entries: Vec::new(),
        }
    );
}

#[test]
fn preboot_history_retry_on_failure_and_batch_coalescing_preserve_causal_seq() {
    let app = "com.example.retry".to_owned();
    let mut state = PrebootHistoryState::default();

    let first = step_preboot_history(
        &mut state,
        RemovalEvent::Remove {
            app: app.clone(),
            seq: 1,
            known_pairs: Vec::new(),
            unresolved_tags: vec!["tag-1".to_owned()],
        },
    );
    assert!(first.contains(&RemovalEffect::QueryHistory { app: app.clone() }));

    // Transient `GetHistoryWithId` failure resets to `Unprobed` so the next call retries.
    assert!(
        step_preboot_history(
            &mut state,
            RemovalEvent::HistoryLoadFailed { app: app.clone() }
        )
        .is_empty()
    );
    assert_eq!(state, PrebootHistoryState::Unprobed);

    // Batch coalescing merges duplicate unprocessed `(app, tag, group)` removals using max `seq`
    // without touching already-processed prefix entries (`0..from_idx`).
    let mut batch = vec![RemovalEffect::RemoveGroupedTag {
        app: app.clone(),
        seq: 1,
        tag: "already-executed".to_owned(),
        group: DEFAULT_GROUP.to_owned(),
    }];
    coalesce_removal_effects(
        &mut batch,
        1,
        vec![
            RemovalEffect::RemoveGroupedTag {
                app: app.clone(),
                seq: 2,
                tag: "already-executed".to_owned(),
                group: DEFAULT_GROUP.to_owned(),
            },
            RemovalEffect::RemoveGroupedTag {
                app: app.clone(),
                seq: 3,
                tag: "dup-tab".to_owned(),
                group: DEFAULT_GROUP.to_owned(),
            },
            RemovalEffect::RemoveGroupedTag {
                app: app.clone(),
                seq: 7,
                tag: "dup-tab".to_owned(),
                group: DEFAULT_GROUP.to_owned(),
            },
            RemovalEffect::QueryHistory { app: app.clone() },
            RemovalEffect::QueryHistory { app: app.clone() },
        ],
    );
    assert_eq!(
        batch,
        vec![
            RemovalEffect::RemoveGroupedTag {
                app: app.clone(),
                seq: 1,
                tag: "already-executed".to_owned(),
                group: DEFAULT_GROUP.to_owned(),
            },
            RemovalEffect::RemoveGroupedTag {
                app: app.clone(),
                seq: 2,
                tag: "already-executed".to_owned(),
                group: DEFAULT_GROUP.to_owned(),
            },
            RemovalEffect::RemoveGroupedTag {
                app: app.clone(),
                seq: 7,
                tag: "dup-tab".to_owned(),
                group: DEFAULT_GROUP.to_owned(),
            },
            RemovalEffect::QueryHistory { app },
        ]
    );
}

#[test]
fn posted_tracker_plan_remove_preserves_evicted_custom_groups_and_post_after_remove_seq() {
    let mut tracker = PostedTracker::new();
    let (applied, _) = tracker.set_limit(2);
    assert_eq!(applied, 2);

    // Insert 3 custom-group toasts so `t-old` is evicted from click-handler retention.
    tracker.insert_grouped("id-old".into(), "t-old".into(), "g:custom".into(), 10i64);
    tracker.insert_grouped("id-keep".into(), "t-keep".into(), "g:custom".into(), 20i64);
    let evicted = tracker.insert_grouped("id-new".into(), "t-new".into(), "g:other".into(), 30i64);
    assert_eq!(evicted.len(), 1);
    assert_eq!(evicted[0].tag, "t-old");

    // `plan_remove` resolves both live `t-keep` and evicted `t-old` without classifying either as unresolved.
    let (remove_seq, removed, known_pairs, unresolved) =
        tracker.plan_remove(&["t-old", "t-keep", "t-keep", "never-posted"]);
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0].tag, "t-keep");
    assert_eq!(
        known_pairs,
        vec![
            ("t-old".to_owned(), "g:custom".to_owned()),
            ("t-keep".to_owned(), "g:custom".to_owned()),
        ]
    );
    assert_eq!(unresolved, vec!["never-posted".to_owned()]);
    assert!(!tracker.has_tag_posted_after("t-keep", "g:custom", remove_seq));

    // Re-posting `t-keep` after `plan_remove` advances its causal sequence above `remove_seq`,
    // protecting the newly posted toast from a delayed background removal.
    tracker.insert_grouped(
        "id-keep-2".into(),
        "t-keep".into(),
        "g:custom".into(),
        40i64,
    );
    assert!(tracker.has_tag_posted_after("t-keep", "g:custom", remove_seq));
    assert!(tracker.has_group_posted_after("g:custom", remove_seq));
    assert!(!tracker.has_group_posted_after("g:other", remove_seq));

    let (group_seq, group_removed, detached_tags) = tracker.plan_remove_group("g:custom");
    assert!(group_seq > remove_seq);
    assert_eq!(group_removed.len(), 1);
    assert_eq!(detached_tags, vec!["t-keep".to_owned()]);
    assert!(!tracker.has_group_posted_after("g:custom", group_seq));
}
