//! Deterministic headless runtime tests for issue #3915:
//! - Whole-row child `on_press` / `on_double_press` coexisting with slot `on_drag` via vertical
//!   drag-axis claiming (`claims_drag_axis(false)` + `drag_threshold(SLOP)`).
//! - Built-in `SortableItem::{on_press, on_press_tx, on_double_press, on_double_press_tx}` slot
//!   handlers (single target, arbitrary drag angles, inline button isolation, read-only lists).
//! - Virtual-row and viewport ergonomics on `SortableList`: `reveal_selected`,
//!   `virtual_selected_row` (bare item id -> `item_key` mapping), `no_scroll_anchor`,
//!   `on_layout_tx`, `on_viewport_layout_tx`, `on_visible_rows`, `decorate_virtual_body`, and
//!   `decorate_scroll_viewport`.

use std::borrow::Cow;
use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use rune::{Cx, Drag, El, Env, Phase, Runtime, ScrollPos, col, el, text};

use super::*;
use crate::Kit;

fn find_rect<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<[f32; 4]> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.rect)
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    find_rect(rt, key).unwrap_or_else(|| panic!("element {key:?} should exist"))
}

fn step_frames<S: 'static>(rt: &mut Runtime<S>, count: usize) {
    for _ in 0..count {
        rt.frame(1.0 / 60.0);
    }
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..40 {
        if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

struct EagerPressApp {
    rows: Vec<String>,
    sortable: SortableState,
    presentation: SortableDragPresentation,
    presses: Vec<String>,
    double_presses: Vec<String>,
    slider_drags: usize,
    drag_starts: usize,
    moves: Vec<SortableMove>,
    layout_rect: Option<[f32; 4]>,
}

impl EagerPressApp {
    fn new(presentation: SortableDragPresentation) -> Self {
        Self {
            rows: vec!["a".into(), "b".into(), "c".into(), "d".into()],
            sortable: SortableState::new(),
            presentation,
            presses: Vec::new(),
            double_presses: Vec::new(),
            slider_drags: 0,
            drag_starts: 0,
            moves: Vec::new(),
            layout_rect: None,
        }
    }
}

fn eager_child_press_view(s: &EagerPressApp, _: &mut Cx<EagerPressApp>) -> El {
    let k = Kit::neutral(true);
    let items = s.rows.iter().map(|id| {
        let pid = id.clone();
        let dpid = id.clone();
        let slider = el()
            .key(format!("slider-{id}"))
            .pin(None, Some(4.0), Some(4.0), None)
            .size(24.0, 24.0)
            .on_drag(|s: &mut EagerPressApp, d: &mut Drag, _| {
                if d.phase == Phase::Move {
                    s.slider_drags += 1;
                }
            });
        let content = el()
            .key(format!("row-{id}"))
            .w_full()
            .h(32.0)
            .on_press(move |s: &mut EagerPressApp| s.presses.push(pid.clone()))
            .on_double_press(move |s: &mut EagerPressApp| s.double_presses.push(dpid.clone()))
            .child(text(id))
            .child(slider);
        SortableItem::new(id, id, content)
    });
    let list = SortableList::new("elist")
        .gap(4.0)
        .drag_presentation(s.presentation)
        .items(items)
        .state(&s.sortable, |s: &mut EagerPressApp| &mut s.sortable)
        .on_drag_start(|s: &mut EagerPressApp| s.drag_starts += 1)
        .on_move_tx(|s: &mut EagerPressApp, mv, tx| {
            let item = s.rows.remove(mv.from_index);
            s.rows.insert(mv.to_index, item);
            s.moves.push(mv);
            tx.instant();
        })
        .on_layout_tx(|s: &mut EagerPressApp, r, tx| {
            s.layout_rect = Some(r);
            tx.live_only();
        })
        .build(&k);
    col().w_full().h_full().child(list)
}

#[test]
fn eager_child_whole_row_press_double_press_and_vertical_drag_coexist() {
    for presentation in [SortableDragPresentation::Lift, SortableDragPresentation::ghost()] {
        let mut rt = Runtime::new(
            EagerPressApp::new(presentation),
            eager_child_press_view,
            (240.0, 220.0),
            Env::new(true, 1.0),
        );
        step_frames(&mut rt, 2);

        // Eager on_layout_tx observes the list container rect (4 * 32 + 3 * 4 = 140).
        let lr = rt.state.layout_rect.expect("eager on_layout_tx should fire");
        assert!((lr[3] - 140.0).abs() < 0.5, "got eager list height {}", lr[3]);

        // 1. Single click with minor wobble within SLOP fires child on_press only.
        let ra = rect_of(&rt, "row-a");
        let ax = ra[0] + 24.0;
        let ay = ra[1] + 16.0;
        rt.pointer_move(ax, ay);
        rt.pointer_down(ax, ay);
        rt.pointer_move(ax + 1.5, ay + 2.0);
        rt.pointer_up(ax + 1.5, ay + 2.0);
        step_frames(&mut rt, 2);
        assert_eq!(rt.state.presses, vec!["a"]);
        assert!(rt.state.double_presses.is_empty());
        assert_eq!(rt.state.drag_starts, 0);
        assert!(rt.state.moves.is_empty());

        // 2. Double click on row-b fires on_press twice and on_double_press once, zero drags.
        let rb = rect_of(&rt, "row-b");
        let bx = rb[0] + 24.0;
        let by = rb[1] + 16.0;
        rt.pointer_move(bx, by);
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(1.0 / 60.0);
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        step_frames(&mut rt, 2);
        assert_eq!(rt.state.presses, vec!["a", "b", "b"]);
        assert_eq!(rt.state.double_presses, vec!["b"]);
        assert_eq!(rt.state.drag_starts, 0);
        assert!(rt.state.moves.is_empty());

        // 3. Vertical drag on row-a past SLOP claims drag, reorders a after c, suppresses press.
        let rc = rect_of(&rt, "row-c");
        let drop_y = rc[1] + rc[3] * 0.8;
        rt.pointer_move(ax, ay);
        rt.pointer_down(ax, ay);
        rt.pointer_move(ax, ay + 8.0);
        step_frames(&mut rt, 1);
        assert_eq!(
            rt.state.sortable.dragging_id(),
            Some("a"),
            "vertical drag past SLOP must claim from whole-row on_press ({presentation:?})"
        );
        rt.pointer_move(ax, drop_y);
        step_frames(&mut rt, 1);
        rt.pointer_up(ax, drop_y);
        step_frames(&mut rt, 2);
        assert_eq!(rt.state.rows, vec!["b", "c", "a", "d"]);
        assert_eq!(rt.state.drag_starts, 1);
        assert_eq!(rt.state.moves.len(), 1);
        assert_eq!(rt.state.presses, vec!["a", "b", "b"], "claimed drag must not fire on_press");
        assert_eq!(rt.state.double_presses, vec!["b"]);

        // 4. First click then second press dragged vertically: only first click presses; no dblclick.
        let ra2 = rect_of(&rt, "row-a");
        let rb2 = rect_of(&rt, "row-b");
        let a2y = ra2[1] + 16.0;
        rt.pointer_move(ax, a2y);
        rt.pointer_down(ax, a2y);
        rt.pointer_up(ax, a2y);
        rt.frame(1.0 / 60.0);
        rt.pointer_down(ax, a2y);
        rt.pointer_move(ax, rb2[1] + 4.0);
        step_frames(&mut rt, 1);
        rt.pointer_up(ax, rb2[1] + 4.0);
        step_frames(&mut rt, 2);
        assert_eq!(rt.state.rows, vec!["a", "b", "c", "d"]);
        assert_eq!(rt.state.presses, vec!["a", "b", "b", "a"]);
        assert_eq!(rt.state.double_presses, vec!["b"]);

        // 5. Horizontal-first drag on child pressable yields cleanly instead of hijacking.
        let ra3 = rect_of(&rt, "row-a");
        let rc3 = rect_of(&rt, "row-c");
        rt.pointer_move(ax, ra3[1] + 16.0);
        rt.pointer_down(ax, ra3[1] + 16.0);
        rt.pointer_move(ax + 14.0, ra3[1] + 16.0);
        rt.pointer_move(ax + 14.0, rc3[1] + 24.0);
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.sortable.dragging_id(), None);
        rt.pointer_up(ax + 14.0, rc3[1] + 24.0);
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.rows, vec!["a", "b", "c", "d"]);

        // 6. Inline child with its own on_drag (slider/handle) keeps its press undisturbed.
        let sl = rect_of(&rt, "slider-a");
        let sx = sl[0] + 12.0;
        let sy = sl[1] + 12.0;
        rt.pointer_move(sx, sy);
        rt.pointer_down(sx, sy);
        rt.pointer_move(sx, sy + 24.0);
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.sortable.dragging_id(), None);
        assert!(rt.state.slider_drags > 0);
        rt.pointer_up(sx, sy + 24.0);
        step_frames(&mut rt, 1);
    }
}

