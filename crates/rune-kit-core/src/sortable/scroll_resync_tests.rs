//! Headless runtime tests verifying that wheel and trackpad scrolling while the pointer stays
//! stationary resyncs an active [`SortableList`] drag's drop target (and `Lift`/`Ghost` visuals),
//! lands drops at the post-scroll index, and adds zero idle overhead when no drag is active.

use std::borrow::Cow;
use std::cell::{Cell, OnceCell};
use std::rc::Rc;

use rune::{Cx, El, Env, GesturePhase, Live, Runtime, ScrollSpec, WheelEvent, col, el, text};

use super::measure::{MeasuredGroup, MeasuredItem, SortableMeasure, for_list};
use super::*;
use crate::Kit;

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    find_el(rt, key)
        .unwrap_or_else(|| panic!("element {key:?} should exist"))
        .rect
}

fn inner_rect_of<S: 'static>(rt: &Runtime<S>, list_key: &str, item_id: &str) -> [f32; 4] {
    let suffix = format!("{}/inner", item_key(list_key, item_id));
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(&suffix))
        .unwrap_or_else(|| panic!("inner element ending with {suffix:?} should exist"))
        .rect
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum ScrollKind {
    DirectWheel,
    NotchedWheel,
    Trackpad,
}

struct WheelScrollApp {
    items: Vec<String>,
    sortable: SortableState,
    presentation: SortableDragPresentation,
    moves: Vec<SortableMove>,
    builds: Rc<Cell<usize>>,
    measure: OnceCell<Rc<SortableMeasure>>,
}

fn wheel_scroll_view(s: &WheelScrollApp, _: &mut Cx<WheelScrollApp>) -> El {
    s.builds.set(s.builds.get() + 1);
    let _ = s.measure.get_or_init(|| for_list("wheel"));
    let k = Kit::neutral(true);
    let list = SortableList::new("wheel")
        .items(
            s.items
                .iter()
                .map(|id| SortableItem::new(id, id, el().w_full().h(36.0).child(text(id)))),
        )
        .gap(4.0)
        .scrollable(true)
        .drag_presentation(s.presentation)
        .state(&s.sortable, |s: &mut WheelScrollApp| &mut s.sortable)
        .on_move_tx(|s: &mut WheelScrollApp, mv, tx| {
            let item = s.items.remove(mv.from_index);
            s.items.insert(mv.to_index, item);
            s.moves.push(mv);
            tx.instant();
        })
        .build(&k);
    col().w_full().h_full().child(list)
}

