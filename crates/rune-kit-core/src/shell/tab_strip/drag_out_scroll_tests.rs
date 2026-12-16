use rune::runtime::TitlebarAction;
use rune::{DragItem, DragOutcome, PointerButton, TextEdit, col, el, text_input};

use super::*;

fn rect_of<S: 'static>(rt: &rune::Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element key {key:?}"))
        .rect
}

fn child_of<S: 'static>(rt: &rune::Runtime<S>, parent_key: &str, child_key: &str) -> rune::runtime::ElementInfo {
    let needle = format!("/{parent_key}/");
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(child_key) && e.path.contains(&needle))
        .unwrap_or_else(|| panic!("missing child {child_key:?} under {parent_key:?}"))
}

#[test]
fn tab_item_drag_out_omits_on_drag_and_supports_os_drag_out_lifecycle() {
    struct S {
        select_early: bool,
        editing: bool,
        with_window_drag: bool,
        edit: TextEdit,
        drag: TabDragState,
        active: String,
        selected: Vec<String>,
        closed: Vec<String>,
        doubled: Vec<String>,
        hovered: Vec<(String, bool)>,
        menus: Vec<String>,
        reorders: Vec<TabReorder>,
        drag_starts: Vec<String>,
        drag_ends: Vec<(String, DragOutcome)>,
    }

    impl Default for S {
        fn default() -> Self {
            Self {
                select_early: true,
                editing: false,
                with_window_drag: false,
                edit: TextEdit::new("Doc A"),
                drag: TabDragState::default(),
                active: "a".into(),
                selected: Vec::new(),
                closed: Vec::new(),
                doubled: Vec::new(),
                hovered: Vec::new(),
                menus: Vec::new(),
                reorders: Vec::new(),
                drag_starts: Vec::new(),
                drag_ends: Vec::new(),
            }
        }
    }

    fn view(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let with_window_drag = s.with_window_drag;
        let mut t0 = TabItem::new("a", "Doc A")
            .drag_out(true)
            .window_drag(with_window_drag)
            .decorate(move |tab, _| {
                let tab = tab.on_secondary_press(|s: &mut S, _, _| s.menus.push("a".into()));
                if with_window_drag {
                    tab
                } else {
                    tab.drag_threshold(10.0)
                        .drag_out(|_: &S| Some(DragItem::new().text("tab-a")))
                        .on_drag_start(|s: &mut S, _| s.drag_starts.push("a".into()))
                        .on_drag_end(|s: &mut S, outcome, _| s.drag_ends.push(("a".into(), outcome)))
                }
            });
        if s.editing {
            t0 = t0.editor(text_input(&s.edit, k.ty.ui_compact).on_edit(|s: &mut S| &mut s.edit).key("a-edit"));
        }
        let t1 = TabItem::new("b", "Doc B")
            .drag_out(true)
            .decorate(|tab, _| {
                tab.drag_threshold(10.0)
                    .drag_out(|_: &S| Some(DragItem::new().text("tab-b")))
                    .on_drag_start(|s: &mut S, _| s.drag_starts.push("b".into()))
                    .on_drag_end(|s: &mut S, outcome, _| s.drag_ends.push(("b".into(), outcome)))
            });
        let t2 = TabItem::new("c", "Doc C");
        let t3 = TabItem::new("d", "Doc D");
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .tabs([t0, t1, t2, t3])
            .active(Some(&s.active))
            .select_on_drag_start(s.select_early)
            .viewport_width(Some(800.0))
            .drag_state(&s.drag, |s: &mut S| &mut s.drag)
            .on_select(|s: &mut S, id, _| {
                s.active = id.to_owned();
                s.selected.push(id.to_owned());
            })
            .on_close(|s: &mut S, id, _| s.closed.push(id.to_owned()))
            .on_double_click(|s: &mut S, id, _| s.doubled.push(id.to_owned()))
            .on_hover(|s: &mut S, id, inside, _| s.hovered.push((id.to_owned(), inside)))
            .on_reorder(|s: &mut S, r, _| s.reorders.push(r))
            .build(&k);
        col().size(800.0, 200.0).child(strip)
    }

    let mut rt = rune::Runtime::new(S::default(), view, (800.0, 200.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let rb = rect_of(&rt, "t-b");
    let (bx, by) = (rb[0] + 24.0, rb[1] + rb[3] / 2.0);

    // 1. Hover works on drag_out tab.
    rt.pointer_move(bx, by);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hovered, [("b".into(), true)]);
    assert_eq!(rt.state.drag.hovered(), Some("b"));

    // 2. With select_on_drag_start(true), mouse-down selects immediately and mouse-up does not duplicate.
    rt.pointer_down(bx, by);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected, ["b"], "press_on_down selects on mouse-down");
    assert_eq!(rt.state.drag.phase(), TabDragPhase::Idle, "TabStrip on_drag must not arm");
    rt.pointer_up(bx, by);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected, ["b"], "release must not fire duplicate on_select");

    // 3. Moving below drag_threshold neither starts OS drag_out nor arms TabDragState reorder.
    rt.state.selected.clear();
    let ra = rect_of(&rt, "t-a");
    let (ax, ay) = (ra[0] + 24.0, ra[1] + ra[3] / 2.0);
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.pointer_move(ax + 6.0, ay);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drag_starts.is_empty());
    assert_eq!(rt.state.drag.phase(), TabDragPhase::Idle);

    // 4. Moving past drag_threshold starts OS drag_out and ends cleanly headless, keeping TabDragState Idle.
    rt.pointer_move(ax + 24.0, ay);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(ax + 24.0, ay);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drag_starts, ["a"]);
    assert_eq!(rt.state.drag_ends, [("a".into(), DragOutcome::Cancelled)]);
    assert!(rt.state.reorders.is_empty());
    assert_eq!(rt.state.drag.phase(), TabDragPhase::Idle);
    assert_eq!(rt.state.selected, ["a"], "selected once on press before drag_out started");

    // 5. Same-strip set_incoming / incoming_slot works while TabDragState remains Idle.
    let rc = rect_of(&rt, "t-c");
    rt.update(|s, _| s.drag.set_incoming(Some([rc[0] + 4.0, rc[1] + rc[3] / 2.0])));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drag.incoming_slot(), Some(2));
    rt.update(|s, _| s.drag.set_incoming(None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drag.incoming_slot(), None);

    // 6. Double-click, secondary press, middle-click, and close button all still work.
    rt.frame(1.0);
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.doubled, ["a"]);

    rt.secondary_down(ax, ay);
    rt.secondary_up(ax, ay);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.menus, ["a"]);

    rt.button_down(ax, ay, PointerButton::Middle);
    rt.button_up(ax, ay, PointerButton::Middle);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.closed, ["a"]);
    rt.state.closed.clear();

    let close_a = child_of(&rt, "t-a", "close").rect;
    let (cx, cy) = (close_a[0] + close_a[2] / 2.0, close_a[1] + close_a[3] / 2.0);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.closed, ["a"]);

    // 7. Blur by clicking bare canvas, then Tab reaches drag_out tab with role "tab" and Space invokes on_select.
    rt.pointer_move(790.0, 190.0);
    rt.pointer_down(790.0, 190.0);
    rt.pointer_up(790.0, 190.0);
    rt.frame(1.0 / 60.0);
    rt.state.selected.clear();
    rt.key(rune::KeyEvent { key: rune::Key::Tab, mods: rune::Mods::default() });
    rt.frame(1.0 / 60.0);
    let focused = rt.elements().into_iter().find(|e| e.focused).expect("focused tab");
    assert_eq!(focused.role, "tab");
    rt.key(rune::KeyEvent { key: rune::Key::Text(" ".into()), mods: rune::Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.selected.is_empty());

    // 8. select_on_drag_start(false) defers selection to release and skips selection when drag_out starts.
    rt.update(|s, _| {
        s.select_early = false;
        s.selected.clear();
        s.drag_starts.clear();
        s.drag_ends.clear();
    });
    rt.frame(1.0 / 60.0);
    rt.pointer_move(bx, by);
    rt.pointer_down(bx, by);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.selected.is_empty(), "must not select on down when select_on_drag_start is false");
    rt.pointer_up(bx, by);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected, ["b"], "selects on clean release");

    rt.state.selected.clear();
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.pointer_move(ax + 24.0, ay);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(ax + 24.0, ay);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drag_starts, ["a"]);
    assert!(rt.state.selected.is_empty(), "drag_out starting suppresses release selection");

    // 9. window_drag(true) takes precedence over drag_out(true) when both are set.
    const DEFER_MOUSE_DRAG: bool =
        cfg!(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")));
    rt.update(|s, _| {
        s.with_window_drag = true;
        s.drag_starts.clear();
        s.selected.clear();
    });
    rt.frame(1.0 / 60.0);
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    if DEFER_MOUSE_DRAG {
        rt.pointer_move(ax + 12.0, ay);
    }
    assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::Drag));
    rt.pointer_up(ax + 12.0, ay);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.selected.is_empty(), "window_drag omits on_select");

    // 9b. Inline editor suppresses tab press/drag_out handlers while editing.
    rt.update(|s, _| {
        s.with_window_drag = false;
        s.editing = true;
        s.drag_starts.clear();
        s.selected.clear();
    });
    rt.frame(1.0 / 60.0);
    let er = rect_of(&rt, "a-edit");
    rt.pointer_move(er[0] + 6.0, er[1] + er[3] / 2.0);
    rt.pointer_down(er[0] + 6.0, er[1] + er[3] / 2.0);
    rt.pointer_move(er[0] + 30.0, er[1] + er[3] / 2.0);
    rt.pointer_up(er[0] + 30.0, er[1] + er[3] / 2.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drag_starts.is_empty(), "editing suppresses drag_out");
    assert!(rt.state.selected.is_empty(), "editing suppresses tab press");

    // 10. Sibling default tab (drag_out(false)) keeps normal built-in drag reorder.
    rt.update(|s, _| {
        s.editing = false;
        s.with_window_drag = false;
        s.select_early = true;
        s.reorders.clear();
    });
    rt.frame(1.0 / 60.0);
    let rc = rect_of(&rt, "t-c");
    let rd = rect_of(&rt, "t-d");
    let (scx, scy) = (rc[0] + 24.0, rc[1] + rc[3] / 2.0);
    rt.pointer_move(scx, scy);
    rt.pointer_down(scx, scy);
    rt.pointer_move(rd[0] + rd[2] * 0.75, scy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drag.dragging(), Some(2));
    rt.pointer_up(rd[0] + rd[2] * 0.75, scy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.reorders, [TabReorder { id: "c".into(), from: 2, to: 3 }]);
}

