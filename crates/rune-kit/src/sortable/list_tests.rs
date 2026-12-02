use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el, text};

use super::*;
use crate::shell::{Reorder, ReorderLanding, SidebarRow};
use crate::Kit;

#[derive(Clone, Debug, PartialEq)]
struct Card {
    id: String,
    label: String,
    height: f32,
}

#[derive(Clone, Debug)]
struct GroupModel {
    id: String,
    label: String,
    collapsed: bool,
    items: Vec<Card>,
}

struct GroupedApp {
    groups: Vec<GroupModel>,
    sortable: SortableState,
    moves: Vec<SortableMove>,
    keyboard_mode: SortableKeyboardMode,
    scrollable: bool,
}

impl GroupedApp {
    fn apply_move(&mut self, mv: SortableMove) {
        self.moves.push(mv.clone());
        let from_g = self
            .groups
            .iter_mut()
            .find(|g| Some(g.id.as_str()) == mv.from_group.as_deref())
            .expect("source group exists");
        let item = from_g.items.remove(mv.from_index);
        let to_g = self
            .groups
            .iter_mut()
            .find(|g| Some(g.id.as_str()) == mv.to_group.as_deref())
            .expect("destination group exists");
        to_g.items.insert(mv.to_index, item);
    }

    fn ids(&self, group_id: &str) -> Vec<String> {
        self.groups
            .iter()
            .find(|g| g.id == group_id)
            .map(|g| g.items.iter().map(|i| i.id.clone()).collect())
            .unwrap_or_default()
    }
}

fn grouped_view(s: &GroupedApp, _: &mut Cx<GroupedApp>) -> El {
    let k = Kit::neutral(true);
    let groups = s.groups.iter().map(|g| {
        SortableGroup::new(&g.id, &g.label)
            .collapsed(g.collapsed)
            .items(g.items.iter().map(|c| {
                SortableItem::new(
                    &c.id,
                    &c.label,
                    el().w_full().h(c.height).child(text(&c.label)),
                )
            }))
    });
    let list = SortableList::new("board")
        .label("Task board")
        .groups(groups)
        .gap(4.0)
        .group_gap(12.0)
        .scrollable(s.scrollable)
        .keyboard_mode(s.keyboard_mode)
        .state(&s.sortable, |s: &mut GroupedApp| &mut s.sortable)
        .on_move_tx(|s: &mut GroupedApp, mv, tx| {
            s.apply_move(mv);
            tx.instant();
        })
        .build(&k);
    col().w_full().h_full().child(list)
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("element {key:?} should exist"))
        .rect
}

fn polite_announcements<S: 'static>(rt: &Runtime<S>) -> Vec<String> {
    rt.accessibility_tree()
        .nodes
        .into_iter()
        .filter_map(|(_, n)| {
            (n.live() == Some(rune::accesskit::Live::Polite))
                .then(|| n.label().map(str::to_owned))
                .flatten()
        })
        .collect()
}