struct VirtualPressApp {
    rows: Vec<String>,
    version: u64,
    sortable: SortableState,
    presentation: SortableDragPresentation,
    presses: Vec<String>,
    double_presses: Vec<String>,
    drag_starts: usize,
    moves: Vec<SortableMove>,
}

impl VirtualPressApp {
    fn new(count: usize, presentation: SortableDragPresentation) -> Self {
        Self {
            rows: (0..count).map(|i| format!("r{i}")).collect(),
            version: 0,
            sortable: SortableState::new(),
            presentation,
            presses: Vec::new(),
            double_presses: Vec::new(),
            drag_starts: 0,
            moves: Vec::new(),
        }
    }
}

fn virtual_child_press_view(s: &VirtualPressApp, _: &mut Cx<VirtualPressApp>) -> El {
    let k = Kit::neutral(true);
    SortableList::new("vpress")
        .gap(4.0)
        .drag_presentation(s.presentation)
        .virtual_rows(
            s.rows.len(),
            32.0,
            |s: &VirtualPressApp, i| Cow::Borrowed(s.rows[i].as_str()),
            |s: &VirtualPressApp, i| {
                let id = s.rows[i].clone();
                let pid = id.clone();
                let dpid = id.clone();
                let content = el()
                    .key(format!("vrow-{id}"))
                    .w_full()
                    .h(32.0)
                    .on_press(move |s: &mut VirtualPressApp| s.presses.push(pid.clone()))
                    .on_double_press(move |s: &mut VirtualPressApp| {
                        s.double_presses.push(dpid.clone());
                    })
                    .child(text(&id));
                SortableItem::new(&id, &id, content)
            },
        )
        .virtual_rows_version(s.version)
        .state(&s.sortable, |s: &mut VirtualPressApp| &mut s.sortable)
        .on_drag_start(|s: &mut VirtualPressApp| s.drag_starts += 1)
        .on_move_tx(|s: &mut VirtualPressApp, mv, tx| {
            let item = s.rows.remove(mv.from_index);
            s.rows.insert(mv.to_index, item);
            s.version += 1;
            s.moves.push(mv);
            tx.instant();
        })
        .build(&k)
}