#[test]
fn horizontal_scroll_sizes_tabs_to_intrinsic_content_width_with_bounds() {
    struct S {
        min_w: Option<f32>,
        max_w: Option<f32>,
        pinned_w: Option<f32>,
    }

    fn view(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .overflow(TabOverflow::Scroll { fade_width: 24.0 })
            .tabs([
                TabItem::new("pin", "Pinned").pinned(true),
                TabItem::new("short", "Hi"),
                TabItem::new("med", "Architecture.rs"),
                TabItem::new(
                    "long",
                    "Very Long Unpinned Document Filename That Definitely Exceeds The Default Cap.cad",
                ),
            ])
            .trailing_action(el().key("plus").size(28.0, 28.0))
            .on_close(|_: &mut S, _, _| {});
        if let Some(v) = s.min_w { strip = strip.tab_min_width(v); }
        if let Some(v) = s.max_w { strip = strip.tab_max_width(v); }
        if let Some(v) = s.pinned_w { strip = strip.pinned_tab_width(v); }
        col().size(320.0, 80.0).child(strip.build(&k))
    }

    // Default bounds match TabOverflow::HORIZONTAL_DEFAULT (min 28, max 224, pinned 36).
    let mut rt = rune::Runtime::new(
        S { min_w: None, max_w: None, pinned_w: None },
        view,
        (320.0, 80.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let pin_w = rect_of(&rt, "t-pin")[2];
    let short_w = rect_of(&rt, "t-short")[2];
    let med_w = rect_of(&rt, "t-med")[2];
    let long_w = rect_of(&rt, "t-long")[2];
    assert_eq!(pin_w, 36.0);
    assert!(short_w.is_finite() && med_w.is_finite() && long_w.is_finite());
    assert!(short_w > 28.0 && short_w < med_w, "short={short_w}, med={med_w}");
    assert!(med_w < long_w, "med={med_w}, long={long_w}");
    assert_eq!(long_w, 224.0, "default max width matches HORIZONTAL_DEFAULT");

    // Strip overflows horizontally while keeping trailing action inside the 320pt viewport.
    let scroll_el = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("strip-scroll")).expect("scroll");
    let list_r = rect_of(&rt, "strip-list");
    let plus_r = rect_of(&rt, "plus");
    assert!(scroll_el.scroll_axes[0], "horizontal scroll axis active");
    assert!(list_r[2] > scroll_el.rect[2], "list {} overflows scroll {}", list_r[2], scroll_el.rect[2]);
    assert!(plus_r[0] + plus_r[2] <= 320.5, "trailing action stays visible: {plus_r:?}");

    // Custom min/max/pinned bounds clamp accordingly.
    rt.update(|s, _| {
        s.min_w = Some(96.0);
        s.max_w = Some(150.0);
        s.pinned_w = Some(44.0);
    });
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert_eq!(rect_of(&rt, "t-pin")[2], 44.0);
    assert_eq!(rect_of(&rt, "t-short")[2], 96.0);
    assert_eq!(rect_of(&rt, "t-long")[2], 150.0);

    // Uncapped max_width (f32::INFINITY) yields finite intrinsic width past 224pt.
    rt.update(|s, _| {
        s.min_w = None;
        s.max_w = Some(f32::INFINITY);
        s.pinned_w = None;
    });
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let uncapped_w = rect_of(&rt, "t-long")[2];
    assert!(uncapped_w.is_finite() && uncapped_w > 224.0, "uncapped={uncapped_w}");

    // Degenerate bounds (inverted, NaN, negative, infinite min) never panic and stay finite.
    let cases = [
        (Some(200.0), Some(100.0), Some(36.0)),
        (Some(f32::NAN), Some(180.0), Some(f32::NAN)),
        (Some(60.0), Some(f32::NAN), Some(-10.0)),
        (Some(f32::NAN), Some(f32::NAN), Some(f32::INFINITY)),
        (Some(-20.0), Some(-5.0), Some(0.0)),
        (Some(f32::INFINITY), Some(180.0), Some(36.0)),
    ];
    for (min_w, max_w, pinned_w) in cases {
        rt.update(|s, _| {
            s.min_w = min_w;
            s.max_w = max_w;
            s.pinned_w = pinned_w;
        });
        rt.frame(1.0 / 60.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
        for key in ["t-pin", "t-short", "t-med", "t-long"] {
            let w = rect_of(&rt, key)[2];
            assert!(w.is_finite() && w >= 0.0, "case ({min_w:?}, {max_w:?}, {pinned_w:?}) {key} w={w}");
        }
        if min_w == Some(200.0) && max_w == Some(100.0) {
            assert_eq!(rect_of(&rt, "t-short")[2], 200.0, "min_width wins when inverted");
            assert_eq!(rect_of(&rt, "t-long")[2], 200.0, "min_width wins when inverted");
        }
    }
}

#[test]
fn horizontal_scroll_reserves_close_and_status_slot_at_rest_without_fading_or_jitter() {
    struct S {
        active: Option<&'static str>,
        hover_none: bool,
    }

    fn view(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .overflow(TabOverflow::Scroll { fade_width: 16.0 })
            .tab_max_width(140.0)
            .active(s.active)
            .hover_none(s.hover_none)
            .tabs([
                TabItem::new("plain", "Hi").closable(false),
                TabItem::new("closable", "Hi").closable(true),
                TabItem::new("status", "Hi").closable(false).status(Some(TabItemStatus::Attention)),
                TabItem::new("both", "Hi").closable(true).status(Some(TabItemStatus::Unread)),
                TabItem::new("tiny", "i").closable(true),
                TabItem::new("capped", "This Label Is Far Too Long To Fit Inside 140 Points").closable(true),
                TabItem::new("after", "Next").closable(true),
            ])
            .on_close(|_: &mut S, _, _| {})
            .build(&k);
        col().size(1000.0, 80.0).child(strip)
    }

    let mut rt = rune::Runtime::new(
        S { active: None, hover_none: false },
        view,
        (1000.0, 80.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let plain_w = rect_of(&rt, "t-plain")[2];
    let closable_w = rect_of(&rt, "t-closable")[2];
    let status_w = rect_of(&rt, "t-status")[2];
    let both_w = rect_of(&rt, "t-both")[2];
    assert_eq!(closable_w - plain_w, 20.0, "closable reserves 20pt extra over plain (24 vs 4)");
    assert_eq!(status_w, closable_w, "status-bearing non-closable tab reserves the same slot width");
    assert_eq!(both_w, closable_w, "with hover, close button shares the status slot");

    let after_x_rest = rect_of(&rt, "t-after")[0];

    // Hover and activate both "closable" ("Hi") and 1-char "tiny" ("i"):
    // no width change, no neighbour shift, label stays visible, unfaded, and clear of status slot.
    for id in ["closable", "tiny"] {
        let tkey = format!("t-{id}");
        let r_before = rect_of(&rt, &tkey);
        rt.pointer_move(r_before[0] + 10.0, r_before[1] + r_before[3] / 2.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rect_of(&rt, &tkey)[2], r_before[2], "hover must not resize {id}");
        assert_eq!(rect_of(&rt, "t-after")[0], after_x_rest, "hover on {id} must not shift neighbours");

        let lbl = child_of(&rt, &tkey, "label");
        let slot = child_of(&rt, &tkey, "status");
        assert!(lbl.opacity > 0.99, "{id} label must stay visible on hover");
        assert!(!lbl.text_cut, "short fitting label {id} must not be cut/faded");
        assert!(
            lbl.rect[0] + lbl.rect[2] <= slot.rect[0] + 0.01,
            "{id} label {:?} overlapped status slot {:?}",
            lbl.rect,
            slot.rect
        );

        rt.update(|s, _| s.active = Some(id));
        rt.frame(1.0 / 60.0);
        let lbl_active = child_of(&rt, &tkey, "label");
        assert!(lbl_active.opacity > 0.99, "{id} label must stay visible when active");
        assert!(!lbl_active.text_cut, "short fitting label {id} must not fade when active");
        assert_eq!(rect_of(&rt, &tkey)[2], r_before[2], "activating {id} must not resize it");
    }

    // A capped title uses the empty slot at rest, even on the active tab. On hover it
    // yields to the close button without changing the tab's width.
    for active in [None, Some("capped")] {
        rt.pointer_move(500.0, 70.0);
        rt.update(move |s, _| s.active = active);
        rt.frame(1.0 / 60.0);
        let tab = rect_of(&rt, "t-capped");
        let rest = child_of(&rt, "t-capped", "label-rest");
        let slot = child_of(&rt, "t-capped", "status");
        assert_eq!(tab[2], 140.0);
        assert!(rest.opacity > 0.99 && rest.text_cut, "the long title fades at the tab's end");
        assert!(rest.rect[0] + rest.rect[2] > slot.rect[0], "the title runs over the empty slot");
        assert!(child_of(&rt, "t-capped", "ground-base").opacity < 0.01, "the slot must not cover the title");
        assert!(child_of(&rt, "t-capped", "hovered").opacity < 0.01);

        rt.pointer_move(tab[0] + 10.0, tab[1] + tab[3] / 2.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rect_of(&rt, "t-capped")[2], tab[2]);
        assert!(child_of(&rt, "t-capped", "label-rest").opacity < 0.01);
        assert!(child_of(&rt, "t-capped", "hovered").opacity > 0.99);
        assert!(child_of(&rt, "t-capped", "close").opacity > 0.99);
        let hovered = child_of(&rt, "t-capped", "label");
        assert!(hovered.text_cut, "the long title fades before the close button");
        assert!(hovered.rect[0] + hovered.rect[2] <= slot.rect[0] + 0.01);
    }

    // Under hover_none(true), a closable tab with a status mark reserves extra room for the mark beside close.
    rt.update(|s, _| s.hover_none = true);
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert_eq!(rect_of(&rt, "t-both")[2] - rect_of(&rt, "t-closable")[2], 20.0);
}

#[test]
fn horizontal_scroll_keeps_width_lock_off_and_tracks_measured_incoming_slot() {
    #[derive(Default)]
    struct S {
        drag: TabDragState,
        closed: Vec<String>,
    }

    fn view(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .overflow(TabOverflow::Scroll { fade_width: 16.0 })
            .tabs([
                TabItem::new("s0", "A"),
                TabItem::new("wide", "Much Wider Middle Tab Label"),
                TabItem::new("s1", "B"),
            ])
            .drag_state(&s.drag, |s: &mut S| &mut s.drag)
            .on_close(|s: &mut S, id, _| s.closed.push(id.to_owned()))
            .build(&k);
        col().size(800.0, 80.0).child(strip)
    }

    let mut rt = rune::Runtime::new(S::default(), view, (800.0, 80.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    // Closing via close button or middle click never sets width_lock in horizontal Scroll mode.
    let close_r = child_of(&rt, "t-s0", "close").rect;
    rt.pointer_move(close_r[0] + close_r[2] / 2.0, close_r[1] + close_r[3] / 2.0);
    rt.pointer_down(close_r[0] + close_r[2] / 2.0, close_r[1] + close_r[3] / 2.0);
    rt.pointer_up(close_r[0] + close_r[2] / 2.0, close_r[1] + close_r[3] / 2.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.closed, ["s0"]);
    assert_eq!(rt.state.drag.width_lock, None, "close button must leave width_lock None");

    let r_wide = rect_of(&rt, "t-wide");
    rt.button_down(r_wide[0] + 12.0, r_wide[1] + 10.0, PointerButton::Middle);
    rt.button_up(r_wide[0] + 12.0, r_wide[1] + 10.0, PointerButton::Middle);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.closed, ["s0", "wide"]);
    assert_eq!(rt.state.drag.width_lock, None, "middle click must leave width_lock None");

    // set_incoming uses each tab's actual measured width and opens a finite incoming gap.
    let r0 = rect_of(&rt, "t-s0");
    let r1 = rect_of(&rt, "t-wide");
    let r2 = rect_of(&rt, "t-s1");
    let cy = r0[1] + r0[3] / 2.0;
    assert!(r1[2] > r0[2] + 50.0, "middle tab {} should be much wider than first {}", r1[2], r0[2]);

    // Just before middle tab's true midpoint -> slot 1 (even though past r0[2] * 1.5).
    let before_mid = r1[0] + r1[2] * 0.45;
    rt.update(|s, _| s.drag.set_incoming(Some([before_mid, cy])));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drag.incoming_slot(), Some(1));
    let gap_w = rect_of(&rt, "strip-list-incoming")[2];
    assert!(gap_w.is_finite() && gap_w > 0.0, "incoming gap must be finite and positive, got {gap_w}");

    // Just past middle tab's true midpoint -> slot 2.
    let after_mid = r1[0] + r1[2] * 0.65;
    rt.update(|s, _| s.drag.set_incoming(Some([after_mid, cy])));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drag.incoming_slot(), Some(2));

    // Past last tab's midpoint -> slot 3 (end).
    rt.update(|s, _| s.drag.set_incoming(Some([r2[0] + r2[2] + 10.0, cy])));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drag.incoming_slot(), Some(3));
}

#[test]
fn horizontal_scroll_variable_width_drag_reorder_groups_and_lazy_tabs() {
    #[derive(Default)]
    struct S {
        drag: TabDragState,
        reorders: Vec<TabReorder>,
        group_reorders: Vec<TabGroupReorder>,
    }

    fn view(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .overflow(TabOverflow::Scroll { fade_width: 16.0 })
            .tabs([
                TabItem::new("s0", "A"),
                TabItem::new("wide", "Extremely Wide Document Name Here"),
                TabItem::new("s1", "B"),
            ])
            .drag_state(&s.drag, |s: &mut S| &mut s.drag)
            .on_reorder(|s: &mut S, r, _| s.reorders.push(r))
            .on_close(|_: &mut S, _, _| {})
            .build(&k);
        col().size(800.0, 80.0).child(strip)
    }

    let mut rt = rune::Runtime::new(S::default(), view, (800.0, 80.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let r0 = rect_of(&rt, "t-s0");
    let r1 = rect_of(&rt, "t-wide");
    let gap = 6.0;
    let short_pitch = r0[2] + gap;
    let wide_pitch = r1[2] + gap;
    assert!(wide_pitch > short_pitch * 1.8, "wide={wide_pitch}, short={short_pitch}");

    // Drag short tab rightward past its OWN half-pitch (would wrongly cross under uniform pitch!)
    // but before half of wide tab's pitch: must NOT cross yet.
    let (x0, y0) = (r0[0] + 20.0, r0[1] + r0[3] / 2.0);
    rt.pointer_move(x0, y0);
    rt.pointer_down(x0, y0);
    let partial = (short_pitch * 0.65).min(wide_pitch * 0.45);
    rt.pointer_move(x0 + partial, y0);
    rt.frame(1.0 / 60.0);
    assert!(
        matches!(rt.state.drag.phase(), TabDragPhase::Dragging(TabDragMode::Reorder { from: 0, to: 0, .. })),
        "expected to=0 at partial={partial}, phase={:?}",
        rt.state.drag.phase()
    );

    // Drag past half of wide tab's pitch -> crosses to slot 1.
    rt.pointer_move(x0 + wide_pitch * 0.55, y0);
    rt.frame(1.0 / 60.0);
    assert!(
        matches!(rt.state.drag.phase(), TabDragPhase::Dragging(TabDragMode::Reorder { from: 0, to: 1, .. })),
        "expected to=1 past wide midpoint, phase={:?}",
        rt.state.drag.phase()
    );
    rt.pointer_up(x0 + wide_pitch * 0.55, y0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.reorders, [TabReorder { id: "s0".into(), from: 0, to: 1 }]);

    // Drag wide tab leftward past half of short tab's pitch -> crosses to slot 0.
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    rt.state.reorders.clear();
    let (x1, y1) = (r1[0] + 40.0, r1[1] + r1[3] / 2.0);
    rt.pointer_move(x1, y1);
    rt.pointer_down(x1, y1);
    rt.pointer_move(x1 - short_pitch * 0.6, y1);
    rt.frame(1.0 / 60.0);
    assert!(
        matches!(rt.state.drag.phase(), TabDragPhase::Dragging(TabDragMode::Reorder { from: 1, to: 0, .. })),
        "expected to=0 crossing short tab leftward, phase={:?}",
        rt.state.drag.phase()
    );
    rt.pointer_up(x1 - short_pitch * 0.6, y1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.reorders, [TabReorder { id: "wide".into(), from: 1, to: 0 }]);

    // TabGroup reorder inside horizontal Scroll content-width strip.
    fn group_view(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let strip = TabStrip::new("gstrip", TabOrientation::Horizontal)
            .overflow(TabOverflow::Scroll { fade_width: 16.0 })
            .tabs([
                TabItem::new("g0", "One"),
                TabItem::new("solo", "Very Long Standalone Tab Label"),
            ])
            .groups([TabGroup::new("grp", 0..1, el().size(48.0, 24.0), 48.0)])
            .drag_state(&s.drag, |s: &mut S| &mut s.drag)
            .on_group_reorder(|s: &mut S, r, _| s.group_reorders.push(r))
            .build(&k);
        col().size(800.0, 80.0).child(strip)
    }
    let mut grt = rune::Runtime::new(S::default(), group_view, (800.0, 80.0), rune::Env::new(true, 1.0));
    grt.frame(0.0);
    grt.settle_all();
    grt.frame(1.0 / 60.0);
    let gh = rect_of(&grt, "g-grp");
    let solo = rect_of(&grt, "t-solo");
    grt.pointer_move(gh[0] + 10.0, gh[1] + 12.0);
    grt.pointer_down(gh[0] + 10.0, gh[1] + 12.0);
    let drag_x = gh[0] + 10.0 + (solo[2] + 6.0) * 0.65;
    grt.pointer_move(drag_x, gh[1] + 12.0);
    grt.frame(1.0 / 60.0);
    grt.pointer_up(drag_x, gh[1] + 12.0);
    grt.frame(1.0 / 60.0);
    assert_eq!(grt.state.group_reorders.len(), 1);
    assert_eq!(grt.state.group_reorders[0].to, 1);

    // lazy_tabs works cleanly in horizontal Scroll both below and above BAND_PAST.
    for total in [4usize, BAND_PAST + 10] {
        let mut lrt = rune::Runtime::new(
            total,
            |&n, _: &mut rune::Cx<usize>| {
                let k = Kit::neutral(true);
                let slots = (0..n)
                    .map(|i| TabSlot { id: format!("t{i}").into(), pinned: i == 0, two_line: false, keep: false })
                    .collect();
                let strip = TabStrip::<usize>::new("lazy", TabOrientation::Horizontal)
                    .overflow(TabOverflow::Scroll { fade_width: 16.0 })
                    .lazy_tabs(slots, |i| {
                        let title = if i % 2 == 0 { "Hi" } else { "Longer Lazy Tab Title" };
                        TabItem::new(format!("t{i}"), title).pinned(i == 0)
                    })
                    .build(&k);
                col().size(400.0, 80.0).child(strip)
            },
            (400.0, 80.0),
            rune::Env::new(true, 1.0),
        );
        lrt.frame(0.0);
        lrt.frame(1.0 / 60.0);
        let p = rect_of(&lrt, "t-t0")[2];
        let a = rect_of(&lrt, "t-t1")[2];
        let b = rect_of(&lrt, "t-t2")[2];
        assert_eq!(p, 36.0);
        assert!(a.is_finite() && b.is_finite() && a > b, "total={total}: a={a}, b={b}");
    }
}

#[test]
fn default_horizontal_strip_remains_equal_width_shrink_then_scroll() {
    let mut rt = rune::Runtime::new(
        (),
        |_, _: &mut rune::Cx<()>| {
            let k = Kit::neutral(true);
            let strip = TabStrip::<()>::new("strip", TabOrientation::Horizontal)
                .tabs([
                    TabItem::new("a", "Hi"),
                    TabItem::new("b", "A Much Longer Tab Title For Equality Check"),
                ])
                .viewport_width(Some(300.0))
                .build(&k);
            col().size(300.0, 80.0).child(strip)
        },
        (300.0, 80.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert_eq!(rect_of(&rt, "t-a")[2], rect_of(&rt, "t-b")[2]);
}

#[test]
fn payload_drop_reads_tab_drag_incoming_slot_before_leave_clears_it() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct IncomingTab(u32);

    #[derive(Default)]
    struct DropState {
        drag: TabDragState,
        dropped_slots: Vec<Option<usize>>,
        log: Vec<&'static str>,
    }

    fn view(s: &DropState, _: &mut rune::Cx<DropState>) -> rune::El {
        let k = Kit::neutral(true);
        let strip = TabStrip::<DropState>::new("strip", TabOrientation::Horizontal)
            .tabs([
                TabItem::new("a", "Alpha"),
                TabItem::new("b", "Beta"),
                TabItem::new("c", "Gamma"),
            ])
            .drag_state(&s.drag, |s: &mut DropState| &mut s.drag)
            .viewport_width(Some(360.0))
            .build(&k)
            .on_payload_hover(|s: &mut DropState, h, _| {
                if h.left() {
                    s.drag.set_incoming(None);
                    s.log.push("leave");
                } else if let Some(pt) = h.point() {
                    s.drag.set_incoming(Some([pt.window_x, pt.window_y]));
                    s.log.push(if h.entered() { "enter" } else { "over" });
                }
            })
            .on_payload_drop_as(|s: &mut DropState, _: &IncomingTab, _, _| {
                s.dropped_slots.push(s.drag.incoming_slot());
                s.log.push("drop");
            });
        col()
            .size(400.0, 140.0)
            .child(
                el().key("drag-src")
                    .size(80.0, 40.0)
                    .drag_payload(IncomingTab(9)),
            )
            .child(strip)
    }

    let mut rt = rune::Runtime::new(
        DropState::default(),
        view,
        (400.0, 140.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let tab_b = rect_of(&rt, "t-b");
    let drop_x = tab_b[0] + tab_b[2] * 0.75;
    let drop_y = tab_b[1] + tab_b[3] * 0.5;

    // Hover onto the strip so TabStrip opens its incoming gap and populates incoming_slot().
    rt.pointer_down(20.0, 20.0);
    rt.pointer_move(drop_x, drop_y);
    rt.frame(2.0 / 60.0);
    let expected_slot = rt.state.drag.incoming_slot();
    assert!(expected_slot.is_some(), "expected open incoming gap before drop");

    // Release over the strip: on_payload_drop_as sees the open incoming_slot(), then Leave clears it.
    rt.pointer_up(drop_x, drop_y);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.dropped_slots, [expected_slot]);
    assert_eq!(rt.state.drag.incoming_slot(), None, "Leave after drop must close incoming gap");
    assert_eq!(rt.state.log, ["enter", "drop", "leave"]);

    // Cancelling outside still fires Leave and clears incoming_slot() without dropping.
    rt.state.log.clear();
    rt.pointer_down(20.0, 20.0);
    rt.pointer_move(drop_x, drop_y);
    rt.frame(4.0 / 60.0);
    assert!(rt.state.drag.incoming_slot().is_some());
    rt.pointer_up(500.0, 500.0);
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.state.dropped_slots.len(), 1);
    assert_eq!(rt.state.drag.incoming_slot(), None);
    assert_eq!(rt.state.log, ["enter", "leave"]);
}