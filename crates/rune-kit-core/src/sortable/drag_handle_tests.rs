//! Headless runtime tests for [`SortableItem::with_handle`] dedicated drag handle mode (#6288):
//! - Dragging inside the item body of a `with_handle` row never starts a reorder drag and leaves
//!   body drag controls uninterrupted, while dragging on the bound handle reorders cleanly (and
//!   computes `Ghost` grab offsets from the row rect rather than the handle's local origin).
//! - Keyboard focus, lift-move-drop, `Alt+Arrow` direct moves, and AccessKit `"Move up"` /
//!   `"Move down"` custom actions live strictly on the bound handle element; the outer `listitem`
//!   slot is not focusable unless `SortableItem::on_press` is set.
//! - `SortableItem::new` keeps full-row drag and slot focus, including when mixed in the same list.

use std::borrow::Cow;

use rune::{Cx, Drag, El, Env, Key, KeyEvent, Mods, Phase, Runtime, col, el, row, text};

use super::*;
use crate::Kit;

fn step_frames<S: 'static>(rt: &mut Runtime<S>, count: usize) {
    for _ in 0..count {
        rt.frame(1.0 / 60.0);
    }
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn focused_path<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).map(|e| e.path)
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .map(|e| e.rect)
        .unwrap_or_else(|| panic!("element {key:?} should exist"))
}

fn drag_between<S: 'static>(rt: &mut Runtime<S>, from: [f32; 2], to: [f32; 2]) {
    rt.pointer_move(from[0], from[1]);
    rt.pointer_down(from[0], from[1]);
    step_frames(rt, 1);
    let mid = [(from[0] + to[0]) * 0.5, (from[1] + to[1]) * 0.5];
    rt.pointer_move(mid[0], mid[1]);
    step_frames(rt, 1);
    rt.pointer_move(to[0], to[1]);
    step_frames(rt, 1);
    rt.pointer_up(to[0], to[1]);
    step_frames(rt, 2);
}

#[derive(Clone)]
struct SectionRow {
    id: String,
    label: String,
    use_handle: bool,
    custom_handle_key: Option<String>,
    custom_handle_label: Option<String>,
    handle_on_right: bool,
    pressable: bool,
    draggable: bool,
}

impl SectionRow {
    fn handled(id: &str, label: &str) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            use_handle: true,
            custom_handle_key: None,
            custom_handle_label: None,
            handle_on_right: false,
            pressable: false,
            draggable: true,
        }
    }

    fn full_row(id: &str, label: &str) -> Self {
        Self { use_handle: false, ..Self::handled(id, label) }
    }
}

struct HandleApp {
    rows: Vec<SectionRow>,
    version: u64,
    sortable: SortableState,
    use_virtual: bool,
    keyboard_mode: SortableKeyboardMode,
    presentation: SortableDragPresentation,
    drag_starts: usize,
    body_drags: usize,
    slot_presses: Vec<String>,
    moves: Vec<SortableMove>,
}

impl HandleApp {
    fn new(rows: Vec<SectionRow>) -> Self {
        Self {
            rows,
            version: 0,
            sortable: SortableState::new(),
            use_virtual: false,
            keyboard_mode: SortableKeyboardMode::Standard,
            presentation: SortableDragPresentation::Lift,
            drag_starts: 0,
            body_drags: 0,
            slot_presses: Vec::new(),
            moves: Vec::new(),
        }
    }

    fn ids(&self) -> Vec<&str> {
        self.rows.iter().map(|r| r.id.as_str()).collect()
    }

    fn build_item(spec: &SectionRow) -> SortableItem {
        let id = spec.id.clone();
        let label = spec.label.clone();
        let body_key = format!("body-{id}");
        let make_body = move || {
            el().key(body_key)
                .grow(1.0)
                .h(40.0)
                .on_drag(|s: &mut HandleApp, d: &mut Drag, _| {
                    if d.phase == Phase::Move {
                        s.body_drags += 1;
                    }
                })
                .child(text(label.clone()))
        };

        let mut item = if spec.use_handle {
            let custom_key = spec.custom_handle_key.clone();
            let custom_label = spec.custom_handle_label.clone();
            let handle_on_right = spec.handle_on_right;
            SortableItem::with_handle(&spec.id, &spec.label, move |handle| {
                let mut grip = el().size(28.0, 40.0).child(text("::"));
                if let Some(k) = custom_key {
                    grip = grip.key(k);
                }
                if let Some(l) = custom_label {
                    grip = grip.label(l);
                }
                let bound = handle.bind(grip);
                let body = make_body();
                if handle_on_right {
                    row().w_full().h(40.0).child(body).child(bound)
                } else {
                    row().w_full().h(40.0).child(bound).child(body)
                }
            })
        } else {
            SortableItem::new(&spec.id, &spec.label, el().key(format!("full-{id}")).w_full().h(40.0).child(text(&spec.label)))
        };

        item = item.draggable(spec.draggable);
        if spec.pressable {
            let press_id = spec.id.clone();
            item = item.on_press(move |s: &mut HandleApp| s.slot_presses.push(press_id.clone()));
        }
        item
    }
}