#[test]
fn wheel_and_trackpad_scroll_while_pointer_stationary_resyncs_target_and_drops_at_post_scroll_index() {
    let cases = [
        (SortableDragPresentation::Lift, ScrollKind::DirectWheel, "lift-direct"),
        (SortableDragPresentation::Lift, ScrollKind::NotchedWheel, "lift-notch"),
        (SortableDragPresentation::ghost(), ScrollKind::Trackpad, "ghost-trackpad"),
        (SortableDragPresentation::Indicator, ScrollKind::NotchedWheel, "indicator-notch"),
    ];

    for (presentation, scroll_kind, label) in cases {
        let builds = Rc::new(Cell::new(0));
        let app = WheelScrollApp {
            items: (0..16).map(|i| format!("i{i}")).collect(),
            sortable: SortableState::new(),
            presentation,
            moves: Vec::new(),
            builds,
            measure: OnceCell::new(),
        };
        let mut rt = Runtime::new(app, wheel_scroll_view, (240.0, 160.0), Env::new(true, 1.0));
        settle(&mut rt);

        // Start dragging item 0 into the vertical center of the 160pt viewport (y = 78, outside edge auto-scroll).
        let r0 = rect_of(&rt, &item_key("wheel", "i0"));
        let sx = r0[0] + 20.0;
        let sy = r0[1] + r0[3] * 0.5;
        let drag_y = 78.0;

        rt.pointer_move(sx, sy);
        rt.pointer_down(sx, sy);
        rt.pointer_move(sx, drag_y);
        settle(&mut rt);

        // Pitch is 36 + 4 = 40pt: at scroll 0, i1 midpoint is 58 and i2 midpoint is 98 -> gap 2, index 1.
        assert_eq!(
            rt.state.sortable.target(),
            Some(&SortableTarget { group: None, index: 1, gap: 2, on_header: false }),
            "{label}: initial pre-scroll target should be index 1"
        );

        // Keep pointer stationary at (sx, drag_y) and scroll down 200pt (5 rows).
        match scroll_kind {
            ScrollKind::DirectWheel => {
                rt.wheel(sx, drag_y, -200.0);
            }
            ScrollKind::NotchedWheel => {
                rt.wheel_event(WheelEvent::new(0.0, -200.0).at(sx, drag_y).notch(true));
            }
            ScrollKind::Trackpad => {
                rt.wheel_event(
                    WheelEvent::new(0.0, -100.0)
                        .at(sx, drag_y)
                        .phase(GesturePhase::Began)
                        .precise(true),
                );
                rt.frame(1.0 / 60.0);
                rt.wheel_event(
                    WheelEvent::new(0.0, -100.0)
                        .at(sx, drag_y)
                        .phase(GesturePhase::Moved)
                        .precise(true),
                );
                rt.frame(1.0 / 60.0);
                rt.wheel_event(
                    WheelEvent::new(0.0, 0.0)
                        .at(sx, drag_y)
                        .phase(GesturePhase::Ended)
                        .precise(true),
                );
            }
        }
        settle(&mut rt);

        // At scroll 200, i6 sits at y=40..76 (mid 58) and i7 at y=80..116 (mid 98) -> gap 7, index 6.
        assert_eq!(
            rt.state.sortable.target(),
            Some(&SortableTarget { group: None, index: 6, gap: 7, on_header: false }),
            "{label}: SortableState::target must resync to post-scroll gap while pointer is stationary"
        );

        if matches!(presentation, SortableDragPresentation::Lift) {
            let lifted_y = inner_rect_of(&rt, "wheel", "i0")[1];
            assert!(
                (lifted_y - (drag_y - 18.0)).abs() < 1.5,
                "{label}: lifted item must stay glued under stationary pointer after wheel scroll, got y={lifted_y}"
            );
        }

        // Dropping immediately at the stationary pointer lands at post-scroll index 6 (not pre-scroll index 1).
        rt.pointer_up(sx, drag_y);
        settle(&mut rt);

        assert_eq!(rt.state.moves.len(), 1, "{label}: drop should commit one move");
        assert_eq!(rt.state.moves[0].item_id, "i0", "{label}");
        assert_eq!(rt.state.moves[0].from_index, 0, "{label}");
        assert_eq!(rt.state.moves[0].to_index, 6, "{label}: drop must land at post-scroll index 6");
        assert_eq!(rt.state.items[6], "i0", "{label}: item order must reflect post-scroll drop");
        let measure = rt.state.measure.get().expect("measure should be captured during view build");
        assert!(!measure.is_pointer_dragging(), "{label}: pointer_dragging must clear after drop");
        assert!(!measure.scroll_resync_pending(), "{label}: scroll_resync_pending must clear after drop");
        assert_eq!(rt.wake_deadline(), None, "{label}: runtime must rest after drop");
    }
}

