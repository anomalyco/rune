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

#[test]
fn frame_paced_auto_scroll_zero_at_dt_zero_proportional_to_dt_and_horizontal() {
    let cfg = AutoScrollConfig::new().edge_zone(40.0).min_speed(60.0).max_speed(600.0);
    assert_eq!(cfg.interval, Duration::ZERO, "default auto-scroll is display-frame paced");

    let vp = [10.0, 100.0, 200.0, 200.0];
    // Zero, negative, and NaN dt never scroll.
    assert_eq!(compute_auto_scroll(&cfg, 300.0, vp, 50.0, 300.0, 0.0), None);
    assert_eq!(compute_auto_scroll(&cfg, 300.0, vp, 50.0, 300.0, -0.016), None);
    assert_eq!(compute_auto_scroll(&cfg, 300.0, vp, 50.0, 300.0, f32::NAN), None);
    assert!(can_auto_scroll(&cfg, 300.0, vp, 50.0, 300.0));
    assert!(!can_auto_scroll(&cfg, 300.0, vp, 300.0, 300.0));

    // Displacement is strictly proportional to dt across 60 Hz, 120 Hz, and 240 Hz frames.
    let s60 = compute_auto_scroll(&cfg, 300.0, vp, 50.0, 300.0, 1.0 / 60.0).unwrap();
    let s120 = compute_auto_scroll(&cfg, 300.0, vp, 50.0, 300.0, 1.0 / 120.0).unwrap();
    let s240 = compute_auto_scroll(&cfg, 300.0, vp, 50.0, 300.0, 1.0 / 240.0).unwrap();
    let d60 = s60.next_offset - 50.0;
    let d120 = s120.next_offset - 50.0;
    let d240 = s240.next_offset - 50.0;
    assert!((d60 - 2.0 * d120).abs() < 1e-4, "60Hz step should be 2x 120Hz step: {d60} vs {d120}");
    assert!((d120 - 2.0 * d240).abs() < 1e-4, "120Hz step should be 2x 240Hz step: {d120} vs {d240}");
    assert_eq!(s120.repeat_after, Duration::ZERO);

    // Horizontal axis scrolls left/right and stops at bounds.
    let right = compute_auto_scroll_axis(&cfg, 210.0, 10.0, 200.0, 20.0, 150.0, 1.0 / 120.0).unwrap();
    assert!(right.velocity > 0.0 && right.next_offset > 20.0);
    let left = compute_auto_scroll_axis(&cfg, 10.0, 10.0, 200.0, 20.0, 150.0, 1.0 / 120.0).unwrap();
    assert!(left.velocity < 0.0 && left.next_offset < 20.0);
    assert_eq!(compute_auto_scroll_axis(&cfg, 10.0, 10.0, 200.0, 0.0, 150.0, 1.0 / 120.0), None);
    assert_eq!(compute_auto_scroll_axis(&cfg, 210.0, 10.0, 200.0, 150.0, 150.0, 1.0 / 120.0), None);

    // Clock integration: entry yields dt == 0, same-frame duplicates yield dt == 0, next frame
    // yields exact elapsed dt, hitch clamps to MAX_AUTO_SCROLL_DT, leaving resets cleanly.
    let mut state = SortableState::new().auto_scroll(cfg);
    assert_eq!(state.step_auto_scroll_clock(1.0, true), 0.0, "entry frame scrolls 0");
    assert_eq!(state.step_auto_scroll_clock(1.0, true), 0.0, "same-frame duplicate scrolls 0");
    let dt120 = state.step_auto_scroll_clock(1.0 + 1.0 / 120.0, true);
    assert!((dt120 - 1.0 / 120.0).abs() < 1e-5);
    let clamped = state.step_auto_scroll_clock(2.5, true);
    assert!((clamped - super::auto_scroll::MAX_AUTO_SCROLL_DT).abs() < 1e-5);
    assert_eq!(state.step_auto_scroll_clock(2.6, false), 0.0, "leaving edge zone clears clock");
    assert_eq!(state.step_auto_scroll_clock(5.0, true), 0.0, "re-entering starts fresh at dt == 0");

    // In the state machine, dt_secs == 0.0 inside an edge zone arms repeat without scrolling.
    let mut layout = mixed_height_flat_layout();
    layout.viewport_rect = Some(vp);
    layout.scroll_offset = 20.0;
    layout.max_scroll = 300.0;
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
    let zero_dt_fx: Vec<_> = state
        .step(SortableEvent::PointerMove { point: [50.0, 295.0], dt_secs: 0.0, repeat: false }, &layout)
        .into_iter()
        .collect();
    assert_eq!(zero_dt_fx, vec![SortableEffect::DragRepeatAfter(Duration::ZERO)]);
}

