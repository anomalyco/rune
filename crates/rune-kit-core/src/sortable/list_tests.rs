use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el, text};

use super::*;
#[cfg(feature = "shell-layout")]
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
            (n.live() == Some(rune::a11y::Live::Polite))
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

#[cfg(feature = "shell-layout")]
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

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn inner_rect_of<S: 'static>(rt: &Runtime<S>, list_key: &str, item_id: &str) -> [f32; 4] {
    let slot_suffix = format!("{}/inner", item_key(list_key, item_id));
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(&slot_suffix))
        .unwrap_or_else(|| panic!("inner element ending with {slot_suffix:?} should exist"))
        .rect
}

fn inner_info_of<S: 'static>(rt: &Runtime<S>, list_key: &str, item_id: &str) -> rune::ElementInfo {
    let slot_suffix = format!("{}/inner", item_key(list_key, item_id));
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(&slot_suffix))
        .unwrap_or_else(|| panic!("inner element ending with {slot_suffix:?} should exist"))
}

#[test]
fn runtime_ghost_presentation_tracks_pointer_at_grab_offset_without_sibling_motion() {
    struct GhostApp {
        items: Vec<Card>,
        sortable: SortableState,
    }
    fn view(s: &GhostApp, _: &mut Cx<GhostApp>) -> El {
        let k = Kit::neutral(true);
        let list = SortableList::new("ghost")
            .items(s.items.iter().map(|c| {
                SortableItem::new(&c.id, &c.label, el().w_full().h(c.height).child(text(&c.label)))
            }))
            .gap(4.0)
            .drag_presentation(SortableDragPresentation::ghost())
            .state(&s.sortable, |s: &mut GhostApp| &mut s.sortable)
            .on_move(|s: &mut GhostApp, mv| {
                let item = s.items.remove(mv.from_index);
                s.items.insert(mv.to_index, item);
            })
            .build(&k);
        col().size(240.0, 300.0).child(list)
    }

    let app = GhostApp {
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

    let r_short = rect_of(&rt, &item_key("ghost", "s"));
    let r_tall_before = inner_rect_of(&rt, "ghost", "t");
    assert!(find_el(&rt, &drag_ghost_key("ghost")).is_none(), "no ghost while idle");

    // Grab Short at grab_offset (25, 10) inside the item and drag past Tall's midpoint in 2D.
    let grab_x = r_short[0] + 25.0;
    let grab_y = r_short[1] + 10.0;
    rt.pointer_move(grab_x, grab_y);
    rt.pointer_down(grab_x, grab_y);
    rt.pointer_move(75.0, 95.0);
    rt.frame(1.0 / 60.0);

    let ghost = find_el(&rt, &drag_ghost_key("ghost")).expect("ghost should mount while dragging");
    assert!(
        (ghost.rect[0] - 50.0).abs() < 0.5 && (ghost.rect[1] - 85.0).abs() < 0.5,
        "ghost top-left tracks pointer minus grab offset: {:?}",
        ghost.rect
    );
    assert!(
        (ghost.rect[2] - r_short[2]).abs() < 0.5 && (ghost.rect[3] - r_short[3]).abs() < 0.5,
        "ghost matches dragged item dimensions: ghost={:?}, item={:?}",
        ghost.rect,
        r_short
    );
    assert!(
        (ghost.layer_opacity - DEFAULT_GHOST_OPACITY).abs() < 1e-3,
        "ghost layer_opacity defaults to 0.95, got {}",
        ghost.layer_opacity
    );

    // Dimmed source stays at original slot with 0.5 opacity; siblings do not shift.
    let src = inner_info_of(&rt, "ghost", "s");
    assert!((src.rect[1] - r_short[1]).abs() < 0.5, "source remains in place");
    assert!((src.opacity - DEFAULT_GHOST_SOURCE_OPACITY).abs() < 1e-3, "source dimmed to 0.5");
    let r_tall_during = inner_rect_of(&rt, "ghost", "t");
    assert!(
        (r_tall_during[1] - r_tall_before[1]).abs() < 0.5,
        "Ghost mode has no sibling motion: before={:?}, during={:?}",
        r_tall_before,
        r_tall_during
    );

    // Moving within the same target slot updates ghost via Live without waiting for target change.
    rt.pointer_move(85.0, 102.0);
    rt.frame(1.0 / 60.0);
    let ghost_moved = find_el(&rt, &drag_ghost_key("ghost")).expect("ghost remains mounted");
    assert!(
        (ghost_moved.rect[0] - 60.0).abs() < 0.5 && (ghost_moved.rect[1] - 92.0).abs() < 0.5,
        "ghost follows pointer continuously: {:?}",
        ghost_moved.rect
    );

    // Release commits reorder and immediately unmounts the ghost.
    rt.pointer_up(85.0, 102.0);
    rt.frame(1.0 / 60.0);
    assert!(find_el(&rt, &drag_ghost_key("ghost")).is_none(), "ghost unmounts immediately on drop");
    let ids: Vec<_> = rt.state.items.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["t", "s", "m"]);
    assert!((inner_info_of(&rt, "ghost", "s").opacity - 1.0).abs() < 1e-3);
}

