//! Regression tests for virtualized [`SortableItemRole::Host`] offscreen keyboard lifts and
//! dynamic [`SortableList::can_move`] AccessKit action filtering under both `.build(&k)` and
//! `.build_for(s, &k)`.

use std::borrow::Cow;
use std::collections::HashMap;

use rune::accesskit::{Node, NodeId, Role};
use rune::{Cx, El, Env, Key, KeyEvent, Runtime, col, el, row, text};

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

fn a11y_map<S: 'static>(rt: &Runtime<S>) -> HashMap<NodeId, Node> {
    rt.accessibility_tree().nodes.into_iter().collect()
}

fn a11y_actions_by_label<S: 'static>(rt: &Runtime<S>, label: &str) -> Vec<String> {
    rt.accessibility_tree()
        .nodes
        .into_iter()
        .find(|(_, n)| n.label() == Some(label))
        .map(|(_, n)| n.custom_actions().iter().map(|a| a.description.clone()).collect())
        .unwrap_or_default()
}

#[test]
fn virtual_host_offscreen_end_commit_survives_unmount_without_group_promotion() {
    struct LargeVirtualHostApp {
        rows: Vec<(String, String)>,
        version: u64,
        sortable: SortableState,
    }

    fn view(s: &LargeVirtualHostApp, _: &mut Cx<LargeVirtualHostApp>) -> El {
        let k = Kit::neutral(true);
        let list = SortableList::new("lb-big")
            .item_role(SortableItemRole::Host)
            .keyboard_mode(SortableKeyboardMode::Standard)
            .gap(4.0)
            .state(&s.sortable, |s: &mut LargeVirtualHostApp| &mut s.sortable)
            .on_move_tx(|s: &mut LargeVirtualHostApp, mv, tx| {
                let item = s.rows.remove(mv.from_index);
                s.rows.insert(mv.to_index, item);
                s.version += 1;
                tx.instant();
            })
            .virtual_rows_version(s.version)
            .virtual_rows(
                s.rows.len(),
                28.0,
                |s: &LargeVirtualHostApp, i| Cow::Borrowed(s.rows[i].0.as_str()),
                |s: &LargeVirtualHostApp, i| {
                    let (id, label) = &s.rows[i];
                    SortableItem::new(
                        id,
                        label,
                        row().key(format!("opt-{id}")).role("option").focusable(true).w_full().h(28.0).child(text(label)),
                    )
                },
            )
            .build(&k);

        col()
            .size(260.0, 268.0)
            .child(el().key("before-btn").role("button").label("Top").focusable(true).size(80.0, 28.0))
            .child(col().key("lb-root").role("listbox").label("Many rows").size(260.0, 200.0).child(list))
            .child(el().key("outside-btn").role("button").label("Done").focusable(true).size(80.0, 28.0))
    }

    let app = LargeVirtualHostApp {
        rows: (0..80).map(|i| (format!("r{i}"), format!("Row {i}"))).collect(),
        version: 0,
        sortable: SortableState::new(),
    };
    let mut rt = Runtime::new(app, view, (260.0, 268.0), Env::new(true, 1.0));
    step_frames(&mut rt, 2);

    // Focus row 0 (skipping before-btn) and lift with Space.
    rt.update(|_, tx| tx.focus("opt-r0", true));
    step_frames(&mut rt, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("opt-r0"));

    rt.key(KeyEvent::from(Key::Text(" ".into())));
    step_frames(&mut rt, 2);
    assert_eq!(rt.state.sortable.keyboard_lifted_id(), Some("r0"));

    // Press End: scrolls viewport to row 79, unmounting row 0. Lift must survive without promoting lb-big!
    rt.key(KeyEvent::from(Key::End));
    step_frames(&mut rt, 4);
    assert!(
        !rt.elements().iter().any(|e| e.key.as_deref() == Some("opt-r0")),
        "source row r0 must be unmounted after scrolling to row 79"
    );
    assert_eq!(
        rt.state.sortable.keyboard_lifted_id(),
        Some("r0"),
        "offscreen scroll must not cancel virtual Host keyboard lift"
    );
    let list_el = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("lb-big")).unwrap();
    assert_eq!(list_el.role, "none");
    assert!(!list_el.focusable, "transparent virtual list wrapper must stay non-focusable offscreen");
    let nodes = a11y_map(&rt);
    assert!(
        !nodes.values().any(|n| matches!(n.role(), Role::Group | Role::List | Role::ListItem)),
        "no Role::Group/List/ListItem wrapper may be promoted while lifted offscreen"
    );
    let (_, lb) = nodes.iter().find(|(_, n)| n.role() == Role::ListBox && n.label() == Some("Many rows")).unwrap();
    let (r79_id, _) = nodes.iter().find(|(_, n)| n.role() == Role::ListBoxOption && n.label() == Some("Row 79")).unwrap();
    assert!(lb.children().contains(r79_id), "ListBox must directly own mounted ListBoxOption rows");

    // Press Enter while source row is unmounted: commits r0 to index 79 and focuses opt-r0.
    rt.key(KeyEvent::from(Key::Enter));
    step_frames(&mut rt, 4);
    assert_eq!(rt.state.sortable.phase(), &SortablePhase::Idle);
    assert_eq!(rt.state.rows[0].0, "r1");
    assert_eq!(rt.state.rows[79].0, "r0");
    assert_eq!(focused_key(&rt).as_deref(), Some("opt-r0"));

    // Tab while lifted cancels cleanly and advances focus to the outside button.
    rt.key(KeyEvent::from(Key::Text(" ".into())));
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.sortable.keyboard_lifted_id(), Some("r0"));
    rt.key(KeyEvent::from(Key::Tab));
    step_frames(&mut rt, 2);
    assert_eq!(rt.state.sortable.phase(), &SortablePhase::Idle);
    assert_eq!(focused_key(&rt).as_deref(), Some("outside-btn"));

    // Focusing an outside control immediately after Space -> ArrowDown (step) must cancel cleanly
    // without any multi-commit blur suppression blocking deliberate focus-out.
    rt.update(|_, tx| tx.focus("opt-r78", true));
    step_frames(&mut rt, 1);
    rt.key(KeyEvent::from(Key::Text(" ".into())));
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.sortable.keyboard_lifted_id(), Some("r78"));
    rt.key(KeyEvent::from(Key::Down));
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.sortable.keyboard_lifted_id(), Some("r78"));
    rt.update(|_, tx| tx.focus("outside-btn", true));
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.sortable.phase(), &SortablePhase::Idle, "deliberate focus-out right after step must cancel lift");
    assert_eq!(focused_key(&rt).as_deref(), Some("outside-btn"));
}