#[test]
fn lift_offset_ghost_position_and_mixed_height_item_shifts() {
    let mut layout = mixed_height_flat_layout();
    layout.scroll_offset = 10.0;
    let mut state = SortableState::new().cancel_outside_x(80.0);

    // Grab Short (index 0, h=24, rect [0, 0, 200, 24]) at grab_offset [30, 10], pointer [30, 10].
    state.step(
        SortableEvent::PointerDown {
            item_id: "a".into(),
            item_label: "Short".into(),
            group: None,
            index: 0,
            point: [30.0, 10.0],
            grab_offset: [30.0, 10.0],
        },
        &layout,
    );
    assert_eq!(state.lift_offset(), None);
    assert_eq!(state.ghost_position(), None);

    // Drag past Tall's midpoint (y = 90) with scroll advanced by +25pt (10 -> 35).
    layout.scroll_offset = 35.0;
    state.step(SortableEvent::PointerMove { point: [55.0, 90.0], dt_secs: 0.0, repeat: false }, &layout);
    assert_eq!(state.dragged_rect(), Some([0.0, 0.0, 200.0, 24.0]));
    assert_eq!(state.ghost_position(), Some([25.0, 80.0]));
    // dy = (90 - 10) + (35 - 10) = 105.0
    assert_eq!(state.lift_offset(), Some(105.0));
    // Mixed-height pitch = 24 + 4 = 28: Tall (index 1) shifts -28, Medium (index 2) stays 0.
    assert_eq!(state.item_shift(None, 0, 4.0), 105.0);
    assert_eq!(state.item_shift(None, 1, 4.0), -28.0);
    assert_eq!(state.item_shift(None, 2, 4.0), 0.0);

    // Outside cancel_outside_x: dragged item keeps lift_offset, siblings return to 0.
    state.step(SortableEvent::PointerMove { point: [200.0, 90.0], dt_secs: 0.0, repeat: false }, &layout);
    assert_eq!(state.target(), None);
    assert_eq!(state.item_shift(None, 0, 4.0), 105.0);
    assert_eq!(state.item_shift(None, 1, 4.0), 0.0);

    // Cancel clears all tracking cleanly.
    state.cancel();
    assert_eq!(state.dragged_rect(), None);
    assert_eq!(state.lift_offset(), None);
    assert_eq!(state.ghost_position(), None);
    assert_eq!(state.item_shift(None, 0, 4.0), 0.0);
    assert_eq!(state.item_shift(None, 1, 4.0), 0.0);

    // Cross-group displacement: dragging Alpha (h=36, gap=4 -> pitch=40) from "todo" index 0
    // into "done" before Gamma (index 0) closes source slot (-40 for Beta) and opens target slot (+40 for Gamma).
    let grouped = grouped_layout_with_empty();
    state.step(
        SortableEvent::PointerDown {
            item_id: "t1".into(),
            item_label: "Alpha".into(),
            group: Some("todo".into()),
            index: 0,
            point: [40.0, 46.0],
            grab_offset: [40.0, 18.0],
        },
        &grouped,
    );
    state.step(SortableEvent::PointerMove { point: [40.0, 260.0], dt_secs: 0.0, repeat: false }, &grouped);
    assert_eq!(state.item_shift(Some("todo"), 1, 4.0), -40.0);
    assert_eq!(state.item_shift(Some("done"), 0, 4.0), 40.0);

    // Targeting a group header highlights the header without shifting target items.
    state.step(SortableEvent::PointerMove { point: [40.0, 232.0], dt_secs: 0.0, repeat: false }, &grouped);
    assert!(state.target().is_some_and(|t| t.on_header));
    assert_eq!(state.item_shift(Some("done"), 0, 4.0), 0.0);
}