#[test]
fn virtual_child_whole_row_press_double_press_and_offscreen_drag_coexist() {
    for presentation in [SortableDragPresentation::Lift, SortableDragPresentation::ghost()] {
        let mut rt = Runtime::new(
            VirtualPressApp::new(150, presentation),
            virtual_child_press_view,
            (260.0, 200.0),
            Env::new(true, 1.0),
        );
        step_frames(&mut rt, 2);

        // Single click & double click on virtual row content.
        let r0 = rect_of(&rt, "vrow-r0");
        let x = r0[0] + 24.0;
        let y0 = r0[1] + 16.0;
        rt.pointer_move(x, y0);
        rt.pointer_down(x, y0);
        rt.pointer_up(x, y0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.presses, vec!["r0"]);
        rt.pointer_down(x, y0);
        rt.pointer_up(x, y0);
        step_frames(&mut rt, 2);
        assert_eq!(rt.state.presses, vec!["r0", "r0"]);
        assert_eq!(rt.state.double_presses, vec!["r0"]);
        assert_eq!(rt.state.drag_starts, 0);

        // Claim vertical drag on whole-row pressable child and scroll source row offscreen.
        rt.pointer_down(x, y0);
        rt.pointer_move(x, y0 + 12.0);
        step_frames(&mut rt, 2);
        assert_eq!(rt.state.sortable.dragging_id(), Some("r0"));
        assert_eq!(rt.state.drag_starts, 1);

        rt.update(|_, tx| tx.scroll_to_y(scroll_viewport_key("vpress"), 80.0 * 36.0));
        step_frames(&mut rt, 3);
        assert!(find_rect(&rt, &item_key("vpress", "r0")).is_none());
        assert_eq!(rt.state.sortable.dragging_id(), Some("r0"));

        let r82 = rect_of(&rt, "vrow-r82");
        let drop_y = r82[1] + r82[3] * 0.8;
        rt.pointer_move(x, drop_y);
        step_frames(&mut rt, 2);
        assert!(
            find_rect(&rt, &drag_ghost_key("vpress")).is_some(),
            "floating copy must remain visible for claimed offscreen virtual drag ({presentation:?})"
        );
        rt.pointer_up(x, drop_y);
        step_frames(&mut rt, 2);

        assert_eq!(rt.state.moves.len(), 1);
        assert_eq!(rt.state.moves[0].item_id, "r0");
        assert_eq!(rt.state.moves[0].to_index, 82);
        assert_eq!(rt.state.rows[82], "r0");
        assert_eq!(rt.state.presses, vec!["r0", "r0"], "claimed virtual drag must not press child");
        assert_eq!(rt.state.double_presses, vec!["r0"]);
    }
}

