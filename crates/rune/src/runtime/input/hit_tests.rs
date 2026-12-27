use crate::{Cx, El, Env, Pick, Runtime, ScrollSpec, TouchPhase, col, el};

#[test]
fn click_after_mount_lands_on_frame_zero_while_paint_opacity_starts_at_zero() {
    #[derive(Default)]
    struct S {
        shown: bool,
        direct_presses: u32,
        nested_presses: u32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().w_full().h_full();
        if s.shown {
            root = root
                .child(
                    el().key("direct")
                        .size(100.0, 40.0)
                        .role("button")
                        .on_press(|s: &mut S| s.direct_presses += 1),
                )
                .child(
                    col().key("panel").size(100.0, 40.0).child(
                        el().key("nested")
                            .size(100.0, 40.0)
                            .role("button")
                            .on_press(|s: &mut S| s.nested_presses += 1),
                    ),
                );
        }
        root
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 120.0), Env::new(false, 1.0));
    rt.frame(0.0);

    rt.update(|s, _| s.shown = true);
    rt.frame(0.0);

    // Visual entrance fade still starts at opacity 0 on frame 0.
    assert_eq!(rt.presented("direct").unwrap().1, 0.0);
    assert_eq!(rt.presented("nested").unwrap().1, 0.0);

    // Clicking the newly mounted button right after frame(0.0) lands immediately.
    let (dx, dy) = rt.find("direct").unwrap();
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(0.0);
    assert_eq!(rt.state.direct_presses, 1, "direct newly mounted button must receive click on frame 0");

    // Clicking a button riding an entering parent container also lands on frame 0.
    let (nx, ny) = rt.find("nested").unwrap();
    rt.pointer_down(nx, ny);
    rt.pointer_up(nx, ny);
    rt.frame(0.0);
    assert_eq!(rt.state.nested_presses, 1, "child riding an entering parent must receive click on frame 0");
}

#[test]
fn sibling_pointer_hover_secondary_wheel_touch_drop_pick_and_modal_paths_work_on_frame_zero() {
    #[derive(Default)]
    struct S {
        shown: bool,
        modal: bool,
        presses: u32,
        hovers: u32,
        hover_enters: u32,
        moves: u32,
        secondary: u32,
        modal_presses: u32,
        modal_dismisses: u32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().w_full().h_full();
        if s.shown {
            root = root
                .child(
                    el().key("btn")
                        .absolute(10.0, 10.0)
                        .size(80.0, 30.0)
                        .hit()
                        .on_press(|s: &mut S| s.presses += 1)
                        .on_hover(|s: &mut S| s.hovers += 1)
                        .on_hover_change(|s: &mut S, on, _| {
                            if on { s.hover_enters += 1; }
                        })
                        .on_pointer_move(|s: &mut S, _| s.moves += 1)
                        .on_secondary_press(|s: &mut S, _, _| s.secondary += 1),
                )
                .child(
                    el().key("drop")
                        .absolute(100.0, 10.0)
                        .size(80.0, 30.0)
                        .on_drop_files(|_: &mut S, _, _| {}),
                )
                .child(
                    col().key("scroll")
                        .absolute(10.0, 50.0)
                        .size(160.0, 60.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(el().key("tall").size(160.0, 300.0)),
                );
        }
        if s.modal {
            root = root.child(
                col().key("dialog")
                    .absolute(20.0, 20.0)
                    .size(160.0, 80.0)
                    .modal(true, |s: &mut S| {
                        s.modal = false;
                        s.modal_dismisses += 1;
                    })
                    .child(
                        el().key("confirm")
                            .size(100.0, 30.0)
                            .on_press(|s: &mut S| s.modal_presses += 1),
                    ),
            );
        }
        root
    }

    let mut rt = Runtime::new(S::default(), view, (220.0, 140.0), Env::new(true, 1.0));
    rt.host.native_overlay = true;
    rt.frame(0.0);

    rt.update(|s, _| s.shown = true);
    rt.frame(0.0);

    // Pick::interactive, Pick::drop_targets, and overlay hit_regions all see the entering nodes.
    let (bx, by) = rt.find("btn").unwrap();
    let (dx, dy) = rt.find("drop").unwrap();
    assert_eq!(
        rt.element_at_with(bx, by, Pick::new().interactive(true)).as_ref().and_then(|p| p.key()),
        Some("btn"),
        "Pick::interactive finds entering button on frame 0",
    );
    assert_eq!(
        rt.element_at_with(dx, dy, Pick::new().drop_targets(true)).as_ref().and_then(|p| p.key()),
        Some("drop"),
        "Pick::drop_targets finds entering drop zone on frame 0",
    );
    assert!(
        !rt.hit_regions().is_empty(),
        "overlay hit_regions includes entering .hit() element on frame 0",
    );

    // Pointer move + hover + secondary click + touch tap on frame 0.
    rt.pointer_move(bx, by);
    rt.secondary_down(bx, by);
    rt.secondary_up(bx, by);
    rt.frame(0.0);
    assert_eq!(rt.state.moves, 1, "pointer_move reaches entering button on frame 0");
    assert_eq!(rt.state.hovers, 1, "on_hover reaches entering button on frame 0");
    assert_eq!(rt.state.hover_enters, 1, "on_hover_change(true) reaches entering button on frame 0");
    assert_eq!(rt.state.secondary, 1, "secondary press reaches entering button on frame 0");

    rt.touch(1, TouchPhase::Started, bx, by, 0.0);
    rt.touch(1, TouchPhase::Ended, bx, by, 0.01);
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 1, "touch tap reaches entering button on frame 0");

    // Wheel hits a newly mounted scroll view on frame 0.
    let (sx, sy) = rt.find("scroll").unwrap();
    let before_tall = rt.find("tall").unwrap().1;
    rt.wheel(sx, sy, -40.0);
    rt.frame(1.0 / 60.0);
    let after_tall = rt.find("tall").unwrap().1;
    assert!(after_tall < before_tall, "wheel scrolls newly mounted scroll view on frame 0 ({before_tall} -> {after_tall})");

    // Clicking a button inside a newly mounted modal on frame 0 invokes the button and keeps the modal open.
    rt.update(|s, _| s.modal = true);
    rt.frame(0.0);
    let (cx, cy) = rt.find("confirm").unwrap();
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.0);
    assert_eq!(rt.state.modal_presses, 1, "button inside newly mounted modal receives click on frame 0");
    assert_eq!(rt.state.modal_dismisses, 0, "clicking modal button on frame 0 does not dismiss modal");
    assert!(rt.state.modal);
}