#[test]
fn auto_scroll_velocity_matches_drag_auto_scroll_ramp_and_bounds() {
    // The edge zone caps at 40% of the extent; a 200pt viewport with a 100pt request uses 80pt.
    let cfg = AutoScrollConfig::new().edge_zone(100.0).min_speed(60.0).max_speed(600.0);

    // Min speed is reached just inside the inner edge of the zone and grows quadratically.
    let inner = auto_scroll_velocity(&cfg, 220.1, 100.0, 200.0, 50.0, 300.0).unwrap();
    let halfway = auto_scroll_velocity(&cfg, 260.0, 100.0, 200.0, 50.0, 300.0).unwrap();
    let edge = auto_scroll_velocity(&cfg, 300.0, 100.0, 200.0, 50.0, 300.0).unwrap();
    assert!(inner > 0.0 && inner < halfway && halfway < edge);
    assert!((edge - 600.0).abs() < 1e-4, "max speed at the viewport edge");
    assert!((halfway - (60.0 + (600.0 - 60.0) * 0.5 * 0.5)).abs() < 1e-4);

    // The 40% cap, not the requested 100pt, decides where the zone starts (200 * 0.4 = 80).
    assert_eq!(auto_scroll_velocity(&cfg, 220.0, 100.0, 200.0, 50.0, 300.0), None);
    assert!(auto_scroll_velocity(&cfg, 220.1, 100.0, 200.0, 50.0, 300.0).is_some());

    // A min speed above max speed clamps to max speed rather than overshooting it.
    let clamped = AutoScrollConfig::new().edge_zone(80.0).min_speed(5_000.0).max_speed(600.0);
    assert!((auto_scroll_velocity(&clamped, 300.0, 100.0, 200.0, 50.0, 300.0).unwrap() - 600.0).abs() < 1e-4);
    assert!((auto_scroll_velocity(&clamped, 220.1, 100.0, 200.0, 50.0, 300.0).unwrap() - 600.0).abs() < 1e-4);

    // Bounds stop each direction even while the pointer sits inside an edge band.
    assert_eq!(auto_scroll_velocity(&cfg, 100.0, 100.0, 200.0, 0.0, 300.0), None);
    assert_eq!(auto_scroll_velocity(&cfg, 300.0, 100.0, 200.0, 300.0, 300.0), None);

    // Degenerate inputs and disabled configs stay allocation-free no-ops.
    assert_eq!(auto_scroll_velocity(&AutoScrollConfig::disabled(), 300.0, 100.0, 200.0, 50.0, 300.0), None);
    assert_eq!(auto_scroll_velocity(&cfg, f32::NAN, 100.0, 200.0, 50.0, 300.0), None);
    assert_eq!(auto_scroll_velocity(&cfg, 300.0, 100.0, 0.0, 50.0, 300.0), None);
    assert_eq!(auto_scroll_velocity(&cfg, 300.0, 100.0, 200.0, 50.0, 0.0), None);
}

