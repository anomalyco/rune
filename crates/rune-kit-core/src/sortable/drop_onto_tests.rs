//! Unit and headless runtime tests for opt-in drop-onto-item support on [`SortableList`]
//! (`allow_drop_onto`, 25/50/25 vertical bands, `on_drop_onto` / `on_drop_onto_tx`,
//! `SortableDropOnto`, and `SortableState::drop_onto_target`).

use rune::{Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el, text};

use super::layout::{ResolvedDragTarget, resolve_drag_target_with_drop_onto};
use super::machine::PointerCommit;
use super::*;
use crate::Kit;

#[derive(Clone, Debug)]
struct Row {
    id: String,
    label: String,
    height: f32,
    selected: bool,
    allow_drop_onto: Option<bool>,
    parent: Option<String>,
}

impl Row {
    fn new(id: &str, label: &str) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            height: 32.0,
            selected: false,
            allow_drop_onto: None,
            parent: None,
        }
    }

    fn height(mut self, h: f32) -> Self {
        self.height = h;
        self
    }

    fn selected(mut self, on: bool) -> Self {
        self.selected = on;
        self
    }

    fn drop_onto(mut self, allow: bool) -> Self {
        self.allow_drop_onto = Some(allow);
        self
    }

    fn child_of(mut self, parent: &str) -> Self {
        self.parent = Some(parent.into());
        self
    }
}

struct FlatApp {
    items: Vec<Row>,
    sortable: SortableState,
    list_allow_drop_onto: bool,
    presentation: SortableDragPresentation,
    use_multi_handler: bool,
    use_drop_onto_handler: bool,
    use_drop_onto_tx: bool,
    guard_descendants: bool,
    single_moves: Vec<SortableMove>,
    multi_moves: Vec<SortableMultiMove>,
    drops_onto: Vec<SortableDropOnto>,
    tx_calls: usize,
    observed_custom_target: Option<String>,
}

impl FlatApp {
    fn new(items: Vec<Row>, presentation: SortableDragPresentation) -> Self {
        Self {
            items,
            sortable: SortableState::new(),
            list_allow_drop_onto: true,
            presentation,
            use_multi_handler: false,
            use_drop_onto_handler: true,
            use_drop_onto_tx: false,
            guard_descendants: false,
            single_moves: Vec::new(),
            multi_moves: Vec::new(),
            drops_onto: Vec::new(),
            tx_calls: 0,
            observed_custom_target: None,
        }
    }

    fn ids(&self) -> Vec<&str> {
        self.items.iter().map(|r| r.id.as_str()).collect()
    }
}

fn flat_view(s: &FlatApp, _: &mut Cx<FlatApp>) -> El {
    let k = Kit::neutral(true);
    let dragged = s.sortable.dragging_ids();
    let custom_target = s.sortable.drop_onto_target();
    let mut list = SortableList::new("tree")
        .allow_drop_onto(s.list_allow_drop_onto)
        .items(s.items.iter().map(|r| {
            let mut content = el().w_full().h(r.height).child(text(&r.label));
            if custom_target == Some(r.id.as_str()) {
                content = content.test_id(format!("custom-onto-{}", r.id));
            }
            let mut item = SortableItem::new(&r.id, &r.label, content).selected(r.selected);
            if let Some(allow) = r.allow_drop_onto {
                item = item.allow_drop_onto(allow);
            }
            if s.guard_descendants
                && let Some(parent) = &r.parent
                && dragged.iter().any(|id| id == parent)
            {
                item = item.allow_drop_onto(false);
            }
            item
        }))
        .gap(4.0)
        .drag_presentation(s.presentation)
        .state(&s.sortable, |s: &mut FlatApp| &mut s.sortable)
        .on_move_tx(|s: &mut FlatApp, mv, tx| {
            s.single_moves.push(mv.clone());
            let row = s.items.remove(mv.from_index);
            s.items.insert(mv.to_index, row);
            tx.instant();
        });
    if s.use_multi_handler {
        list = list.on_move_multi_tx(|s: &mut FlatApp, mv, tx| {
            s.multi_moves.push(mv.clone());
            let mut pulled = Vec::with_capacity(mv.item_ids.len());
            for id in &mv.item_ids {
                if let Some(pos) = s.items.iter().position(|r| &r.id == id) {
                    pulled.push(s.items.remove(pos));
                }
            }
            let at = mv.to_index.min(s.items.len());
            for (offset, row) in pulled.into_iter().enumerate() {
                s.items.insert(at + offset, row);
            }
            tx.instant();
        });
    }
    if s.use_drop_onto_handler {
        if s.use_drop_onto_tx {
            list = list.on_drop_onto_tx(|s: &mut FlatApp, onto, tx| {
                s.tx_calls += 1;
                s.observed_custom_target = Some(onto.target_id.clone());
                s.drops_onto.push(onto);
                tx.instant();
            });
        } else {
            list = list.on_drop_onto(|s: &mut FlatApp, onto| {
                s.drops_onto.push(onto);
            });
        }
    }
    col().size(240.0, 420.0).child(list.build(&k))
}

