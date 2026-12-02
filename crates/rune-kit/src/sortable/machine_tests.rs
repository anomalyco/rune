use std::time::Duration;

use super::*;

fn item(id: &str, label: &str, y: f32, h: f32) -> SortableItemLayout {
    SortableItemLayout { id: id.into(), label: label.into(), rect: [0.0, y, 200.0, h] }
}

fn mixed_height_flat_layout() -> SortableLayout {
    // 0: y=0..24 (mid=12), 1: y=28..128 (mid=78), 2: y=132..172 (mid=152)
    SortableLayout {
        groups: vec![SortableGroupLayout {
            id: None,
            label: String::new(),
            header_rect: None,
            body_rect: Some([0.0, 0.0, 200.0, 172.0]),
            collapsed: false,
            items: vec![
                item("a", "Short", 0.0, 24.0),
                item("b", "Tall card", 28.0, 100.0),
                item("c", "Medium", 132.0, 40.0),
            ],
        }],
        viewport_rect: None,
        scroll_offset: 0.0,
        max_scroll: 0.0,
    }
}

fn grouped_layout_with_empty() -> SortableLayout {
    SortableLayout {
        groups: vec![
            SortableGroupLayout {
                id: Some("todo".into()),
                label: "To Do".into(),
                header_rect: Some([0.0, 0.0, 200.0, 24.0]),
                body_rect: Some([0.0, 28.0, 200.0, 100.0]),
                collapsed: false,
                items: vec![
                    item("t1", "Alpha", 28.0, 36.0),  // mid = 46
                    item("t2", "Beta", 68.0, 60.0),   // mid = 98
                ],
            },
            SortableGroupLayout {
                id: Some("empty".into()),
                label: "In Progress".into(),
                header_rect: Some([0.0, 140.0, 200.0, 24.0]),
                body_rect: Some([0.0, 168.0, 200.0, 40.0]),
                collapsed: false,
                items: vec![],
            },
            SortableGroupLayout {
                id: Some("done".into()),
                label: "Done".into(),
                header_rect: Some([0.0, 220.0, 200.0, 24.0]),
                body_rect: Some([0.0, 248.0, 200.0, 84.0]),
                collapsed: false,
                items: vec![
                    item("d1", "Gamma", 248.0, 84.0), // mid = 290
                ],
            },
        ],
        viewport_rect: None,
        scroll_offset: 0.0,
        max_scroll: 0.0,
    }
}

#[test]
fn mixed_height_midpoint_reorder_down_and_up() {
    let layout = mixed_height_flat_layout();
    let mut state = SortableState::new();

    // Drag short item 0 (h=24) past tall item 1 (h=100, mid=78).
    state.step(
        SortableEvent::PointerDown {
            item_id: "a".into(),
            item_label: "Short".into(),
            group: None,
            index: 0,
            point: [50.0, 12.0],
            grab_offset: [50.0, 12.0],
        },
        &layout,
    );
    // Inside slop (<4pt): stays Pressed.
    state.step(SortableEvent::PointerMove { point: [50.0, 14.0], dt_secs: 0.0, repeat: false }, &layout);
    assert!(!state.is_active());

    // At y=77 (just above tall card's midpoint 78): target stays index 0 (no-op).
    state.step(SortableEvent::PointerMove { point: [50.0, 77.0], dt_secs: 0.0, repeat: false }, &layout);
    assert_eq!(state.target(), Some(&SortableTarget { group: None, index: 0, gap: 1, on_header: false }));

    // At y=79 (crossed tall card's midpoint 78): target moves to index 1, visual gap 2.
    state.step(SortableEvent::PointerMove { point: [50.0, 79.0], dt_secs: 0.0, repeat: false }, &layout);
    assert_eq!(state.target(), Some(&SortableTarget { group: None, index: 1, gap: 2, on_header: false }));

    // At y=153 (crossed medium item 2's midpoint 152): target moves to index 2, visual gap 3.
    state.step(SortableEvent::PointerMove { point: [50.0, 153.0], dt_secs: 0.0, repeat: false }, &layout);
    assert_eq!(state.target(), Some(&SortableTarget { group: None, index: 2, gap: 3, on_header: false }));

    // Release commits (0 -> 2).
    let effects: Vec<_> = state.step(SortableEvent::PointerUp { cancelled: false }, &layout).into_iter().collect();
    assert_eq!(
        effects,
        vec![SortableEffect::Commit(SortableMove {
            item_id: "a".into(),
            from_group: None,
            from_index: 0,
            to_group: None,
            to_index: 2,
        })]
    );
    assert_eq!(state.phase(), &SortablePhase::Idle);

    // Dragging upward: item 2 (mid=152) above item 1's midpoint (78) lands at index 1 (gap 1).
    state.step(
        SortableEvent::PointerDown {
            item_id: "c".into(),
            item_label: "Medium".into(),
            group: None,
            index: 2,
            point: [50.0, 152.0],
            grab_offset: [50.0, 20.0],
        },
        &layout,
    );
    state.step(SortableEvent::PointerMove { point: [50.0, 77.0], dt_secs: 0.0, repeat: false }, &layout);
    assert_eq!(state.target(), Some(&SortableTarget { group: None, index: 1, gap: 1, on_header: false }));
    let effects: Vec<_> = state.step(SortableEvent::PointerUp { cancelled: false }, &layout).into_iter().collect();
    assert_eq!(
        effects,
        vec![SortableEffect::Commit(SortableMove {
            item_id: "c".into(),
            from_group: None,
            from_index: 2,
            to_group: None,
            to_index: 1,
        })]
    );
}