#[test]
fn eager_plain_build_and_build_for_both_omit_dynamically_forbidden_can_move_a11y_actions() {
    struct PlainCanMoveApp {
        block_b: bool,
        use_build_for: bool,
        sortable: SortableState,
    }

    fn view(s: &PlainCanMoveApp, _: &mut Cx<PlainCanMoveApp>) -> El {
        let k = Kit::neutral(true);
        let ga = SortableGroup::new("a", "Group A").items([
            SortableItem::new("a1", "A1", el().w_full().h(28.0).child(text("A1"))),
            SortableItem::new("a2", "A2", el().w_full().h(28.0).child(text("A2"))),
        ]);
        let gb = SortableGroup::new("b", "Group B").items([
            SortableItem::new("b1", "B1", el().w_full().h(28.0).child(text("B1"))),
            SortableItem::new("b2", "B2", el().w_full().h(28.0).child(text("B2"))),
        ]);
        let list = SortableList::new("plain-cm")
            .groups([ga, gb])
            .state(&s.sortable, |s: &mut PlainCanMoveApp| &mut s.sortable)
            .can_move(|s: &PlainCanMoveApp, _, to_group| !(s.block_b && to_group == Some("b")));
        let built = if s.use_build_for { list.build_for(s, &k) } else { list.build(&k) };
        col().size(260.0, 260.0).child(built)
    }

    // 1. Plain .build(&k) syncs live can_move actions on mount and on subsequent state changes.
    let mut rt = Runtime::new(
        PlainCanMoveApp { block_b: true, use_build_for: false, sortable: SortableState::new() },
        view,
        (260.0, 260.0),
        Env::new(true, 1.0),
    );
    step_frames(&mut rt, 3);
    assert_eq!(a11y_actions_by_label(&rt, "A2"), vec!["Move up"], "plain .build(&k) must omit forbidden Move down");
    assert_eq!(a11y_actions_by_label(&rt, "B1"), vec!["Move up"], "plain .build(&k) must omit forbidden Move down");

    rt.update(|s, _| s.block_b = false);
    step_frames(&mut rt, 3);
    assert_eq!(a11y_actions_by_label(&rt, "A2"), vec!["Move up", "Move down"]);
    assert_eq!(a11y_actions_by_label(&rt, "B1"), vec!["Move up", "Move down"]);

    rt.update(|s, _| s.block_b = true);
    step_frames(&mut rt, 3);
    assert_eq!(a11y_actions_by_label(&rt, "A2"), vec!["Move up"]);

    // 2. .build_for(s, &k) evaluates synchronously on frame 1 without a post-layout sync pass.
    let mut rt_for = Runtime::new(
        PlainCanMoveApp { block_b: true, use_build_for: true, sortable: SortableState::new() },
        view,
        (260.0, 260.0),
        Env::new(true, 1.0),
    );
    step_frames(&mut rt_for, 1);
    assert_eq!(a11y_actions_by_label(&rt_for, "A2"), vec!["Move up"]);
    assert_eq!(a11y_actions_by_label(&rt_for, "B1"), vec!["Move up"]);
}