struct GroupData {
    id: String,
    label: String,
    items: Vec<Row>,
}

struct GroupedApp {
    groups: Vec<GroupData>,
    sortable: SortableState,
    moves: Vec<SortableMove>,
    drops_onto: Vec<SortableDropOnto>,
}

fn grouped_view(s: &GroupedApp, _: &mut Cx<GroupedApp>) -> El {
    let k = Kit::neutral(true);
    let list = SortableList::new("board")
        .allow_drop_onto(true)
        .groups(s.groups.iter().map(|g| {
            SortableGroup::new(&g.id, &g.label).items(g.items.iter().map(|r| {
                let mut item = SortableItem::new(
                    &r.id,
                    &r.label,
                    el().w_full().h(r.height).child(text(&r.label)),
                )
                .selected(r.selected);
                if let Some(allow) = r.allow_drop_onto {
                    item = item.allow_drop_onto(allow);
                }
                item
            }))
        }))
        .gap(4.0)
        .group_gap(12.0)
        .state(&s.sortable, |s: &mut GroupedApp| &mut s.sortable)
        .on_move_tx(|s: &mut GroupedApp, mv, tx| {
            s.moves.push(mv);
            tx.instant();
        })
        .on_drop_onto_tx(|s: &mut GroupedApp, onto, tx| {
            s.drops_onto.push(onto);
            tx.instant();
        });
    col().size(240.0, 420.0).child(list.build(&k))
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    find_el(rt, key).unwrap_or_else(|| panic!("element {key:?} should exist")).rect
}

fn inner_info_of<S: 'static>(rt: &Runtime<S>, list_key: &str, item_id: &str) -> rune::ElementInfo {
    let suffix = format!("{}/inner", item_key(list_key, item_id));
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(&suffix))
        .unwrap_or_else(|| panic!("inner element ending with {suffix:?} should exist"))
}

fn color_close(a: Color, b: Color) -> bool {
    (a.r - b.r).abs() < 2e-3
        && (a.g - b.g).abs() < 2e-3
        && (a.b - b.b).abs() < 2e-3
        && (a.a - b.a).abs() < 2e-3
}

#[test]
fn non_exhaustive_excluded_public_types_remain_backward_compatible() {
    // Compile-time guard: existing non-#[non_exhaustive] public types keep exact fields/variants.
    let target = SortableTarget { group: None, index: 1, gap: 2, on_header: false };
    let mv = SortableMove {
        item_id: "a".into(),
        from_group: None,
        from_index: 0,
        to_group: None,
        to_index: 1,
    };
    let item = SortableItemLayout { id: "a".into(), label: "Alpha".into(), rect: [0.0, 0.0, 100.0, 32.0] };
    let fx = SortableEffect::Commit(mv);
    let matched = match fx {
        SortableEffect::Commit(_)
        | SortableEffect::ScrollTo(_)
        | SortableEffect::DragRepeatAfter(_)
        | SortableEffect::ScrollIntoView(_)
        | SortableEffect::Focus(_)
        | SortableEffect::Announce(_) => true,
    };
    assert!(matched && !target.on_header && item.rect[3] == 32.0);
}