#[test]
fn cross_group_pointer_moves_empty_group_header_and_collapsed() {
    let mut layout = grouped_layout_with_empty();
    let mut state = SortableState::new();

    // 1. Drag from "todo" into empty group "empty".
    state.step(
        SortableEvent::PointerDown {
            item_id: "t1".into(),
            item_label: "Alpha".into(),
            group: Some("todo".into()),
            index: 0,
            point: [50.0, 40.0],
            grab_offset: [50.0, 12.0],
        },
        &layout,
    );
    state.step(SortableEvent::PointerMove { point: [50.0, 185.0], dt_secs: 0.0, repeat: false }, &layout);
    assert_eq!(
        state.target(),
        Some(&SortableTarget { group: Some("empty".into()), index: 0, gap: 0, on_header: false })
    );
    let effects: Vec<_> = state.step(SortableEvent::PointerUp { cancelled: false }, &layout).into_iter().collect();
    assert_eq!(
        effects,
        vec![SortableEffect::Commit(SortableMove {
            item_id: "t1".into(),
            from_group: Some("todo".into()),
            from_index: 0,
            to_group: Some("empty".into()),
            to_index: 0,
        })]
    );

    // 2. Drag from "todo" onto "done" group's header -> appends at index 1 with on_header = true.
    state.step(
        SortableEvent::PointerDown {
            item_id: "t1".into(),
            item_label: "Alpha".into(),
            group: Some("todo".into()),
            index: 0,
            point: [50.0, 40.0],
            grab_offset: [50.0, 12.0],
        },
        &layout,
    );
    state.step(SortableEvent::PointerMove { point: [50.0, 232.0], dt_secs: 0.0, repeat: false }, &layout);
    assert_eq!(
        state.target(),
        Some(&SortableTarget { group: Some("done".into()), index: 1, gap: 1, on_header: true })
    );
    let effects: Vec<_> = state.step(SortableEvent::PointerUp { cancelled: false }, &layout).into_iter().collect();
    assert_eq!(
        effects,
        vec![SortableEffect::Commit(SortableMove {
            item_id: "t1".into(),
            from_group: Some("todo".into()),
            from_index: 0,
            to_group: Some("done".into()),
            to_index: 1,
        })]
    );

    // 3. Dragging item 1 of "todo" upward onto its OWN header lands at index 0 (start of "todo").
    state.step(
        SortableEvent::PointerDown {
            item_id: "t2".into(),
            item_label: "Beta".into(),
            group: Some("todo".into()),
            index: 1,
            point: [50.0, 98.0],
            grab_offset: [50.0, 30.0],
        },
        &layout,
    );
    state.step(SortableEvent::PointerMove { point: [50.0, 10.0], dt_secs: 0.0, repeat: false }, &layout);
    assert_eq!(
        state.target(),
        Some(&SortableTarget { group: Some("todo".into()), index: 0, gap: 0, on_header: false })
    );
    state.cancel();

    // 4. Collapsed target group appends on drop.
    layout.groups[2].collapsed = true;
    state.step(
        SortableEvent::PointerDown {
            item_id: "t1".into(),
            item_label: "Alpha".into(),
            group: Some("todo".into()),
            index: 0,
            point: [50.0, 40.0],
            grab_offset: [50.0, 12.0],
        },
        &layout,
    );
    state.step(SortableEvent::PointerMove { point: [50.0, 232.0], dt_secs: 0.0, repeat: false }, &layout);
    assert_eq!(
        state.target(),
        Some(&SortableTarget { group: Some("done".into()), index: 1, gap: 1, on_header: true })
    );
}