struct SlotPressApp {
    rows: Vec<String>,
    version: u64,
    sortable: SortableState,
    bind_state: bool,
    use_virtual: bool,
    presses: Vec<String>,
    double_presses: Vec<String>,
    inline_clicks: Vec<String>,
}

impl SlotPressApp {
    fn new(use_virtual: bool, bind_state: bool) -> Self {
        Self {
            rows: vec!["a".into(), "b".into(), "c".into()],
            version: 0,
            sortable: SortableState::new(),
            bind_state,
            use_virtual,
            presses: Vec::new(),
            double_presses: Vec::new(),
            inline_clicks: Vec::new(),
        }
    }

    fn make_item(id: &str) -> SortableItem {
        let p = id.to_owned();
        let dp = id.to_owned();
        let btn_id = id.to_owned();
        let content = el().w_full().h(32.0).child(text(id)).child(
            el().key(format!("eye-{id}"))
                .pin(None, Some(4.0), Some(4.0), None)
                .size(20.0, 20.0)
                .on_press(move |s: &mut SlotPressApp| s.inline_clicks.push(btn_id.clone())),
        );
        SortableItem::new(id, id, content)
            .on_press_tx(move |s: &mut SlotPressApp, _| s.presses.push(p.clone()))
            .on_double_press(move |s: &mut SlotPressApp| s.double_presses.push(dp.clone()))
    }
}

fn slot_press_view(s: &SlotPressApp, _: &mut Cx<SlotPressApp>) -> El {
    let k = Kit::neutral(true);
    let mut list = SortableList::new("slotlist").gap(4.0);
    if s.use_virtual {
        list = list
            .virtual_rows(
                s.rows.len(),
                32.0,
                |s: &SlotPressApp, i| Cow::Borrowed(s.rows[i].as_str()),
                |s: &SlotPressApp, i| SlotPressApp::make_item(&s.rows[i]),
            )
            .virtual_rows_version(s.version);
    } else {
        list = list.items(s.rows.iter().map(|id| SlotPressApp::make_item(id)));
    }
    if s.bind_state {
        list = list.state(&s.sortable, |s: &mut SlotPressApp| &mut s.sortable).on_move_tx(
            |s: &mut SlotPressApp, mv, tx| {
                let item = s.rows.remove(mv.from_index);
                s.rows.insert(mv.to_index, item);
                s.version += 1;
                tx.instant();
            },
        );
    }
    list.build(&k)
}

