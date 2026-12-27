use super::*;
use crate::taskbar::{Taskbar, TaskbarProgress};

#[test]
fn desktop_id_normalization_and_launcher_uri_formatting() {
    assert_eq!(normalize_desktop_id("com.example.App").as_deref(), Some("com.example.App"));
    assert_eq!(normalize_desktop_id("  com.example.App  ").as_deref(), Some("com.example.App"));
    assert_eq!(
        normalize_desktop_id("ai.opencode.desktop").as_deref(),
        Some("ai.opencode.desktop")
    );
    assert_eq!(
        normalize_desktop_id("org.telegram.desktop").as_deref(),
        Some("org.telegram.desktop")
    );
    assert_eq!(normalize_desktop_id("opencode-rune").as_deref(), Some("opencode-rune"));
    assert_eq!(normalize_desktop_id("codenomad").as_deref(), Some("codenomad"));
    assert_eq!(normalize_desktop_id("my-app_v2").as_deref(), Some("my-app_v2"));

    assert_eq!(
        normalize_desktop_id_override("com.example.App").as_deref(),
        Some("com.example.App")
    );
    assert_eq!(
        normalize_desktop_id_override("com.example.App.desktop").as_deref(),
        Some("com.example.App")
    );
    assert_eq!(
        normalize_desktop_id_override("  org.gnome.Notes.desktop ").as_deref(),
        Some("org.gnome.Notes")
    );
    assert_eq!(
        normalize_desktop_id_override("opencode-rune.desktop").as_deref(),
        Some("opencode-rune")
    );
    assert_eq!(
        normalize_desktop_id_override("ai.opencode.desktop.desktop").as_deref(),
        Some("ai.opencode.desktop")
    );
    assert_eq!(
        normalize_desktop_id_override("foo.desktop.desktop").as_deref(),
        Some("foo.desktop")
    );
    assert_eq!(normalize_desktop_id_override("foo .desktop"), None);
    assert_eq!(normalize_desktop_id_override("..desktop"), None);

    assert_eq!(
        launcher_app_uri("com.example.App").as_deref(),
        Some("application://com.example.App.desktop")
    );
    assert_eq!(
        launcher_app_uri("opencode-rune").as_deref(),
        Some("application://opencode-rune.desktop")
    );
    assert_eq!(
        launcher_app_uri("ai.opencode.desktop").as_deref(),
        Some("application://ai.opencode.desktop.desktop")
    );
    assert_eq!(
        launcher_app_uri("  org.telegram.desktop ").as_deref(),
        Some("application://org.telegram.desktop.desktop")
    );

    for bad in [
        "",
        "   ",
        ".desktop",
        ".hidden",
        "../escape",
        "com..example",
        "com/example/App",
        "com\\example\\App",
        "bad id",
        "bad\tid",
        "bad\nid",
        "bad\0id",
        "application://com.example.App.desktop",
    ] {
        assert_eq!(normalize_desktop_id(bad), None, "expected None for {bad:?}");
        assert_eq!(normalize_desktop_id_override(bad), None, "expected None override for {bad:?}");
        assert_eq!(launcher_app_uri(bad), None, "expected None URI for {bad:?}");
    }
}

#[test]
fn desktop_id_resolution_precedence() {
    assert_eq!(
        resolve_desktop_id(Some("win.id"), Some("override.id"), Some("proc.id")).as_deref(),
        Some("win.id")
    );
    assert_eq!(
        resolve_desktop_id(Some("ai.opencode.desktop"), Some("override.id"), Some("proc.id"))
            .as_deref(),
        Some("ai.opencode.desktop")
    );
    assert_eq!(
        resolve_desktop_id(Some("   "), Some("override.id.desktop"), Some("proc.id")).as_deref(),
        Some("override.id")
    );
    assert_eq!(
        resolve_desktop_id(None, Some("ai.opencode.desktop.desktop"), Some("proc.id")).as_deref(),
        Some("ai.opencode.desktop")
    );
    assert_eq!(
        resolve_desktop_id(None, Some("bad/id"), Some("proc.id")).as_deref(),
        Some("proc.id")
    );
    assert_eq!(
        resolve_desktop_id(None, None, Some("ai.opencode.desktop")).as_deref(),
        Some("ai.opencode.desktop")
    );
    assert_eq!(resolve_desktop_id(None, None, None), None);
}