#[test]
fn external_watch_scroll_viewport_wheel_scroll_resyncs_target_and_keeps_ghost_glued() {
    struct ExternalScrollApp {
        items: Vec<String>,
        sortable: SortableState,
        moves: Vec<SortableMove>,
    }

    fn view(s: &ExternalScrollApp, _: &mut Cx<ExternalScrollApp>) -> El {
        let k = Kit::neutral(true);
        let list = SortableList::new("ext")
            .items(
                s.items
                    .iter()
                    .map(|id| SortableItem::new(id, id, el().w_full().h(36.0).child(text(id)))),
            )
            .gap(4.0)
            .scroll_viewport_key("ext-vp")
            .drag_presentation(SortableDragPresentation::ghost())
            .state(&s.sortable, |s: &mut ExternalScrollApp| &mut s.sortable)
            .on_move_tx(|s: &mut ExternalScrollApp, mv, tx| {
                let item = s.items.remove(mv.from_index);
                s.items.insert(mv.to_index, item);
                s.moves.push(mv);
                tx.instant();
            })
            .build(&k);
        let vp = watch_scroll_viewport(
            col().key("ext-vp").size(240.0, 160.0).scroll(ScrollSpec::default()).child(list),
            "ext",
        );
        col().size(240.0, 160.0).child(vp)
    }

    let app = ExternalScrollApp {
        items: (0..16).map(|i| format!("e{i}")).collect(),
        sortable: SortableState::new(),
        moves: Vec::new(),
    };
    let mut rt = Runtime::new(app, view, (240.0, 160.0), Env::new(true, 1.0));
    settle(&mut rt);

    let r0 = rect_of(&rt, &item_key("ext", "e0"));
    let sx = r0[0] + 20.0;
    let sy = r0[1] + r0[3] * 0.5;
    let drag_y = 78.0;

    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.pointer_move(sx, drag_y);
    settle(&mut rt);

    let ghost_before = find_el(&rt, &drag_ghost_key("ext")).expect("ghost should mount while dragging");
    assert_eq!(
        rt.state.sortable.target(),
        Some(&SortableTarget { group: None, index: 1, gap: 2, on_header: false })
    );

    // Wheel-scroll the external viewport down 200pt while pointer remains stationary.
    rt.wheel(sx, drag_y, -200.0);
    rt.frame(1.0 / 60.0);
    let ghost_same_frame = find_el(&rt, &drag_ghost_key("ext")).expect("ghost should remain mounted");
    assert!(
        (ghost_same_frame.rect[1] - ghost_before.rect[1]).abs() < 1.0,
        "ghost in external scrolled host must stay glued on the scrolled frame: before={}, after={}",
        ghost_before.rect[1],
        ghost_same_frame.rect[1]
    );

    settle(&mut rt);
    let ghost_settled = find_el(&rt, &drag_ghost_key("ext")).expect("ghost should remain mounted");
    assert!(
        (ghost_settled.rect[1] - ghost_before.rect[1]).abs() < 1.0,
        "ghost must stay glued after resync settle: before={}, after={}",
        ghost_before.rect[1],
        ghost_settled.rect[1]
    );
    assert_eq!(
        rt.state.sortable.target(),
        Some(&SortableTarget { group: None, index: 6, gap: 7, on_header: false }),
        "external scroll viewport must resync SortableState::target under stationary pointer"
    );

    rt.pointer_up(sx, drag_y);
    settle(&mut rt);
    assert_eq!(rt.state.moves.len(), 1);
    assert_eq!(rt.state.moves[0].to_index, 6);
    assert_eq!(rt.state.items[6], "e0");
}

#[test]
fn virtual_rows_wheel_scroll_beyond_overscan_resyncs_target_and_drops_accurately() {
    struct VirtualScrollApp {
        rows: Vec<String>,
        version: u64,
        sortable: SortableState,
        moves: Vec<SortableMove>,
    }

    fn view(s: &VirtualScrollApp, _: &mut Cx<VirtualScrollApp>) -> El {
        let k = Kit::neutral(true);
        SortableList::new("vwheel")
            .gap(4.0)
            .virtual_rows(
                s.rows.len(),
                32.0,
                |s: &VirtualScrollApp, i| Cow::Borrowed(s.rows[i].as_str()),
                |s: &VirtualScrollApp, i| {
                    let id = &s.rows[i];
                    SortableItem::new(id, id, el().w_full().h(32.0).child(text(id)))
                },
            )
            .virtual_rows_version(s.version)
            .state(&s.sortable, |s: &mut VirtualScrollApp| &mut s.sortable)
            .on_move_tx(|s: &mut VirtualScrollApp, mv, tx| {
                let item = s.rows.remove(mv.from_index);
                s.rows.insert(mv.to_index, item);
                s.version += 1;
                s.moves.push(mv);
                tx.instant();
            })
            .build(&k)
    }

    let app = VirtualScrollApp {
        rows: (0..120).map(|i| format!("r{i}")).collect(),
        version: 0,
        sortable: SortableState::new(),
        moves: Vec::new(),
    };
    let mut rt = Runtime::new(app, view, (240.0, 160.0), Env::new(true, 1.0));
    settle(&mut rt);

    let r0 = rect_of(&rt, &item_key("vwheel", "r0"));
    let sx = r0[0] + 20.0;
    let sy = r0[1] + r0[3] * 0.5;
    let drag_y = 78.0;

    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.pointer_move(sx, drag_y);
    settle(&mut rt);

    // Pitch is 32 + 4 = 36pt: at scroll 0, r1 mid is 52 and r2 mid is 88 -> gap 2, index 1.
    assert_eq!(
        rt.state.sortable.target(),
        Some(&SortableTarget { group: None, index: 1, gap: 2, on_header: false })
    );

    // Scroll 30 rows (1080pt) down, well past overscan so r0 unmounts and r30.. mount.
    rt.wheel(sx, drag_y, -1080.0);
    settle(&mut rt);

    // At scroll 1080, r31 mid is 52 and r32 mid is 88 -> gap 32, index 31.
    assert_eq!(
        rt.state.sortable.target(),
        Some(&SortableTarget { group: None, index: 31, gap: 32, on_header: false }),
        "virtualized SortableList must resync target after wheel-scrolling past overscan"
    );

    rt.pointer_up(sx, drag_y);
    settle(&mut rt);
    assert_eq!(rt.state.moves.len(), 1);
    assert_eq!(rt.state.moves[0].item_id, "r0");
    assert_eq!(rt.state.moves[0].to_index, 31);
    assert_eq!(rt.state.rows[31], "r0");
}