#[test]
fn authored_opacity_zero_live_opacity_zero_exiting_and_enter_delay_still_ignore_hits() {
    struct S {
        show: bool,
        live_zero: crate::Live<f32>,
        zero_presses: u32,
        parent_zero_presses: u32,
        live_zero_presses: u32,
        delayed_presses: u32,
        frozen_presses: u32,
        exiting_presses: u32,
        exit_now: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().w_full().h_full();
        if s.show {
            root = root
                .child(
                    el().key("zero")
                        .absolute(0.0, 0.0)
                        .size(60.0, 30.0)
                        .opacity(0.0)
                        .on_press(|s: &mut S| s.zero_presses += 1),
                )
                .child(
                    col().key("parent-zero")
                        .absolute(70.0, 0.0)
                        .size(60.0, 30.0)
                        .opacity(0.0)
                        .child(
                            el().key("child-of-zero")
                                .size(60.0, 30.0)
                                .on_press(|s: &mut S| s.parent_zero_presses += 1),
                        ),
                )
                .child(
                    el().key("live-zero")
                        .absolute(140.0, 0.0)
                        .size(60.0, 30.0)
                        .live_opacity(&s.live_zero)
                        .on_press(|s: &mut S| s.live_zero_presses += 1),
                )
                .child(
                    el().key("delayed")
                        .absolute(0.0, 40.0)
                        .size(60.0, 30.0)
                        .enter_delay(0.5)
                        .on_press(|s: &mut S| s.delayed_presses += 1),
                )
                .child(
                    el().key("frozen")
                        .absolute(70.0, 40.0)
                        .size(60.0, 30.0)
                        .time_scale(0.0)
                        .on_press(|s: &mut S| s.frozen_presses += 1),
                );
        }
        if !s.exit_now {
            root = root.child(
                el().key("exiting")
                    .absolute(140.0, 40.0)
                    .size(60.0, 30.0)
                    .on_press(|s: &mut S| s.exiting_presses += 1),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        S {
            show: false,
            live_zero: crate::Live::new(0.0),
            zero_presses: 0,
            parent_zero_presses: 0,
            live_zero_presses: 0,
            delayed_presses: 0,
            frozen_presses: 0,
            exiting_presses: 0,
            exit_now: false,
        },
        view,
        (220.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let click = |rt: &mut Runtime<S>, x: f32, y: f32| {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
    };

    rt.update(|s, _| {
        s.show = true;
        s.exit_now = true;
    });
    rt.frame(0.0);

    click(&mut rt, 30.0, 15.0);
    click(&mut rt, 100.0, 15.0);
    click(&mut rt, 170.0, 15.0);
    click(&mut rt, 30.0, 55.0);
    click(&mut rt, 100.0, 55.0);
    click(&mut rt, 170.0, 55.0);
    assert_eq!(
        (
            rt.state.zero_presses,
            rt.state.parent_zero_presses,
            rt.state.live_zero_presses,
            rt.state.delayed_presses,
            rt.state.frozen_presses,
            rt.state.exiting_presses,
        ),
        (0, 0, 0, 0, 0, 0),
        "opacity(0), parent opacity(0), live_opacity(0), waiting enter_delay, frozen clock, and exiting nodes must not take hits",
    );

    // Once enter_delay elapses, the delayed button becomes clickable.
    rt.frame(0.5);
    click(&mut rt, 30.0, 55.0);
    assert_eq!(rt.state.delayed_presses, 1, "delayed button takes hits once its entrance starts");
}

#[test]
fn hover_group_overhanging_entering_child_and_group_opacity_entering_child() {
    #[derive(Default)]
    struct S {
        shown: bool,
        overhang_presses: u32,
        reveal_presses: u32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut row = col().key("row").absolute(0.0, 0.0).size(100.0, 40.0).hover_group();
        if s.shown {
            row = row
                .child(
                    el().key("overhang")
                        .absolute(110.0, 0.0)
                        .size(40.0, 40.0)
                        .on_press(|s: &mut S| s.overhang_presses += 1),
                )
                .child(
                    el().key("reveal")
                        .absolute(60.0, 0.0)
                        .size(80.0, 40.0)
                        .group_opacity(0.0, 1.0)
                        .on_press(|s: &mut S| s.reveal_presses += 1),
                );
        }
        col().w_full().h_full().child(row)
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, _| s.shown = true);
    rt.frame(0.0);

    // While the hover_group is unhovered, the hover-revealed entering child (group_opacity(0, 1))
    // is clipped to the hover_group: its outside-group overhang misses, while its inside-group part hits.
    rt.pointer_down(105.0, 20.0);
    rt.pointer_up(105.0, 20.0);
    rt.frame(0.0);
    assert_eq!(rt.state.reveal_presses, 0, "group_opacity entering child outside its hover_group does not take hits while unhovered");

    // Normal newly mounted child overhanging its hover_group is still clickable outside the group's rect.
    rt.pointer_down(130.0, 20.0);
    rt.pointer_up(130.0, 20.0);
    rt.frame(0.0);
    assert_eq!(rt.state.overhang_presses, 1, "overhanging entering child without group_opacity is not clipped to hover_group");

    // Inside-group portion of the group_opacity entering child is clickable on frame 0.
    rt.pointer_down(80.0, 20.0);
    rt.pointer_up(80.0, 20.0);
    rt.frame(0.0);
    assert_eq!(rt.state.reveal_presses, 1, "group_opacity entering child is clickable inside its hover_group on frame 0");
}

#[test]
fn cursor_target_reuses_disabled_cursor_cache_across_moves_and_invalidates_on_change() {
    #[derive(Default)]
    struct S {
        default_disabled: bool,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.press_cursor(crate::Cursor::Pointer);
        if s.default_disabled {
            cx.disabled_cursor(crate::Cursor::NotAllowed);
        }
        el().size(240.0, 80.0)
            .child(el().key("dis").role("button").absolute(10.0, 10.0).size(80.0, 30.0).disabled(true))
            .child(
                el().key("top")
                    .role("button")
                    .absolute(60.0, 10.0)
                    .size(60.0, 30.0)
                    .on_press(|_: &mut S| {}),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (240.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.core().tree.has_disabled);

    // Without Cx::disabled_cursor or explicit disabled cursor, the cache builds once with zero entries.
    for x in [20.0, 30.0, 40.0, 150.0] {
        rt.pointer_move(x, 20.0);
        assert_eq!(rt.cursor(), crate::Cursor::Default);
    }
    rt.frame(1.0 / 60.0);
    rt.pointer_move(25.0, 25.0);
    assert_eq!(rt.cursor(), crate::Cursor::Default);
    assert_eq!(rt.core().hit.disabled_cursor_cache.borrow().rebuilds, 1);
    assert!(rt.core().hit.disabled_cursor_cache.borrow().entries.is_empty());

    // Enabling Cx::disabled_cursor invalidates and rebuilds once, preserving paint-order overlap.
    rt.update(|s, _| s.default_disabled = true);
    rt.frame(0.0);
    rt.pointer_move(25.0, 25.0);
    assert_eq!(rt.cursor(), crate::Cursor::NotAllowed);
    rt.pointer_move(75.0, 25.0);
    assert_eq!(rt.cursor(), crate::Cursor::Pointer);
    rt.pointer_move(35.0, 25.0);
    assert_eq!(rt.cursor(), crate::Cursor::NotAllowed);
    assert_eq!(rt.core().hit.disabled_cursor_cache.borrow().rebuilds, 2);
    assert_eq!(rt.core().hit.disabled_cursor_cache.borrow().entries.len(), 1);
}

#[test]
fn handlerless_explicit_cursor_child_overrides_hit_target_without_intercepting_input() {
    use crate::{Cursor, Drag, Phase, row};

    #[derive(Default)]
    struct S {
        dragging: bool,
        drag_moves: u32,
        presses: u32,
        btn_presses: u32,
        grip_cursor: bool,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.press_cursor(Cursor::Pointer);
        let grip = el()
            .key("grip")
            .absolute(0.0, 0.0)
            .size(40.0, 40.0)
            .child(el().key("grip-icon").absolute(12.0, 12.0).size(16.0, 16.0));
        let grip = if s.grip_cursor { grip.cursor(Cursor::Grab) } else { grip };

        el().size(320.0, 200.0)
            .child(
                // Draggable & pressable row (like a SortableList row).
                el().key("row")
                    .absolute(0.0, 0.0)
                    .size(300.0, 40.0)
                    .cursor(if s.dragging { Cursor::Grabbing } else { Cursor::Crosshair })
                    .on_press(|s: &mut S| s.presses += 1)
                    .on_drag(|s: &mut S, d: &mut Drag, _| match d.phase {
                        Phase::Down => s.dragging = true,
                        Phase::Move => s.drag_moves += 1,
                        Phase::Up => s.dragging = false,
                    })
                    .child(grip)
                    // Pointer-move observer without a cursor over the right half of grip must not mask Grab.
                    .child(
                        el().key("obs")
                            .absolute(28.0, 0.0)
                            .size(12.0, 40.0)
                            .on_pointer_move(|_: &mut S, _| {}),
                    )
                    // Interactive sibling button overlapping [36..80] wins on its overlap.
                    .child(
                        el().key("overlap-btn")
                            .absolute(36.0, 0.0)
                            .size(44.0, 40.0)
                            .on_press(|s: &mut S| s.btn_presses += 1),
                    )
                    // Explicit Cursor::Default resets the parent's cursor.
                    .child(el().key("reset").absolute(90.0, 0.0).size(40.0, 40.0).cursor(Cursor::Default))
                    // Nested handler-less explicit cursors: innermost wins inside its bounds.
                    .child(
                        el().key("outer-cur")
                            .absolute(140.0, 0.0)
                            .size(60.0, 40.0)
                            .cursor(Cursor::Alias)
                            .child(el().key("inner-cur").absolute(0.0, 0.0).size(24.0, 40.0).cursor(Cursor::Help)),
                    ),
            )
            // Pressable row relying on Cx::press_cursor (no explicit cursor on row).
            .child(
                row()
                    .key("press-row")
                    .absolute(0.0, 50.0)
                    .size(200.0, 30.0)
                    .on_press(|_: &mut S| {})
                    .child(el().key("press-grip").size(30.0, 30.0).cursor(Cursor::Grab))
                    .child(el().key("press-body").size(170.0, 30.0)),
            )
            // Non-primary `.hit()` panel without its own cursor enclosing a handler-less cursor child.
            .child(
                el().key("hit-panel")
                    .absolute(0.0, 90.0)
                    .size(120.0, 30.0)
                    .hit()
                    .child(el().key("panel-copy").absolute(0.0, 0.0).size(40.0, 30.0).cursor(Cursor::Copy)),
            )
            // Handler-less cursor painted BEHIND a `.hit()` panel must stay ignored.
            .child(el().key("behind-panel").absolute(140.0, 90.0).size(60.0, 30.0).cursor(Cursor::Wait))
            .child(el().key("front-panel").absolute(140.0, 90.0).size(60.0, 30.0).hit())
            // Handler-less cursor completely outside any hit target stays Default.
            .child(el().key("standalone").absolute(0.0, 140.0).size(80.0, 30.0).cursor(Cursor::Move))
    }

    let mut rt = Runtime::new(S { grip_cursor: true, ..S::default() }, view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.core().tree.has_explicit_cursor);

    // Moving over standalone (no hit target, no disabled nodes) returns Default without building the cache.
    rt.pointer_move(20.0, 155.0);
    assert_eq!(rt.cursor(), Cursor::Default, "standalone handler-less cursor outside any hit target stays Default");
    assert_eq!(rt.core().hit.disabled_cursor_cache.borrow().rebuilds, 0);

    // Grip and its nested icon child show Grab; pointer-move observer without a cursor does not mask it.
    rt.pointer_move(6.0, 20.0);
    assert_eq!(rt.cursor(), Cursor::Grab);
    rt.pointer_move(20.0, 20.0);
    assert_eq!(rt.cursor(), Cursor::Grab, "nested non-interactive child inside grip inherits Grab");
    rt.pointer_move(32.0, 20.0);
    assert_eq!(rt.cursor(), Cursor::Grab, "cursor-less pointer-move observer does not mask grip");

    // Overlapping interactive button wins via paint order; reset overrides with Default; nested inner wins.
    rt.pointer_move(38.0, 20.0);
    assert_eq!(rt.cursor(), Cursor::Pointer, "later-painted interactive button wins on overlap");
    rt.pointer_move(110.0, 20.0);
    assert_eq!(rt.cursor(), Cursor::Default, "explicit Cursor::Default overrides parent Crosshair");
    rt.pointer_move(150.0, 20.0);
    assert_eq!(rt.cursor(), Cursor::Help, "inner handler-less cursor overrides outer");
    rt.pointer_move(180.0, 20.0);
    assert_eq!(rt.cursor(), Cursor::Alias, "outer handler-less cursor applies outside inner");
    rt.pointer_move(250.0, 20.0);
    assert_eq!(rt.cursor(), Cursor::Crosshair, "bare area of row keeps row cursor");

    // Pressable row with Cx::press_cursor.
    rt.pointer_move(15.0, 65.0);
    assert_eq!(rt.cursor(), Cursor::Grab);
    rt.pointer_move(100.0, 65.0);
    assert_eq!(rt.cursor(), Cursor::Pointer);

    // Non-primary `.hit()` panel: child above it shows Copy; element behind a cover panel stays Default.
    rt.pointer_move(20.0, 105.0);
    assert_eq!(rt.cursor(), Cursor::Copy);
    rt.pointer_move(80.0, 105.0);
    assert_eq!(rt.cursor(), Cursor::Default);
    rt.pointer_move(170.0, 105.0);
    assert_eq!(rt.cursor(), Cursor::Default, "handler-less cursor behind a `.hit()` cover stays ignored");

    // Repeated moves within the same commit reuse the cache without rebuilding.
    assert_eq!(rt.core().hit.disabled_cursor_cache.borrow().rebuilds, 1);

    // Flushing the queued `on_pointer_move` on `obs` commits once and invalidates the cache;
    // a subsequent genuinely idle frame + repeated moves reuse the cache without rebuilding.
    let gen_before_flush = rt.core().commit.commit_gen();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.commit_gen(), gen_before_flush + 1);
    rt.pointer_move(10.0, 20.0);
    assert_eq!(rt.cursor(), Cursor::Grab);
    assert_eq!(rt.core().hit.disabled_cursor_cache.borrow().rebuilds, 2);

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.commit_gen(), gen_before_flush + 1);
    rt.pointer_move(20.0, 20.0);
    assert_eq!(rt.cursor(), Cursor::Grab);
    rt.pointer_move(10.0, 20.0);
    assert_eq!(rt.cursor(), Cursor::Grab);
    assert_eq!(rt.core().hit.disabled_cursor_cache.borrow().rebuilds, 2);

    // Grip is NOT in `hit.hits`, NOT `Pick::interactive`, NOT `hovered`, and passes clicks/drags to `row`.
    let picked = rt.element_at_with(10.0, 20.0, Pick::default().interactive(true));
    assert_eq!(picked.as_ref().and_then(|p| p.key()), Some("row"));
    assert!(rt.core().pointer.hovered.as_deref().is_some_and(|p| p.ends_with("row")));
    let grip_id = rt.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some("grip")).map(|n| n.id);
    assert!(grip_id.is_some_and(|id| rt.core().hit.hits().iter().all(|&(hid, _)| hid != id)));

    rt.pointer_down(10.0, 20.0);
    rt.frame(0.0);
    assert_eq!(rt.cursor(), Cursor::Grabbing, "held drag uses the captured row's cursor");
    rt.pointer_move(18.0, 24.0);
    rt.frame(0.0);
    assert_eq!(rt.state.drag_moves, 1);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    rt.pointer_up(10.0, 20.0);
    rt.frame(0.0);
    assert_eq!(rt.cursor(), Cursor::Grab, "releasing drag over grip restores Grab");
    assert_eq!(rt.state.btn_presses, 0);

    // Plain click on grip invokes row's on_press.
    rt.pointer_down(10.0, 20.0);
    rt.pointer_up(10.0, 20.0);
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 1);

    // Removing grip's explicit cursor invalidates the cache and falls back to row's Crosshair.
    rt.update(|s, _| s.grip_cursor = false);
    rt.frame(0.0);
    rt.pointer_move(10.0, 20.0);
    assert_eq!(rt.cursor(), Cursor::Crosshair);
}

#[test]
fn handlerless_explicit_cursor_respects_disabled_inert_opacity_clip_paint_order_rtl_and_modals() {
    use crate::{Cursor, Direction};

    #[derive(Default)]
    struct S {
        disabled_cursor: bool,
        modal_open: bool,
        lifted_order: i16,
        rtl: bool,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.press_cursor(Cursor::Pointer);
        if s.disabled_cursor {
            cx.disabled_cursor(Cursor::NotAllowed);
        }
        let mut root = el()
            .size(320.0, 240.0)
            .child(
                el().key("canvas")
                    .absolute(0.0, 0.0)
                    .size(320.0, 240.0)
                    .cursor(Cursor::Crosshair)
                    .on_press(|_: &mut S| {}),
            )
            // Disabled control wrapping a handler-less Grab child must NOT show Grab.
            .child(
                el().key("dis-row")
                    .role("button")
                    .absolute(10.0, 10.0)
                    .size(60.0, 30.0)
                    .disabled(true)
                    .child(el().key("dis-grip").size(30.0, 30.0).cursor(Cursor::Grab)),
            )
            // Enabled Grab wrapper containing a disabled button (and a no_disabled_cursor sibling).
            .child(
                el().key("grab-wrap")
                    .absolute(80.0, 10.0)
                    .size(90.0, 30.0)
                    .cursor(Cursor::Grab)
                    .child(el().key("inner-dis").role("button").absolute(0.0, 0.0).size(30.0, 30.0).disabled(true))
                    .child(
                        el().key("inner-opt-out")
                            .role("button")
                            .absolute(30.0, 0.0)
                            .size(30.0, 30.0)
                            .disabled(true)
                            .no_disabled_cursor(),
                    ),
            )
            // Inert and opacity-0 handler-less explicit cursors must be ignored.
            .child(el().key("inert-grip").absolute(180.0, 10.0).size(40.0, 30.0).inert().cursor(Cursor::Grab))
            .child(el().key("hidden-grip").absolute(230.0, 10.0).size(40.0, 30.0).opacity(0.0).cursor(Cursor::Grab))
            // Scroll-clipped handler-less cursor child.
            .child(
                col()
                    .key("scroller")
                    .absolute(10.0, 60.0)
                    .size(100.0, 40.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().size(100.0, 60.0))
                    .child(el().key("clipped-grip").size(100.0, 30.0).cursor(Cursor::Grab)),
            )
            // Out-of-tree paint_order sibling overlapping an interactive button.
            .child(
                el().key("lifted-grip")
                    .absolute(130.0, 60.0)
                    .size(50.0, 30.0)
                    .paint_order(s.lifted_order)
                    .cursor(Cursor::Grab),
            )
            .child(
                el().key("order-btn")
                    .absolute(130.0, 60.0)
                    .size(50.0, 30.0)
                    .on_press(|_: &mut S| {}),
            )
            // RTL-mirrored diagonal cursor on a handler-less child.
            .child(
                el().key("rtl-grip")
                    .absolute(200.0, 60.0)
                    .size(40.0, 30.0)
                    .cursor(Cursor::ResizeNwse)
                    .mirror_in_rtl(),
            );

        if s.modal_open {
            root = root.child(
                el().key("modal")
                    .absolute(120.0, 120.0)
                    .size(160.0, 80.0)
                    .modal(true, |s: &mut S| s.modal_open = false)
                    .child(el().key("modal-grip").absolute(10.0, 10.0).size(40.0, 30.0).cursor(Cursor::Grab)),
            );
        }
        if s.rtl { root.dir(Direction::Rtl) } else { root }
    }

    let mut rt = Runtime::new(S::default(), view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Disabled row suppresses child's Grab (Crosshair while disabled_cursor is off, NotAllowed when on).
    rt.pointer_move(20.0, 25.0);
    assert_eq!(rt.cursor(), Cursor::Crosshair, "child Grab inside disabled row is ignored");

    rt.update(|s, _| s.disabled_cursor = true);
    rt.frame(0.0);
    rt.pointer_move(20.0, 25.0);
    assert_eq!(rt.cursor(), Cursor::NotAllowed, "disabled row shows disabled_cursor instead of child Grab");

    // Disabled button above enabled Grab wrapper: NotAllowed without opt-out, Grab with opt-out.
    rt.pointer_move(95.0, 25.0);
    assert_eq!(rt.cursor(), Cursor::NotAllowed);
    rt.pointer_move(125.0, 25.0);
    assert_eq!(rt.cursor(), Cursor::Grab, "no_disabled_cursor lets enclosing handler-less Grab through");
    rt.pointer_move(155.0, 25.0);
    assert_eq!(rt.cursor(), Cursor::Grab);

    // Inert and transparent children are ignored.
    rt.pointer_move(200.0, 25.0);
    assert_eq!(rt.cursor(), Cursor::Crosshair);
    rt.pointer_move(250.0, 25.0);
    assert_eq!(rt.cursor(), Cursor::Crosshair);

    // Scroll clipping: ignored below viewport, active once scrolled into view without rebuilding cache.
    rt.pointer_move(40.0, 130.0);
    assert_eq!(rt.cursor(), Cursor::Crosshair);
    let rebuilds_before_scroll = rt.core().hit.disabled_cursor_cache.borrow().rebuilds;
    rt.wheel(40.0, 75.0, -200.0);
    rt.frame(1.0);
    rt.pointer_move(40.0, 85.0);
    assert_eq!(rt.cursor(), Cursor::Grab, "scrolled-in handler-less grip shows Grab");
    assert_eq!(
        rt.core().hit.disabled_cursor_cache.borrow().rebuilds,
        rebuilds_before_scroll,
        "pure scroll updates cursor visibility without rebuilding the cache",
    );

    // paint_order: below button -> Pointer; lifted above button -> Grab.
    rt.pointer_move(155.0, 75.0);
    assert_eq!(rt.cursor(), Cursor::Pointer);
    rt.update(|s, _| s.lifted_order = 5);
    rt.frame(0.0);
    assert!(!rt.core().paint.layer_paint_order().is_empty());
    rt.pointer_move(155.0, 75.0);
    assert_eq!(rt.cursor(), Cursor::Grab, "paint_order-lifted handler-less cursor overrides button");

    // RTL mirroring on handler-less cursor child.
    let (rx, ry) = rt.find("rtl-grip").expect("rtl-grip");
    rt.pointer_move(rx, ry);
    assert_eq!(rt.cursor(), Cursor::ResizeNwse);
    rt.update(|s, _| s.rtl = true);
    rt.frame(0.0);
    let (rx, ry) = rt.find("rtl-grip").expect("rtl-grip rtl");
    rt.pointer_move(rx, ry);
    assert_eq!(rt.cursor(), Cursor::ResizeNesw, "mirror_in_rtl swaps diagonal cursor on handler-less child");

    // Modal blocks background handler-less cursor while honoring one inside the modal.
    rt.update(|s, _| {
        s.rtl = false;
        s.modal_open = true;
    });
    rt.frame(0.0);
    rt.pointer_move(155.0, 25.0);
    assert_eq!(rt.cursor(), Cursor::Default, "background handler-less cursor blocked behind modal");
    rt.pointer_move(145.0, 145.0);
    assert_eq!(rt.cursor(), Cursor::Grab, "handler-less cursor inside active modal applies");
}

#[test]
fn handlerless_explicit_cursor_skips_auto_selectable_and_interactive_cursors() {
    use crate::{Cursor, Link, TextStyle, rich, text};

    fn plain_view(sel_off: &bool, _: &mut Cx<bool>) -> El {
        let st = TextStyle::new(14.0, 400.0).lh(20.0);
        let root = col()
            .size(240.0, 120.0)
            .on_press(|_: &mut bool| {})
            .child(el().size(120.0, 30.0).cursor(Cursor::Pointer).on_press(|_: &mut bool| {}))
            .child(el().size(120.0, 30.0).hit().cursor(Cursor::Wait))
            .child(text("Selectable text").key("sel").font(st).w(200.0).selectable(true));
        if *sel_off { root.selection_enabled(false) } else { root }
    }

    let mut rt = Runtime::new(false, plain_view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.core().tree.has_explicit_cursor);
    rt.pointer_move(20.0, 15.0);
    assert_eq!(rt.cursor(), Cursor::Pointer);
    let (sx, sy) = rt.find("sel").expect("sel");
    rt.pointer_move(sx, sy);
    assert_eq!(rt.cursor(), Cursor::Text);
    assert_eq!(rt.core().hit.disabled_cursor_cache.borrow().rebuilds, 0);

    rt.update(|off, _| *off = true);
    rt.frame(0.0);
    assert!(!rt.core().tree.has_explicit_cursor);
    rt.pointer_move(sx, sy);
    assert_eq!(rt.cursor(), Cursor::Default, "auto-assigned SELECTABLE_CURSOR stays off when selection is disabled");
    assert_eq!(rt.core().hit.disabled_cursor_cache.borrow().rebuilds, 0);

    // Non-selectable linked text with an explicit El::cursor applies over plain text beside the link
    // only when inside a hit target.
    fn link_view(in_hit: &bool, _: &mut Cx<bool>) -> El {
        let st = TextStyle::new(14.0, 400.0).lh(20.0);
        let item = rich("Plain text and docs", Vec::new())
            .key("linked")
            .font(st)
            .w(220.0)
            .link(Link::new(15..19, "https://docs.example"))
            .cursor(Cursor::Help);
        let box_el = el().size(240.0, 40.0).child(item);
        if *in_hit { box_el.on_press(|_: &mut bool| {}) } else { box_el }
    }

    let mut lrt = Runtime::new(true, link_view, (240.0, 60.0), Env::new(true, 1.0));
    lrt.frame(0.0);
    assert!(lrt.core().tree.has_explicit_cursor);
    lrt.pointer_move(8.0, 10.0);
    assert_eq!(lrt.cursor(), Cursor::Help, "explicit cursor on linked text covers plain text inside a hit target");
    lrt.update(|in_hit, _| *in_hit = false);
    lrt.frame(0.0);
    lrt.pointer_move(8.0, 10.0);
    assert_eq!(lrt.cursor(), Cursor::Default, "plain text of linked element outside any hit target stays Default");
}

#[test]
fn cursor_target_uses_tree_order_with_non_monotonic_slots() {
    use crate::{Cursor, Transition};

    #[derive(Clone, Copy)]
    enum Mode {
        DisabledUnderButton,
        ButtonUnderDisabled,
        GrabUnderHit,
        HitUnderGrab,
    }
    struct S {
        mode: Mode,
        show_earlier: bool,
    }
    fn rect(key: &'static str) -> El {
        el().key(key).absolute(0.0, 0.0).size(80.0, 40.0).transition(Transition::none())
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.press_cursor(Cursor::Pointer);
        cx.disabled_cursor(Cursor::NotAllowed);
        let (earlier, later) = match s.mode {
            Mode::DisabledUnderButton => (
                rect("earlier").role("button").disabled(true),
                rect("later").role("button").on_press(|_: &mut S| {}),
            ),
            Mode::ButtonUnderDisabled => (
                rect("earlier").role("button").on_press(|_: &mut S| {}),
                rect("later").role("button").disabled(true),
            ),
            Mode::GrabUnderHit => (
                rect("earlier").cursor(Cursor::Grab),
                rect("later").hit(),
            ),
            Mode::HitUnderGrab => (
                rect("earlier").hit(),
                rect("later").cursor(Cursor::Grab),
            ),
        };
        let mut root = el().size(120.0, 80.0);
        if s.show_earlier {
            root = root.child(earlier);
        }
        root.child(later)
    }

    let cases = [
        (Mode::DisabledUnderButton, Cursor::Pointer, "enabled button over later-mounted disabled sibling"),
        (Mode::ButtonUnderDisabled, Cursor::NotAllowed, "disabled button over later-mounted enabled sibling"),
        (Mode::GrabUnderHit, Cursor::Default, "plain hit cover over later-mounted handler-less cursor"),
        (Mode::HitUnderGrab, Cursor::Grab, "handler-less cursor over later-mounted plain hit cover"),
    ];
    for (mode, expected, label) in cases {
        let mut rt = Runtime::new(S { mode, show_earlier: false }, view, (120.0, 80.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|s, tx| {
            s.show_earlier = true;
            tx.instant();
        });
        rt.frame(0.0);

        let earlier_slot = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("earlier")).expect("earlier");
        let later_slot = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("later")).expect("later");
        assert!(earlier_slot > later_slot, "{label}: expected earlier_slot ({earlier_slot}) > later_slot ({later_slot})");
        assert!(rt.core().paint.layer_paint_order().is_empty(), "{label}: must exercise empty layer_paint_order");

        rt.pointer_move(20.0, 20.0);
        assert_eq!(rt.cursor(), expected, "{label}");
    }
}

#[test]
fn virtual_rows_local_pointer_y_does_not_wrap_past_scene_origin_span() {
    use std::borrow::Cow;
    use crate::{GrowthSpec, PointerEvent, Tx, row, text};

    fn view(_: &f32, _: &mut Cx<f32>) -> El {
        let rows = col()
            .key("rows")
            .growth(GrowthSpec::default())
            .w_full()
            .virtual_rows(
                500,
                40.0,
                |_: &f32, i| Cow::Owned(i.to_string()),
                |_: &f32, i| row().h(40.0).child(text(format!("row {i}"))),
            )
            .on_pointer_move_local(|local_y: &mut f32, ev: PointerEvent, _: &mut Tx| *local_y = ev.y);
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(rows)
    }

    let mut rt = Runtime::new(0.0f32, view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut scrolled = 0.0f32;
    for step in 0..20 {
        rt.pointer_move(200.0 + (step % 2) as f32, 100.0);
        rt.frame(1.0 / 60.0);
        let expected = scrolled + 100.0;
        assert!((rt.state - expected).abs() < 1.0, "step={step}: expected {expected}, got {}", rt.state);
        rt.wheel(200.0, 100.0, -500.0);
        for _ in 0..60 {
            rt.frame(1.0 / 60.0);
        }
        scrolled += 500.0;
    }
}
