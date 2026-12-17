use rune::{Cx, El, Env, Key, KeyEvent, Mods, Orientation, Runtime, col, row, text};

use super::*;

fn key(k: Key) -> KeyEvent {
    KeyEvent { key: k, mods: Mods::default() }
}

fn alt_key(k: Key) -> KeyEvent {
    KeyEvent { key: k, mods: Mods { alt: true, ..Mods::default() } }
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, k: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == k {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, k))
}

fn flat_items() -> Vec<SortableItemBounds> {
    vec![
        SortableItemBounds::new("a", 0, [0.0, 0.0, 200.0, 40.0]),
        SortableItemBounds::new("b", 1, [0.0, 40.0, 200.0, 40.0]).accepts_drop_onto(true),
        SortableItemBounds::new("c", 2, [0.0, 80.0, 200.0, 40.0]),
        SortableItemBounds::new("d", 3, [0.0, 120.0, 200.0, 40.0]),
    ]
}

#[test]
fn pointer_drag_slop_commit_and_click_swallow() {
    let items = flat_items();
    let mut st = SortableState::new();
    st.step(SortableEvent::PointerDown {
        item_ids: vec!["a".into()],
        group: None,
        index: 0,
        pointer: [10.0, 15.0],
        scroll_offset: 0.0,
    });
    assert!(!st.is_dragging());

    // Inside slop: stays Pressed.
    st.step(SortableEvent::PointerMove {
        pointer: [11.0, 17.0],
        items: &items,
        scroll_offset: 0.0,
    });
    assert!(!st.is_dragging());

    // Past slop, past midpoint of item "c" (y = 100) -> post-removal index 2.
    st.step(SortableEvent::PointerMove {
        pointer: [10.0, 110.0],
        items: &items,
        scroll_offset: 0.0,
    });
    assert!(st.is_dragging());
    assert_eq!(st.dragged_ids(), &["a"]);
    assert_eq!(st.target(), Some(SortableTarget::gap(None, 2)));

    let fx: Vec<_> = st.step(SortableEvent::PointerUp { cancelled: false }).into_iter().collect();
    assert_eq!(
        fx,
        vec![SortableEffect::CommitMove(SortableMultiMove {
            item_ids: vec!["a".into()],
            to_group: None,
            to_index: 2,
        })]
    );
    assert!(!st.is_dragging());
    assert!(st.take_swallow_click());
    assert!(!st.take_swallow_click());
}

#[test]
fn pointer_cancel_and_cross_axis_bounds_restore_order() {
    let items = flat_items();
    let mut st = SortableState::new().cancel_outside_cross(30.0);
    st.step(SortableEvent::PointerDown {
        item_ids: vec!["b".into()],
        group: None,
        index: 1,
        pointer: [50.0, 55.0],
        scroll_offset: 0.0,
    });
    st.step(SortableEvent::PointerMove {
        pointer: [100.0, 130.0],
        items: &items,
        scroll_offset: 0.0,
    });
    assert!(st.target().is_none(), "out-of-bounds hides active target");

    let fx: Vec<_> = st.step(SortableEvent::PointerUp { cancelled: false }).into_iter().collect();
    assert_eq!(
        fx,
        vec![SortableEffect::RestoreOrder {
            item_ids: vec!["b".into()],
            origin_group: None,
            origin_index: 1,
        }]
    );

    // Explicit cancel() also restores.
    st.step(SortableEvent::PointerDown {
        item_ids: vec!["a".into(), "c".into()],
        group: Some("g1".into()),
        index: 0,
        pointer: [10.0, 10.0],
        scroll_offset: 0.0,
    });
    st.step(SortableEvent::PointerMove {
        pointer: [10.0, 90.0],
        items: &items,
        scroll_offset: 0.0,
    });
    let cancel_fx: Vec<_> = st.cancel().into_iter().collect();
    assert_eq!(
        cancel_fx,
        vec![SortableEffect::RestoreOrder {
            item_ids: vec!["a".into(), "c".into()],
            origin_group: Some("g1".into()),
            origin_index: 0,
        }]
    );
}

#[test]
fn drop_onto_nesting_target_fires_when_hovering_center_band() {
    let items = flat_items();
    let mut st = SortableState::new().drop_onto_fraction(0.5);
    st.step(SortableEvent::PointerDown {
        item_ids: vec!["a".into()],
        group: None,
        index: 0,
        pointer: [10.0, 10.0],
        scroll_offset: 0.0,
    });
    // Item "b" spans y = 40..80; 0.5 centre band is y = 50..70.
    st.step(SortableEvent::PointerMove {
        pointer: [10.0, 60.0],
        items: &items,
        scroll_offset: 0.0,
    });
    assert_eq!(st.target(), Some(SortableTarget::onto(None, 0, "b")));
    let fx: Vec<_> = st.step(SortableEvent::PointerUp { cancelled: false }).into_iter().collect();
    assert_eq!(
        fx,
        vec![SortableEffect::CommitDropOnto(SortableDropOnto {
            item_ids: vec!["a".into()],
            target_id: "b".into(),
            target_group: None,
        })]
    );
}