#[test]
fn dbus_paths_and_coordinator_bus_names_are_valid_and_deterministic() {
    let ids = [
        "com.example.App",
        "ai.opencode.desktop",
        "ai.opencode",
        "codenomad",
        "0-leading-digit",
        "a-b.c_d",
        "com.example.Other",
    ];
    let mut names = std::collections::HashSet::new();
    let mut paths = std::collections::HashSet::new();

    for id in ids {
        let lp = launcher_object_path(id).expect("valid launcher object path");
        assert!(lp.starts_with("/com/canonical/unity/launcherentry/e"));
        assert_eq!(launcher_object_path(id).as_deref(), Some(lp.as_str()));

        let bn = coordinator_bus_name(id).expect("valid bus name");
        assert!(bn.starts_with("dev.rune.TaskbarBadge.e"));
        assert!(bn.len() <= 255);
        assert!(bn.split('.').all(|seg| {
            !seg.is_empty()
                && !seg.starts_with(|c: char| c.is_ascii_digit())
                && seg.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }));

        let cp = coordinator_object_path(id).expect("valid coordinator path");
        assert!(cp.starts_with("/dev/rune/TaskbarBadge/e"));
        assert!(cp.split('/').skip(1).all(|seg| {
            !seg.is_empty() && seg.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }));

        assert!(names.insert(bn), "bus name collision for {id}");
        assert!(paths.insert(lp), "object path collision for {id}");
    }

    assert_eq!(launcher_object_path(""), None);
    assert_eq!(coordinator_bus_name("bad/id"), None);
    assert_eq!(coordinator_object_path(".."), None);
}

#[test]
fn properties_dict_encodes_count_progress_and_urgent_per_unity_spec() {
    let empty = LauncherEntryState::EMPTY.encode_properties();
    assert_eq!(
        empty,
        [
            ("count", LauncherValue::I64(0)),
            ("count-visible", LauncherValue::Bool(false)),
            ("progress", LauncherValue::F64(0.0)),
            ("progress-visible", LauncherValue::Bool(false)),
            ("urgent", LauncherValue::Bool(false)),
        ]
    );

    let badge = LauncherEntryState::from_taskbar(&Taskbar::new().badge(7, "7 unread")).encode_properties();
    assert_eq!(
        badge,
        [
            ("count", LauncherValue::I64(7)),
            ("count-visible", LauncherValue::Bool(true)),
            ("progress", LauncherValue::F64(0.0)),
            ("progress-visible", LauncherValue::Bool(false)),
            ("urgent", LauncherValue::Bool(false)),
        ]
    );

    let busy = LauncherEntryState::from_taskbar(&Taskbar::new().progress(TaskbarProgress::Busy)).encode_properties();
    assert_eq!(
        busy,
        [
            ("count", LauncherValue::I64(0)),
            ("count-visible", LauncherValue::Bool(false)),
            ("progress", LauncherValue::F64(0.0)),
            ("progress-visible", LauncherValue::Bool(true)),
            ("urgent", LauncherValue::Bool(false)),
        ]
    );

    let paused = LauncherEntryState::from_taskbar(&Taskbar::new().progress(TaskbarProgress::Paused)).encode_properties();
    assert_eq!(
        paused,
        [
            ("count", LauncherValue::I64(0)),
            ("count-visible", LauncherValue::Bool(false)),
            ("progress", LauncherValue::F64(1.0)),
            ("progress-visible", LauncherValue::Bool(true)),
            ("urgent", LauncherValue::Bool(false)),
        ]
    );

    let error = LauncherEntryState::from_taskbar(
        &Taskbar::new().badge(2, "2 failed").progress(TaskbarProgress::Error),
    )
    .encode_properties();
    assert_eq!(
        error,
        [
            ("count", LauncherValue::I64(2)),
            ("count-visible", LauncherValue::Bool(true)),
            ("progress", LauncherValue::F64(1.0)),
            ("progress-visible", LauncherValue::Bool(true)),
            ("urgent", LauncherValue::Bool(true)),
        ]
    );

    // D-Bus interface/member constants match Unity LauncherEntry and coordinator contracts.
    assert_eq!(LAUNCHER_INTERFACE, "com.canonical.Unity.LauncherEntry");
    assert_eq!(LAUNCHER_SIGNAL, "Update");
    assert_eq!(AGGREGATOR_NAMESPACE, "dev.rune.TaskbarBadge");
    assert_eq!(AGGREGATOR_INTERFACE, "dev.rune.TaskbarBadge.Aggregator");

    // Wire round-trip preserves count, progress rank, and urgency; negative counts clamp to 0.
    let err_state = LauncherEntryState { count: 5, progress: TaskbarProgress::Error, urgent: true };
    let (wc, wr, wu) = err_state.to_wire();
    assert_eq!((wc, wr, wu), (5, 3, true));
    assert_eq!(LauncherEntryState::from_wire(wc, wr, wu), err_state);

    let clamped = LauncherEntryState::from_wire(-99, 250, false);
    assert_eq!(clamped.count, 0);
    assert_eq!(clamped.progress, TaskbarProgress::Error);
    assert!(clamped.urgent);

    // Multi-window sum beyond u32::MAX stays exact in i64 and saturates safely at i64::MAX.
    let big = LauncherEntryState { count: i64::from(u32::MAX), ..LauncherEntryState::EMPTY };
    assert_eq!(big.merge(big).count, i64::from(u32::MAX) * 2);
    let max = LauncherEntryState { count: i64::MAX, ..LauncherEntryState::EMPTY };
    assert_eq!(max.merge(big).count, i64::MAX);
}