#[test]
fn idle_wheel_scroll_without_active_drag_causes_zero_view_rebuilds_and_wakes() {
    let builds = Rc::new(Cell::new(0));
    let app = WheelScrollApp {
        items: (0..16).map(|i| format!("i{i}")).collect(),
        sortable: SortableState::new(),
        presentation: SortableDragPresentation::Lift,
        moves: Vec::new(),
        builds: builds.clone(),
        measure: OnceCell::new(),
    };
    let mut rt = Runtime::new(app, wheel_scroll_view, (240.0, 160.0), Env::new(true, 1.0));
    settle(&mut rt);

    let measure = Rc::clone(rt.state.measure.get().expect("measure should be captured during view build"));
    assert!(!measure.is_pointer_dragging(), "idle list must not report active pointer drag");
    assert!(!measure.scroll_resync_pending(), "idle list must start with scroll_resync_pending == false");

    let builds_before = builds.get();
    rt.wheel(40.0, 78.0, -200.0);
    settle(&mut rt);

    let r0_after = rect_of(&rt, &item_key("wheel", "i0"));
    assert!(
        r0_after[1] < -150.0,
        "list should have scrolled down while idle, got y={}",
        r0_after[1]
    );
    assert_eq!(
        builds.get(),
        builds_before,
        "idle wheel scroll without an active drag must not trigger view rebuilds"
    );
    assert!(
        !measure.scroll_resync_pending(),
        "idle wheel scroll without an active drag must leave scroll_resync_pending == false"
    );
    assert_eq!(rt.wake_deadline(), None, "idle wheel scroll must leave no pending wake");
    assert!(!rt.frame(1.0 / 60.0), "idle list must rest after wheel scroll");

    // After a pointer drag completes, subsequent idle scrolling must also keep
    // pointer_dragging == false and scroll_resync_pending == false.
    let r6 = rect_of(&rt, &item_key("wheel", "i6"));
    let sx = r6[0] + 20.0;
    let sy = r6[1] + r6[3] * 0.5;
    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.pointer_move(sx, sy + 16.0);
    settle(&mut rt);
    assert!(measure.is_pointer_dragging(), "active pointer drag must set pointer_dragging == true");
    rt.pointer_up(sx, sy + 16.0);
    settle(&mut rt);
    assert!(!measure.is_pointer_dragging(), "completed drag must clear pointer_dragging");
    assert!(!measure.scroll_resync_pending(), "completed drag must leave scroll_resync_pending == false");

    let builds_after_drag = builds.get();
    rt.wheel(40.0, 78.0, 120.0);
    settle(&mut rt);
    let r0_scrolled_back = rect_of(&rt, &item_key("wheel", "i0"));
    assert!(
        r0_scrolled_back[1] > r0_after[1] + 50.0,
        "post-drag idle wheel scroll should move list back up: before={}, after={}",
        r0_after[1],
        r0_scrolled_back[1]
    );
    assert_eq!(
        builds.get(),
        builds_after_drag,
        "post-drag idle wheel scroll must not trigger view rebuilds"
    );
    assert!(
        !measure.scroll_resync_pending(),
        "post-drag idle wheel scroll must leave scroll_resync_pending == false"
    );
    assert_eq!(rt.wake_deadline(), None, "post-drag idle wheel scroll must leave no pending wake");
    assert!(!rt.frame(1.0 / 60.0), "list must rest after post-drag idle wheel scroll");
}