#[test]
fn multi_item_move_preserves_relative_order_and_detects_noops() {
    let mut ids = vec!["a", "b", "c", "d", "e"];
    let moved = vec!["b".to_owned(), "d".to_owned()];
    assert!(!is_multi_move_noop(&ids, &moved, 2));
    assert!(apply_multi_move(&mut ids, |s| s, &moved, 2));
    assert_eq!(ids, vec!["a", "c", "b", "d", "e"]);
    assert!(is_multi_move_noop(&ids, &moved, 2));
    assert!(!apply_multi_move(&mut ids, |s| s, &moved, 2));

    // Single move clamps destination cleanly.
    assert!(apply_single_move(&mut ids, 0, 99));
    assert_eq!(ids, vec!["c", "b", "d", "e", "a"]);
    assert!(!apply_single_move(&mut ids, 99, 0));
}

#[test]
fn keyboard_lift_move_drop_cancel_and_alt_arrows() {
    let mut st = SortableState::new();
    let (handled, fx) = st.handle_key(&key(Key::Text(" ".into())), "b", "Beta", None, 1, 4);
    assert!(handled);
    assert!(st.is_keyboard_lifted());
    assert!(fx.into_iter().any(|e| matches!(e, SortableEffect::Announce(m) if m.contains("Picked up Beta"))));

    let (handled, _) = st.handle_key(&key(Key::Down), "b", "Beta", None, 1, 4);
    assert!(handled);
    assert_eq!(st.target().map(|t| t.index), Some(2));

    let (handled, _) = st.handle_key(&key(Key::End), "b", "Beta", None, 1, 4);
    assert!(handled);
    assert_eq!(st.target().map(|t| t.index), Some(3));

    let (handled, fx) = st.handle_key(&key(Key::Enter), "b", "Beta", None, 1, 4);
    assert!(handled);
    assert!(!st.is_keyboard_lifted());
    let fx_vec: Vec<_> = fx.into_iter().collect();
    assert!(fx_vec.contains(&SortableEffect::CommitMove(SortableMultiMove {
        item_ids: vec!["b".into()],
        to_group: None,
        to_index: 3,
    })));
    assert!(fx_vec.contains(&SortableEffect::FocusItem("b".into())));

    // Lift then Escape cancels and restores.
    st.handle_key(&key(Key::Enter), "c", "Gamma", None, 2, 4);
    st.handle_key(&key(Key::Home), "c", "Gamma", None, 2, 4);
    let (handled, fx) = st.handle_key(&key(Key::Escape), "c", "Gamma", None, 2, 4);
    assert!(handled);
    assert!(!st.is_keyboard_lifted());
    assert!(fx.into_iter().any(|e| matches!(
        e,
        SortableEffect::RestoreOrder { origin_index: 2, .. }
    )));

    // AltArrowsOnly ignores bare Space/Enter, allows Alt+ArrowUp.
    let mut alt_st = SortableState::new().keyboard_mode(SortableKeyboardMode::AltArrowsOnly);
    let (h, _) = alt_st.handle_key(&key(Key::Enter), "b", "Beta", None, 1, 3);
    assert!(!h);
    let (h, fx) = alt_st.handle_key(&alt_key(Key::Up), "b", "Beta", None, 1, 3);
    assert!(h);
    assert!(fx.into_iter().any(|e| matches!(
        e,
        SortableEffect::CommitMove(SortableMultiMove { to_index: 0, .. })
    )));
}

#[test]
fn edge_auto_scroll_ramps_and_clamps_deterministically() {
    let cfg = AutoScrollConfig::default();
    // Middle of viewport -> no scroll.
    assert!(compute_auto_scroll(100.0, 0.0, 200.0, 50.0, 300.0, 0.016, cfg).is_none());
    // Disabled -> no scroll.
    assert!(compute_auto_scroll(0.0, 0.0, 200.0, 50.0, 300.0, 0.016, AutoScrollConfig::disabled()).is_none());
    // At top limit -> cannot scroll further up.
    assert!(compute_auto_scroll(0.0, 0.0, 200.0, 0.0, 300.0, 0.016, cfg).is_none());
    // Past bottom edge -> scrolls down, clamped to MAX_AUTO_SCROLL_DT (0.05 * 600 = 30 pt).
    let step = compute_auto_scroll(210.0, 0.0, 200.0, 50.0, 300.0, 1.0, cfg).expect("scroll step");
    assert_eq!(step.velocity, DEFAULT_MAX_SPEED);
    assert_eq!(step.next_offset, 80.0);
    // Clamped at max_scroll.
    let top_clamped = compute_auto_scroll(210.0, 0.0, 200.0, 295.0, 300.0, 0.05, cfg).expect("clamped");
    assert_eq!(top_clamped.next_offset, 300.0);
}