#[test]
fn keyboard_lift_step_across_groups_commit_and_cancel_with_aria_announcements() {
    let layout = grouped_layout_with_empty();
    let mut state = SortableState::new();

    // Lift "Alpha" at (todo, 0).
    let lift_fx: Vec<_> = state
        .step(
            SortableEvent::KeyboardLift {
                item_id: "t1".into(),
                item_label: "Alpha".into(),
                group: Some("todo".into()),
                index: 0,
            },
            &layout,
        )
        .into_iter()
        .collect();
    assert_eq!(state.keyboard_lifted_id(), Some("t1"));
    assert!(matches!(&lift_fx[..], [SortableEffect::Announce(msg)] if msg.contains("Picked up Alpha in To Do, position 1 of 2")));

    // Step 1: down within "todo" -> index 1.
    let fx: Vec<_> = state.step(SortableEvent::KeyboardStep(KeyboardStep::Down), &layout).into_iter().collect();
    assert_eq!(state.target(), Some(&SortableTarget { group: Some("todo".into()), index: 1, gap: 2, on_header: false }));
    assert!(fx.iter().any(|e| matches!(e, SortableEffect::Announce(m) if m.contains("Alpha, To Do, position 2 of 2"))));

    // Step 2: cross group boundary into EMPTY group "empty" -> index 0!
    let fx: Vec<_> = state.step(SortableEvent::KeyboardStep(KeyboardStep::Down), &layout).into_iter().collect();
    assert_eq!(state.target(), Some(&SortableTarget { group: Some("empty".into()), index: 0, gap: 0, on_header: false }));
    assert!(fx.iter().any(|e| matches!(e, SortableEffect::Announce(m) if m.contains("In Progress, position 1 of 1"))));

    // Step 3: cross into "done" -> index 0 (before Gamma).
    state.step(SortableEvent::KeyboardStep(KeyboardStep::Down), &layout);
    assert_eq!(state.target(), Some(&SortableTarget { group: Some("done".into()), index: 0, gap: 0, on_header: false }));

    // Commit drops Alpha into "done" at index 0 with Focus + ScrollIntoView + Announce.
    let commit_fx: Vec<_> = state.step(SortableEvent::KeyboardCommit, &layout).into_iter().collect();
    assert_eq!(state.phase(), &SortablePhase::Idle);
    assert!(commit_fx.contains(&SortableEffect::Commit(SortableMove {
        item_id: "t1".into(),
        from_group: Some("todo".into()),
        from_index: 0,
        to_group: Some("done".into()),
        to_index: 0,
    })));
    assert!(commit_fx.contains(&SortableEffect::Focus("t1".into())));
    assert!(commit_fx.iter().any(|e| matches!(e, SortableEffect::Announce(m) if m.contains("Dropped Alpha in Done, position 1 of 2"))));

    // Lift again, step down, then Cancel (Escape) -> no Commit, cancel announcement emitted.
    state.step(
        SortableEvent::KeyboardLift {
            item_id: "t1".into(),
            item_label: "Alpha".into(),
            group: Some("todo".into()),
            index: 0,
        },
        &layout,
    );
    state.step(SortableEvent::KeyboardStep(KeyboardStep::Down), &layout);
    let cancel_fx: Vec<_> = state.step(SortableEvent::Cancel, &layout).into_iter().collect();
    assert_eq!(state.phase(), &SortablePhase::Idle);
    assert!(!cancel_fx.iter().any(|e| matches!(e, SortableEffect::Commit(_))));
    assert!(matches!(&cancel_fx[..], [SortableEffect::Announce(m)] if m.contains("Reorder cancelled") && m.contains("Alpha")));
}

#[test]
fn keyboard_direct_move_crosses_into_empty_group_and_announces() {
    let layout = grouped_layout_with_empty();
    let mut state = SortableState::new();

    // Alt+Down on the last item of "todo" ("Beta", index 1) crosses directly into empty "empty" at index 0!
    let fx: Vec<_> = state
        .step(
            SortableEvent::KeyboardDirectMove {
                item_id: "t2".into(),
                item_label: "Beta".into(),
                group: Some("todo".into()),
                index: 1,
                step: KeyboardStep::Down,
            },
            &layout,
        )
        .into_iter()
        .collect();
    assert!(fx.contains(&SortableEffect::Commit(SortableMove {
        item_id: "t2".into(),
        from_group: Some("todo".into()),
        from_index: 1,
        to_group: Some("empty".into()),
        to_index: 0,
    })));
    assert!(fx.iter().any(|e| matches!(e, SortableEffect::Announce(m) if m.contains("Moved Beta to In Progress, position 1 of 1"))));
}