fn handle_view(s: &HandleApp, _: &mut Cx<HandleApp>) -> El {
    let k = Kit::neutral(true);
    let mut list = SortableList::new("hlist")
        .gap(4.0)
        .keyboard_mode(s.keyboard_mode)
        .drag_presentation(s.presentation)
        .state(&s.sortable, |s: &mut HandleApp| &mut s.sortable)
        .on_drag_start(|s: &mut HandleApp| s.drag_starts += 1)
        .on_move_tx(|s: &mut HandleApp, mv, tx| {
            let row = s.rows.remove(mv.from_index);
            s.rows.insert(mv.to_index, row);
            s.moves.push(mv);
            s.version += 1;
            tx.instant();
        });

    if s.use_virtual {
        list = list
            .virtual_rows(
                s.rows.len(),
                40.0,
                |s: &HandleApp, i| Cow::Borrowed(s.rows[i].id.as_str()),
                |s: &HandleApp, i| HandleApp::build_item(&s.rows[i]),
            )
            .virtual_rows_version(s.version);
    } else {
        list = list.items(s.rows.iter().map(HandleApp::build_item));
    }

    col().w_full().h_full().child(col().w_full().grow(1.0).min_h(0.0).child(list.build(&k)))
}

#[test]
fn with_handle_body_drag_does_not_reorder_while_handle_drag_reorders_cleanly() {
    for use_virtual in [false, true] {
        for presentation in [SortableDragPresentation::Lift, SortableDragPresentation::ghost()] {
            let mut app = HandleApp::new(vec![
                SectionRow::handled("a", "Alpha"),
                SectionRow::handled("b", "Beta"),
                SectionRow::handled("c", "Gamma"),
            ]);
            app.use_virtual = use_virtual;
            app.presentation = presentation;
            for r in &mut app.rows {
                r.handle_on_right = true;
            }

            let mut rt = Runtime::new(app, handle_view, (260.0, 220.0), Env::new(true, 1.0));
            step_frames(&mut rt, 2);

            // 1. Dragging on the item body does NOT start a reorder drag and leaves body drag active.
            let body_a = rect_of(&rt, "body-a");
            let body_c = rect_of(&rt, "body-c");
            drag_between(
                &mut rt,
                [body_a[0] + 20.0, body_a[1] + 20.0],
                [body_c[0] + 20.0, body_c[1] + 32.0],
            );
            assert_eq!(
                rt.state.ids(),
                ["a", "b", "c"],
                "body drag must not reorder (virtual={use_virtual}, pres={presentation:?})"
            );
            assert_eq!(rt.state.drag_starts, 0);
            assert!(rt.state.moves.is_empty());
            assert!(
                rt.state.body_drags > 0,
                "body inner drag handler must remain uninterrupted (virtual={use_virtual})"
            );

            // 2. Dragging on the right-aligned handle DOES start a reorder drag cleanly.
            let slot_a = rect_of(&rt, &item_key("hlist", "a"));
            let handle_a = rect_of(&rt, &item_handle_key("hlist", "a"));
            let slot_c = rect_of(&rt, &item_key("hlist", "c"));
            assert!(handle_a[0] > slot_a[0] + 100.0, "handle should sit on right side of slot");

            let start = [handle_a[0] + handle_a[2] * 0.5, handle_a[1] + handle_a[3] * 0.5];
            let target = [start[0], slot_c[1] + slot_c[3] * 0.8];

            rt.pointer_move(start[0], start[1]);
            rt.pointer_down(start[0], start[1]);
            step_frames(&mut rt, 1);
            rt.pointer_move(start[0], start[1] + 12.0);
            step_frames(&mut rt, 1);

            // Ghost position must track the row's top-left, not jump to the handle's x offset.
            if matches!(presentation, SortableDragPresentation::Ghost { .. }) {
                let ghost_pos = rt.state.sortable.ghost_position().expect("ghost active during drag");
                assert!(
                    (ghost_pos[0] - slot_a[0]).abs() < 1.0,
                    "ghost x should align with slot left ({}), got {} (virtual={use_virtual})",
                    slot_a[0],
                    ghost_pos[0]
                );
            }

            rt.pointer_move(target[0], target[1]);
            step_frames(&mut rt, 1);
            rt.pointer_up(target[0], target[1]);
            step_frames(&mut rt, 2);

            assert_eq!(
                rt.state.ids(),
                ["b", "c", "a"],
                "handle drag must reorder a to end (virtual={use_virtual}, pres={presentation:?})"
            );
            assert_eq!(rt.state.drag_starts, 1);
            assert_eq!(rt.state.moves.len(), 1);
        }
    }
}