#[test]
fn sortable_item_builtin_press_and_double_press_work_in_eager_and_virtual_lists() {
    for use_virtual in [false, true] {
        let mut rt = Runtime::new(
            SlotPressApp::new(use_virtual, true),
            slot_press_view,
            (240.0, 180.0),
            Env::new(true, 1.0),
        );
        step_frames(&mut rt, 2);

        // Slot retains role = ListItem when SortableItem::on_press is attached.
        let tree = rt.accessibility_tree();
        let has_listitem = tree.nodes.iter().any(|(_, n)| {
            n.role() == rune::accesskit::Role::ListItem && n.label() == Some("a")
        });
        assert!(has_listitem, "slot must keep listitem role (virtual={use_virtual})");

        // Double click on slot a.
        let ra = rect_of(&rt, &item_key("slotlist", "a"));
        let x = ra[0] + 24.0;
        let ya = ra[1] + 16.0;
        rt.pointer_move(x, ya);
        rt.pointer_down(x, ya);
        rt.pointer_up(x, ya);
        rt.frame(1.0 / 60.0);
        rt.pointer_down(x, ya);
        rt.pointer_up(x, ya);
        step_frames(&mut rt, 2);
        assert_eq!(rt.state.presses, vec!["a", "a"]);
        assert_eq!(rt.state.double_presses, vec!["a"]);

        // Horizontal-first then vertical drag still reorders when using SortableItem::on_press.
        let rc = rect_of(&rt, &item_key("slotlist", "c"));
        rt.pointer_down(x, ya);
        rt.pointer_move(x + 16.0, ya);
        rt.pointer_move(x + 16.0, rc[1] + rc[3] * 0.8);
        step_frames(&mut rt, 1);
        rt.pointer_up(x + 16.0, rc[1] + rc[3] * 0.8);
        step_frames(&mut rt, 2);
        assert_eq!(rt.state.rows, vec!["b", "c", "a"], "virtual={use_virtual}");
        assert_eq!(rt.state.presses, vec!["a", "a"], "drag must suppress slot on_press");
        assert_eq!(rt.state.double_presses, vec!["a"]);

        // Inline button click fires only the button; vertical drag on button claims row without firing either.
        let eye = rect_of(&rt, "eye-b");
        let ex = eye[0] + 10.0;
        let ey = eye[1] + 10.0;
        rt.pointer_move(ex, ey);
        rt.pointer_down(ex, ey);
        rt.pointer_up(ex, ey);
        step_frames(&mut rt, 2);
        assert_eq!(rt.state.inline_clicks, vec!["b"]);
        assert_eq!(rt.state.presses, vec!["a", "a"]);

        let ra_now = rect_of(&rt, &item_key("slotlist", "a"));
        rt.pointer_down(ex, ey);
        rt.pointer_move(ex, ra_now[1] + ra_now[3] * 0.8);
        step_frames(&mut rt, 1);
        rt.pointer_up(ex, ra_now[1] + ra_now[3] * 0.8);
        step_frames(&mut rt, 2);
        assert_eq!(rt.state.rows, vec!["c", "a", "b"], "virtual={use_virtual}");
        assert_eq!(rt.state.inline_clicks, vec!["b"], "claimed drag must not click inline button");
        assert_eq!(rt.state.presses, vec!["a", "a"], "claimed drag must not trigger slot on_press");
    }

    // Also works when SortableList::state is omitted (read-only list).
    let mut rt_ro = Runtime::new(
        SlotPressApp::new(false, false),
        slot_press_view,
        (240.0, 180.0),
        Env::new(true, 1.0),
    );
    step_frames(&mut rt_ro, 2);
    let rb = rect_of(&rt_ro, &item_key("slotlist", "b"));
    rt_ro.pointer_move(rb[0] + 20.0, rb[1] + 16.0);
    rt_ro.pointer_down(rb[0] + 20.0, rb[1] + 16.0);
    rt_ro.pointer_up(rb[0] + 20.0, rb[1] + 16.0);
    step_frames(&mut rt_ro, 1);
    assert_eq!(rt_ro.state.presses, vec!["b"]);
}

struct RevealApp {
    rows: Vec<String>,
    selected: Option<String>,
    reveal: bool,
    configure_before: bool,
    hover_selects: Option<String>,
}

fn reveal_view(s: &RevealApp, _: &mut Cx<RevealApp>) -> El {
    let k = Kit::neutral(true);
    let hover_sel = s.hover_selects.clone();
    let mut list = SortableList::new("rev");
    if s.configure_before {
        list = list.reveal_selected(s.reveal).virtual_selected_row(s.selected.as_deref());
    }
    list = list.gap(4.0).virtual_rows(
        s.rows.len(),
        24.0,
        |s: &RevealApp, i| Cow::Borrowed(s.rows[i].as_str()),
        move |s: &RevealApp, i| {
            let id = s.rows[i].clone();
            let hs = hover_sel.clone();
            let content = el().w_full().h(24.0).child(text(&id)).on_hover_change(
                move |s: &mut RevealApp, on, _| {
                    if on && i == 0 && let Some(target) = &hs {
                        s.selected = Some(target.clone());
                    }
                },
            );
            SortableItem::new(&id, &id, content)
        },
    );
    if !s.configure_before {
        list = list.reveal_selected(s.reveal).virtual_selected_row(s.selected.as_deref());
    }
    col().w_full().h_full().child(list.build(&k))
}