#[test]
fn edge_auto_scroll_velocity_scaling_clamping_and_stop() {
    let cfg = AutoScrollConfig::new()
        .edge_zone(40.0)
        .min_speed(60.0)
        .max_speed(600.0)
        .interval(Duration::from_millis(16));
    let vp = [0.0, 100.0, 200.0, 200.0]; // y in 100..300

    // Centre dead zone (y = 200): no scroll.
    assert_eq!(compute_auto_scroll(&cfg, 200.0, vp, 50.0, 300.0, 0.016), None);

    // Near bottom edge (y = 280 -> 20pt from bottom, halfway into 40pt zone) scrolls down slower than at edge (y = 300).
    let half = compute_auto_scroll(&cfg, 280.0, vp, 50.0, 300.0, 0.016).expect("halfway in bottom edge zone");
    let at_edge = compute_auto_scroll(&cfg, 300.0, vp, 50.0, 300.0, 0.016).expect("at bottom edge");
    let past_edge = compute_auto_scroll(&cfg, 450.0, vp, 50.0, 300.0, 0.016).expect("past bottom edge");
    assert!(half.velocity > 0.0 && at_edge.velocity > half.velocity);
    assert!((at_edge.velocity - 600.0).abs() < 1e-3);
    assert_eq!(past_edge.velocity, at_edge.velocity, "velocity clamps at max_speed past the viewport edge");

    // Near top edge scrolls up (negative velocity) and clamps at 0.0.
    let up = compute_auto_scroll(&cfg, 100.0, vp, 2.0, 300.0, 0.016).expect("near top edge");
    assert!(up.velocity < 0.0);
    assert_eq!(up.next_offset, 0.0, "clamps at scroll top 0.0");

    // Already at scroll bounds -> returns None (stops cleanly).
    assert_eq!(compute_auto_scroll(&cfg, 100.0, vp, 0.0, 300.0, 0.016), None);
    assert_eq!(compute_auto_scroll(&cfg, 300.0, vp, 300.0, 300.0, 0.016), None);

    // Disabled config returns None.
    assert_eq!(compute_auto_scroll(&AutoScrollConfig::disabled(), 300.0, vp, 50.0, 300.0, 0.016), None);

    // State machine stops emitting ScrollTo/DragRepeatAfter once PointerUp or horizontal cancel fires.
    let mut layout = mixed_height_flat_layout();
    layout.viewport_rect = Some(vp);
    layout.scroll_offset = 20.0;
    layout.max_scroll = 300.0;

    let mut state = SortableState::new().auto_scroll(cfg).cancel_outside_x(80.0);
    state.step(
        SortableEvent::PointerDown {
            item_id: "a".into(),
            item_label: "Short".into(),
            group: None,
            index: 0,
            point: [50.0, 120.0],
            grab_offset: [50.0, 10.0],
        },
        &layout,
    );
    let edge_fx: Vec<_> = state
        .step(SortableEvent::PointerMove { point: [50.0, 295.0], dt_secs: 0.016, repeat: false }, &layout)
        .into_iter()
        .collect();
    assert!(edge_fx.iter().any(|e| matches!(e, SortableEffect::ScrollTo(y) if *y > 20.0)));
    assert!(edge_fx.iter().any(|e| matches!(e, SortableEffect::DragRepeatAfter(_))));

    // Moving horizontally outside cancel_outside_x clears target and stops auto-scroll.
    let outside_fx: Vec<_> = state
        .step(SortableEvent::PointerMove { point: [200.0, 295.0], dt_secs: 0.016, repeat: false }, &layout)
        .into_iter()
        .collect();
    assert_eq!(state.target(), None);
    assert!(outside_fx.is_empty());

    // Dropping cancels cleanly.
    let up_fx: Vec<_> = state.step(SortableEvent::PointerUp { cancelled: false }, &layout).into_iter().collect();
    assert!(up_fx.is_empty());
    assert_eq!(state.phase(), &SortablePhase::Idle);
}

#[test]
fn lost_release_observation_recovers_back_to_idle() {
    let layout = mixed_height_flat_layout();
    let mut state = SortableState::new();
    state.step(
        SortableEvent::PointerDown {
            item_id: "a".into(),
            item_label: "Short".into(),
            group: None,
            index: 0,
            point: [10.0, 10.0],
            grab_offset: [10.0, 10.0],
        },
        &layout,
    );
    state.step(SortableEvent::PointerMove { point: [10.0, 40.0], dt_secs: 0.0, repeat: false }, &layout);
    assert!(state.is_active());
    // One unheard move is allowed (observer may run before drag).
    state.step(SortableEvent::ObservePointer { point: [10.0, 50.0] }, &layout);
    assert!(state.is_active());
    // Second distinct unheard move proves release was lost -> back to Idle.
    state.step(SortableEvent::ObservePointer { point: [10.0, 60.0] }, &layout);
    assert_eq!(state.phase(), &SortablePhase::Idle);
}