#[test]
fn with_handle_keyboard_focus_reorder_and_a11y_actions_sit_on_handle_without_slot_tab_stop() {
    for use_virtual in [false, true] {
        let mut rows = vec![
            SectionRow::handled("a", "Alpha"),
            SectionRow::handled("b", "Beta"),
            SectionRow::handled("c", "Gamma"),
        ];
        rows[0].custom_handle_label = Some("Reorder Alpha".into());
        rows[1].custom_handle_label = Some("Reorder Beta".into());
        rows[2].custom_handle_label = Some("Reorder Gamma".into());

        let mut app = HandleApp::new(rows);
        app.use_virtual = use_virtual;

        let mut rt = Runtime::new(app, handle_view, (260.0, 220.0), Env::new(true, 1.0));
        rt.set_tab_visits_controls(true);
        step_frames(&mut rt, 2);

        // Tab steps directly handle-a -> handle-b -> handle-c with zero slot Tab stops.
        let ha = item_handle_key("hlist", "a");
        let hb = item_handle_key("hlist", "b");
        let hc = item_handle_key("hlist", "c");
        for expected in [&ha, &hb, &hc] {
            rt.key(KeyEvent::from(Key::Tab));
            step_frames(&mut rt, 1);
            assert_eq!(
                focused_key(&rt).as_deref(),
                Some(expected.as_str()),
                "Tab must skip outer slot and focus handle directly (virtual={use_virtual})"
            );
        }

        // AccessKit custom actions live on the handles, NOT on the outer listitem slots.
        let tree = rt.accessibility_tree();
        let actions_by_label = |lbl: &str| -> Vec<String> {
            tree.nodes
                .iter()
                .find(|(_, n)| n.label() == Some(lbl))
                .map(|(_, n)| n.custom_actions().iter().map(|a| a.description.clone()).collect())
                .unwrap_or_default()
        };
        assert!(actions_by_label("Alpha").is_empty(), "outer listitem slot must have no move actions");
        assert!(actions_by_label("Beta").is_empty(), "outer listitem slot must have no move actions");
        assert!(actions_by_label("Gamma").is_empty(), "outer listitem slot must have no move actions");
        assert_eq!(actions_by_label("Reorder Alpha"), vec!["Move down"]);
        assert_eq!(actions_by_label("Reorder Beta"), vec!["Move up", "Move down"]);
        assert_eq!(actions_by_label("Reorder Gamma"), vec!["Move up"]);

        // Space + ArrowUp + Enter on handle-c lifts, steps, drops, and restores focus to handle-c.
        rt.key(KeyEvent::from(Key::Text(" ".into())));
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.sortable.keyboard_lifted_id(), Some("c"));

        rt.key(KeyEvent::from(Key::Up));
        step_frames(&mut rt, 1);
        rt.key(KeyEvent::from(Key::Enter));
        step_frames(&mut rt, 3);

        assert_eq!(rt.state.ids(), ["a", "c", "b"], "lift-move-drop on handle must reorder (virtual={use_virtual})");
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some(hc.as_str()),
            "focus must stay on moved item's handle after commit (virtual={use_virtual})"
        );

        // Alt+ArrowUp on handle-c moves it to index 0 and keeps focus on handle-c.
        rt.key(KeyEvent { key: Key::Up, mods: Mods { alt: true, ..Mods::default() } });
        step_frames(&mut rt, 3);
        assert_eq!(rt.state.ids(), ["c", "a", "b"], "Alt+Up on handle must reorder (virtual={use_virtual})");
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some(hc.as_str()),
            "focus must stay on handle after Alt+Arrow (virtual={use_virtual})"
        );

        // Space then Escape cancels lift cleanly and keeps focus on handle-c.
        rt.key(KeyEvent::from(Key::Text(" ".into())));
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.sortable.keyboard_lifted_id(), Some("c"));
        rt.key(KeyEvent::from(Key::Escape));
        step_frames(&mut rt, 3);
        assert_eq!(rt.state.sortable.phase(), &SortablePhase::Idle);
        assert_eq!(focused_key(&rt).as_deref(), Some(hc.as_str()));
    }
}