#[test]
fn virtual_reveal_selected_maps_bare_ids_and_respects_none_and_hover() {
    for configure_before in [false, true] {
        let app = RevealApp {
            rows: (0..120).map(|i| format!("layer-{i}")).collect(),
            selected: Some("layer-0".into()),
            reveal: true,
            configure_before,
            hover_selects: Some("layer-75".into()),
        };
        let mut rt = Runtime::new(app, reveal_view, (240.0, 140.0), Env::new(true, 1.0));
        settle(&mut rt);
        assert!(find_rect(&rt, &item_key("rev", "layer-0")).is_some());
        assert!(find_rect(&rt, &item_key("rev", "layer-80")).is_none());

        // Hover-driven selection change must NOT auto-scroll.
        let r0 = rect_of(&rt, &item_key("rev", "layer-0"));
        rt.pointer_move(r0[0] + 12.0, r0[1] + 12.0);
        settle(&mut rt);
        assert_eq!(rt.state.selected.as_deref(), Some("layer-75"));
        assert!(find_rect(&rt, &item_key("rev", "layer-75")).is_none());

        // External / keyboard selection change scrolls bare item id into view.
        rt.update(|s, _| {
            s.hover_selects = None;
            s.selected = Some("layer-80".into());
        });
        settle(&mut rt);
        assert!(
            find_rect(&rt, &item_key("rev", "layer-80")).is_some(),
            "layer-80 must reveal into view (configure_before={configure_before})"
        );

        // Clearing to None, scrolling back to top, then re-selecting layer-80 reveals again.
        rt.update(|s, tx| {
            s.selected = None;
            tx.scroll_to_y(scroll_viewport_key("rev"), 0.0);
        });
        settle(&mut rt);
        assert!(find_rect(&rt, &item_key("rev", "layer-80")).is_none());

        rt.update(|s, _| s.selected = Some("layer-80".into()));
        settle(&mut rt);
        assert!(find_rect(&rt, &item_key("rev", "layer-80")).is_some());

        // Disabling reveal_selected suppresses auto-scroll.
        rt.update(|s, tx| {
            s.reveal = false;
            tx.scroll_to_y(scroll_viewport_key("rev"), 0.0);
        });
        settle(&mut rt);
        rt.update(|s, _| s.selected = Some("layer-95".into()));
        settle(&mut rt);
        assert!(find_rect(&rt, &item_key("rev", "layer-95")).is_none());
    }
}

struct AnchorApp {
    rows: Vec<String>,
    version: u64,
    no_anchor: bool,
    scroll_y: Rc<Cell<f32>>,
}

fn anchor_view(s: &AnchorApp, _: &mut Cx<AnchorApp>) -> El {
    let k = Kit::neutral(true);
    let sy = s.scroll_y.clone();
    let mut list = SortableList::new("anc")
        .gap(4.0)
        .virtual_rows(
            s.rows.len(),
            32.0,
            |s: &AnchorApp, i| Cow::Borrowed(s.rows[i].as_str()),
            |s: &AnchorApp, i| {
                let id = &s.rows[i];
                SortableItem::new(id, id, el().w_full().h(32.0).child(text(id)))
            },
        )
        .virtual_rows_version(s.version)
        .decorate_scroll_viewport(move |v| {
            v.on_scroll_offset(move |pos: ScrollPos| sy.set(pos.offset[1]))
        });
    if s.no_anchor {
        list = list.no_scroll_anchor();
    }
    list.build(&k)
}

#[test]
fn virtual_no_scroll_anchor_disables_prepend_anchoring() {
    let run = |no_anchor: bool| -> f32 {
        let scroll_y = Rc::new(Cell::new(0.0));
        let app = AnchorApp {
            rows: (0..80).map(|i| format!("r{i}")).collect(),
            version: 0,
            no_anchor,
            scroll_y: scroll_y.clone(),
        };
        let mut rt = Runtime::new(app, anchor_view, (240.0, 180.0), Env::new(true, 1.0));
        settle(&mut rt);
        rt.update(|_, tx| tx.scroll_to_y(scroll_viewport_key("anc"), 360.0));
        settle(&mut rt);
        assert!((scroll_y.get() - 360.0).abs() < 1.0);

        // Prepend 5 rows (5 * (32 + 4) = 180 pt).
        rt.update(|s, _| {
            let mut prepended: Vec<String> = (0..5).map(|i| format!("new-{i}")).collect();
            prepended.append(&mut s.rows);
            s.rows = prepended;
            s.version += 1;
        });
        settle(&mut rt);
        scroll_y.get()
    };

    let anchored = run(false);
    let unanchored = run(true);
    assert!(
        anchored > 500.0,
        "default virtual list should anchor scroll offset when prepending, got {anchored}"
    );
    assert!(
        (unanchored - 360.0).abs() < 1.0,
        "no_scroll_anchor should hold scroll offset at 360.0, got {unanchored}"
    );
}

struct HooksApp {
    rows: Vec<String>,
    version: u64,
    sortable: SortableState,
    body_rect: Option<[f32; 4]>,
    viewport_rect: Option<[f32; 4]>,
    visible_ranges: Vec<Range<usize>>,
    scroll_y: Rc<Cell<f32>>,
    moves: Vec<SortableMove>,
}