#[test]
fn pointer_down_cancel_x_and_slop_guard_non_finite_coordinates() {
    let mut layout = mixed_height_flat_layout();
    let mut state = SortableState::new().cancel_outside_x(80.0);

    // 1. Non-finite PointerDown coordinates are ignored while idle.
    for bad_pt in [
        [f32::NAN, 12.0],
        [50.0, f32::NAN],
        [f32::INFINITY, 12.0],
        [50.0, f32::NEG_INFINITY],
    ] {
        state.step(
            SortableEvent::PointerDown {
                item_id: "a".into(),
                item_label: "Short".into(),
                group: None,
                index: 0,
                point: bad_pt,
                grab_offset: [10.0, 10.0],
            },
            &layout,
        );
        assert_eq!(state.phase(), &SortablePhase::Idle, "bad point {bad_pt:?} must not enter Pressed");
        assert!(!state.is_held());
    }

    // 2. Finite PointerDown sanitizes non-finite grab_offset and scroll_offset to 0.0.
    layout.scroll_offset = f32::NAN;
    state.step(
        SortableEvent::PointerDown {
            item_id: "a".into(),
            item_label: "Short".into(),
            group: None,
            index: 0,
            point: [50.0, 12.0],
            grab_offset: [f32::NAN, f32::INFINITY],
        },
        &layout,
    );
    assert_eq!(state.start_scroll_offset(), 0.0);
    assert_eq!(state.current_scroll_offset(), 0.0);
    assert!(matches!(state.phase(), SortablePhase::Pressed { grab_offset, .. } if *grab_offset == [0.0, 0.0]));

    // Subsequent non-finite PointerDown does not overwrite the valid Pressed state.
    state.step(
        SortableEvent::PointerDown {
            item_id: "b".into(),
            item_label: "Tall card".into(),
            group: None,
            index: 1,
            point: [f32::NAN, 40.0],
            grab_offset: [5.0, 5.0],
        },
        &layout,
    );
    assert!(matches!(state.phase(), SortablePhase::Pressed { item_id, .. } if item_id == "a"));

    // 3. is_outside_cancel_x treats non-finite pointer_x or start_x as outside.
    assert!(state.is_outside_cancel_x(f32::NAN, Some([0.0, 200.0])));
    assert!(state.is_outside_cancel_x(f32::INFINITY, Some([0.0, 200.0])));
    assert!(!state.is_outside_cancel_x(60.0, Some([0.0, 200.0])));

    let mut bounds_state = SortableState::new().cancel_outside_bounds_x(20.0);
    bounds_state.begin_pointer_down(
        "a".into(),
        "Short".into(),
        None,
        0,
        [50.0, 12.0],
        [0.0, 0.0],
        None,
        f32::NEG_INFINITY,
    );
    assert_eq!(bounds_state.start_scroll_offset(), 0.0);
    assert!(bounds_state.is_outside_cancel_x(f32::NAN, Some([0.0, 200.0])));
    assert!(bounds_state.is_outside_cancel_x(f32::NAN, None));
    assert!(!bounds_state.is_outside_cancel_x(50.0, Some([0.0, 200.0])));

    // 4. Corrupted non-finite start_point in Pressed fails closed in slop check and is_outside_cancel_x.
    state.phase = SortablePhase::Pressed {
        item_id: "a".into(),
        item_label: "Short".into(),
        from_group: None,
        from_index: 0,
        start_point: [f32::NAN, 12.0],
        grab_offset: [0.0, 0.0],
    };
    assert!(state.is_outside_cancel_x(50.0, Some([0.0, 200.0])));
    layout.scroll_offset = 0.0;
    state.step(SortableEvent::PointerMove { point: [50.0, 90.0], dt_secs: 0.0, repeat: false }, &layout);
    assert!(!state.is_active(), "non-finite start_point must not promote Pressed to PointerDragging");

    // 5. Extreme finite start_point -> point distance avoids f32 overflow and crosses slop.
    state.phase = SortablePhase::Pressed {
        item_id: "a".into(),
        item_label: "Short".into(),
        from_group: None,
        from_index: 0,
        start_point: [-f32::MAX, 0.0],
        grab_offset: [0.0, 0.0],
    };
    state.step(SortableEvent::PointerMove { point: [f32::MAX, 80.0], dt_secs: 0.0, repeat: false }, &layout);
    assert!(state.is_active());
}