#[test]
fn hit_testing_bands_25_50_25_headers_collapsed_and_viewport_clip() {
    let layout = SortableLayout {
        groups: vec![
            SortableGroupLayout {
                id: Some("g1".into()),
                label: "Group 1".into(),
                header_rect: Some([0.0, 0.0, 200.0, 24.0]),
                body_rect: Some([0.0, 28.0, 200.0, 124.0]),
                collapsed: false,
                items: vec![
                    SortableItemLayout {
                        id: "a".into(),
                        label: "A".into(),
                        rect: [0.0, 28.0, 200.0, 32.0], // [28, 60]
                    },
                    SortableItemLayout {
                        id: "b".into(),
                        label: "B".into(),
                        rect: [0.0, 64.0, 200.0, 80.0], // [64, 144] -> 25%=84, 75%=124
                    },
                ],
            },
            SortableGroupLayout {
                id: Some("g2".into()),
                label: "Group 2".into(),
                header_rect: Some([0.0, 156.0, 200.0, 24.0]),
                body_rect: None,
                collapsed: true,
                items: vec![SortableItemLayout {
                    id: "hidden".into(),
                    label: "Hidden".into(),
                    rect: [0.0, 184.0, 200.0, 40.0], // stale rect inside collapsed group
                }],
            },
        ],
        viewport_rect: Some([0.0, 0.0, 200.0, 240.0]),
        scroll_offset: 0.0,
        max_scroll: 100.0,
    };
    let flags = vec![vec![true, true], vec![true]];
    let dragged = vec!["a".to_owned()];

    let midpoint = SortableHitPolicy::Midpoint;

    // Group header keeps precedence over items.
    assert!(matches!(
        resolve_drag_target_with_drop_onto(&layout, Some("g1"), 0, "a", &dragged, &flags, 168.0, midpoint),
        ResolvedDragTarget::Gap { target: Some(SortableTarget { on_header: true, .. }), .. }
    ));

    // Self-target in middle band of dragged item falls back to gap reorder.
    assert!(matches!(
        resolve_drag_target_with_drop_onto(&layout, Some("g1"), 0, "a", &dragged, &flags, 44.0, midpoint),
        ResolvedDragTarget::Gap { noop: true, .. }
    ));

    // Mixed-height row "b" ([64, 144], h=80): top [64, 84), mid [84, 124), bottom [124, 144].
    for top_y in [64.0, 74.0, 83.9] {
        assert_eq!(
            resolve_drag_target_with_drop_onto(&layout, Some("g1"), 0, "a", &dragged, &flags, top_y, midpoint),
            ResolvedDragTarget::Gap {
                target: Some(SortableTarget {
                    group: Some("g1".into()),
                    index: 0,
                    gap: 1,
                    on_header: false,
                }),
                noop: true,
            },
            "y={top_y} must be top 25% band (before b)"
        );
    }
    for mid_y in [84.0, 104.0, 123.9] {
        assert_eq!(
            resolve_drag_target_with_drop_onto(&layout, Some("g1"), 0, "a", &dragged, &flags, mid_y, midpoint),
            ResolvedDragTarget::OntoItem { target_id: "b".into(), target_group: Some("g1".into()) },
            "y={mid_y} must be middle 50% band (onto b)"
        );
    }
    for bot_y in [124.0, 134.0, 144.0] {
        assert_eq!(
            resolve_drag_target_with_drop_onto(&layout, Some("g1"), 0, "a", &dragged, &flags, bot_y, midpoint),
            ResolvedDragTarget::Gap {
                target: Some(SortableTarget {
                    group: Some("g1".into()),
                    index: 1,
                    gap: 2,
                    on_header: false,
                }),
                noop: false,
            },
            "y={bot_y} must be bottom 25% band (after b)"
        );
    }

    // Inter-item gap [60, 64] resolves to gap reorder, not drop-onto.
    assert!(matches!(
        resolve_drag_target_with_drop_onto(&layout, Some("g1"), 0, "a", &dragged, &flags, 62.0, midpoint),
        ResolvedDragTarget::Gap { .. }
    ));

    // Collapsed group's stale item rect is never targeted for drop-onto.
    assert!(matches!(
        resolve_drag_target_with_drop_onto(&layout, Some("g1"), 0, "a", &dragged, &flags, 204.0, midpoint),
        ResolvedDragTarget::Gap { .. }
    ));

    // Pointer outside scroll viewport cannot drop onto an off-screen clipped row.
    let mut clipped = layout.clone();
    clipped.viewport_rect = Some([0.0, 0.0, 200.0, 90.0]);
    assert!(matches!(
        resolve_drag_target_with_drop_onto(&clipped, Some("g1"), 0, "a", &dragged, &flags, 104.0, midpoint),
        ResolvedDragTarget::Gap { .. }
    ));

    // Non-finite pointer_y safely yields no target.
    assert_eq!(
        resolve_drag_target_with_drop_onto(&layout, Some("g1"), 0, "a", &dragged, &flags, f32::NAN, midpoint),
        ResolvedDragTarget::Gap { target: None, noop: true }
    );
}