fn hooks_view(s: &HooksApp, _: &mut Cx<HooksApp>) -> El {
    let k = Kit::neutral(true);
    let sy = s.scroll_y.clone();
    SortableList::new("hooks")
        .gap(4.0)
        .virtual_rows(
            s.rows.len(),
            32.0,
            |s: &HooksApp, i| Cow::Borrowed(s.rows[i].as_str()),
            |s: &HooksApp, i| {
                let id = &s.rows[i];
                SortableItem::new(id, id, el().w_full().h(32.0).child(text(id)))
            },
        )
        .virtual_rows_version(s.version)
        .on_layout_tx(|s: &mut HooksApp, r, tx| {
            s.body_rect = Some(r);
            tx.live_only();
        })
        .on_viewport_layout_tx(|s: &mut HooksApp, r, tx| {
            s.viewport_rect = Some(r);
            tx.live_only();
        })
        .on_visible_rows(|s: &mut HooksApp, range| {
            s.visible_ranges.push(range);
            false
        })
        .decorate_virtual_body(|b| b.px(12.0))
        .decorate_scroll_viewport(move |v| {
            v.on_scroll_offset(move |pos: ScrollPos| sy.set(pos.offset[1]))
        })
        .state(&s.sortable, |s: &mut HooksApp| &mut s.sortable)
        .on_move_tx(|s: &mut HooksApp, mv, tx| {
            let item = s.rows.remove(mv.from_index);
            s.rows.insert(mv.to_index, item);
            s.version += 1;
            s.moves.push(mv);
            tx.instant();
        })
        .build(&k)
}