#[test]
fn aria_sortable_helpers_expose_list_and_grabbed_listitem() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        aria_sortable_list(col().key("sort-list"), Some("Tasks"), Some(Orientation::Vertical))
            .child(aria_sortable_item(row().key("i0").size(100.0, 24.0).child(text("One")), "One", 0, 2, true))
            .child(aria_sortable_item(row().key("i1").size(100.0, 24.0).child(text("Two")), "Two", 1, 2, false))
    }

    let mut rt = Runtime::new((), view, (200.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let list = find_a11y(&tree, "sort-list").expect("list");
    assert_eq!(list["role"], "list");
    assert_eq!(list["orientation"], "vertical");
    assert_eq!(list["setSize"], 2);
    let i0 = find_a11y(&tree, "i0").expect("i0");
    assert_eq!(i0["role"], "list-item");
    assert_eq!(i0["position"], 1);
    assert_eq!(i0["roleDescription"], "reorderable item, grabbed");
    let i1 = find_a11y(&tree, "i1").expect("i1");
    assert_eq!(i1["position"], 2);
}

fn kanban_groups() -> Vec<SortableGroupBounds> {
    vec![
        SortableGroupBounds::new("todo", 2)
            .label("To Do")
            .header_rect([0.0, 0.0, 200.0, 28.0])
            .body_rect([0.0, 28.0, 200.0, 80.0]),
        SortableGroupBounds::new("locked", 2)
            .label("Read Only")
            .header_rect([0.0, 120.0, 200.0, 28.0])
            .body_rect([0.0, 148.0, 200.0, 80.0])
            .locked(true),
        SortableGroupBounds::new("empty", 0)
            .label("Empty")
            .header_rect([0.0, 240.0, 200.0, 28.0])
            .body_rect([0.0, 268.0, 200.0, 60.0]),
        SortableGroupBounds::new("done", 3)
            .label("Done")
            .header_rect([0.0, 340.0, 200.0, 28.0])
            .collapsed(true),
    ]
}

fn kanban_items() -> Vec<SortableItemBounds> {
    vec![
        SortableItemBounds::new("t0", 0, [0.0, 28.0, 200.0, 40.0]).group("todo"),
        SortableItemBounds::new("t1", 1, [0.0, 68.0, 200.0, 40.0]).group("todo"),
        SortableItemBounds::new("l0", 0, [0.0, 148.0, 200.0, 40.0]).group("locked"),
        SortableItemBounds::new("l1", 1, [0.0, 188.0, 200.0, 40.0]).group("locked"),
    ]
}

#[test]
fn grouped_pointer_targets_collapsed_empty_and_locked_groups() {
    let groups = kanban_groups();
    let items = kanban_items();
    let dragged = vec!["t0".to_owned()];

    // Hovering empty group's body resolves to index 0 gap (not on_header).
    assert_eq!(
        resolve_sortable_target_in_groups(
            &items,
            &groups,
            &dragged,
            [50.0, 290.0],
            SortableAxis::Vertical,
            0.0,
            None,
        ),
        Some(SortableTarget::gap(Some("empty".into()), 0))
    );

    // Hovering collapsed group's header resolves to on_header append at item_count = 3.
    assert_eq!(
        resolve_sortable_target_in_groups(
            &items,
            &groups,
            &dragged,
            [50.0, 354.0],
            SortableAxis::Vertical,
            0.0,
            None,
        ),
        Some(SortableTarget::header("done", 3))
    );

    // Hovering a locked group's header or body returns None.
    assert_eq!(
        resolve_sortable_target_in_groups(
            &items,
            &groups,
            &dragged,
            [50.0, 130.0],
            SortableAxis::Vertical,
            0.0,
            None,
        ),
        None
    );
    assert_eq!(
        resolve_sortable_target_in_groups(
            &items,
            &groups,
            &dragged,
            [50.0, 170.0],
            SortableAxis::Vertical,
            0.0,
            None,
        ),
        None
    );

    // Dragging out of a locked group is blocked before entering PointerDragging.
    let mut st = SortableState::new();
    st.step(SortableEvent::PointerDown {
        item_ids: vec!["l0".into()],
        group: Some("locked".into()),
        index: 0,
        pointer: [50.0, 160.0],
        scroll_offset: 0.0,
    });
    st.step(SortableEvent::PointerMoveInGroups {
        pointer: [50.0, 290.0],
        items: &items,
        groups: &groups,
        scroll_offset: 0.0,
    });
    assert!(!st.is_dragging());
    assert!(st.step(SortableEvent::PointerUp { cancelled: false }).is_empty());

    // Dragging from unlocked into locked hides target and restores on release.
    st.step(SortableEvent::PointerDown {
        item_ids: vec!["t0".into()],
        group: Some("todo".into()),
        index: 0,
        pointer: [50.0, 40.0],
        scroll_offset: 0.0,
    });
    st.step(SortableEvent::PointerMoveInGroups {
        pointer: [50.0, 170.0],
        items: &items,
        groups: &groups,
        scroll_offset: 0.0,
    });
    assert!(st.is_dragging());
    assert!(st.target().is_none(), "hovering locked group must hide active target");
    let fx: Vec<_> = st.step(SortableEvent::PointerUp { cancelled: false }).into_iter().collect();
    assert_eq!(
        fx,
        vec![SortableEffect::RestoreOrder {
            item_ids: vec!["t0".into()],
            origin_group: Some("todo".into()),
            origin_index: 0,
        }]
    );

    // Dragging onto collapsed group's header commits append to that group.
    st.step(SortableEvent::PointerDown {
        item_ids: vec!["t0".into()],
        group: Some("todo".into()),
        index: 0,
        pointer: [50.0, 40.0],
        scroll_offset: 0.0,
    });
    st.step(SortableEvent::PointerMoveInGroups {
        pointer: [50.0, 354.0],
        items: &items,
        groups: &groups,
        scroll_offset: 0.0,
    });
    assert_eq!(st.target(), Some(SortableTarget::header("done", 3)));
    let fx: Vec<_> = st.step(SortableEvent::PointerUp { cancelled: false }).into_iter().collect();
    assert_eq!(
        fx,
        vec![SortableEffect::CommitMove(SortableMultiMove {
            item_ids: vec!["t0".into()],
            to_group: Some("done".into()),
            to_index: 3,
        })]
    );
}

#[test]
fn can_drop_onto_predicate_requires_all_dragged_ids_and_falls_back_to_gap() {
    let items = flat_items();
    // Allow "a" onto "b", forbid "c" onto "b" (e.g. cycle prevention).
    let mut st = SortableState::new()
        .drop_onto_fraction(0.5)
        .can_drop_onto(|dragged, target| !(dragged == "c" && target == "b"));

    // Preserve Clone + Debug + PartialEq on SortableState with predicate attached.
    let cloned = st.clone();
    assert_eq!(st, cloned);
    assert!(format!("{st:?}").contains("CanDropOntoPredicate"));

    // Single allowed drag hits drop_onto centre band of "b" (y = 50..70).
    st.step(SortableEvent::PointerDown {
        item_ids: vec!["a".into()],
        group: None,
        index: 0,
        pointer: [10.0, 10.0],
        scroll_offset: 0.0,
    });
    st.step(SortableEvent::PointerMove {
        pointer: [10.0, 60.0],
        items: &items,
        scroll_offset: 0.0,
    });
    assert_eq!(st.target(), Some(SortableTarget::onto(None, 0, "b")));
    st.cancel();

    // Multi-drag ["a", "c"]: "c" fails predicate -> falls back to midpoint gap (y = 55 < mid 60 -> index 0).
    st.step(SortableEvent::PointerDown {
        item_ids: vec!["a".into(), "c".into()],
        group: None,
        index: 0,
        pointer: [10.0, 10.0],
        scroll_offset: 0.0,
    });
    st.step(SortableEvent::PointerMove {
        pointer: [10.0, 55.0],
        items: &items,
        scroll_offset: 0.0,
    });
    assert_eq!(st.target(), Some(SortableTarget::gap(None, 0)));

    // Past midpoint (y = 65 > mid 60) -> index 1 gap (after "b").
    st.step(SortableEvent::PointerMove {
        pointer: [10.0, 65.0],
        items: &items,
        scroll_offset: 0.0,
    });
    assert_eq!(st.target(), Some(SortableTarget::gap(None, 1)));
}

#[test]
fn keyboard_cross_group_move_skips_locked_restores_origin_and_uses_custom_announcer() {
    let groups = kanban_groups();
    let custom: SortableAnnounceFn = std::rc::Rc::new(|ev| match ev {
        SortableAnnouncement::Lifted { label, group, position, total, .. } => {
            format!("LIFT:{label}:{}:{position}/{total}", group.unwrap_or("-"))
        }
        SortableAnnouncement::Moved { label, group, position, total, .. } => {
            format!("MOVE:{label}:{}:{position}/{total}", group.unwrap_or("-"))
        }
        SortableAnnouncement::Dropped { label, group, position, total, .. } => {
            format!("DROP:{label}:{}:{position}/{total}", group.unwrap_or("-"))
        }
        SortableAnnouncement::Cancelled { label, group, position, total, .. } => {
            format!("CANCEL:{label}:{}:{position}/{total}", group.unwrap_or("-"))
        }
    });
    let mut st = SortableState::new().announcement_formatter_fn(custom);
    assert_eq!(st, st.clone());

    // Cannot lift or Alt+Arrow out of locked group.
    let (h, _) = st.handle_key_in_groups(&key(Key::Enter), "l0", "Locked", "locked", 0, &groups);
    assert!(!h);
    let (h, _) =
        st.handle_key_in_groups(&alt_key(Key::Down), "l0", "Locked", "locked", 0, &groups);
    assert!(!h);

    // Lift item 1 in "todo" ("To Do"), step Down across locked into "empty", then onto collapsed "done".
    let (h, fx) = st.handle_key_in_groups(&key(Key::Enter), "t1", "Task 1", "todo", 1, &groups);
    assert!(h);
    assert_eq!(
        fx.into_iter().collect::<Vec<_>>(),
        vec![SortableEffect::Announce("LIFT:Task 1:To Do:2/2".into())]
    );

    let (h, fx) = st.handle_key_in_groups(&key(Key::Down), "t1", "Task 1", "todo", 1, &groups);
    assert!(h);
    assert_eq!(st.target(), Some(SortableTarget::gap(Some("empty".into()), 0)));
    assert_eq!(
        fx.into_iter().collect::<Vec<_>>(),
        vec![SortableEffect::Announce("MOVE:Task 1:Empty:1/1".into())]
    );

    let (h, fx) = st.handle_key_in_groups(&key(Key::Down), "t1", "Task 1", "todo", 1, &groups);
    assert!(h);
    assert_eq!(st.target(), Some(SortableTarget::header("done", 3)));
    assert_eq!(
        fx.into_iter().collect::<Vec<_>>(),
        vec![SortableEffect::Announce("MOVE:Task 1:Done:4/4".into())]
    );

    // Escape restores origin_group ("todo") and origin_index (1) with origin_len (2).
    let (h, fx) = st.handle_key_in_groups(&key(Key::Escape), "t1", "Task 1", "todo", 1, &groups);
    assert!(h);
    assert!(!st.is_keyboard_lifted());
    let fx_vec: Vec<_> = fx.into_iter().collect();
    assert!(fx_vec.contains(&SortableEffect::RestoreOrder {
        item_ids: vec!["t1".into()],
        origin_group: Some("todo".into()),
        origin_index: 1,
    }));
    assert!(fx_vec.contains(&SortableEffect::Announce("CANCEL:Task 1:To Do:2/2".into())));

    // Lift at index 0 in "todo", move to index 0 in "empty", and drop: commits even though index == 0!
    st.handle_key_in_groups(&key(Key::Enter), "t0", "Task 0", "todo", 0, &groups);
    st.handle_key_in_groups(&key(Key::Down), "t0", "Task 0", "todo", 0, &groups);
    st.handle_key_in_groups(&key(Key::Down), "t0", "Task 0", "todo", 0, &groups);
    assert_eq!(st.target(), Some(SortableTarget::gap(Some("empty".into()), 0)));
    let (h, fx) = st.handle_key_in_groups(&key(Key::Enter), "t0", "Task 0", "todo", 0, &groups);
    assert!(h);
    let fx_vec: Vec<_> = fx.into_iter().collect();
    assert!(fx_vec.contains(&SortableEffect::CommitMove(SortableMultiMove {
        item_ids: vec!["t0".into()],
        to_group: Some("empty".into()),
        to_index: 0,
    })));
    assert!(fx_vec.contains(&SortableEffect::Announce("DROP:Task 0:Empty:1/1".into())));

    // Alt+Arrow directly crosses into unlocked empty group from last slot of "todo".
    let (h, fx) =
        st.handle_key_in_groups(&alt_key(Key::Down), "t1", "Task 1", "todo", 1, &groups);
    assert!(h);
    assert!(fx.into_iter().any(|e| matches!(
        e,
        SortableEffect::CommitMove(SortableMultiMove {
            to_group: Some(g),
            to_index: 0,
            ..
        }) if g == "empty"
    )));

    // Default announcement includes group display name when present.
    assert_eq!(
        default_sortable_announcement(SortableAnnouncement::Moved {
            label: "Card",
            group: Some("Done"),
            position: 4,
            total: 4,
        }),
        "Moved Card to position 4 of 4 in Done."
    );
}

#[test]
fn auto_scroll_tick_in_groups_scrolls_and_updates_target() {
    let groups = kanban_groups();
    let items = kanban_items();
    let mut st = SortableState::new();
    st.step(SortableEvent::PointerDown {
        item_ids: vec!["t0".into()],
        group: Some("todo".into()),
        index: 0,
        pointer: [50.0, 40.0],
        scroll_offset: 50.0,
    });
    st.step(SortableEvent::PointerMoveInGroups {
        pointer: [50.0, 354.0],
        items: &items,
        groups: &groups,
        scroll_offset: 50.0,
    });
    // First tick seeds clock; second tick scrolls near bottom edge of 0..360 viewport.
    assert!(st
        .step(SortableEvent::AutoScrollTickInGroups {
            now: 1.0,
            viewport_start: 0.0,
            viewport_extent: 360.0,
            max_scroll: 300.0,
            items: &items,
            groups: &groups,
        })
        .is_empty());
    let fx: Vec<_> = st
        .step(SortableEvent::AutoScrollTickInGroups {
            now: 1.05,
            viewport_start: 0.0,
            viewport_extent: 360.0,
            max_scroll: 300.0,
            items: &items,
            groups: &groups,
        })
        .into_iter()
        .collect();
    assert!(matches!(fx.as_slice(), [SortableEffect::ScrollTo(off)] if *off > 50.0));
    assert_eq!(st.target(), Some(SortableTarget::header("done", 3)));
}

#[test]
fn multi_drag_with_any_locked_item_is_blocked_at_start_and_mid_drag() {
    let groups = kanban_groups();
    let items = kanban_items();
    let mixed_ids = vec!["t0".to_owned(), "l0".to_owned()];

    // Direct target resolution blocks a drag carrying any locked item.
    assert_eq!(
        resolve_sortable_target_in_groups(
            &items,
            &groups,
            &mixed_ids,
            [50.0, 290.0],
            SortableAxis::Vertical,
            0.0,
            None,
        ),
        None
    );

    // Anchor "t0" is in unlocked "todo", but "l0" is in locked "locked" -> drag cannot start.
    let mut st = SortableState::new();
    st.step(SortableEvent::PointerDown {
        item_ids: mixed_ids.clone(),
        group: Some("todo".into()),
        index: 0,
        pointer: [50.0, 40.0],
        scroll_offset: 0.0,
    });
    st.step(SortableEvent::PointerMoveInGroups {
        pointer: [50.0, 290.0],
        items: &items,
        groups: &groups,
        scroll_offset: 0.0,
    });
    assert!(!st.is_dragging(), "multi-drag containing a locked item must not start");
    assert!(st.step(SortableEvent::PointerUp { cancelled: false }).is_empty());

    // If a carried item's group becomes locked mid-drag, target hides and release restores.
    let mut unlocked_groups = kanban_groups();
    unlocked_groups[1].locked = false;
    st.step(SortableEvent::PointerDown {
        item_ids: mixed_ids.clone(),
        group: Some("todo".into()),
        index: 0,
        pointer: [50.0, 40.0],
        scroll_offset: 0.0,
    });
    st.step(SortableEvent::PointerMoveInGroups {
        pointer: [50.0, 290.0],
        items: &items,
        groups: &unlocked_groups,
        scroll_offset: 0.0,
    });
    assert!(st.is_dragging());
    assert_eq!(st.target(), Some(SortableTarget::gap(Some("empty".into()), 0)));

    // Now re-lock "locked" mid-drag.
    st.step(SortableEvent::PointerMoveInGroups {
        pointer: [50.0, 295.0],
        items: &items,
        groups: &groups,
        scroll_offset: 0.0,
    });
    assert!(st.target().is_none(), "locking a carried item's group mid-drag must hide target");
    let fx: Vec<_> = st.step(SortableEvent::PointerUp { cancelled: false }).into_iter().collect();
    assert_eq!(
        fx,
        vec![SortableEffect::RestoreOrder {
            item_ids: mixed_ids,
            origin_group: Some("todo".into()),
            origin_index: 0,
        }]
    );
}

#[test]
fn keyboard_drop_cancels_and_restores_when_origin_or_target_group_locks_after_lift() {
    let groups = kanban_groups();

    // Case 1: target group locks after lift -> Enter cancels/restores (no CommitMove, no "Dropped").
    let mut st = SortableState::new();
    st.handle_key_in_groups(&key(Key::Enter), "t1", "Task 1", "todo", 1, &groups);
    st.handle_key_in_groups(&key(Key::Down), "t1", "Task 1", "todo", 1, &groups);
    assert_eq!(st.target(), Some(SortableTarget::gap(Some("empty".into()), 0)));

    let mut target_locked = kanban_groups();
    target_locked[2].locked = true;
    let (h, fx) =
        st.handle_key_in_groups(&key(Key::Enter), "t1", "Task 1", "todo", 1, &target_locked);
    assert!(h);
    assert!(!st.is_keyboard_lifted());
    let fx_vec: Vec<_> = fx.into_iter().collect();
    assert!(!fx_vec.iter().any(|e| matches!(e, SortableEffect::CommitMove(_))));
    assert!(fx_vec.contains(&SortableEffect::RestoreOrder {
        item_ids: vec!["t1".into()],
        origin_group: Some("todo".into()),
        origin_index: 1,
    }));
    assert!(fx_vec.iter().any(|e| matches!(
        e,
        SortableEffect::Announce(m) if m.contains("Reorder cancelled") && !m.contains("Dropped")
    )));

    // Case 2: origin group locks after lift -> Enter cancels/restores (no CommitMove, no "Dropped").
    st.handle_key_in_groups(&key(Key::Enter), "t1", "Task 1", "todo", 1, &groups);
    st.handle_key_in_groups(&key(Key::Down), "t1", "Task 1", "todo", 1, &groups);
    let mut origin_locked = kanban_groups();
    origin_locked[0].locked = true;
    let (h, fx) =
        st.handle_key_in_groups(&key(Key::Enter), "t1", "Task 1", "todo", 1, &origin_locked);
    assert!(h);
    assert!(!st.is_keyboard_lifted());
    let fx_vec: Vec<_> = fx.into_iter().collect();
    assert!(!fx_vec.iter().any(|e| matches!(e, SortableEffect::CommitMove(_))));
    assert!(fx_vec.contains(&SortableEffect::RestoreOrder {
        item_ids: vec!["t1".into()],
        origin_group: Some("todo".into()),
        origin_index: 1,
    }));
    assert!(fx_vec.iter().any(|e| matches!(
        e,
        SortableEffect::Announce(m) if m.contains("Reorder cancelled") && !m.contains("Dropped")
    )));
}

#[test]
fn auto_scroll_tick_in_groups_revalidates_locks_before_clock_init_and_zero_delta() {
    let items = kanban_items();
    let mixed_ids = vec!["t0".to_owned(), "l0".to_owned()];

    // Case 1: first tick (last_scroll_clock == None) sees carried item's group became locked ->
    // clears stale target immediately so PointerUp restores instead of committing.
    let mut unlocked = kanban_groups();
    unlocked[1].locked = false;
    let mut st = SortableState::new();
    st.step(SortableEvent::PointerDown {
        item_ids: mixed_ids.clone(),
        group: Some("todo".into()),
        index: 0,
        pointer: [50.0, 40.0],
        scroll_offset: 50.0,
    });
    st.step(SortableEvent::PointerMoveInGroups {
        pointer: [50.0, 290.0],
        items: &items,
        groups: &unlocked,
        scroll_offset: 50.0,
    });
    assert_eq!(st.target(), Some(SortableTarget::gap(Some("empty".into()), 0)));

    let relocked = kanban_groups();
    assert!(st
        .step(SortableEvent::AutoScrollTickInGroups {
            now: 1.0,
            viewport_start: 0.0,
            viewport_extent: 400.0,
            max_scroll: 300.0,
            items: &items,
            groups: &relocked,
        })
        .is_empty());
    assert!(st.target().is_none(), "initial tick must clear target when a dragged item locks");
    let fx: Vec<_> = st.step(SortableEvent::PointerUp { cancelled: false }).into_iter().collect();
    assert_eq!(
        fx,
        vec![SortableEffect::RestoreOrder {
            item_ids: mixed_ids,
            origin_group: Some("todo".into()),
            origin_index: 0,
        }]
    );

    // Case 2: zero-scroll-delta tick (pointer centered in viewport) sees existing target group
    // became locked -> clears stale target immediately so PointerUp restores instead of committing.
    let base_groups = kanban_groups();
    st.step(SortableEvent::PointerDown {
        item_ids: vec!["t0".into()],
        group: Some("todo".into()),
        index: 0,
        pointer: [50.0, 40.0],
        scroll_offset: 50.0,
    });
    st.step(SortableEvent::PointerMoveInGroups {
        pointer: [50.0, 290.0],
        items: &items,
        groups: &base_groups,
        scroll_offset: 50.0,
    });
    assert_eq!(st.target(), Some(SortableTarget::gap(Some("empty".into()), 0)));
    // Seed clock while target is still unlocked (pointer y=290 is center of 0..600 -> zero scroll).
    assert!(st
        .step(SortableEvent::AutoScrollTickInGroups {
            now: 1.0,
            viewport_start: 0.0,
            viewport_extent: 600.0,
            max_scroll: 300.0,
            items: &items,
            groups: &base_groups,
        })
        .is_empty());
    assert_eq!(st.target(), Some(SortableTarget::gap(Some("empty".into()), 0)));

    // Lock target group "empty" and tick again with zero scroll delta.
    let mut target_locked = kanban_groups();
    target_locked[2].locked = true;
    assert!(st
        .step(SortableEvent::AutoScrollTickInGroups {
            now: 1.05,
            viewport_start: 0.0,
            viewport_extent: 600.0,
            max_scroll: 300.0,
            items: &items,
            groups: &target_locked,
        })
        .is_empty());
    assert!(st.target().is_none(), "zero-delta tick must clear target when target group locks");
    let fx: Vec<_> = st.step(SortableEvent::PointerUp { cancelled: false }).into_iter().collect();
    assert_eq!(
        fx,
        vec![SortableEffect::RestoreOrder {
            item_ids: vec!["t0".into()],
            origin_group: Some("todo".into()),
            origin_index: 0,
        }]
    );
}

#[test]
fn step_keyboard_and_announcements_handle_huge_counts_in_o_groups() {
    let groups = vec![
        SortableGroupBounds::new("a", usize::MAX),
        SortableGroupBounds::new("locked", usize::MAX).locked(true),
        SortableGroupBounds::new("b", usize::MAX),
        SortableGroupBounds::new("collapsed", usize::MAX).collapsed(true),
    ];
    assert_eq!(
        step_keyboard_in_groups(&groups, Some("a"), Some("a"), 0, isize::MAX),
        Some(SortableTarget::header("collapsed", usize::MAX))
    );
    assert_eq!(
        step_keyboard_in_groups(&groups, Some("a"), Some("collapsed"), usize::MAX, isize::MIN),
        Some(SortableTarget::gap(Some("a".into()), 0))
    );
    assert_eq!(
        step_keyboard_in_groups(&groups, Some("a"), Some("a"), usize::MAX - 1, 1),
        Some(SortableTarget::gap(Some("b".into()), 0))
    );
    assert_eq!(
        step_keyboard_in_groups(&groups, Some("a"), Some("b"), 0, -1),
        Some(SortableTarget::gap(Some("a".into()), usize::MAX - 1))
    );
    assert_eq!(
        step_keyboard_in_groups(&groups, Some("a"), Some("b"), usize::MAX, 1),
        Some(SortableTarget::header("collapsed", usize::MAX))
    );
    assert_eq!(
        step_keyboard_in_groups(&groups, Some("a"), Some("b"), usize::MAX, 0),
        Some(SortableTarget::gap(Some("b".into()), usize::MAX))
    );
    assert_eq!(step_keyboard_in_groups(&groups, Some("locked"), Some("locked"), 0, 1), None);
    assert_eq!(step_keyboard_in_groups(&groups, Some("a"), None, 0, 1), None);

    let mut st = SortableState::new();
    assert!(st.handle_key_in_groups(&key(Key::Enter), "x", "Item", "a", 0, &groups).0);
    let (h, fx) = st.handle_key_in_groups(&key(Key::End), "x", "Item", "a", 0, &groups);
    assert!(h && !fx.is_empty());
    assert_eq!(st.target(), Some(SortableTarget::header("collapsed", usize::MAX)));
    let (h, fx) = st.handle_key_in_groups(&key(Key::Enter), "x", "Item", "a", 0, &groups);
    assert!(h && fx.into_iter().any(|e| matches!(e, SortableEffect::CommitMove(_))));

    let mut flat = SortableState::new();
    assert!(flat.handle_key(&key(Key::Enter), "x", "Item", None, 0, usize::MAX).0);
    assert!(flat.handle_key(&key(Key::End), "x", "Item", None, 0, usize::MAX).0);
    assert_eq!(flat.target(), Some(SortableTarget::gap(None, usize::MAX - 1)));
    assert!(flat.handle_key(&key(Key::Home), "x", "Item", None, 0, usize::MAX).0);
    assert_eq!(flat.target(), Some(SortableTarget::gap(None, 0)));
}

#[test]
fn sortable_pointer_and_auto_scroll_guard_non_finite_and_negative_inputs() {
    let items = flat_items();
    let mut st = SortableState::new();

    st.step(SortableEvent::PointerDown {
        item_ids: vec!["a".into()],
        group: None,
        index: 0,
        pointer: [f32::NAN, 10.0],
        scroll_offset: f32::NAN,
    });
    assert_eq!((st.phase(), st.scroll_offset), (&SortablePhase::Idle, 0.0));

    st.step(SortableEvent::PointerDown {
        item_ids: vec!["a".into()],
        group: None,
        index: 0,
        pointer: [10.0, f32::INFINITY],
        scroll_offset: -25.0,
    });
    assert_eq!((st.phase(), st.scroll_offset), (&SortablePhase::Idle, 0.0));

    st.step(SortableEvent::PointerDown {
        item_ids: vec!["a".into()],
        group: None,
        index: 0,
        pointer: [10.0, 10.0],
        scroll_offset: -5.0,
    });
    assert_eq!(st.scroll_offset, 0.0);
    st.step(SortableEvent::PointerMove { pointer: [f32::NAN, 200.0], items: &items, scroll_offset: f32::INFINITY });
    assert!(!st.is_dragging() && st.scroll_offset == 0.0);

    st.step(SortableEvent::PointerMove { pointer: [10.0, 155.0], items: &items, scroll_offset: 10.0 });
    assert!(st.is_dragging());
    let before = st.phase().clone();
    st.step(SortableEvent::PointerMove { pointer: [10.0, f32::NEG_INFINITY], items: &items, scroll_offset: -10.0 });
    assert_eq!((st.phase(), st.scroll_offset), (&before, 0.0));

    let tick = |st: &mut SortableState, now: f64| {
        st.step(SortableEvent::AutoScrollTick { now, viewport_start: 0.0, viewport_extent: 160.0, max_scroll: 200.0, items: &items })
    };
    assert!(tick(&mut st, f64::NAN).is_empty());
    assert!(tick(&mut st, 1.0).is_empty());
    assert!(tick(&mut st, f64::INFINITY).is_empty());
    let fx: Vec<_> = tick(&mut st, 1.05).into_iter().collect();
    assert!(matches!(fx.as_slice(), [SortableEffect::ScrollTo(off)] if off.is_finite() && *off > 0.0));
}

#[test]
fn sortable_distance_skips_nan_rects_in_grouped_and_ungrouped_targets() {
    let groups = vec![
        SortableGroupBounds::new("bad", 0).header_rect([f32::NAN, 0.0, 100.0, 20.0]),
        SortableGroupBounds::new("ok", 0).body_rect([200.0, 200.0, 100.0, 40.0]),
    ];
    let dragged = vec!["x".to_owned()];
    assert_eq!(
        resolve_sortable_target_in_groups(&[], &groups, &dragged, [10.0, 10.0], SortableAxis::Vertical, 0.0, None),
        Some(SortableTarget::gap(Some("ok".into()), 0)),
    );
    let items = vec![
        SortableItemBounds::new("n", 0, [f32::NAN, 0.0, 100.0, 40.0]).group("bad"),
        SortableItemBounds::new("a", 0, [200.0, 0.0, 100.0, 40.0]).group("ok"),
    ];
    assert_eq!(
        resolve_sortable_target(&items, &dragged, [10.0, 10.0], SortableAxis::Vertical, 0.0),
        Some(SortableTarget::gap(Some("ok".into()), 0)),
    );
    let only_nan = vec![SortableItemBounds::new("n", 0, [0.0, 0.0, f32::NAN, 40.0]).group("bad")];
    assert_eq!(resolve_sortable_target(&only_nan, &dragged, [10.0, 10.0], SortableAxis::Vertical, 0.0), None);
    let inf_groups = vec![
        SortableGroupBounds::new("inf", 0).body_rect([0.0, 0.0, f32::INFINITY, 40.0]),
        SortableGroupBounds::new("ok", 0).body_rect([200.0, 200.0, 100.0, 40.0]),
    ];
    assert_eq!(
        resolve_sortable_target_in_groups(&[], &inf_groups, &dragged, [10.0, 10.0], SortableAxis::Vertical, 0.0, None),
        Some(SortableTarget::gap(Some("ok".into()), 0)),
    );
    let main_bad = vec![
        SortableItemBounds::new("ny", 0, [0.0, f32::NAN, 100.0, 40.0]).group("bad"),
        SortableItemBounds::new("ih", 0, [0.0, 0.0, 100.0, f32::INFINITY]).group("bad"),
        SortableItemBounds::new("ok", 0, [200.0, 0.0, 100.0, 40.0]).group("ok"),
    ];
    assert_eq!(
        resolve_sortable_target(&main_bad, &dragged, [10.0, 10.0], SortableAxis::Vertical, 0.0),
        Some(SortableTarget::gap(Some("ok".into()), 0)),
    );
    let in_group = vec![
        SortableItemBounds::new("bad", 0, [f32::NAN, 0.0, 100.0, 40.0]).group("ok").accepts_drop_onto(true),
        SortableItemBounds::new("ok_i", 1, [0.0, 40.0, 100.0, 40.0]).group("ok"),
    ];
    let g = vec![SortableGroupBounds::new("ok", 2).body_rect([0.0, 0.0, 100.0, 80.0])];
    assert_eq!(resolve_sortable_target_in_groups(&in_group, &g, &dragged, [50.0, 20.0], SortableAxis::Vertical, 0.5, None), Some(SortableTarget::gap(Some("ok".into()), 1)));
}