#[test]
fn single_process_multi_window_aggregation_and_close_transitions() {
    let proc_id = Some("com.example.App");
    let mut agg = WindowAggregator::default();

    // Lazy: default state on unseen window emits nothing.
    assert!(agg.set(1, &Taskbar::default(), proc_id).is_empty());
    assert!(agg.remove(1, proc_id).is_empty());

    // Window 1 shows badge 3 + Busy.
    assert_eq!(
        agg.set(1, &Taskbar::new().badge(3, "3").progress(TaskbarProgress::Busy), proc_id),
        vec![LauncherUpdate {
            desktop_id: "com.example.App".into(),
            state: LauncherEntryState { count: 3, progress: TaskbarProgress::Busy, urgent: false },
        }]
    );

    // Duplicate call with identical aggregate emits nothing.
    assert!(
        agg.set(1, &Taskbar::new().badge(3, "different description").progress(TaskbarProgress::Busy), proc_id)
            .is_empty()
    );

    // Window 2 adds badge 5 + Error -> summed count 8, highest progress Error, urgent true.
    assert_eq!(
        agg.set(2, &Taskbar::new().badge(5, "5").progress(TaskbarProgress::Error), proc_id),
        vec![LauncherUpdate {
            desktop_id: "com.example.App".into(),
            state: LauncherEntryState { count: 8, progress: TaskbarProgress::Error, urgent: true },
        }]
    );

    // Window 3 adds badge 0 + Paused -> Error still dominates, count unchanged -> deduplicated.
    assert!(agg.set(3, &Taskbar::new().progress(TaskbarProgress::Paused), proc_id).is_empty());

    // Closing window 2 subtracts 5 and steps progress down from Error to Paused (urgent clears).
    assert_eq!(
        agg.remove(2, proc_id),
        vec![LauncherUpdate {
            desktop_id: "com.example.App".into(),
            state: LauncherEntryState { count: 3, progress: TaskbarProgress::Paused, urgent: false },
        }]
    );

    // Closing window 3 drops progress from Paused to Busy, count stays 3.
    assert_eq!(
        agg.remove(3, proc_id),
        vec![LauncherUpdate {
            desktop_id: "com.example.App".into(),
            state: LauncherEntryState { count: 3, progress: TaskbarProgress::Busy, urgent: false },
        }]
    );

    // Closing the last window publishes cleared state (`count = 0, count-visible = false`).
    assert_eq!(
        agg.remove(1, proc_id),
        vec![LauncherUpdate {
            desktop_id: "com.example.App".into(),
            state: LauncherEntryState::EMPTY,
        }]
    );

    // Repeated remove / default set emits nothing further.
    assert!(agg.remove(1, proc_id).is_empty());
    assert!(agg.set(4, &Taskbar::default(), proc_id).is_empty());
}