#[test]
fn virtual_layout_visible_rows_and_decorate_hooks_compose_without_breaking_drag() {
    let scroll_y = Rc::new(Cell::new(0.0));
    let app = HooksApp {
        rows: (0..100).map(|i| format!("r{i}")).collect(),
        version: 0,
        sortable: SortableState::new(),
        body_rect: None,
        viewport_rect: None,
        visible_ranges: Vec::new(),
        scroll_y: scroll_y.clone(),
        moves: Vec::new(),
    };
    let mut rt = Runtime::new(app, hooks_view, (260.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Body height = 100 * 32 + 99 * 4 = 3596; viewport height = 200.
    let br = rt.state.body_rect.expect("on_layout_tx should report virtual body rect");
    let vr = rt.state.viewport_rect.expect("on_viewport_layout_tx should report viewport rect");
    assert!((br[3] - 3596.0).abs() < 1.0, "expected body height 3596, got {}", br[3]);
    assert!((vr[3] - 200.0).abs() < 1.0, "expected viewport height 200, got {}", vr[3]);

    // decorate_virtual_body applied px(12.0).
    let r0 = rect_of(&rt, &item_key("hooks", "r0"));
    assert!((r0[0] - 12.0).abs() < 0.5, "expected row inset 12.0, got {}", r0[0]);

    // on_visible_rows fired on initial layout.
    assert!(!rt.state.visible_ranges.is_empty());
    assert_eq!(rt.state.visible_ranges[0].start, 0);

    // Scrolling updates both caller's on_scroll_offset AND on_visible_rows AND internal drag measure.
    rt.update(|_, tx| tx.scroll_to_y(scroll_viewport_key("hooks"), 50.0 * 36.0));
    settle(&mut rt);
    assert!((scroll_y.get() - 1800.0).abs() < 1.0);
    let last_range = rt.state.visible_ranges.last().expect("visible range after scroll");
    assert!(last_range.start >= 48 && last_range.end > 52, "got range {last_range:?}");

    // Post-scroll drag-and-drop still resolves exact gap indices above row 50.
    let r50 = rect_of(&rt, &item_key("hooks", "r50"));
    let r52 = rect_of(&rt, &item_key("hooks", "r52"));
    let x = r50[0] + 20.0;
    rt.pointer_move(x, r50[1] + 16.0);
    rt.pointer_down(x, r50[1] + 16.0);
    rt.pointer_move(x, r52[1] + r52[3] * 0.8);
    step_frames(&mut rt, 2);
    rt.pointer_up(x, r52[1] + r52[3] * 0.8);
    step_frames(&mut rt, 2);
    assert_eq!(rt.state.moves.len(), 1);
    assert_eq!(rt.state.moves[0].item_id, "r50");
    assert_eq!(rt.state.moves[0].from_index, 50);
    assert_eq!(rt.state.moves[0].to_index, 52);
}

#[test]
fn sortable_item_selected_sets_a11y_selected_on_listitem_slots() {
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Mode {
        Flat,
        Grouped,
        VirtualItem,
        VirtualPredicate,
        ReadOnlyDisabledKeyboard,
    }

    struct SelApp {
        mode: Mode,
        selected: Vec<&'static str>,
        sortable: SortableState,
    }

    fn make_item(id: &str, selected: bool) -> SortableItem {
        SortableItem::new(id, id, el().w_full().h(32.0).child(text(id))).selected(selected)
    }

    fn view(s: &SelApp, _: &mut Cx<SelApp>) -> El {
        let k = Kit::neutral(true);
        let ids = ["a", "b", "c"];
        let mut list = SortableList::new("sellist").gap(4.0);
        match s.mode {
            Mode::Flat => {
                list = list
                    .items(ids.iter().map(|id| make_item(id, s.selected.contains(id))))
                    .state(&s.sortable, |s: &mut SelApp| &mut s.sortable);
            }
            Mode::Grouped => {
                list = list
                    .groups([
                        SortableGroup::new("g1", "Group 1").items([
                            make_item("a", s.selected.contains(&"a")),
                            make_item("b", s.selected.contains(&"b")),
                        ]),
                        SortableGroup::new("g2", "Group 2")
                            .items([make_item("c", s.selected.contains(&"c"))]),
                    ])
                    .state(&s.sortable, |s: &mut SelApp| &mut s.sortable);
            }
            Mode::VirtualItem => {
                list = list
                    .virtual_rows(
                        ids.len(),
                        32.0,
                        move |_: &SelApp, i| Cow::Borrowed(ids[i]),
                        move |s: &SelApp, i| make_item(ids[i], s.selected.contains(&ids[i])),
                    )
                    .state(&s.sortable, |s: &mut SelApp| &mut s.sortable);
            }
            Mode::VirtualPredicate => {
                list = list
                    .virtual_rows(
                        ids.len(),
                        32.0,
                        move |_: &SelApp, i| Cow::Borrowed(ids[i]),
                        move |_: &SelApp, i| make_item(ids[i], false),
                    )
                    .virtual_selected(move |s: &SelApp, i| s.selected.contains(&ids[i]))
                    .state(&s.sortable, |s: &mut SelApp| &mut s.sortable);
            }
            Mode::ReadOnlyDisabledKeyboard => {
                list = list
                    .keyboard_mode(SortableKeyboardMode::Disabled)
                    .items(ids.iter().map(|id| make_item(id, s.selected.contains(id))));
            }
        }
        col().size(240.0, 220.0).child(list.build(&k))
    }

    fn assert_selection(rt: &Runtime<SelApp>, expected: &[(&str, bool)], mode: Mode) {
        let tree = rt.accessibility_tree();
        let elems = rt.elements();
        for &(id, want_selected) in expected {
            let node = tree
                .nodes
                .iter()
                .find_map(|(_, n)| {
                    (n.role() == rune::accesskit::Role::ListItem && n.label() == Some(id))
                        .then_some(n)
                })
                .unwrap_or_else(|| panic!("missing listitem {id:?} in mode {mode:?}"));
            let want_a11y = want_selected.then_some(true);
            assert_eq!(
                node.is_selected(),
                want_a11y,
                "a11y is_selected mismatch for {id:?} in mode {mode:?}"
            );
            let key = item_key("sellist", id);
            let el_info = elems
                .iter()
                .find(|e| e.key.as_deref() == Some(key.as_str()))
                .unwrap_or_else(|| panic!("missing element {key:?} in mode {mode:?}"));
            assert_eq!(
                el_info.item_selected, want_selected,
                "ElementInfo::item_selected mismatch for {id:?} in mode {mode:?}"
            );
        }
    }

    for mode in [
        Mode::Flat,
        Mode::Grouped,
        Mode::VirtualItem,
        Mode::VirtualPredicate,
        Mode::ReadOnlyDisabledKeyboard,
    ] {
        let mut rt = Runtime::new(
            SelApp { mode, selected: vec!["b"], sortable: SortableState::new() },
            view,
            (240.0, 220.0),
            Env::new(true, 1.0),
        );
        step_frames(&mut rt, 2);
        assert_selection(&rt, &[("a", false), ("b", true), ("c", false)], mode);

        // Toggling selection updates both AccessKit selected state and ElementInfo::item_selected.
        rt.update(|s, _| s.selected = vec!["a", "c"]);
        step_frames(&mut rt, 2);
        assert_selection(&rt, &[("a", true), ("b", false), ("c", true)], mode);

        // Clearing selection returns all listitems to unselected default (None in AccessKit).
        rt.update(|s, _| s.selected.clear());
        step_frames(&mut rt, 2);
        assert_selection(&rt, &[("a", false), ("b", false), ("c", false)], mode);
    }
}