#[test]
fn runtime_viewport_shrink_and_move_reclamps_ghost_under_stationary_pointer() {
    struct ResizeClampApp {
        items: Vec<String>,
        sortable: SortableState,
        vp_x: f32,
        vp_y: f32,
        vp_w: f32,
    }
    fn view(s: &ResizeClampApp, _: &mut Cx<ResizeClampApp>) -> El {
        let k = Kit::neutral(true);
        let list = SortableList::new("rc")
            .items(s.items.iter().map(|id| SortableItem::new(id, id, el().w_full().h(32.0).child(text(id)))))
            .gap(4.0)
            .scrollable(true)
            .drag_presentation(SortableDragPresentation::ghost())
            .ghost_clamp_to_viewport(true)
            .state(&s.sortable, |s: &mut ResizeClampApp| &mut s.sortable)
            .build(&k);
        el().w_full().h_full().child(el().pin(Some(s.vp_x), Some(s.vp_y), None, Some(10.0)).w(s.vp_w).child(list))
    }

    let app = ResizeClampApp {
        items: (0..8).map(|i| format!("r{i}")).collect(),
        sortable: SortableState::new().auto_scroll(AutoScrollConfig::disabled()),
        vp_x: 40.0,
        vp_y: 30.0,
        vp_w: 180.0,
    };
    let mut rt = Runtime::new(app, view, (400.0, 180.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Drag past bottom-right of [40, 30, 180, 140]: ghost clamps to bottom 170.
    let r0 = rect_of(&rt, &item_key("rc", "r0"));
    rt.pointer_move(r0[0] + 20.0, r0[1] + 10.0);
    rt.pointer_down(r0[0] + 20.0, r0[1] + 10.0);
    rt.pointer_move(320.0, 260.0);
    settle(&mut rt);
    let g0 = find_el(&rt, &drag_ghost_key("rc")).expect("ghost mounted");
    assert!(g0.rect[1] + g0.rect[3] <= 170.5 && g0.rect[1] >= 137.0, "initial bottom clamp: {:?}", g0.rect);

    // 1. Shrink window height (viewport [40, 30, 180, 140] -> [40, 30, 180, 90]) without moving pointer.
    rt.set_viewport((400.0, 130.0), 1.0);
    settle(&mut rt);
    let g1 = find_el(&rt, &drag_ghost_key("rc")).expect("ghost remains mounted after viewport shrink");
    assert!(
        g1.rect[1] >= 29.5 && g1.rect[1] + g1.rect[3] <= 120.5 && g1.rect[1] >= 87.0,
        "viewport shrink must re-clamp ghost to new bottom 120: {:?}",
        g1.rect
    );

    // 2. Move viewport origin and resize width/height -> [90, 60, 120, 90] under stationary pointer.
    rt.update(|s, tx| {
        s.vp_x = 90.0;
        s.vp_y = 60.0;
        s.vp_w = 120.0;
        tx.instant();
    });
    rt.set_viewport((400.0, 160.0), 1.0);
    settle(&mut rt);
    let g2 = find_el(&rt, &drag_ghost_key("rc")).expect("ghost remains mounted after viewport move");
    assert!(
        (g2.rect[0] - 90.0).abs() < 0.5
            && g2.rect[1] >= 117.0
            && g2.rect[1] + g2.rect[3] <= 150.5,
        "moved viewport [90, 60, 120, 90] must re-clamp ghost to left 90 / bottom 150: {:?}",
        g2.rect
    );

    rt.pointer_up(320.0, 260.0);
    settle(&mut rt);
}

#[test]
fn sync_groups_preserves_rects_across_reorders_and_duplicate_ids() {
    let rects = |i: usize| {
        let y = i as f32 * 60.0;
        ([0.0, y, 100.0, 20.0], [0.0, y + 20.0, 100.0, 40.0], [1.0, y + 21.0, 90.0, 18.0])
    };
    let mk = |id: Option<&str>, hdr: [f32; 4], body: [f32; 4], item: (&str, [f32; 4])| MeasuredGroup {
        id: id.map(str::to_owned),
        label: String::new(),
        collapsed: false,
        locked: false,
        header_rect: Some(Live::new(hdr)),
        body_rect: Live::new(body),
        items: vec![MeasuredItem {
            id: item.0.to_owned(),
            label: String::new(),
            rect: Live::new(item.1),
            allow_drop_onto: false,
        }],
    };
    let z = [0.0; 4];
    let m = for_list("sync-groups-reorder-parity");

    // 12 groups (> 8) exercise the lazy HashMap index, including None and duplicate ids.
    let mut initial = Vec::with_capacity(12);
    let (h0, b0, i0) = rects(0);
    initial.push(mk(None, h0, b0, ("i0", i0)));
    let (h1, b1, i1) = rects(1);
    initial.push(mk(Some("dup"), h1, b1, ("i1", i1)));
    for idx in 2..10usize {
        let (h, b, ir) = rects(idx);
        let gid = format!("g{idx}");
        let iid = format!("i{idx}");
        initial.push(mk(Some(&gid), h, b, (&iid, ir)));
    }
    let (h10, b10, i10) = rects(10);
    initial.push(mk(Some("dup"), h10, b10, ("i10", i10)));
    let (h11, b11, i11) = rects(11);
    initial.push(mk(Some("g11"), h11, b11, ("i11", i11)));
    m.sync_groups(initial);

    let (h9, b9, i9) = rects(9);
    m.sync_groups(vec![
        mk(Some("g11"), z, z, ("i0", z)),
        mk(Some("g9"), z, z, ("i9", z)),
        mk(Some("dup"), z, z, ("i10", z)),
        mk(None, z, z, ("i11", z)),
        mk(Some("fresh"), z, z, ("new", z)),
    ]);
    m.with_snapshot(|layout| {
        assert_eq!((layout.groups[0].header_rect, layout.groups[0].body_rect), (Some(h11), Some(b11)));
        assert_eq!(layout.groups[0].items[0].rect, i0);
        assert_eq!((layout.groups[1].header_rect, layout.groups[1].body_rect), (Some(h9), Some(b9)));
        assert_eq!(layout.groups[1].items[0].rect, i9);
        // Duplicate group id matches the first occurrence (index 1), matching Iterator::find.
        assert_eq!((layout.groups[2].header_rect, layout.groups[2].body_rect), (Some(h1), Some(b1)));
        assert_eq!(layout.groups[2].items[0].rect, i10);
        assert_eq!((layout.groups[3].header_rect, layout.groups[3].body_rect), (Some(h0), Some(b0)));
        assert_eq!(layout.groups[3].items[0].rect, i11);
        assert_eq!((layout.groups[4].header_rect, layout.groups[4].body_rect), (Some(z), Some(z)));
        assert_eq!(layout.groups[4].items[0].rect, z);
    });

    // Follow-up reorder with 5 groups (<= 8) exercises the allocation-free linear scan.
    m.sync_groups(vec![
        mk(Some("fresh"), z, z, ("new", z)),
        mk(None, z, z, ("i11", z)),
        mk(Some("dup"), z, z, ("i10", z)),
        mk(Some("g9"), z, z, ("i9", z)),
        mk(Some("g11"), z, z, ("i0", z)),
    ]);
    m.with_snapshot(|layout| {
        assert_eq!((layout.groups[1].header_rect, layout.groups[1].body_rect), (Some(h0), Some(b0)));
        assert_eq!((layout.groups[2].header_rect, layout.groups[2].body_rect), (Some(h1), Some(b1)));
        assert_eq!((layout.groups[4].header_rect, layout.groups[4].body_rect), (Some(h11), Some(b11)));
    });
}