#[test]
fn per_window_app_id_and_runtime_desktop_override_rekey_cleanly() {
    let proc_id = Some("com.example.Main");
    let mut agg = WindowAggregator::default();

    assert!(agg.register_window_app_id(2, "com.example.Helper", proc_id).is_empty());
    assert_eq!(
        agg.set(1, &Taskbar::new().badge(2, "main"), proc_id),
        vec![LauncherUpdate {
            desktop_id: "com.example.Main".into(),
            state: LauncherEntryState { count: 2, progress: TaskbarProgress::None, urgent: false },
        }]
    );
    assert_eq!(
        agg.set(2, &Taskbar::new().badge(4, "helper"), proc_id),
        vec![LauncherUpdate {
            desktop_id: "com.example.Helper".into(),
            state: LauncherEntryState { count: 4, progress: TaskbarProgress::None, urgent: false },
        }]
    );

    // Overriding process desktop ID moves window 1 (clearing Main and publishing Custom) without
    // disturbing window 2's explicit per-window override.
    assert_eq!(
        agg.set_desktop_id_override("com.example.Custom", proc_id),
        vec![
            LauncherUpdate {
                desktop_id: "com.example.Custom".into(),
                state: LauncherEntryState { count: 2, progress: TaskbarProgress::None, urgent: false },
            },
            LauncherUpdate {
                desktop_id: "com.example.Main".into(),
                state: LauncherEntryState::EMPTY,
            },
        ]
    );

    // Clearing the override (blank string) moves window 1 back to process app_id.
    assert_eq!(
        agg.set_desktop_id_override("   ", proc_id),
        vec![
            LauncherUpdate {
                desktop_id: "com.example.Custom".into(),
                state: LauncherEntryState::EMPTY,
            },
            LauncherUpdate {
                desktop_id: "com.example.Main".into(),
                state: LauncherEntryState { count: 2, progress: TaskbarProgress::None, urgent: false },
            },
        ]
    );

    // Missing desktop ID degrades as a no-op; configuring one later publishes live window state.
    let mut no_id = WindowAggregator::default();
    assert!(no_id.set(10, &Taskbar::new().badge(6, "pending"), None).is_empty());
    assert_eq!(
        no_id.set_desktop_id_override("com.example.Late", None),
        vec![LauncherUpdate {
            desktop_id: "com.example.Late".into(),
            state: LauncherEntryState { count: 6, progress: TaskbarProgress::None, urgent: false },
        }]
    );

    // Reverse-DNS app IDs ending in `.desktop` keep their trailing `.desktop` segment across
    // process app_id, per-window app_id, and explicit `.desktop` filename overrides (never
    // double-stripped or double-appended).
    let mut rdns = WindowAggregator::default();
    let updates = rdns.set(1, &Taskbar::new().badge(3, "unread"), Some("ai.opencode.desktop"));
    assert_eq!(
        updates,
        vec![LauncherUpdate {
            desktop_id: "ai.opencode.desktop".into(),
            state: LauncherEntryState { count: 3, progress: TaskbarProgress::None, urgent: false },
        }]
    );
    assert_eq!(
        launcher_app_uri(&updates[0].desktop_id).as_deref(),
        Some("application://ai.opencode.desktop.desktop")
    );

    // Explicit `.desktop` filename overrides strip at most one `.desktop` suffix.
    let overridden = rdns.set_desktop_id_override("opencode-rune.desktop", Some("ai.opencode.desktop"));
    assert_eq!(
        overridden,
        vec![
            LauncherUpdate {
                desktop_id: "ai.opencode.desktop".into(),
                state: LauncherEntryState::EMPTY,
            },
            LauncherUpdate {
                desktop_id: "opencode-rune".into(),
                state: LauncherEntryState { count: 3, progress: TaskbarProgress::None, urgent: false },
            },
        ]
    );
    assert_eq!(
        launcher_app_uri(&overridden[1].desktop_id).as_deref(),
        Some("application://opencode-rune.desktop")
    );

    // Explicit `<id>.desktop` override for an ID that ends in `.desktop` keeps the inner segment.
    let restored =
        rdns.set_desktop_id_override("ai.opencode.desktop.desktop", Some("opencode-rune"));
    assert_eq!(
        restored,
        vec![
            LauncherUpdate {
                desktop_id: "ai.opencode.desktop".into(),
                state: LauncherEntryState { count: 3, progress: TaskbarProgress::None, urgent: false },
            },
            LauncherUpdate {
                desktop_id: "opencode-rune".into(),
                state: LauncherEntryState::EMPTY,
            },
        ]
    );
    assert_eq!(
        launcher_app_uri(&restored[0].desktop_id).as_deref(),
        Some("application://ai.opencode.desktop.desktop")
    );

    // Per-window `App::app_id` ending in `.desktop` also preserves the trailing segment.
    let mut win_rdns = WindowAggregator::default();
    assert!(win_rdns.register_window_app_id(2, "ai.opencode.desktop", Some("opencode-rune")).is_empty());
    let win_updates = win_rdns.set(2, &Taskbar::new().badge(1, "alert"), Some("opencode-rune"));
    assert_eq!(
        win_updates,
        vec![LauncherUpdate {
            desktop_id: "ai.opencode.desktop".into(),
            state: LauncherEntryState { count: 1, progress: TaskbarProgress::None, urgent: false },
        }]
    );
    assert_eq!(
        launcher_app_uri(&win_updates[0].desktop_id).as_deref(),
        Some("application://ai.opencode.desktop.desktop")
    );
}