#[test]
fn runtime_mixed_height_pointer_reorder_uses_measured_midpoints() {
    struct FlatApp {
        items: Vec<Card>,
        sortable: SortableState,
    }
    fn view(s: &FlatApp, _: &mut Cx<FlatApp>) -> El {
        let k = Kit::neutral(true);
        let list = SortableList::new("mixed")
            .items(s.items.iter().map(|c| {
                SortableItem::new(&c.id, &c.label, el().w_full().h(c.height).child(text(&c.label)))
            }))
            .gap(4.0)
            .state(&s.sortable, |s: &mut FlatApp| &mut s.sortable)
            .on_move(|s: &mut FlatApp, mv| {
                let item = s.items.remove(mv.from_index);
                s.items.insert(mv.to_index, item);
            })
            .build(&k);
        col().size(240.0, 300.0).child(list)
    }

    let app = FlatApp {
        items: vec![
            Card { id: "s".into(), label: "Short".into(), height: 24.0 },
            Card { id: "t".into(), label: "Tall".into(), height: 100.0 },
            Card { id: "m".into(), label: "Medium".into(), height: 40.0 },
        ],
        sortable: SortableState::new(),
    };
    let mut rt = Runtime::new(app, view, (240.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let r_short = rect_of(&rt, &item_key("mixed", "s"));
    let r_tall = rect_of(&rt, &item_key("mixed", "t"));
    let tall_mid = r_tall[1] + r_tall[3] * 0.5;

    // Drag short card down, but stop BEFORE tall card's midpoint -> no reorder.
    let sx = r_short[0] + 20.0;
    let sy = r_short[1] + r_short[3] * 0.5;
    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.pointer_move(sx, tall_mid - 10.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(sx, tall_mid - 10.0);
    rt.frame(1.0 / 60.0);
    let ids: Vec<_> = rt.state.items.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["s", "t", "m"], "stopping above tall card's midpoint keeps original order");

    // Drag short card PAST tall card's midpoint -> lands at index 1.
    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.pointer_move(sx, tall_mid + 10.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(sx, tall_mid + 10.0);
    rt.frame(1.0 / 60.0);
    let ids: Vec<_> = rt.state.items.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["t", "s", "m"], "crossing tall card's midpoint drops short card after it");
}

#[test]
fn runtime_scrolled_two_groups_edge_auto_scroll_and_cross_group_drop() {
    let app = GroupedApp {
        groups: vec![
            GroupModel {
                id: "g1".into(),
                label: "Backlog".into(),
                collapsed: false,
                items: (0..6)
                    .map(|i| Card {
                        id: format!("a{i}"),
                        label: format!("Alpha {i}"),
                        height: 36.0,
                    })
                    .collect(),
            },
            GroupModel {
                id: "g2".into(),
                label: "Archive".into(),
                collapsed: false,
                items: vec![
                    Card { id: "b0".into(), label: "Beta 0".into(), height: 48.0 },
                    Card { id: "b1".into(), label: "Beta 1".into(), height: 48.0 },
                ],
            },
        ],
        sortable: SortableState::new().auto_scroll(
            AutoScrollConfig::new().edge_zone(40.0).max_speed(600.0).min_speed(120.0),
        ),
        moves: Vec::new(),
        keyboard_mode: SortableKeyboardMode::Standard,
        scrollable: true,
    };

    // Short viewport (160pt tall) so Group 2 ("Archive") starts completely below the fold.
    let mut rt = Runtime::new(app, grouped_view, (240.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let r_a0 = rect_of(&rt, &item_key("board", "a0"));
    let r_b0_before = rect_of(&rt, &item_key("board", "b0"));
    assert!(r_b0_before[1] > 160.0, "Group 2 starts below the 160pt viewport: y={}", r_b0_before[1]);

    // Grab a0 and drag past the bottom edge of the 160pt viewport (y = 158).
    let sx = r_a0[0] + 20.0;
    let sy = r_a0[1] + r_a0[3] * 0.5;
    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.pointer_move(sx, 158.0);
    // Advance frames while pointer stays held at the bottom edge so drag_repeat_after scrolls down.
    for _ in 0..45 {
        rt.frame(1.0 / 60.0);
    }

    let r_b0_after = rect_of(&rt, &item_key("board", "b0"));
    assert!(
        r_b0_after[1] < r_b0_before[1] - 100.0,
        "edge auto-scroll should have scrolled Group 2 into view: before={}, after={}",
        r_b0_before[1],
        r_b0_after[1]
    );

    // Move pointer over b1's lower half and release to drop a0 into Group 2!
    let r_b1 = rect_of(&rt, &item_key("board", "b1"));
    let drop_y = (r_b1[1] + r_b1[3] * 0.75).min(155.0);
    rt.pointer_move(sx, drop_y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(sx, drop_y);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.moves.len(), 1);
    assert_eq!(rt.state.moves[0].from_group.as_deref(), Some("g1"));
    assert_eq!(rt.state.moves[0].to_group.as_deref(), Some("g2"));
    assert!(rt.state.ids("g2").contains(&"a0".to_string()));
    assert!(!rt.state.ids("g1").contains(&"a0".to_string()));

    // Verify auto-scroll stopped cleanly after drop (no further scroll drift across 15 frames).
    let y_after_drop = rect_of(&rt, &item_key("board", "b0"))[1];
    for _ in 0..15 {
        rt.frame(1.0 / 60.0);
    }
    let y_later = rect_of(&rt, &item_key("board", "b0"))[1];
    assert!(
        (y_later - y_after_drop).abs() < 0.5,
        "auto-scroll must stop cleanly after release: before={y_after_drop}, after={y_later}"
    );
}

#[test]
fn runtime_pointer_drop_into_empty_group_and_onto_header() {
    let app = GroupedApp {
        groups: vec![
            GroupModel {
                id: "g1".into(),
                label: "Inbox".into(),
                collapsed: false,
                items: vec![
                    Card { id: "x1".into(), label: "Item 1".into(), height: 32.0 },
                    Card { id: "x2".into(), label: "Item 2".into(), height: 32.0 },
                ],
            },
            GroupModel {
                id: "g2".into(),
                label: "Empty".into(),
                collapsed: false,
                items: vec![],
            },
        ],
        sortable: SortableState::new(),
        moves: Vec::new(),
        keyboard_mode: SortableKeyboardMode::Standard,
        scrollable: false,
    };

    let mut rt = Runtime::new(app, grouped_view, (240.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // 1. Drag x1 into empty group g2's empty drop zone.
    let r_x1 = rect_of(&rt, &item_key("board", "x1"));
    let r_empty = rect_of(&rt, "board-empty-g2");
    rt.pointer_move(r_x1[0] + 20.0, r_x1[1] + 16.0);
    rt.pointer_down(r_x1[0] + 20.0, r_x1[1] + 16.0);
    rt.pointer_move(r_empty[0] + 20.0, r_empty[1] + r_empty[3] * 0.5);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(r_empty[0] + 20.0, r_empty[1] + r_empty[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ids("g1"), vec!["x2"]);
    assert_eq!(rt.state.ids("g2"), vec!["x1"]);

    // 2. Drag x2 onto g2's header -> appends after x1!
    let r_x2 = rect_of(&rt, &item_key("board", "x2"));
    let r_hdr = rect_of(&rt, &group_header_key("board", "g2"));
    rt.pointer_move(r_x2[0] + 20.0, r_x2[1] + 16.0);
    rt.pointer_down(r_x2[0] + 20.0, r_x2[1] + 16.0);
    rt.pointer_move(r_hdr[0] + 20.0, r_hdr[1] + r_hdr[3] * 0.5);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(r_hdr[0] + 20.0, r_hdr[1] + r_hdr[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ids("g1"), Vec::<String>::new());
    assert_eq!(rt.state.ids("g2"), vec!["x1", "x2"]);
}

#[test]
fn runtime_keyboard_lift_move_commit_escape_and_alt_arrows_with_live_aria() {
    let app = GroupedApp {
        groups: vec![
            GroupModel {
                id: "g1".into(),
                label: "First".into(),
                collapsed: false,
                items: vec![
                    Card { id: "k1".into(), label: "One".into(), height: 32.0 },
                    Card { id: "k2".into(), label: "Two".into(), height: 32.0 },
                ],
            },
            GroupModel {
                id: "g2".into(),
                label: "Second".into(),
                collapsed: false,
                items: vec![],
            },
        ],
        sortable: SortableState::new(),
        moves: Vec::new(),
        keyboard_mode: SortableKeyboardMode::Standard,
        scrollable: false,
    };

    let mut rt = Runtime::new(app, grouped_view, (240.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Focus k1 via Tab.
    rt.key(KeyEvent::from(Key::Tab));
    rt.frame(1.0 / 60.0);

    // Space lifts k1 and announces pickup.
    rt.key(KeyEvent::from(Key::Text(" ".into())));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.keyboard_lifted_id(), Some("k1"));
    assert!(
        polite_announcements(&rt).iter().any(|m| m.contains("Picked up One")),
        "lift should emit polite ARIA announcement: {:?}",
        polite_announcements(&rt)
    );

    // ArrowDown twice: (g1, 0) -> (g1, 1) -> empty (g2, 0)!
    rt.key(KeyEvent::from(Key::Down));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent::from(Key::Down));
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.sortable.target(),
        Some(&SortableTarget { group: Some("g2".into()), index: 0, gap: 0, on_header: false })
    );

    // Enter commits k1 into empty group g2 and announces drop.
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.phase(), &SortablePhase::Idle);
    assert_eq!(rt.state.ids("g1"), vec!["k2"]);
    assert_eq!(rt.state.ids("g2"), vec!["k1"]);
    assert!(
        polite_announcements(&rt).iter().any(|m| m.contains("Dropped One in Second")),
        "drop should emit polite ARIA announcement: {:?}",
        polite_announcements(&rt)
    );

    // Lift k1 (still focused!), ArrowUp, then Escape cancels cleanly without moving.
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.keyboard_lifted_id(), Some("k1"));
    rt.key(KeyEvent::from(Key::Up));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.phase(), &SortablePhase::Idle);
    assert_eq!(rt.state.ids("g2"), vec!["k1"], "Escape cancels without moving");
    assert!(
        polite_announcements(&rt).iter().any(|m| m.contains("Reorder cancelled")),
        "cancel should emit polite ARIA announcement: {:?}",
        polite_announcements(&rt)
    );

    // Direct Alt+ArrowUp moves k1 immediately back into g1 at index 1 with announcement!
    let alt_up = KeyEvent { key: Key::Up, mods: Mods { alt: true, ..Mods::default() } };
    rt.key(alt_up);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ids("g1"), vec!["k2", "k1"]);
    assert_eq!(rt.state.ids("g2"), Vec::<String>::new());
    assert!(
        polite_announcements(&rt).iter().any(|m| m.contains("Moved One to First")),
        "Alt+Up should emit polite ARIA announcement: {:?}",
        polite_announcements(&rt)
    );
}

#[test]
fn runtime_alt_arrows_only_mode_preserves_space_enter_and_exposes_a11y_actions() {
    let app = GroupedApp {
        groups: vec![GroupModel {
            id: "g1".into(),
            label: "Tasks".into(),
            collapsed: false,
            items: vec![
                Card { id: "a".into(), label: "First".into(), height: 32.0 },
                Card { id: "b".into(), label: "Second".into(), height: 32.0 },
            ],
        }],
        sortable: SortableState::new(),
        moves: Vec::new(),
        keyboard_mode: SortableKeyboardMode::AltArrowsOnly,
        scrollable: false,
    };

    let mut rt = Runtime::new(app, grouped_view, (240.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Focus first item.
    rt.key(KeyEvent::from(Key::Tab));
    rt.frame(1.0 / 60.0);

    // Bare Space and Enter do NOT enter lift mode in AltArrowsOnly mode.
    rt.key(KeyEvent::from(Key::Text(" ".into())));
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.phase(), &SortablePhase::Idle);

    // AccessKit custom actions advertise "Move down" on first item and "Move up" on second item.
    let tree = rt.accessibility_tree();
    let actions_of = |label: &str| -> Vec<String> {
        tree.nodes
            .iter()
            .find(|(_, n)| n.label() == Some(label))
            .map(|(_, n)| {
                n.custom_actions()
                    .iter()
                    .map(|a| a.description.clone())
                    .collect()
            })
            .unwrap_or_default()
    };
    assert_eq!(actions_of("First"), vec!["Move down"]);
    assert_eq!(actions_of("Second"), vec!["Move up"]);

    // Alt+ArrowDown still reorders immediately.
    let alt_down = KeyEvent { key: Key::Down, mods: Mods { alt: true, ..Mods::default() } };
    rt.key(alt_down);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ids("g1"), vec!["b", "a"]);
}

#[test]
fn existing_reorder_and_sidebar_row_reorder_remain_compatible() {
    struct SidebarApp {
        items: Vec<String>,
        reorder: Reorder,
    }
    fn view(s: &SidebarApp, _: &mut Cx<SidebarApp>) -> El {
        let k = Kit::neutral(true);
        col().size(220.0, 200.0).gap(2.0).children(
            s.items.iter().enumerate().map(|(i, label)| {
                SidebarRow::new(label.as_str())
                    .reorder(
                        &s.reorder,
                        i,
                        s.items.len(),
                        |s: &mut SidebarApp| &mut s.reorder,
                        |s: &mut SidebarApp, from, to| {
                            let item = s.items.remove(from);
                            s.items.insert(to, item);
                        },
                    )
                    .build(&k)
            }),
        )
    }

    let app = SidebarApp {
        items: vec!["Alpha".into(), "Beta".into(), "Gamma".into()],
        reorder: Reorder::new().gap(2.0).landing(ReorderLanding::HalfRow),
    };
    let mut rt = Runtime::new(app, view, (220.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.reorder.dragging(), None);
    assert_eq!(rt.state.items, ["Alpha", "Beta", "Gamma"]);
}