#[test]
fn non_finite_move_or_refresh_clears_target_when_outside_and_preserves_scroll_offset() {
    use super::machine::LayoutDragSource;
    use super::measure::DropOntoFlags;

    let mut layout = mixed_height_flat_layout();

    let start_drag = |layout: &mut SortableLayout, cancel_x: Option<f32>| {
        layout.scroll_offset = 10.0;
        let mut s = match cancel_x {
            Some(max) => SortableState::new().cancel_outside_x(max),
            None => SortableState::new(),
        };
        s.step(
            SortableEvent::PointerDown {
                item_id: "a".into(),
                item_label: "Short".into(),
                group: None,
                index: 0,
                point: [50.0, 12.0],
                grab_offset: [10.0, 10.0],
            },
            layout,
        );
        layout.scroll_offset = 35.0;
        s.step(SortableEvent::PointerMove { point: [50.0, 90.0], dt_secs: 0.0, repeat: false }, layout);
        assert!(s.target().is_some());
        s
    };

    // 1. Non-finite PointerMove / refresh_pointer_target with outside x clears stale target and blocks commit.
    for bad_pt in [[f32::NAN, 90.0], [f32::NAN, f32::NAN], [f32::INFINITY, 90.0], [200.0, f32::NAN]] {
        let mut s = start_drag(&mut layout, Some(80.0));
        let fx: Vec<_> = s
            .step(SortableEvent::PointerMove { point: bad_pt, dt_secs: 0.0, repeat: false }, &layout)
            .into_iter()
            .collect();
        assert!(fx.is_empty());
        assert_eq!(s.target(), None, "PointerMove {bad_pt:?} must clear stale target");
        let up: Vec<_> = s.step(SortableEvent::PointerUp { cancelled: false }, &layout).into_iter().collect();
        assert!(up.is_empty(), "PointerUp after {bad_pt:?} must not commit");

        let mut sr = start_drag(&mut layout, Some(80.0));
        let src = LayoutDragSource { layout: &layout, drop_onto_flags: DropOntoFlags::EMPTY, allowed_groups: None, horizontal: false, scroll_x: 0.0 };
        sr.refresh_pointer_target(bad_pt, &src);
        assert_eq!(sr.target(), None, "refresh_pointer_target {bad_pt:?} must clear stale target");
    }

    // 2. Non-finite x without cancel_outside_x and finite in-bounds x with NaN y keep the prior target.
    let mut unbounded = start_drag(&mut layout, None);
    unbounded.step(SortableEvent::PointerMove { point: [f32::NAN, f32::NAN], dt_secs: 0.0, repeat: false }, &layout);
    assert!(unbounded.target().is_some());

    let mut in_bounds_y_nan = start_drag(&mut layout, Some(80.0));
    in_bounds_y_nan.step(SortableEvent::PointerMove { point: [50.0, f32::NAN], dt_secs: 0.0, repeat: false }, &layout);
    assert!(in_bounds_y_nan.target().is_some());

    // 3. Non-finite scroll_offset on subsequent moves keeps the previous finite offset and lift_offset.
    let mut s = start_drag(&mut layout, Some(80.0));
    assert_eq!(s.current_scroll_offset(), 35.0);
    assert_eq!(s.lift_offset(), Some(103.0));
    for bad_scroll in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        layout.scroll_offset = bad_scroll;
        s.step(SortableEvent::PointerMove { point: [50.0, 90.0], dt_secs: 0.0, repeat: false }, &layout);
        assert_eq!(s.current_scroll_offset(), 35.0, "bad scroll {bad_scroll} must not overwrite offset");
        assert_eq!(s.lift_offset(), Some(103.0), "lift_offset must stay valid on bad scroll {bad_scroll}");
    }
}