#[test]
fn peer_aggregator_owner_combines_peers_ignores_self_and_handles_disconnects() {
    let me = ":1.10";
    let mut owner = PeerAggregator::new();
    assert_eq!(owner.set_multiprocess(true), vec![PeerAction::AcquireQueuedName]);
    assert_eq!(owner.mode(), PeerMode::Acquiring);
    assert!(
        owner
            .set_local(LauncherEntryState { count: 2, progress: TaskbarProgress::Busy, urgent: false })
            .is_empty()
    );
    assert_eq!(
        owner.on_name_requested(true),
        vec![PeerAction::EmitSignal(LauncherEntryState {
            count: 2,
            progress: TaskbarProgress::Busy,
            urgent: false,
        })]
    );
    assert_eq!(owner.mode(), PeerMode::Owner);

    // Self-report racing promotion must not double-count local state.
    assert!(
        owner
            .on_peer_report(
                me,
                me,
                LauncherEntryState { count: 2, progress: TaskbarProgress::Busy, urgent: false }
            )
            .is_empty()
    );

    // Two remote peers report counts 3 (Paused) and 4 (Error/urgent).
    assert_eq!(
        owner.on_peer_report(
            ":1.20",
            me,
            LauncherEntryState { count: 3, progress: TaskbarProgress::Paused, urgent: false }
        ),
        vec![PeerAction::EmitSignal(LauncherEntryState {
            count: 5,
            progress: TaskbarProgress::Paused,
            urgent: false,
        })]
    );
    assert_eq!(
        owner.on_peer_report(
            ":1.30",
            me,
            LauncherEntryState { count: 4, progress: TaskbarProgress::Error, urgent: true }
        ),
        vec![PeerAction::EmitSignal(LauncherEntryState {
            count: 9,
            progress: TaskbarProgress::Error,
            urgent: true,
        })]
    );

    // Owner's own windows closing keeps remote peers' combined state alive (never wipes).
    assert_eq!(
        owner.set_local(LauncherEntryState::EMPTY),
        vec![PeerAction::EmitSignal(LauncherEntryState {
            count: 7,
            progress: TaskbarProgress::Error,
            urgent: true,
        })]
    );

    // Peer :1.30 crashes (NameOwnerChanged old=":1.30", new="") -> drops to peer :1.20 only.
    assert_eq!(
        owner.on_name_removed(":1.30"),
        vec![PeerAction::EmitSignal(LauncherEntryState {
            count: 3,
            progress: TaskbarProgress::Paused,
            urgent: false,
        })]
    );
    // Unrelated bus disconnect is ignored.
    assert!(owner.on_name_removed(":1.99").is_empty());

    // Peer :1.20 clears cleanly -> drops to EMPTY.
    assert_eq!(
        owner.on_peer_clear(":1.20", me),
        vec![PeerAction::EmitSignal(LauncherEntryState::EMPTY)]
    );
}