#[test]
fn with_handle_keeps_slot_focusable_only_when_on_press_is_set_and_preserves_custom_handle_key() {
    let mut r0 = SectionRow::handled("a", "Alpha");
    r0.pressable = true;
    r0.custom_handle_key = Some("custom-grip-a".into());
    let r1 = SectionRow::handled("b", "Beta");

    let mut rt = Runtime::new(HandleApp::new(vec![r0, r1]), handle_view, (260.0, 200.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    step_frames(&mut rt, 2);

    // Tab 1: pressable slot of row "a".
    rt.key(KeyEvent::from(Key::Tab));
    step_frames(&mut rt, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some(item_key("hlist", "a").as_str()));

    // Enter activates slot on_press without lifting.
    rt.key(KeyEvent::from(Key::Enter));
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.slot_presses, vec!["a"]);
    assert_eq!(rt.state.sortable.phase(), &SortablePhase::Idle);

    // Tab 2: custom-keyed handle of row "a".
    rt.key(KeyEvent::from(Key::Tab));
    step_frames(&mut rt, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("custom-grip-a"));

    // Tab 3: skips non-pressable row "b" slot and lands directly on row "b"'s default handle.
    rt.key(KeyEvent::from(Key::Tab));
    step_frames(&mut rt, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some(item_handle_key("hlist", "b").as_str()));

    // Alt+Down on custom-keyed handle reorders and restores focus to "custom-grip-a".
    rt.update(|_, tx| tx.focus("custom-grip-a", true));
    step_frames(&mut rt, 1);
    rt.key(KeyEvent { key: Key::Down, mods: Mods { alt: true, ..Mods::default() } });
    step_frames(&mut rt, 2);
    assert_eq!(rt.state.ids(), ["b", "a"]);
    assert_eq!(focused_key(&rt).as_deref(), Some("custom-grip-a"));
}

#[test]
fn with_handle_respects_draggable_false_and_keyboard_mode_disabled() {
    // 1. Non-draggable handle item has no drag, no Tab stop, and no move actions.
    let mut locked = SectionRow::handled("locked", "Locked");
    locked.draggable = false;
    locked.custom_handle_label = Some("Reorder Locked".into());
    let mut movable = SectionRow::handled("open", "Open");
    movable.custom_handle_label = Some("Reorder Open".into());

    let mut rt = Runtime::new(
        HandleApp::new(vec![locked, movable]),
        handle_view,
        (260.0, 180.0),
        Env::new(true, 1.0),
    );
    rt.set_tab_visits_controls(true);
    step_frames(&mut rt, 2);

    // Tab skips locked handle and lands directly on open handle.
    rt.key(KeyEvent::from(Key::Tab));
    step_frames(&mut rt, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some(item_handle_key("hlist", "open").as_str()));

    let tree = rt.accessibility_tree();
    let locked_actions: Vec<String> = tree
        .nodes
        .iter()
        .find(|(_, n)| n.label() == Some("Reorder Locked"))
        .map(|(_, n)| n.custom_actions().iter().map(|a| a.description.clone()).collect())
        .unwrap_or_default();
    assert!(locked_actions.is_empty(), "non-draggable handle must expose no move actions");

    // Dragging locked handle does not start a drag.
    let lh = rect_of(&rt, &item_handle_key("hlist", "locked"));
    let oh = rect_of(&rt, &item_handle_key("hlist", "open"));
    drag_between(&mut rt, [lh[0] + 10.0, lh[1] + 20.0], [oh[0] + 10.0, oh[1] + 35.0]);
    assert_eq!(rt.state.ids(), ["locked", "open"]);
    assert_eq!(rt.state.drag_starts, 0);

    // 2. SortableKeyboardMode::Disabled keeps handle pointer drag while dropping handle focus.
    let mut disabled_app = HandleApp::new(vec![
        SectionRow::handled("x", "X"),
        SectionRow::handled("y", "Y"),
    ]);
    disabled_app.keyboard_mode = SortableKeyboardMode::Disabled;
    let mut rt2 = Runtime::new(disabled_app, handle_view, (260.0, 180.0), Env::new(true, 1.0));
    rt2.set_tab_visits_controls(true);
    step_frames(&mut rt2, 2);

    rt2.key(KeyEvent::from(Key::Tab));
    step_frames(&mut rt2, 1);
    assert_eq!(focused_key(&rt2), None, "Disabled keyboard mode must not make handles focusable");

    let hx = rect_of(&rt2, &item_handle_key("hlist", "x"));
    let sy = rect_of(&rt2, &item_key("hlist", "y"));
    drag_between(&mut rt2, [hx[0] + 10.0, hx[1] + 20.0], [hx[0] + 10.0, sy[1] + 35.0]);
    assert_eq!(rt2.state.ids(), ["y", "x"], "handle pointer drag must still work when keyboard is Disabled");
}

#[test]
fn sortable_item_new_keeps_full_row_drag_and_slot_focus_alongside_with_handle() {
    let mut h_row = SectionRow::handled("h", "Handled");
    h_row.custom_handle_label = Some("Reorder Handled".into());
    let rows = vec![SectionRow::full_row("f", "FullRow"), h_row];

    let mut rt = Runtime::new(HandleApp::new(rows), handle_view, (260.0, 180.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    step_frames(&mut rt, 2);

    // Tab 1 hits FullRow's slot; Tab 2 skips Handled's slot and hits Handled's handle.
    rt.key(KeyEvent::from(Key::Tab));
    step_frames(&mut rt, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some(item_key("hlist", "f").as_str()));

    rt.key(KeyEvent::from(Key::Tab));
    step_frames(&mut rt, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some(item_handle_key("hlist", "h").as_str()));

    // Full-row drag on SortableItem::new reorders across the with_handle item cleanly.
    let rf = rect_of(&rt, &item_key("hlist", "f"));
    let rh = rect_of(&rt, &item_key("hlist", "h"));
    drag_between(&mut rt, [rf[0] + 120.0, rf[1] + 20.0], [rf[0] + 120.0, rh[1] + 35.0]);
    assert_eq!(rt.state.ids(), ["h", "f"], "SortableItem::new must keep full-row drag");
    assert_eq!(rt.state.drag_starts, 1);
}

#[test]
fn with_handle_shared_custom_handle_key_across_rows_restores_focus_to_moved_row() {
    for use_virtual in [false, true] {
        let mut rows = vec![
            SectionRow::handled("a", "Alpha"),
            SectionRow::handled("b", "Beta"),
            SectionRow::handled("c", "Gamma"),
        ];
        for r in &mut rows {
            r.custom_handle_key = Some("grip".into());
        }
        // Keep row "c"'s outer slot focusable too so focus return must target row "c"'s handle,
        // neither row "a"'s colliding "grip" nor row "c"'s outer slot.
        rows[2].pressable = true;

        let mut app = HandleApp::new(rows);
        app.use_virtual = use_virtual;

        let mut rt = Runtime::new(app, handle_view, (260.0, 220.0), Env::new(true, 1.0));
        rt.set_tab_visits_controls(true);
        step_frames(&mut rt, 2);

        let slot_a = item_key("hlist", "a");
        let slot_c = item_key("hlist", "c");

        // Tab to row "c"'s handle: a-grip -> b-grip -> c-slot -> c-grip.
        for _ in 0..4 {
            rt.key(KeyEvent::from(Key::Tab));
            step_frames(&mut rt, 1);
        }
        assert_eq!(focused_key(&rt).as_deref(), Some("grip"));
        assert!(
            focused_path(&rt).as_deref().is_some_and(|p| p.contains(&slot_c)),
            "initial focus must sit on row c's grip, got {:?} (virtual={use_virtual})",
            focused_path(&rt)
        );

        // 1. Lift-move-drop (Space -> Up -> Enter) moves row "c" to index 1 and restores focus to row "c"'s grip.
        rt.key(KeyEvent::from(Key::Text(" ".into())));
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.sortable.keyboard_lifted_id(), Some("c"));

        rt.key(KeyEvent::from(Key::Up));
        step_frames(&mut rt, 1);
        rt.key(KeyEvent::from(Key::Enter));
        step_frames(&mut rt, 3);

        assert_eq!(rt.state.ids(), ["a", "c", "b"]);
        assert_eq!(focused_key(&rt).as_deref(), Some("grip"));
        let after_drop = focused_path(&rt).unwrap_or_default();
        assert!(
            after_drop.contains(&slot_c) && !after_drop.contains(&slot_a),
            "focus after lift-drop must stay on row c's grip, got {after_drop:?} (virtual={use_virtual})"
        );

        // 2. Direct Alt+Down moves row "c" back to index 2 and keeps focus on row "c"'s grip.
        rt.key(KeyEvent { key: Key::Down, mods: Mods { alt: true, ..Mods::default() } });
        step_frames(&mut rt, 3);
        assert_eq!(rt.state.ids(), ["a", "b", "c"]);
        assert_eq!(focused_key(&rt).as_deref(), Some("grip"));
        let after_alt = focused_path(&rt).unwrap_or_default();
        assert!(
            after_alt.contains(&slot_c) && !after_alt.contains(&slot_a),
            "focus after Alt+Arrow must stay on row c's grip, got {after_alt:?} (virtual={use_virtual})"
        );

        // 3. Space then Escape cancels lift and keeps focus on row "c"'s grip.
        rt.key(KeyEvent::from(Key::Text(" ".into())));
        step_frames(&mut rt, 1);
        rt.key(KeyEvent::from(Key::Escape));
        step_frames(&mut rt, 3);
        assert_eq!(rt.state.sortable.phase(), &SortablePhase::Idle);
        assert_eq!(focused_key(&rt).as_deref(), Some("grip"));
        let after_cancel = focused_path(&rt).unwrap_or_default();
        assert!(
            after_cancel.contains(&slot_c) && !after_cancel.contains(&slot_a),
            "focus after cancel must stay on row c's grip, got {after_cancel:?} (virtual={use_virtual})"
        );
    }
}

#[test]
fn with_handle_virtual_lift_focus_state_is_isolated_across_runtimes() {
    let mut rows1 = vec![
        SectionRow::handled("a", "Alpha"),
        SectionRow::handled("b", "Beta"),
        SectionRow::handled("c", "Gamma"),
    ];
    for r in &mut rows1 {
        r.custom_handle_key = Some("grip".into());
    }
    let mut app1 = HandleApp::new(rows1);
    app1.use_virtual = true;

    let mut app2 = HandleApp::new(vec![
        SectionRow::full_row("a", "Alpha"),
        SectionRow::full_row("b", "Beta"),
        SectionRow::full_row("c", "Gamma"),
    ]);
    app2.use_virtual = true;

    let mut rt1 = Runtime::new(app1, handle_view, (260.0, 220.0), Env::new(true, 1.0));
    let mut rt2 = Runtime::new(app2, handle_view, (260.0, 220.0), Env::new(true, 1.0));
    rt1.set_tab_visits_controls(true);
    rt2.set_tab_visits_controls(true);
    step_frames(&mut rt1, 2);
    step_frames(&mut rt2, 2);

    // Lift row "c" by its handle in runtime 1.
    for _ in 0..3 {
        rt1.key(KeyEvent::from(Key::Tab));
        step_frames(&mut rt1, 1);
    }
    rt1.key(KeyEvent::from(Key::Text(" ".into())));
    step_frames(&mut rt1, 1);
    assert_eq!(rt1.state.sortable.keyboard_lifted_id(), Some("c"));

    // Meanwhile in runtime 2 (same list_key "hlist"), lift and cancel row "c".
    for _ in 0..3 {
        rt2.key(KeyEvent::from(Key::Tab));
        step_frames(&mut rt2, 1);
    }
    rt2.key(KeyEvent::from(Key::Text(" ".into())));
    step_frames(&mut rt2, 1);
    assert_eq!(rt2.state.sortable.keyboard_lifted_id(), Some("c"));
    rt2.key(KeyEvent::from(Key::Escape));
    step_frames(&mut rt2, 2);
    assert_eq!(rt2.state.sortable.phase(), &SortablePhase::Idle);

    // Committing runtime 1's lift must still restore focus to row "c"'s "grip" handle.
    rt1.key(KeyEvent::from(Key::Up));
    step_frames(&mut rt1, 1);
    rt1.key(KeyEvent::from(Key::Enter));
    step_frames(&mut rt1, 3);

    let slot_c = item_key("hlist", "c");
    assert_eq!(rt1.state.ids(), ["a", "c", "b"]);
    assert_eq!(focused_key(&rt1).as_deref(), Some("grip"));
    assert!(
        focused_path(&rt1).as_deref().is_some_and(|p| p.contains(&slot_c)),
        "runtime 2 must not clobber runtime 1's virtual lifted handle focus target, got {:?}",
        focused_path(&rt1)
    );
}