#[test]
fn default_disabled_reorders_without_firing_drop_onto() {
    let mut app = FlatApp::new(
        vec![Row::new("a", "Alpha"), Row::new("b", "Beta"), Row::new("c", "Gamma")],
        SortableDragPresentation::Indicator,
    );
    app.list_allow_drop_onto = false;
    let mut rt = Runtime::new(app, flat_view, (240.0, 420.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let ra = rect_of(&rt, &item_key("tree", "a"));
    let rb = rect_of(&rt, &item_key("tree", "b"));
    rt.pointer_move(40.0, ra[1] + 16.0);
    rt.pointer_down(40.0, ra[1] + 16.0);
    rt.pointer_move(40.0, rb[1] + rb[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.drop_onto_target(), None);
    assert!(rt.state.sortable.target().is_some());
    assert!(find_el(&rt, "tree-drop-bar").is_some());
    rt.pointer_up(40.0, rb[1] + rb[3] * 0.5);
    rt.frame(1.0 / 60.0);

    assert!(rt.state.drops_onto.is_empty());
    assert_eq!(rt.state.single_moves.len(), 1);
    assert_eq!(rt.state.ids(), ["b", "a", "c"]);
}

#[test]
fn lift_ghost_and_indicator_highlight_hide_bar_hold_shifts_and_commit() {
    let k = Kit::neutral(true);
    let expected_fill = k.c.bg_accent.alpha(0.14);

    for presentation in [
        SortableDragPresentation::Lift,
        SortableDragPresentation::ghost(),
        SortableDragPresentation::Indicator,
    ] {
        let mut app = FlatApp::new(
            vec![
                Row::new("a", "Alpha"),
                Row::new("b", "Beta"),
                Row::new("c", "Gamma").height(48.0),
            ],
            presentation,
        );
        app.use_drop_onto_tx = matches!(presentation, SortableDragPresentation::Lift);
        let mut rt = Runtime::new(app, flat_view, (240.0, 420.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        let ra = rect_of(&rt, &item_key("tree", "a"));
        let rb = rect_of(&rt, &item_key("tree", "b"));
        let rc = rect_of(&rt, &item_key("tree", "c"));

        // Press on "a" (still Pressed -> drop_onto_target is None).
        rt.pointer_move(40.0, ra[1] + 16.0);
        rt.pointer_down(40.0, ra[1] + 16.0);
        assert_eq!(rt.state.sortable.drop_onto_target(), None);

        // Move into bottom 25% of "b" -> normal gap reorder (index 1, gap 2).
        rt.pointer_move(40.0, rb[1] + rb[3] * 0.88);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.sortable.drop_onto_target(), None);
        assert_eq!(rt.state.sortable.target().map(|t| t.gap), Some(2));
        if matches!(presentation, SortableDragPresentation::Lift) {
            assert!(rt.state.sortable.item_shift(None, 1, 4.0) < 0.0, "sibling b shifts in Lift gap");
        } else {
            assert!(find_el(&rt, "tree-drop-bar").is_some(), "bar visible in bottom band");
        }

        // Move into middle 50% of "c" -> targets onto "c", hides bar, holds all sibling shifts at 0.
        let c_mid = rc[1] + rc[3] * 0.5;
        rt.pointer_move(40.0, c_mid);
        rt.frame(1.0 / 60.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);

        assert_eq!(rt.state.sortable.drop_onto_target(), Some("c"));
        assert_eq!(rt.state.sortable.target(), None);
        assert!(find_el(&rt, "tree-drop-bar").is_none(), "bar hidden while targeting onto item");
        assert!(
            rt.elements().iter().any(|e| e.test_id.as_deref() == Some("custom-onto-c")),
            "view observes drop_onto_target() for custom styling"
        );

        let c_inner = inner_info_of(&rt, "tree", "c");
        assert!(
            color_close(c_inner.fill, expected_fill),
            "target row tint matches group header for {presentation:?}: got {:?}",
            c_inner.fill
        );
        assert!(
            c_inner.border_color.is_some_and(|c| color_close(c, k.c.border_focus)),
            "target row border matches border_focus for {presentation:?}: got {:?}",
            c_inner.border_color
        );
        let b_inner = inner_info_of(&rt, "tree", "b");
        assert_eq!(b_inner.border_color, None, "non-target row has no border");

        // All sibling shifts stay 0 while targeting onto "c", while dragged "a" still tracks pointer.
        assert_eq!(rt.state.sortable.item_shift(None, 1, 4.0), 0.0);
        assert_eq!(rt.state.sortable.item_shift(None, 2, 4.0), 0.0);
        assert!(rt.state.sortable.item_shift(None, 0, 4.0) > 0.0);

        // Jump directly from "c" middle band to "b" middle band (verifies Ghost/Indicator rebuild
        // when target() stays None -> None while drop_onto_target() changes Some("c") -> Some("b")).
        let b_mid = rb[1] + rb[3] * 0.5;
        rt.pointer_move(40.0, b_mid);
        rt.frame(1.0 / 60.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.sortable.drop_onto_target(), Some("b"));
        assert!(
            inner_info_of(&rt, "tree", "b")
                .border_color
                .is_some_and(|c| color_close(c, k.c.border_focus)),
            "highlight moved directly from c to b for {presentation:?}"
        );
        assert_eq!(inner_info_of(&rt, "tree", "c").border_color, None);

        // Release on "b" middle band -> commits on_drop_onto only.
        rt.pointer_up(40.0, b_mid);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.sortable.drop_onto_target(), None);
        assert!(!rt.state.sortable.is_active());
        assert!(rt.state.single_moves.is_empty());
        assert!(rt.state.multi_moves.is_empty());
        assert_eq!(rt.state.drops_onto.len(), 1);
        assert_eq!(rt.state.drops_onto[0].item_ids, vec!["a"]);
        assert_eq!(rt.state.drops_onto[0].target_id, "b");
        assert_eq!(rt.state.drops_onto[0].target_group, None);
        if matches!(presentation, SortableDragPresentation::Lift) {
            assert_eq!(rt.state.tx_calls, 1);
            assert_eq!(rt.state.observed_custom_target.as_deref(), Some("b"));
        }
    }
}

#[test]
fn top_and_bottom_bands_reorder_while_per_item_override_and_descendant_guard_work() {
    // List default false + per-item true on "folder" only.
    let mut app = FlatApp::new(
        vec![
            Row::new("file1", "File 1"),
            Row::new("folder", "Folder").drop_onto(true),
            Row::new("file2", "File 2"),
        ],
        SortableDragPresentation::Indicator,
    );
    app.list_allow_drop_onto = false;
    let mut rt = Runtime::new(app, flat_view, (240.0, 420.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let r1 = rect_of(&rt, &item_key("tree", "file1"));
    let rf = rect_of(&rt, &item_key("tree", "folder"));
    let r2 = rect_of(&rt, &item_key("tree", "file2"));

    rt.pointer_move(40.0, r1[1] + 16.0);
    rt.pointer_down(40.0, r1[1] + 16.0);
    // Middle of file2 (default false) -> gap reorder.
    rt.pointer_move(40.0, r2[1] + 16.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.drop_onto_target(), None);
    // Middle of folder (override true) -> drop-onto.
    rt.pointer_move(40.0, rf[1] + 16.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.drop_onto_target(), Some("folder"));
    // Bottom 25% of folder -> reorders after folder.
    rt.pointer_move(40.0, rf[1] + rf[3] - 2.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.drop_onto_target(), None);
    rt.pointer_up(40.0, rf[1] + rf[3] - 2.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drops_onto.is_empty());
    assert_eq!(rt.state.ids(), ["folder", "file1", "file2"]);

    // List default true + dynamic descendant guard inspecting dragging_ids() in view + locked row.
    let mut tree_app = FlatApp::new(
        vec![
            Row::new("dir", "Dir"),
            Row::new("child", "Child").child_of("dir"),
            Row::new("locked", "Locked").drop_onto(false),
            Row::new("sibling", "Sibling"),
        ],
        SortableDragPresentation::Indicator,
    );
    tree_app.guard_descendants = true;
    let mut trt = Runtime::new(tree_app, flat_view, (240.0, 420.0), Env::new(true, 1.0));
    trt.frame(0.0);
    trt.frame(1.0 / 60.0);

    let r_dir = rect_of(&trt, &item_key("tree", "dir"));
    let r_child = rect_of(&trt, &item_key("tree", "child"));
    let r_locked = rect_of(&trt, &item_key("tree", "locked"));
    let r_sib = rect_of(&trt, &item_key("tree", "sibling"));

    trt.pointer_move(40.0, r_dir[1] + 10.0);
    trt.pointer_down(40.0, r_dir[1] + 10.0);
    // Cross slop first so view rebuilds with dragging_ids() == ["dir"].
    trt.pointer_move(40.0, r_dir[1] + 18.0);
    trt.frame(1.0 / 60.0);

    // Descendant "child" is dynamically disabled -> falls back to gap reorder.
    trt.pointer_move(40.0, r_child[1] + 16.0);
    trt.frame(1.0 / 60.0);
    assert_eq!(trt.state.sortable.drop_onto_target(), None);
    assert_eq!(inner_info_of(&trt, "tree", "child").border_color, None);

    // Explicitly disabled "locked" row -> falls back to gap reorder.
    trt.pointer_move(40.0, r_locked[1] + 16.0);
    trt.frame(1.0 / 60.0);
    assert_eq!(trt.state.sortable.drop_onto_target(), None);

    // Unrelated "sibling" remains droppable.
    trt.pointer_move(40.0, r_sib[1] + 16.0);
    trt.frame(1.0 / 60.0);
    assert_eq!(trt.state.sortable.drop_onto_target(), Some("sibling"));
    trt.pointer_up(40.0, r_sib[1] + 16.0);
    trt.frame(1.0 / 60.0);
    assert_eq!(trt.state.drops_onto.len(), 1);
    assert_eq!(trt.state.drops_onto[0].target_id, "sibling");

    // Fast single-step jump straight onto descendant: no highlight on rebuild, release falls back
    // to gap reorder instead of dropping onto the descendant!
    trt.pointer_move(40.0, r_dir[1] + 16.0);
    trt.pointer_down(40.0, r_dir[1] + 16.0);
    trt.pointer_move(40.0, r_child[1] + 16.0);
    trt.frame(1.0 / 60.0);
    assert_eq!(inner_info_of(&trt, "tree", "child").border_color, None);
    trt.pointer_up(40.0, r_child[1] + 16.0);
    trt.frame(1.0 / 60.0);
    assert_eq!(trt.state.drops_onto.len(), 1, "must not drop folder onto its own descendant");
    assert_eq!(trt.state.single_moves.len(), 1, "fast jump falls back to gap reorder on release");
}

#[test]
fn multi_item_drag_drops_onto_unselected_and_skips_dragged_items() {
    let mut app = FlatApp::new(
        vec![
            Row::new("a", "Alpha").selected(true),
            Row::new("b", "Beta"),
            Row::new("c", "Gamma").selected(true),
            Row::new("d", "Delta"),
        ],
        SortableDragPresentation::Lift,
    );
    app.use_multi_handler = true;
    let mut rt = Runtime::new(app, flat_view, (240.0, 420.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let rc = rect_of(&rt, &item_key("tree", "c"));
    let ra = rect_of(&rt, &item_key("tree", "a"));
    let rb = rect_of(&rt, &item_key("tree", "b"));
    let rd = rect_of(&rt, &item_key("tree", "d"));

    // Grab second selected item "c"; carries ["a", "c"] in original list order.
    rt.pointer_move(40.0, rc[1] + 16.0);
    rt.pointer_down(40.0, rc[1] + 16.0);

    // Middle of another dragged item ("a") falls back to gap reorder (no self-drop).
    rt.pointer_move(40.0, ra[1] + 16.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.drop_onto_target(), None);
    assert!(find_el(&rt, "tree-drop-bar").is_some(), "multi-drag Lift shows bar on gap fallback");

    // Middle of unselected item "b" targets onto "b" and hides the multi-drag Lift bar.
    rt.pointer_move(40.0, rb[1] + 16.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.drop_onto_target(), Some("b"));
    assert!(find_el(&rt, "tree-drop-bar").is_none(), "multi-drag Lift hides bar on drop-onto");

    rt.pointer_up(40.0, rb[1] + 16.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.multi_moves.is_empty());
    assert!(rt.state.single_moves.is_empty());
    assert_eq!(rt.state.drops_onto.len(), 1);
    assert_eq!(rt.state.drops_onto[0].item_ids, vec!["a", "c"]);
    assert_eq!(rt.state.drops_onto[0].target_id, "b");
    assert_eq!(rt.state.drops_onto[0].target_group, None);

    // Dragging an unselected item "d" onto a selected item "a" IS allowed (carries only ["d"]).
    rt.pointer_move(40.0, rd[1] + 16.0);
    rt.pointer_down(40.0, rd[1] + 16.0);
    rt.pointer_move(40.0, ra[1] + 16.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.drop_onto_target(), Some("a"));
    rt.pointer_up(40.0, ra[1] + 16.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drops_onto.len(), 2);
    assert_eq!(rt.state.drops_onto[1].item_ids, vec!["d"]);
    assert_eq!(rt.state.drops_onto[1].target_id, "a");
}

#[test]
fn cross_group_drop_onto_reports_target_group_holds_all_shifts_and_preserves_header_drop() {
    let app = GroupedApp {
        groups: vec![
            GroupData {
                id: "todo".into(),
                label: "Todo".into(),
                items: vec![Row::new("t1", "Task 1"), Row::new("t2", "Task 2")],
            },
            GroupData {
                id: "done".into(),
                label: "Done".into(),
                items: vec![Row::new("d1", "Done 1"), Row::new("d2", "Done 2")],
            },
        ],
        sortable: SortableState::new(),
        moves: Vec::new(),
        drops_onto: Vec::new(),
    };
    let mut rt = Runtime::new(app, grouped_view, (240.0, 420.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let r_t1 = rect_of(&rt, &item_key("board", "t1"));
    let r_d1 = rect_of(&rt, &item_key("board", "d1"));
    let r_hdr = rect_of(&rt, &group_header_key("board", "done"));

    rt.pointer_move(40.0, r_t1[1] + 16.0);
    rt.pointer_down(40.0, r_t1[1] + 16.0);
    rt.pointer_move(40.0, r_d1[1] + 16.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.drop_onto_target(), Some("d1"));
    assert_eq!(rt.state.sortable.target(), None);
    // Siblings in BOTH source group and destination group hold shift at 0.
    assert_eq!(rt.state.sortable.item_shift(Some("todo"), 1, 4.0), 0.0);
    assert_eq!(rt.state.sortable.item_shift(Some("done"), 0, 4.0), 0.0);
    assert_eq!(rt.state.sortable.item_shift(Some("done"), 1, 4.0), 0.0);

    rt.pointer_up(40.0, r_d1[1] + 16.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.moves.is_empty());
    assert_eq!(rt.state.drops_onto.len(), 1);
    assert_eq!(rt.state.drops_onto[0].item_ids, vec!["t1"]);
    assert_eq!(rt.state.drops_onto[0].target_id, "d1");
    assert_eq!(rt.state.drops_onto[0].target_group.as_deref(), Some("done"));

    // Group header drops still append via on_move (not on_drop_onto).
    rt.pointer_move(40.0, r_t1[1] + 16.0);
    rt.pointer_down(40.0, r_t1[1] + 16.0);
    rt.pointer_move(40.0, r_hdr[1] + r_hdr[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.drop_onto_target(), None);
    assert!(rt.state.sortable.target().is_some_and(|t| t.on_header));
    rt.pointer_up(40.0, r_hdr[1] + r_hdr[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drops_onto.len(), 1);
    assert_eq!(rt.state.moves.len(), 1);
    assert_eq!(rt.state.moves[0].to_group.as_deref(), Some("done"));
}

#[test]
fn cancel_outside_x_cancel_lost_release_and_missing_handler_are_safe() {
    let mut app = FlatApp::new(
        vec![Row::new("a", "Alpha"), Row::new("b", "Beta")],
        SortableDragPresentation::Indicator,
    );
    app.sortable = SortableState::new().cancel_outside_x(30.0);
    let mut rt = Runtime::new(app, flat_view, (240.0, 420.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let ra = rect_of(&rt, &item_key("tree", "a"));
    let rb = rect_of(&rt, &item_key("tree", "b"));

    rt.pointer_move(60.0, ra[1] + 16.0);
    rt.pointer_down(60.0, ra[1] + 16.0);
    rt.pointer_move(60.0, rb[1] + 16.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.drop_onto_target(), Some("b"));
    assert!(inner_info_of(&rt, "tree", "b").border_color.is_some());

    // Move outside cancel_x -> clears drop_onto_target and highlight.
    rt.pointer_move(120.0, rb[1] + 16.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.drop_onto_target(), None);
    assert_eq!(inner_info_of(&rt, "tree", "b").border_color, None);

    // Move back inside -> restores drop_onto_target and highlight.
    rt.pointer_move(60.0, rb[1] + 16.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.drop_onto_target(), Some("b"));
    assert!(inner_info_of(&rt, "tree", "b").border_color.is_some());

    // Release outside cancel_x -> no commit.
    rt.pointer_up(120.0, rb[1] + 16.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drops_onto.is_empty());
    assert!(rt.state.single_moves.is_empty());
    assert_eq!(rt.state.sortable.drop_onto_target(), None);

    // Missing on_drop_onto handler: dropping on middle band does not spuriously fire on_move.
    let mut no_handler_app = FlatApp::new(
        vec![Row::new("a", "Alpha"), Row::new("b", "Beta")],
        SortableDragPresentation::Indicator,
    );
    no_handler_app.use_drop_onto_handler = false;
    let mut nh_rt = Runtime::new(no_handler_app, flat_view, (240.0, 420.0), Env::new(true, 1.0));
    nh_rt.frame(0.0);
    nh_rt.frame(1.0 / 60.0);
    let nh_ra = rect_of(&nh_rt, &item_key("tree", "a"));
    let nh_rb = rect_of(&nh_rt, &item_key("tree", "b"));
    nh_rt.pointer_move(60.0, nh_ra[1] + 16.0);
    nh_rt.pointer_down(60.0, nh_ra[1] + 16.0);
    nh_rt.pointer_move(60.0, nh_rb[1] + 16.0);
    nh_rt.frame(1.0 / 60.0);
    assert_eq!(nh_rt.state.sortable.drop_onto_target(), Some("b"));
    nh_rt.pointer_up(60.0, nh_rb[1] + 16.0);
    nh_rt.frame(1.0 / 60.0);
    assert!(nh_rt.state.single_moves.is_empty());
    assert_eq!(nh_rt.state.ids(), ["a", "b"]);

    // State-machine cancel, cancelled PointerUp, and lost release all clear drop_onto_target().
    let layout = SortableLayout {
        groups: vec![SortableGroupLayout {
            id: None,
            label: String::new(),
            header_rect: None,
            body_rect: Some([0.0, 0.0, 200.0, 68.0]),
            collapsed: false,
            items: vec![
                SortableItemLayout { id: "a".into(), label: "A".into(), rect: [0.0, 0.0, 200.0, 32.0] },
                SortableItemLayout { id: "b".into(), label: "B".into(), rect: [0.0, 36.0, 200.0, 32.0] },
            ],
        }],
        viewport_rect: None,
        scroll_offset: 0.0,
        max_scroll: 0.0,
    };
    let flags = vec![vec![true, true]];
    let start_onto = || {
        let mut st = SortableState::new();
        let down = st.step(
            SortableEvent::PointerDown {
                item_id: "a".into(),
                item_label: "A".into(),
                group: None,
                index: 0,
                point: [20.0, 16.0],
                grab_offset: [20.0, 16.0],
            },
            &layout,
        );
        assert!(down.is_empty());
        let mv = st.step_pointer_move_with_drop_onto([20.0, 52.0], 0.0, false, &layout, &flags);
        assert!(mv.is_empty());
        assert_eq!(st.drop_onto_target(), Some("b"));
        st
    };

    let mut st = start_onto();
    let fx = st.cancel();
    assert!(fx.is_empty());
    assert_eq!(st.drop_onto_target(), None);

    let mut st = start_onto();
    let (fx, commit) = st.commit_pointer_up(true, &layout);
    assert!(fx.is_empty());
    assert!(matches!(commit, PointerCommit::None));
    assert_eq!(st.drop_onto_target(), None);

    let mut st = start_onto();
    assert!(st.step(SortableEvent::ObservePointer { point: [21.0, 52.0] }, &layout).is_empty());
    assert!(st.step(SortableEvent::ObservePointer { point: [22.0, 52.0] }, &layout).is_empty());
    assert_eq!(st.drop_onto_target(), None);
    assert!(!st.is_held());
}

#[test]
fn keyboard_lift_and_alt_arrow_remain_gap_only_when_allow_drop_onto_enabled() {
    let app = FlatApp::new(
        vec![Row::new("a", "Alpha"), Row::new("b", "Beta"), Row::new("c", "Gamma")],
        SortableDragPresentation::Lift,
    );
    let mut rt = Runtime::new(app, flat_view, (240.0, 420.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Focus first item and enter keyboard lift with Space.
    rt.key(KeyEvent::from(Key::Tab));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent::from(Key::Text(" ".into())));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.keyboard_lifted_id(), Some("a"));
    assert_eq!(rt.state.sortable.drop_onto_target(), None);

    // One ArrowDown moves straight to index 1 (no intermediate "onto b" stop).
    rt.key(KeyEvent::from(Key::Down));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.drop_onto_target(), None);
    assert_eq!(rt.state.sortable.target().map(|t| t.index), Some(1));

    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drops_onto.is_empty());
    assert_eq!(rt.state.ids(), ["b", "a", "c"]);

    // Alt+ArrowDown moves directly by one slot without drop-onto.
    let mut alt_down = KeyEvent::from(Key::Down);
    alt_down.mods = Mods { alt: true, ..Mods::default() };
    rt.key(alt_down);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drops_onto.is_empty());
    assert_eq!(rt.state.sortable.drop_onto_target(), None);
    assert_eq!(rt.state.ids(), ["b", "c", "a"]);
}