#[test]
fn peer_aggregator_promotion_and_successor_handoff() {
    let me = ":1.20";
    let mut peer = PeerAggregator::new();
    assert_eq!(peer.set_multiprocess(true), vec![PeerAction::AcquireQueuedName]);
    assert!(
        peer.set_local(LauncherEntryState { count: 3, progress: TaskbarProgress::None, urgent: false })
            .is_empty()
    );
    assert_eq!(
        peer.on_name_requested(false),
        vec![PeerAction::SendReport(LauncherEntryState {
            count: 3,
            progress: TaskbarProgress::None,
            urgent: false,
        })]
    );
    assert_eq!(peer.mode(), PeerMode::Peer);

    // Redundant local update is deduplicated.
    assert!(
        peer.set_local(LauncherEntryState { count: 3, progress: TaskbarProgress::None, urgent: false })
            .is_empty()
    );

    // Another successor (:1.15) takes ownership -> peer immediately re-reports local state.
    assert_eq!(
        peer.on_owner_changed(":1.15", me),
        vec![PeerAction::SendReport(LauncherEntryState {
            count: 3,
            progress: TaskbarProgress::None,
            urgent: false,
        })]
    );
    assert_eq!(peer.mode(), PeerMode::Peer);

    // When :1.15 exits and D-Bus promotes us (:1.20) -> become Owner and publish local state.
    assert_eq!(
        peer.on_owner_changed(me, me),
        vec![PeerAction::EmitSignal(LauncherEntryState {
            count: 3,
            progress: TaskbarProgress::None,
            urgent: false,
        })]
    );
    assert_eq!(peer.mode(), PeerMode::Owner);

    // Remaining peer (:1.30) re-reports to us -> combined sum 5.
    assert_eq!(
        peer.on_peer_report(
            ":1.30",
            me,
            LauncherEntryState { count: 2, progress: TaskbarProgress::None, urgent: false }
        ),
        vec![PeerAction::EmitSignal(LauncherEntryState {
            count: 5,
            progress: TaskbarProgress::None,
            urgent: false,
        })]
    );

    // Disabling multi-process mode releases the queued name and reverts to local-only state (3).
    assert_eq!(
        peer.set_multiprocess(false),
        vec![
            PeerAction::ReleaseQueuedName,
            PeerAction::EmitSignal(LauncherEntryState {
                count: 3,
                progress: TaskbarProgress::None,
                urgent: false,
            }),
        ]
    );
    assert_eq!(peer.mode(), PeerMode::SingleProcess);

    // Promotion with EMPTY local state still force-emits EMPTY to wipe a crashed owner's badge.
    let mut idle_peer = PeerAggregator::new();
    let _ = idle_peer.set_multiprocess(true);
    assert!(idle_peer.on_name_requested(false).is_empty());
    assert_eq!(
        idle_peer.on_owner_changed(me, me),
        vec![PeerAction::EmitSignal(LauncherEntryState::EMPTY)]
    );
}

#[test]
fn peer_disabling_multiprocess_clears_remote_and_emits_local() {
    let mut peer = PeerAggregator::new();
    let _ = peer.set_multiprocess(true);
    let _ = peer.set_local(LauncherEntryState { count: 4, progress: TaskbarProgress::Paused, urgent: false });
    let _ = peer.on_name_requested(false);
    assert_eq!(
        peer.set_multiprocess(false),
        vec![
            PeerAction::SendClear,
            PeerAction::ReleaseQueuedName,
            PeerAction::EmitSignal(LauncherEntryState {
                count: 4,
                progress: TaskbarProgress::Paused,
                urgent: false,
            }),
        ]
    );
    assert_eq!(peer.mode(), PeerMode::SingleProcess);
}