#[test]
fn runtime_lift_presentation_tracks_pointer_displaces_neighbours_and_settles_with_reduced_motion() {
    struct LiftApp {
        items: Vec<Card>,
        sortable: SortableState,
    }
    fn view(s: &LiftApp, _: &mut Cx<LiftApp>) -> El {
        let k = Kit::neutral(true);
        let list = SortableList::new("lift")
            .items(s.items.iter().map(|c| {
                SortableItem::new(&c.id, &c.label, el().w_full().h(c.height).child(text(&c.label)))
            }))
            .gap(4.0)
            .drag_presentation(SortableDragPresentation::Lift)
            .state(&s.sortable, |s: &mut LiftApp| &mut s.sortable)
            .on_move(|s: &mut LiftApp, mv| {
                let item = s.items.remove(mv.from_index);
                s.items.insert(mv.to_index, item);
            })
            .build(&k);
        col().size(240.0, 300.0).child(list)
    }

    let make_rt = |reduced_motion: bool| {
        let app = LiftApp {
            items: vec![
                Card { id: "s".into(), label: "Short".into(), height: 24.0 },
                Card { id: "t".into(), label: "Tall".into(), height: 100.0 },
                Card { id: "m".into(), label: "Medium".into(), height: 40.0 },
            ],
            sortable: SortableState::new(),
        };
        let mut rt = Runtime::new(app, view, (240.0, 300.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(reduced_motion);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    };

    // 1. Standard motion: lifted item tracks pointer immediately, neighbour springs aside, drop settles.
    let mut rt = make_rt(false);
    let r_short = rect_of(&rt, &item_key("lift", "s"));
    let sx = r_short[0] + 20.0;
    let sy = r_short[1] + 12.0; // center of 24pt Short

    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    // Drag past Tall's midpoint (y=78) to y=100 (Short visual top = 88, new slot after drop = 104).
    rt.pointer_move(sx, 100.0);
    rt.frame(1.0 / 60.0);

    let lifted_y = inner_rect_of(&rt, "lift", "s")[1];
    assert!((lifted_y - 88.0).abs() < 0.5, "lifted item follows pointer instantly: y={lifted_y}");

    // Tall (originally at y=28) is springing upward toward y=0 (not yet fully landed on frame 1).
    let tall_mid_spring = inner_rect_of(&rt, "lift", "t")[1];
    assert!(
        tall_mid_spring > 0.5 && tall_mid_spring < 27.5,
        "neighbour springs aside smoothly: y={tall_mid_spring}"
    );
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    let tall_settled = inner_rect_of(&rt, "lift", "t")[1];
    assert!(tall_settled.abs() < 0.5, "neighbour finishes at y=0 to open the gap: y={tall_settled}");

    // Drop Short at y=100 (drawn top 88.0 -> resting new slot 104.0): settles on spring!
    rt.pointer_up(sx, 100.0);
    rt.frame(1.0 / 60.0);
    let ids: Vec<_> = rt.state.items.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["t", "s", "m"]);
    let drop_mid = inner_rect_of(&rt, "lift", "s")[1];
    assert!(
        drop_mid > 88.5 && drop_mid < 103.5,
        "dropped item settles on the list spring instead of snapping: y={drop_mid}"
    );
    for _ in 0..45 {
        rt.frame(1.0 / 60.0);
    }
    let drop_rest = inner_rect_of(&rt, "lift", "s")[1];
    assert!((drop_rest - 104.0).abs() < 0.5, "dropped item rests at new slot y=104: y={drop_rest}");

    // 2. Reduce Motion: neighbour displacement and drop both land immediately in one frame.
    let mut rm = make_rt(true);
    rm.pointer_move(sx, sy);
    rm.pointer_down(sx, sy);
    rm.pointer_move(sx, 100.0);
    rm.frame(1.0 / 60.0);
    assert!(
        inner_rect_of(&rm, "lift", "t")[1].abs() < 0.5,
        "under Reduce Motion neighbour snaps immediately to y=0"
    );
    rm.pointer_up(sx, 100.0);
    rm.frame(1.0 / 60.0);
    let rm_drop = inner_rect_of(&rm, "lift", "s")[1];
    assert!(
        (rm_drop - 104.0).abs() < 0.5,
        "under Reduce Motion dropped item lands immediately at y=104: y={rm_drop}"
    );
}

#[test]
fn runtime_auto_scroll_advances_every_120hz_frame_zero_at_dt_zero_and_event_rate_independent() {
    let make_rt = || {
        let app = GroupedApp {
            groups: vec![GroupModel {
                id: "g1".into(),
                label: "Long".into(),
                collapsed: false,
                items: (0..18)
                    .map(|i| Card {
                        id: format!("i{i}"),
                        label: format!("Item {i}"),
                        height: 36.0,
                    })
                    .collect(),
            }],
            sortable: SortableState::new().auto_scroll(
                AutoScrollConfig::new().edge_zone(40.0).max_speed(600.0).min_speed(120.0),
            ),
            moves: Vec::new(),
            keyboard_mode: SortableKeyboardMode::Standard,
            scrollable: true,
        };
        let mut rt = Runtime::new(app, grouped_view, (240.0, 160.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 120.0);
        rt
    };

    // 1. 120 Hz pacing + dt == 0 zero scroll + event-rate independence.
    let mut rt120 = make_rt();
    let r0 = rect_of(&rt120, &item_key("board", "i0"));
    let sx = r0[0] + 20.0;
    let sy = r0[1] + 18.0;
    rt120.pointer_move(sx, sy);
    rt120.pointer_down(sx, sy);
    rt120.pointer_move(sx, 158.0);
    // Entry frame at dt == 0 must NOT scroll.
    rt120.frame(0.0);
    let y_entry = rect_of(&rt120, &item_key("board", "i0"))[1];
    assert!((y_entry - r0[1]).abs() < 0.1, "zero scroll on dt == 0 entry frame");

    // Multiple raw pointer events on the same dt == 0 frame must NOT scroll either.
    for dx in 1..=5 {
        rt120.pointer_move(sx + dx as f32 * 0.5, 158.0);
    }
    rt120.frame(0.0);
    let y_same_frame = rect_of(&rt120, &item_key("board", "i0"))[1];
    assert!(
        (y_same_frame - y_entry).abs() < 0.1,
        "high-rate pointer events at dt == 0 must not drive auto-scroll: before={y_entry}, after={y_same_frame}"
    );

    // Every single 120 Hz frame (12 consecutive frames = 0.1s) must advance the scroll!
    let mut prev_y = y_same_frame;
    for frame_idx in 0..12 {
        rt120.frame(1.0 / 120.0);
        let next_y = rect_of(&rt120, &item_key("board", "i0"))[1];
        assert!(
            next_y < prev_y - 1.0,
            "120 Hz frame {frame_idx} must advance scroll smoothly: prev={prev_y}, next={next_y}"
        );
        prev_y = next_y;
    }
    let scrolled_120hz = y_same_frame - prev_y;

    // 2. Compare against 60 Hz over the exact same elapsed 0.1s (6 frames at 1/60s):
    //    distance traveled must match (proportional to elapsed dt, independent of refresh rate).
    let mut rt60 = make_rt();
    rt60.pointer_move(sx, sy);
    rt60.pointer_down(sx, sy);
    rt60.pointer_move(sx, 158.0);
    rt60.frame(0.0);
    let y0_60 = rect_of(&rt60, &item_key("board", "i0"))[1];
    for _ in 0..6 {
        rt60.frame(1.0 / 60.0);
    }
    let scrolled_60hz = y0_60 - rect_of(&rt60, &item_key("board", "i0"))[1];
    assert!(
        (scrolled_120hz - scrolled_60hz).abs() < 1.5,
        "0.1s of 120Hz scroll ({scrolled_120hz}) must match 0.1s of 60Hz scroll ({scrolled_60hz})"
    );

    // Target updates cleanly as items scroll under the pointer, and stops cleanly on cancel.
    assert!(
        rt120.state.sortable.target().is_some_and(|t| t.index > 2),
        "drop target advanced as list auto-scrolled: {:?}",
        rt120.state.sortable.target()
    );
    rt120.cancel_pointer();
    rt120.frame(1.0 / 120.0);
    let y_cancelled = rect_of(&rt120, &item_key("board", "i0"))[1];
    for _ in 0..10 {
        rt120.frame(1.0 / 120.0);
    }
    let y_later = rect_of(&rt120, &item_key("board", "i0"))[1];
    assert!((y_later - y_cancelled).abs() < 0.5, "auto-scroll stops cleanly on cancel");
}

#[test]
fn runtime_horizontal_external_scroll_auto_scrolls_left_and_right_edges() {
    struct WideApp {
        items: Vec<Card>,
        sortable: SortableState,
    }
    fn view(s: &WideApp, _: &mut Cx<WideApp>) -> El {
        let k = Kit::neutral(true);
        let list = SortableList::new("wide")
            .items(s.items.iter().map(|c| {
                SortableItem::new(&c.id, &c.label, el().w(500.0).h(c.height).child(text(&c.label)))
            }))
            .gap(4.0)
            .scroll_viewport_key("wide-vp")
            .drag_presentation(SortableDragPresentation::ghost())
            .state(&s.sortable, |s: &mut WideApp| &mut s.sortable)
            .build(&k);
        let vp = watch_scroll_viewport(
            col().key("wide-vp").size(200.0, 200.0).scroll_xy().child(
                col().w(500.0).child(list),
            ),
            "wide",
        );
        col().size(200.0, 200.0).child(vp)
    }

    let app = WideApp {
        items: vec![
            Card { id: "a".into(), label: "Alpha".into(), height: 40.0 },
            Card { id: "b".into(), label: "Beta".into(), height: 40.0 },
        ],
        sortable: SortableState::new().auto_scroll(
            AutoScrollConfig::new().edge_zone(40.0).max_speed(600.0).min_speed(120.0),
        ),
    };
    let mut rt = Runtime::new(app, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);

    let x_before = rect_of(&rt, &item_key("wide", "a"))[0];
    rt.pointer_move(40.0, 20.0);
    rt.pointer_down(40.0, 20.0);
    rt.pointer_move(196.0, 20.0);
    rt.frame(0.0);
    for _ in 0..15 {
        rt.frame(1.0 / 120.0);
    }
    let x_after_right = rect_of(&rt, &item_key("wide", "a"))[0];
    assert!(
        x_after_right < x_before - 30.0,
        "right edge auto-scroll scrolled horizontally: before={x_before}, after={x_after_right}"
    );

    // Drag back near left edge -> scrolls back toward x=0 and stops at 0.
    rt.pointer_move(4.0, 20.0);
    rt.frame(0.0);
    for _ in 0..30 {
        rt.frame(1.0 / 120.0);
    }
    let x_after_left = rect_of(&rt, &item_key("wide", "a"))[0];
    assert!(
        (x_after_left - x_before).abs() < 0.5,
        "left edge auto-scroll returned cleanly to start: before={x_before}, after={x_after_left}"
    );
}

#[test]
fn horizontal_axis_reorders_along_x_and_long_press_lift_ignores_plain_swipe() {
    struct StripApp {
        ids: Vec<&'static str>,
        sortable: SortableState,
        long_press: bool,
    }
    fn view(s: &StripApp, _: &mut Cx<StripApp>) -> El {
        let k = Kit::neutral(true);
        let list = SortableList::new("strip")
            .axis(SortableAxis::Horizontal)
            .long_press_lift(s.long_press)
            .gap(4.0)
            .items(s.ids.iter().map(|&id| SortableItem::new(id, id, el().size(60.0, 32.0).child(text(id)))))
            .state(&s.sortable, |s: &mut StripApp| &mut s.sortable)
            .on_move_tx(|s: &mut StripApp, mv, tx| {
                let item = s.ids.remove(mv.from_index);
                s.ids.insert(mv.to_index, item);
                tx.instant();
            })
            .build(&k);
        col().w_full().h_full().child(list)
    }

    let mut rt = Runtime::new(
        StripApp { ids: vec!["a", "b", "c"], sortable: SortableState::default(), long_press: false },
        view,
        (300.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let ra = rect_of(&rt, &item_key("strip", "a"));
    let rb = rect_of(&rt, &item_key("strip", "b"));
    let rc = rect_of(&rt, &item_key("strip", "c"));
    assert!(ra[0] < rb[0] && rb[0] < rc[0], "items lay out horizontally: {ra:?} {rb:?} {rc:?}");
    assert!((ra[1] - rb[1]).abs() < 0.5, "items share a row");

    // Drag "a" horizontally past "c"'s midpoint -> ["b", "c", "a"].
    let start_x = ra[0] + ra[2] * 0.5;
    let y = ra[1] + ra[3] * 0.5;
    let end_x = rc[0] + rc[2] * 0.8;
    rt.pointer_move(start_x, y);
    rt.pointer_down(start_x, y);
    rt.pointer_move(end_x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(end_x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ids, ["b", "c", "a"]);

    // With long_press_lift(true), an immediate drag without holding does not reorder.
    rt.update(|s, tx| {
        s.long_press = true;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    rt.pointer_move(start_x, y);
    rt.pointer_down(start_x, y);
    rt.pointer_move(end_x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(end_x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ids, ["b", "c", "a"]);
}
