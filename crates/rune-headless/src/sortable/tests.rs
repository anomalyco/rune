use rune::{Cx, El, Env, Key, KeyEvent, Mods, Orientation, Runtime, col, row, text};

use super::*;

fn key(k: Key) -> KeyEvent {
    KeyEvent { key: k, mods: Mods::default() }
}

fn alt_key(k: Key) -> KeyEvent {
    KeyEvent { key: k, mods: Mods { alt: true, ..Mods::default() } }
}

fn find_a11y<'a>(v: &'a serde_json::Value, k: &str) -> Option<&'a serde_json::Value> {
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
    assert_eq!(st.target(), Some(SortableTarget { group: None, index: 2, drop_onto: None }));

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
    assert_eq!(
        st.target(),
        Some(SortableTarget { group: None, index: 0, drop_onto: Some("b".into()) })
    );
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