#[test]
fn dot_badge_emits_zero_count_not_visible_and_preserves_progress() {
    let dot_only = LauncherEntryState::from_taskbar(&Taskbar::new().dot("Unread messages"));
    assert_eq!(dot_only, LauncherEntryState::EMPTY);
    assert_eq!(
        dot_only.encode_properties(),
        [
            ("count", LauncherValue::I64(0)),
            ("count-visible", LauncherValue::Bool(false)),
            ("progress", LauncherValue::F64(0.0)),
            ("progress-visible", LauncherValue::Bool(false)),
            ("urgent", LauncherValue::Bool(false)),
        ]
    );

    let dot_with_progress = LauncherEntryState::from_taskbar(
        &Taskbar::new().dot("Unread").progress(TaskbarProgress::Paused),
    );
    assert_eq!(
        dot_with_progress.encode_properties(),
        [
            ("count", LauncherValue::I64(0)),
            ("count-visible", LauncherValue::Bool(false)),
            ("progress", LauncherValue::F64(1.0)),
            ("progress-visible", LauncherValue::Bool(true)),
            ("urgent", LauncherValue::Bool(false)),
        ]
    );

    // In WindowAggregator, a fresh dot-only window stays lazy, switching from a count to a dot
    // clears count-visible cleanly, and a dot window adds 0 alongside a counted window.
    let proc_id = Some("com.example.Chat");
    let mut agg = WindowAggregator::default();
    assert!(agg.set(1, &Taskbar::new().dot("Unread"), proc_id).is_empty());
    assert_eq!(
        agg.set(1, &Taskbar::new().badge(3, "3 mentions"), proc_id),
        vec![LauncherUpdate {
            desktop_id: "com.example.Chat".into(),
            state: LauncherEntryState { count: 3, progress: TaskbarProgress::None, urgent: false },
        }]
    );
    assert_eq!(
        agg.set(1, &Taskbar::new().dot("Unread"), proc_id),
        vec![LauncherUpdate {
            desktop_id: "com.example.Chat".into(),
            state: LauncherEntryState::EMPTY,
        }]
    );
    assert_eq!(
        agg.set(2, &Taskbar::new().badge(4, "4 mentions"), proc_id),
        vec![LauncherUpdate {
            desktop_id: "com.example.Chat".into(),
            state: LauncherEntryState { count: 4, progress: TaskbarProgress::None, urgent: false },
        }]
    );
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[test]
fn dbus_update_signal_wire_encoding_and_names() {
    use rune_dbus::{ObjectPath, Value, VarDict, validate_interface_name};

    let bus_name = coordinator_bus_name("com.example.App").expect("bus name");
    assert!(validate_interface_name(bus_name.as_str()).is_ok());
    let coord_path = coordinator_object_path("com.example.App").expect("coord path");
    assert!(ObjectPath::try_from(coord_path.as_str()).is_ok());
    let launch_path = launcher_object_path("com.example.App").expect("launch path");
    assert!(ObjectPath::try_from(launch_path.as_str()).is_ok());

    let state = LauncherEntryState {
        count: 12,
        progress: TaskbarProgress::Error,
        urgent: true,
    };
    let msg = crate::taskbar::dbus::build_update_signal("com.example.App", state)
        .expect("valid desktop id")
        .expect("signal message build");
    assert_eq!(msg.header.interface.as_deref(), Some(LAUNCHER_INTERFACE));
    assert_eq!(msg.header.member.as_deref(), Some(LAUNCHER_SIGNAL));
    assert_eq!(msg.header.path.as_deref(), Some(launch_path.as_str()));

    let (app_uri, props): (String, VarDict) =
        msg.decode_body().expect("decode Update(sa{sv})");
    assert_eq!(app_uri, "application://com.example.App.desktop");

    let rdns_launch_path = launcher_object_path("ai.opencode.desktop").expect("rdns launch path");
    let rdns_msg = crate::taskbar::dbus::build_update_signal("ai.opencode.desktop", state)
        .expect("valid reverse-DNS .desktop app id")
        .expect("signal message build");
    assert_eq!(rdns_msg.header.path.as_deref(), Some(rdns_launch_path.as_str()));
    let (rdns_uri, _): (String, VarDict) =
        rdns_msg.decode_body().expect("decode reverse-DNS Update(sa{sv})");
    assert_eq!(rdns_uri, "application://ai.opencode.desktop.desktop");
    assert_eq!(props.len(), 5);

    let count = props.get("count").expect("count");
    assert_eq!(count.value_signature().unwrap().as_str(), "x");
    assert!(matches!(count, Value::I64(12)));

    let count_visible = props.get("count-visible").expect("count-visible");
    assert_eq!(count_visible.value_signature().unwrap().as_str(), "b");
    assert!(matches!(count_visible, Value::Bool(true)));

    let progress = props.get("progress").expect("progress");
    assert_eq!(progress.value_signature().unwrap().as_str(), "d");
    assert!(matches!(progress, Value::F64(p) if (*p - 1.0).abs() < f64::EPSILON));

    let progress_visible = props.get("progress-visible").expect("progress-visible");
    assert_eq!(progress_visible.value_signature().unwrap().as_str(), "b");
    assert!(matches!(progress_visible, Value::Bool(true)));

    let urgent = props.get("urgent").expect("urgent");
    assert_eq!(urgent.value_signature().unwrap().as_str(), "b");
    assert!(matches!(urgent, Value::Bool(true)));
}

#[test]
fn determinate_progress_clamps_deduplicates_encodes_and_merges() {
    assert_eq!(TaskbarProgress::Value(f32::NAN), TaskbarProgress::Value(0.0));
    assert_eq!(TaskbarProgress::Value(-0.0), TaskbarProgress::Value(0.0));
    assert_eq!(TaskbarProgress::Value(-2.5), TaskbarProgress::Value(0.0));
    assert_eq!(TaskbarProgress::Value(2.5), TaskbarProgress::Value(1.0));
    assert_ne!(TaskbarProgress::Value(0.4), TaskbarProgress::Value(0.5));
    assert_ne!(TaskbarProgress::Value(0.0), TaskbarProgress::Busy);

    let tb = Taskbar::new().progress(TaskbarProgress::Value(0.4));
    let props = LauncherEntryState::from_taskbar(&tb).encode_properties();
    assert_eq!(
        props,
        [
            ("count", LauncherValue::I64(0)),
            ("count-visible", LauncherValue::Bool(false)),
            ("progress", LauncherValue::F64(f64::from(0.4_f32))),
            ("progress-visible", LauncherValue::Bool(true)),
            ("urgent", LauncherValue::Bool(false)),
        ]
    );

    let nan_state = LauncherEntryState::from_taskbar(&Taskbar::new().progress(TaskbarProgress::Value(f32::NAN)));
    assert_eq!(nan_state.progress_fields(), (0.0, true));
    let hi_state = LauncherEntryState::from_taskbar(&Taskbar::new().progress(TaskbarProgress::Value(3.0)));
    assert_eq!(hi_state.progress_fields(), (1.0, true));

    // `Value` ranks with `Busy` on the wire and in aggregation, preferring the higher known value.
    let v2 = LauncherEntryState { progress: TaskbarProgress::Value(0.2), ..LauncherEntryState::EMPTY };
    let v6 = LauncherEntryState { progress: TaskbarProgress::Value(0.6), ..LauncherEntryState::EMPTY };
    let busy = LauncherEntryState { progress: TaskbarProgress::Busy, ..LauncherEntryState::EMPTY };
    let paused = LauncherEntryState { progress: TaskbarProgress::Paused, ..LauncherEntryState::EMPTY };
    assert_eq!(v2.to_wire(), (0, 1, false));
    assert_eq!(v2.merge(v6).progress, TaskbarProgress::Value(0.6));
    assert_eq!(v6.merge(v2).progress, TaskbarProgress::Value(0.6));
    assert_eq!(busy.merge(v2).progress, TaskbarProgress::Value(0.2));
    assert_eq!(v2.merge(busy).progress, TaskbarProgress::Value(0.2));
    assert_eq!(v6.merge(paused).progress, TaskbarProgress::Paused);
}
