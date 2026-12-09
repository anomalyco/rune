//! `Runtime::presented_pose` and the moving flag cover shadow and rotation springs;
//! Picking shares press geometry, but also finds elements without handlers.
use rune::{Color, Cx, El, Env, Runtime, Shadow, Spring, Tx, col, el};
use std::f32::consts::FRAC_PI_4;

fn moving<T>(rt: &Runtime<T>, key: &str) -> bool {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().moving
}

fn settle<T>(rt: &mut Runtime<T>) {
    for _ in 0..120 {
        rt.frame(1.0 / 60.0);
    }
}

fn sh(y: f32) -> Shadow {
    Shadow { x: 0.0, y, blur: 8.0, spread: 0.0, color: Color::BLACK.alpha(0.3), inset: false }
}

fn card(on: &bool, _: &mut Cx<bool>) -> El {
    let shadow = sh(if *on { 12.0 } else { 2.0 });
    col().w_full().h_full().items_start().padding(50.0).child(
        el().key("a").size(100.0, 40.0).fill(Color::WHITE).motion(Spring::new(0.3, 0.0)).box_shadow(shadow),
    )
}

#[test]
fn a_shadow_only_step_reports_moving_until_it_lands() {
    let mut rt = Runtime::new(false, card, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!moving(&rt, "a"));
    assert_eq!(rt.presented_pose("a").unwrap().shadows()[0].y, 2.0);
    rt.update(|s, _| *s = true);
    rt.frame(1.0 / 60.0);
    assert!(moving(&rt, "a"), "the shadow's y is springing");
    let pose = rt.presented_pose("a").unwrap();
    assert!(pose.moving());
    let y = pose.shadows()[0].y;
    assert!(y > 2.0 && y < 12.0, "mid-spring y: {y}");
    settle(&mut rt);
    assert!(!moving(&rt, "a"));
    let pose = rt.presented_pose("a").unwrap();
    assert!(!pose.moving());
    assert_eq!(pose.shadows()[0].y, 12.0);
}

#[test]
fn a_rotation_only_step_reports_moving_until_it_lands() {
    fn view(on: &bool, _: &mut Cx<bool>) -> El {
        col().w_full().h_full().items_start().padding(50.0).child(
            el().key("a").size(100.0, 40.0).fill(Color::WHITE).motion(Spring::new(0.3, 0.0))
                .rotate(if *on { 1.0 } else { 0.0 }),
        )
    }
    let mut rt = Runtime::new(false, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!moving(&rt, "a"));
    rt.update(|s, _| *s = true);
    rt.frame(1.0 / 60.0);
    assert!(moving(&rt, "a"));
    let r = rt.presented_pose("a").unwrap().rotation();
    assert!(r > 0.0 && r < 1.0, "mid-spring rotation: {r}");
    settle(&mut rt);
    assert!(!moving(&rt, "a"));
    let pose = rt.presented_pose("a").unwrap();
    assert!((pose.rotation() - 1.0).abs() < 1e-3);
    assert!(!pose.moving());
}

#[derive(Default)]
struct Hits(Vec<&'static str>);

fn bar(_: &Hits, _: &mut Cx<Hits>) -> El {
    col().w_full().h_full().items_start().padding(50.0)
        .on_press(|s: &mut Hits| s.0.push("bg"))
        .child(
            // 100x20 about (100, 60), turned 45°.
            el().key("bar").size(100.0, 20.0).fill(Color::WHITE).rotate(FRAC_PI_4)
                .on_press(|s: &mut Hits| s.0.push("bar"))
                .child(el().key("inner").size(10.0, 10.0)),
        )
}

fn key_at(rt: &Runtime<Hits>, x: f32, y: f32) -> Option<String> {
    rt.element_at(x, y).and_then(|p| p.key().map(str::to_owned))
}

#[test]
fn element_at_follows_the_turned_box_and_agrees_with_presses() {
    let mut rt = Runtime::new(Hits::default(), bar, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // In the upright layout box [50..150, 50..70]; off the 45° diagonal.
    assert_ne!(key_at(&rt, 60.0, 52.0).as_deref(), Some("bar"));
    assert!(!rt.contains("bar", 60.0, 52.0));
    // On the diagonal, outside the upright box.
    assert_eq!(key_at(&rt, 120.0, 80.0).as_deref(), Some("bar"));
    assert!(rt.contains("bar", 120.0, 80.0));
    // In the upright bounding box, outside the turned rect.
    assert!(!rt.contains("bar", 130.0, 30.0));
    assert!(rt.element_at(130.0, 30.0).unwrap().key().is_none(), "the background column");
    // A child with no handlers is found.
    assert_eq!(key_at(&rt, 71.7, 24.6).as_deref(), Some("inner"));
    assert_eq!(rt.element_at(500.0, 500.0), None);

    for (x, y) in [(60.0, 52.0), (120.0, 80.0), (130.0, 30.0), (80.0, 40.0), (140.0, 90.0), (71.7, 24.6)] {
        let picked_bar = matches!(key_at(&rt, x, y).as_deref(), Some("bar" | "inner"));
        rt.state.0.clear();
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.0 == ["bar"], picked_bar, "({x}, {y}): press {:?}", rt.state.0);
    }
}

#[test]
fn a_canvas_handler_picks_its_last_presented_children_before_rebuilding() {
    #[derive(Default)]
    struct Canvas { point: (f32, f32), picked: Option<String>, hide: bool }
    fn view(s: &Canvas, _: &mut Cx<Canvas>) -> El {
        el().w_full().h_full()
            .child(col().key("canvas").w_full().h_full().items_start().padding(50.0)
                .on_pointer_move_local(|s: &mut Canvas, p, _| s.point = (p.window_x, p.window_y))
                .on_press(|s: &mut Canvas, tx: &mut Tx| {
                    s.hide = true;
                    tx.element_at_in("canvas", s.point.0, s.point.1, |s: &mut Canvas, p, tx| {
                        s.picked = p.and_then(|p| p.key().map(str::to_owned));
                        tx.instant();
                    });
                })
                .children((!s.hide).then(|| el().key("bar").size(100.0, 20.0).rotate(FRAC_PI_4))))
            // This paints last, but has no input handlers. Scoped picking ignores it.
            .child(el().key("overlay").w_full().h_full().absolute(0.0, 0.0))
    }
    let mut rt = Runtime::new(Canvas::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.element_at(120.0, 80.0).unwrap().key(), Some("overlay"));
    assert!(rt.element_at_in("absent", 120.0, 80.0).is_none());
    rt.pointer_move(120.0, 80.0);
    rt.frame(0.0);
    rt.pointer_down(120.0, 80.0);
    rt.pointer_up(120.0, 80.0);
    rt.frame(0.0);
    assert_eq!(rt.state.picked.as_deref(), Some("bar"));
    assert!(!rt.contains("canvas/bar", 120.0, 80.0));
}

#[test]
fn picking_uses_raise_cache_scale_origin_offset_and_ancestor_clip() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full().h_full()
            .child(col().key("clip").size(100.0, 100.0).items_start().clip_rounded(0.0)
                .child(el().key("raised").size(80.0, 40.0).scale(2.0).origin(0.0, 0.0)
                    .offset(20.0, 20.0).raise().cache()))
            .child(el().key("later").size(100.0, 100.0).absolute(0.0, 0.0))
            .child(el().key("hidden").w_full().h_full().opacity(0.0).absolute(0.0, 0.0))
    }
    let mut rt = Runtime::new((), view, (300.0, 300.0), Env::new(true, 2.0));
    rt.frame(0.0);
    assert_eq!(rt.element_at(90.0, 50.0).unwrap().key(), Some("raised"));
    assert!(!rt.contains("raised", 110.0, 50.0), "ancestor clip cuts the scaled child");
    assert!(!rt.contains("hidden", 50.0, 50.0));
    assert!(rt.contains("raised", 30.0, 30.0), "no fill is still pickable geometry");
}

#[test]
fn a_shadow_colour_only_step_settles() {
    fn view(on: &bool, _: &mut Cx<bool>) -> El {
        el().key("a").size(40.0, 40.0).motion(Spring::new(0.3, 0.0))
            .box_shadow(Shadow { color: if *on { Color::WHITE } else { Color::BLACK }, ..sh(2.0) })
    }
    let mut rt = Runtime::new(false, view, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, _| *s = true);
    rt.frame(1.0 / 60.0);
    assert!(moving(&rt, "a"));
    assert_ne!(rt.presented_pose("a").unwrap().shadows()[0].color, Color::WHITE);
    settle(&mut rt);
    assert!(!moving(&rt, "a"));
    assert!(!rt.presented_pose("a").unwrap().moving());
}

#[test]
fn an_icon_turn_only_step_settles() {
    fn view(on: &bool, _: &mut Cx<bool>) -> El {
        static DOT: rune::Icon = rune::Icon { name: "dot", view: 24.0, body: "<circle cx=\"12\" cy=\"12\" r=\"8\"/>" };
        rune::icon(&DOT, 40.0).key("a").motion(Spring::new(0.3, 0.0))
            .icon_rotation(if *on { 1.0 } else { 0.0 })
    }
    let mut rt = Runtime::new(false, view, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, _| *s = true);
    rt.frame(1.0 / 60.0);
    assert!(moving(&rt, "a"));
    assert!(rt.presented_pose("a").unwrap().moving());
    settle(&mut rt);
    assert!(!moving(&rt, "a"));
    assert!(!rt.presented_pose("a").unwrap().moving());
}

#[test]
fn pose_and_element_moving_agree_for_loops_and_an_anchors_shadow() {
    fn view(on: &bool, _: &mut Cx<bool>) -> El {
        col().w_full().h_full()
            .child(el().key("anchor").size(40.0, 40.0).motion(Spring::new(0.3, 0.0))
                .box_shadow(sh(if *on { 12.0 } else { 2.0 })))
            .child(el().key("popup").size(20.0, 20.0).above("anchor", 0.0))
            .child(el().key("loop").size(20.0, 20.0).looping(rune::LoopSpec::rotation(1.0)))
    }
    let mut rt = Runtime::new(false, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, _| *s = true);
    rt.frame(1.0 / 60.0);
    assert!(moving(&rt, "popup"));
    assert!(rt.presented_pose("popup").unwrap().moving());
    settle(&mut rt);
    assert!(!moving(&rt, "popup"));
    assert!(!rt.presented_pose("popup").unwrap().moving());
    assert!(moving(&rt, "loop"));
    assert!(rt.presented_pose("loop").unwrap().moving());
}

#[test]
fn a_turned_ancestor_clips_its_child_in_layer_coordinates() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().padding(50.0).items_start().child(
            el().key("clip").size(100.0, 100.0).rotate(FRAC_PI_4).clip_rounded(0.0)
                .child(el().key("child").size(200.0, 100.0).absolute(0.0, 0.0)),
        )
    }
    let mut rt = Runtime::new((), view, (300.0, 300.0), Env::new(true, 2.0));
    rt.frame(0.0);
    assert!(rt.contains("child", 100.0, 100.0));
    assert!(!rt.contains("child", 149.5, 149.5), "inside child but outside the turned parent clip");
    assert_eq!(rt.element_at(100.0, 100.0).unwrap().key(), Some("child"));
    assert_ne!(rt.element_at(149.5, 149.5).unwrap().key(), Some("child"));
}

#[test]
fn sticky_and_anchored_elements_pick_in_paint_order_after_scrolling() {
    fn view(_: &Hits, _: &mut Cx<Hits>) -> El {
        col().w_full().h_full().child(
            col().key("scroll").size(100.0, 100.0).scroll(rune::ScrollSpec { stick_bottom: false })
                .child(col().w_full().h(300.0)
                    .child(el().key("header").w_full().h(30.0).sticky_top(0.0)
                        .on_press(|s: &mut Hits| s.0.push("header")))
                    .child(el().key("row").w_full().h(270.0)
                        .on_press(|s: &mut Hits| s.0.push("row")))
                    .child(el().key("popup").size(60.0, 20.0)
                        .anchored("header", rune::Side::Bottom, rune::Align::Start, 0.0)
                        .on_press(|s: &mut Hits| s.0.push("popup")))),
        )
    }
    let mut rt = Runtime::new(Hits::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_y("scroll", 20.0));
    rt.frame(0.0);
    for (y, expected) in [(15.0, "header"), (35.0, "popup"), (65.0, "row")] {
        assert_eq!(rt.element_at(20.0, y).unwrap().key(), Some(expected));
        rt.state.0.clear();
        rt.pointer_down(20.0, y);
        rt.pointer_up(20.0, y);
        rt.frame(0.0);
        assert_eq!(rt.state.0, [expected]);
    }
}

#[test]
fn pick_transparent_finds_opacity_zero_elements_but_not_exiting_ones() {
    #[derive(Default)]
    struct S { plain: Option<String>, with: Option<String>, gone: bool }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        el().w_full().h_full().child(
            col().key("canvas").w_full().h_full().items_start()
                .child(el().key("clear").size(50.0, 50.0).opacity(0.0))
                .child(el().key("parent").size(50.0, 50.0).opacity(0.0)
                    .child(el().key("kid").size(20.0, 20.0)))
                .children((!s.gone).then(|| el().key("leaver").size(50.0, 50.0).fill(Color::WHITE)
                    .transition(rune::Transition::opacity()))),
        )
    }
    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let on = rune::Pick::new().transparent(true);
    let key = |p: Option<rune::Picked>| p.and_then(|p| p.key().map(str::to_owned));
    // `clear` is at y 0..50, `parent` (and `kid`) at 50..100.
    assert_ne!(key(rt.element_at(10.0, 10.0)).as_deref(), Some("clear"));
    assert_eq!(key(rt.element_at_with(10.0, 10.0, rune::Pick::default())).as_deref(), key(rt.element_at(10.0, 10.0)).as_deref());
    assert_eq!(key(rt.element_at_with(10.0, 10.0, on)).as_deref(), Some("clear"));
    assert_eq!(key(rt.element_at_in_with("canvas", 10.0, 10.0, on)).as_deref(), Some("clear"));
    assert_ne!(key(rt.element_at_in("canvas", 10.0, 10.0)).as_deref(), Some("clear"));
    assert!(!rt.contains("clear", 10.0, 10.0));
    assert!(rt.contains_with("clear", 10.0, 10.0, on));
    // A child of an opacity-0 parent inherits 0.
    assert_ne!(key(rt.element_at(10.0, 60.0)).as_deref(), Some("kid"));
    assert_eq!(key(rt.element_at_with(10.0, 60.0, on)).as_deref(), Some("kid"));
    assert!(rt.contains_with("kid", 10.0, 60.0, on) && !rt.contains("kid", 10.0, 60.0));

    // The Tx path.
    fn read(s: &mut S, with: bool, tx: &mut rune::Tx) {
        let on = rune::Pick::new().transparent(with);
        let f = move |s: &mut S, p: Option<rune::Picked>, _: &mut rune::Tx| {
            let k = p.and_then(|p| p.key().map(str::to_owned));
            if with { s.with = k } else { s.plain = k }
        };
        let _ = s;
        tx.element_at_in_with("canvas", 10.0, 10.0, on, f);
    }
    rt.update(|s, tx| { read(s, false, tx); read(s, true, tx); });
    rt.frame(0.0);
    assert_ne!(rt.state.plain.as_deref(), Some("clear"));
    assert_eq!(rt.state.with.as_deref(), Some("clear"));

    // An exiting element is skipped even with the option.
    let (x, y) = (10.0, 110.0);
    assert_eq!(key(rt.element_at_with(x, y, on)).as_deref(), Some("leaver"));
    rt.update(|s, _| s.gone = true);
    rt.frame(1.0 / 60.0);
    assert_ne!(key(rt.element_at_with(x, y, on)).as_deref(), Some("leaver"));
    assert!(!rt.contains_with("leaver", x, y, on));
}
#[test]
fn pick_interactive_skips_passive_layers_and_matches_presses() {
    #[derive(Default)]
    struct S { pressed: bool }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(300.0, 200.0)
            .child(col().key("rows")
                .child(el().key("row-1").size(300.0, 30.0)
                    .on_press(|s: &mut S| s.pressed = true)
                    .child(el().key("row-label").size(120.0, 20.0))))
            .child(col().key("layer").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .child(el().key("bar").w(6.0).h_full()))
    }
    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Default pick still stops on the topmost passive overlay layer.
    let plain = rt.element_at(150.0, 15.0).unwrap();
    assert_eq!(plain.key(), Some("layer"));
    assert_eq!(rt.element_at_with(150.0, 15.0, rune::Pick::default()), Some(plain));

    // Pick::interactive skips both the passive overlay layer and passive child label inside row-1.
    let inter = rune::Pick::new().interactive(true);
    let hit = rt.element_at_with(150.0, 15.0, inter).unwrap();
    assert_eq!(hit.key(), Some("row-1"));
    assert_eq!(hit.rect(), [0.0, 0.0, 300.0, 30.0]);
    assert_eq!(hit.local(), [150.0, 15.0]);

    let over_child = rt.element_at_with(20.0, 10.0, inter).unwrap();
    assert_eq!(over_child.key(), Some("row-1"));
    assert_eq!(over_child.local(), [20.0, 10.0]);
    // PartialEq / Eq compare element identity (path and key), not the queried local point.
    assert_eq!(hit, over_child);

    // Empty area below row-1 has only passive boxes.
    assert_eq!(rt.element_at_with(150.0, 100.0, inter), None);

    // contains_with respects Pick::interactive.
    assert!(rt.contains("layer", 150.0, 15.0));
    assert!(!rt.contains_with("layer", 150.0, 15.0, inter));
    assert!(rt.contains_with("row-1", 150.0, 15.0, inter));

    // A real press at the same point reaches row-1.
    rt.pointer_move(150.0, 15.0);
    rt.pointer_down(150.0, 15.0);
    rt.pointer_up(150.0, 15.0);
    rt.frame(0.016);
    assert!(rt.state.pressed);
}

#[test]
fn pick_drop_targets_and_combined_paint_order() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(300.0, 200.0)
            // Left half: drop zone painted below an interactive button.
            .child(el().key("zone-under").absolute(10.0, 10.0).size(120.0, 80.0)
                .on_drop_files(|_: &mut (), _, _| {})
                .child(el().key("inner-drop").absolute(10.0, 10.0).size(40.0, 30.0)
                    .on_drop_files(|_: &mut (), _, _| {})))
            .child(el().key("btn-over").absolute(60.0, 20.0).size(60.0, 40.0)
                .on_press(|_: &mut ()| {}))
            // Right half: interactive button painted below a drop zone.
            .child(el().key("btn-under").absolute(160.0, 10.0).size(120.0, 80.0)
                .on_press(|_: &mut ()| {}))
            .child(el().key("zone-over").absolute(180.0, 20.0).size(80.0, 40.0)
                .on_drop_files(|_: &mut (), _, _| {}))
            // Passive full-size overlay over everything.
            .child(el().key("passive-cover").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)))
    }
    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let drops = rune::Pick::new().drop_targets(true);
    let inter = rune::Pick::new().interactive(true);
    let both = rune::Pick::new().interactive(true).drop_targets(true);

    // Passive cover wins for default pick everywhere.
    assert_eq!(rt.element_at(30.0, 30.0).unwrap().key(), Some("passive-cover"));

    // Nested drop zones: innermost wins at overlap, outer wins outside inner.
    let inner = rt.element_at_with(30.0, 30.0, drops).unwrap();
    assert_eq!(inner.key(), Some("inner-drop"));
    assert_eq!(inner.rect(), [20.0, 20.0, 40.0, 30.0]);
    assert_eq!(inner.local(), [10.0, 10.0]);
    assert_eq!(rt.element_at_with(30.0, 30.0, inter), None);

    // Where btn-over overlaps zone-under (80, 35):
    assert_eq!(rt.element_at_with(80.0, 35.0, drops).unwrap().key(), Some("zone-under"));
    assert_eq!(rt.element_at_with(80.0, 35.0, inter).unwrap().key(), Some("btn-over"));
    assert_eq!(rt.element_at_with(80.0, 35.0, both).unwrap().key(), Some("btn-over"));

    // Where zone-over overlaps btn-under (200, 35):
    assert_eq!(rt.element_at_with(200.0, 35.0, drops).unwrap().key(), Some("zone-over"));
    assert_eq!(rt.element_at_with(200.0, 35.0, inter).unwrap().key(), Some("btn-under"));
    assert_eq!(rt.element_at_with(200.0, 35.0, both).unwrap().key(), Some("zone-over"));

    // contains_with checks the target directly regardless of paint order.
    assert!(rt.contains_with("zone-under", 80.0, 35.0, drops));
    assert!(!rt.contains_with("zone-under", 80.0, 35.0, inter));
    assert!(rt.contains_with("btn-under", 200.0, 35.0, inter));
    assert!(!rt.contains_with("btn-under", 200.0, 35.0, drops));
    assert!(rt.contains_with("zone-over", 200.0, 35.0, both));
    assert!(!rt.contains_with("passive-cover", 200.0, 35.0, both));
}

#[test]
fn pick_filters_respect_inert_modal_exiting_opacity_and_edges() {
    #[derive(Default)]
    struct S { modal_open: bool, gone: bool }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        el().size(300.0, 200.0)
            .child(col().key("inert-group").absolute(0.0, 0.0).size(100.0, 60.0).inert()
                .child(el().key("inert-btn").size(50.0, 30.0).on_press(|_: &mut S| {}))
                .child(el().key("inert-drop").size(50.0, 30.0).on_drop_files(|_: &mut S, _, _| {})))
            .child(el().key("live-btn").absolute(110.0, 10.0).size(60.0, 40.0).on_press(|_: &mut S| {}))
            .child(el().key("live-drop").absolute(180.0, 10.0).size(60.0, 40.0).on_drop_files(|_: &mut S, _, _| {}))
            .child(el().key("clear-btn").absolute(10.0, 80.0).size(60.0, 40.0).opacity(0.0).on_press(|_: &mut S| {}))
            .child(el().key("zero-btn").absolute(100.0, 80.0).size(0.0, 0.0).on_press(|_: &mut S| {}))
            .children((!s.gone).then(|| el().key("leaving-btn").absolute(120.0, 80.0).size(60.0, 40.0)
                .fill(Color::WHITE).transition(rune::Transition::opacity()).on_press(|_: &mut S| {})))
            .children(s.modal_open.then(|| {
                el().key("dialog").absolute(80.0, 130.0).size(140.0, 50.0).modal_trap()
                    .child(el().key("modal-btn").size(60.0, 40.0).on_press(|_: &mut S| {}))
            }))
    }
    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let inter = rune::Pick::new().interactive(true);
    let drops = rune::Pick::new().drop_targets(true);

    // Inert elements are found by default pick, skipped by interactive and drop_targets.
    assert_eq!(rt.element_at(15.0, 15.0).unwrap().key(), Some("inert-btn"));
    assert_eq!(rt.element_at_with(15.0, 15.0, inter), None);
    assert_eq!(rt.element_at_with(15.0, 45.0, drops), None);
    assert!(!rt.contains_with("inert-btn", 15.0, 15.0, inter));
    assert!(!rt.contains_with("inert-drop", 15.0, 45.0, drops));

    // Opacity-0 interactive element takes no input, so interactive skips it.
    assert_eq!(rt.element_at_with(30.0, 100.0, inter), None);
    assert_eq!(rt.element_at_with(30.0, 100.0, rune::Pick::new().transparent(true)).unwrap().key(), Some("clear-btn"));

    // Zero-size and non-finite coordinates never match.
    assert_eq!(rt.element_at_with(100.0, 80.0, inter), None);
    assert_eq!(rt.element_at_with(f32::NAN, 15.0, inter), None);
    assert_eq!(rt.element_at_with(f32::INFINITY, 15.0, drops), None);
    assert_eq!(rt.element_at(f32::NAN, f32::NAN), None);

    // Exiting element is skipped.
    assert_eq!(rt.element_at_with(140.0, 95.0, inter).unwrap().key(), Some("leaving-btn"));
    rt.update(|s, _| s.gone = true);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.element_at_with(140.0, 95.0, inter), None);

    // Opening a modal blocks background interactive and drop targets, while modal controls match.
    assert_eq!(rt.element_at_with(130.0, 25.0, inter).unwrap().key(), Some("live-btn"));
    assert_eq!(rt.element_at_with(200.0, 25.0, drops).unwrap().key(), Some("live-drop"));
    rt.update(|s, tx| { s.modal_open = true; tx.instant(); });
    rt.frame(0.0);
    assert_eq!(rt.element_at(130.0, 25.0).unwrap().key(), Some("live-btn"));
    assert_eq!(rt.element_at_with(130.0, 25.0, inter), None);
    assert_eq!(rt.element_at_with(200.0, 25.0, drops), None);
    assert_eq!(rt.element_at_with(100.0, 145.0, inter).unwrap().key(), Some("modal-btn"));
}

#[test]
fn picked_rect_and_local_match_pointer_events_under_scroll_scale_and_rotate() {
    #[derive(Default)]
    struct S {
        last_local: Option<[f32; 2]>,
        tx_picked: Option<rune::Picked>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().size(400.0, 300.0)
            // Scrolled list at (10, 10)
            .child(col().key("scroller").absolute(10.0, 10.0).size(140.0, 80.0)
                .scroll(rune::ScrollSpec { stick_bottom: false })
                .child(col().w_full().h(240.0)
                    .child(el().key("pad-top").w_full().h(60.0))
                    .child(el().key("scroll-row").w_full().h(40.0)
                        .on_pointer_move_local(|s: &mut S, p, _| s.last_local = Some([p.x, p.y]))
                        .on_press(|_: &mut S, tx: &mut Tx| {
                            tx.element_at_in_with(
                                "scroller",
                                45.0,
                                55.0,
                                rune::Pick::new().interactive(true),
                                |s: &mut S, p, _| s.tx_picked = p,
                            );
                        }))))
            // Scaled box at (180, 20), layout 80x40 scaled 2x about origin (0, 0) -> drawn [180, 20, 160, 80]
            .child(el().key("scaled").absolute(180.0, 20.0).size(80.0, 40.0)
                .scale(2.0).origin(0.0, 0.0)
                .on_pointer_move_local(|s: &mut S, p, _| s.last_local = Some([p.x, p.y])))
            // Rotated box at (100, 160), layout 100x20 rotated 90 deg CW about center (150, 170)
            .child(el().key("turned").absolute(100.0, 160.0).size(100.0, 20.0)
                .rotate(std::f32::consts::FRAC_PI_2)
                .on_pointer_move_local(|s: &mut S, p, _| s.last_local = Some([p.x, p.y])))
            // Passive cover over everything
            .child(el().key("cover").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)))
    }

    fn assert_eq_trait<T: Eq>() {}
    assert_eq_trait::<rune::Picked>();

    for scale in [1.0, 2.0] {
        let mut rt = Runtime::new(S::default(), view, (400.0, 300.0), Env::new(true, scale));
        rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to_y("scroller", 30.0));
        rt.frame(0.0);

        let inter = rune::Pick::new().interactive(true);
        let elem_rect = |rt: &Runtime<S>, k: &str| {
            rt.elements().into_iter().find(|e| e.key.as_deref() == Some(k)).unwrap().rect
        };

        // 1. Scrolled row: scroller at y=10, pad-top=60, scrolled by 30 => row drawn at y=40..80.
        let p = rt.element_at_with(45.0, 55.0, inter).unwrap();
        assert_eq!(p.key(), Some("scroll-row"));
        assert_eq!(p.rect(), elem_rect(&rt, "scroll-row"));
        assert!((p.rect()[0] - 10.0).abs() < 1e-3 && (p.rect()[1] - 40.0).abs() < 1e-3);
        assert!((p.local()[0] - 35.0).abs() < 1e-3 && (p.local()[1] - 15.0).abs() < 1e-3);
        rt.pointer_move(45.0, 55.0);
        rt.frame(0.0);
        let ev = rt.state.last_local.unwrap();
        assert!((ev[0] - p.local()[0]).abs() < 1e-3 && (ev[1] - p.local()[1]).abs() < 1e-3);

        // Tx::element_at_in_with returns identical rect and local from a handler.
        rt.pointer_down(45.0, 55.0);
        rt.pointer_up(45.0, 55.0);
        rt.frame(0.0);
        let txp = rt.state.tx_picked.clone().unwrap();
        assert_eq!(txp, p);
        assert_eq!(txp.rect(), p.rect());
        assert_eq!(txp.local(), p.local());

        // 2. Scaled element: drawn [180, 20, 160, 80]; window point (260, 60) -> local (40, 20).
        let ps = rt.element_at_with(260.0, 60.0, inter).unwrap();
        assert_eq!(ps.key(), Some("scaled"));
        assert_eq!(ps.rect(), elem_rect(&rt, "scaled"));
        assert!((ps.rect()[2] - 160.0).abs() < 1e-3 && (ps.rect()[3] - 80.0).abs() < 1e-3);
        assert!((ps.local()[0] - 40.0).abs() < 1e-3 && (ps.local()[1] - 20.0).abs() < 1e-3);
        rt.state.last_local = None;
        rt.pointer_move(260.0, 60.0);
        rt.frame(0.0);
        let ev = rt.state.last_local.unwrap();
        assert!((ev[0] - ps.local()[0]).abs() < 1e-3 && (ev[1] - ps.local()[1]).abs() < 1e-3);

        // 3. Rotated element: center (150, 170); window point (150, 200) is 30pt down from center
        // which unturns 90 deg CCW to +30pt right of center -> local (80, 10).
        let pt = rt.element_at_with(150.0, 200.0, inter).unwrap();
        assert_eq!(pt.key(), Some("turned"));
        assert_eq!(pt.rect(), elem_rect(&rt, "turned"));
        assert!((pt.local()[0] - 80.0).abs() < 1e-2 && (pt.local()[1] - 10.0).abs() < 1e-2,
            "scale={scale}: rotated local={:?}", pt.local());
        rt.state.last_local = None;
        rt.pointer_move(150.0, 200.0);
        rt.frame(0.0);
        let ev = rt.state.last_local.unwrap();
        assert!((ev[0] - pt.local()[0]).abs() < 1e-3 && (ev[1] - pt.local()[1]).abs() < 1e-3);
    }
}

#[test]
fn elements_at_returns_stack_topmost_first_with_scope_clips_visibility_and_raise() {
    #[derive(Default)]
    struct S {
        show_leaving: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("root").size(300.0, 200.0)
            .child(
                col().key("board").size(200.0, 120.0)
                    .child(el().key("raised").raise().pin(Some(10.0), Some(10.0), None, None).size(60.0, 60.0))
                    .child(el().key("slot").pin(Some(10.0), Some(10.0), None, None).size(60.0, 60.0))
                    .child(el().key("clear").opacity(0.0).pin(Some(10.0), Some(10.0), None, None).size(60.0, 60.0))
                    .child(el().key("card").pin(Some(10.0), Some(10.0), None, None).size(60.0, 60.0))
                    .child(
                        col().key("clipper").clip_rounded(0.0).pin(Some(100.0), Some(10.0), None, None).size(40.0, 40.0)
                            .child(el().key("clipped-child").size(80.0, 40.0)),
                    )
                    .children(s.show_leaving.then(|| {
                        el().key("leaving")
                            .transition(rune::Transition::opacity())
                            .pin(Some(10.0), Some(10.0), None, None)
                            .size(60.0, 60.0)
                    })),
            )
            .child(el().key("overlay").pin(Some(0.0), Some(0.0), None, None).size(300.0, 200.0))
    }

    let keys = |v: Vec<rune::Picked>| -> Vec<String> {
        v.into_iter().filter_map(|p| p.key().map(str::to_owned)).collect()
    };

    let mut rt = Runtime::new(S { show_leaving: true }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Full stack at (30, 30): raised paints above unraised elements, overlay sits above board.
    let all = rt.elements_at(30.0, 30.0);
    assert_eq!(all.first(), rt.element_at(30.0, 30.0).as_ref());
    assert_eq!(keys(all), ["raised", "overlay", "leaving", "card", "slot", "board", "root"]);

    // Scoped to board: overlay and root are excluded, missing scope returns empty.
    let in_board = rt.elements_at_in("board", 30.0, 30.0);
    assert_eq!(in_board.first(), rt.element_at_in("board", 30.0, 30.0).as_ref());
    let slot = in_board.iter().find(|p| p.key() == Some("slot")).unwrap();
    assert_eq!(slot.rect(), [10.0, 10.0, 60.0, 60.0]);
    assert_eq!(slot.local(), [20.0, 20.0]);
    assert_eq!(keys(in_board), ["raised", "leaving", "card", "slot", "board"]);
    assert!(rt.elements_at_in("absent", 30.0, 30.0).is_empty());

    // Pick::transparent includes opacity-0 layer in its paint position.
    let with_clear = rt.elements_at_in_with("board", 30.0, 30.0, rune::Pick::new().transparent(true));
    assert_eq!(with_clear.first(), rt.element_at_in_with("board", 30.0, 30.0, rune::Pick::new().transparent(true)).as_ref());
    assert_eq!(keys(with_clear), ["raised", "leaving", "card", "clear", "slot", "board"]);

    // Clipped child is included inside clipper (120, 25), excluded outside clipper (160, 25).
    assert_eq!(keys(rt.elements_at_in("board", 120.0, 25.0)), ["clipped-child", "clipper", "board"]);
    assert_eq!(keys(rt.elements_at_in("board", 160.0, 25.0)), ["board"]);

    // Exiting element is skipped even with transparent(true).
    rt.update(|s, _| s.show_leaving = false);
    rt.frame(1.0 / 60.0);
    assert_eq!(keys(rt.elements_at_in("board", 30.0, 30.0)), ["raised", "card", "slot", "board"]);
    assert_eq!(
        keys(rt.elements_at_in_with("board", 30.0, 30.0, rune::Pick::new().transparent(true))),
        ["raised", "card", "clear", "slot", "board"]
    );

    // Non-finite and out-of-bounds coordinates return empty.
    assert!(rt.elements_at(f32::NAN, 10.0).is_empty());
    assert!(rt.elements_at(10.0, f32::INFINITY).is_empty());
    assert!(rt.elements_at(500.0, 500.0).is_empty());
}

#[test]
fn elements_at_with_interactive_and_drop_targets_preserves_order_and_dedups() {
    #[derive(Default)]
    struct S {
        modal: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("root").size(300.0, 200.0)
            .child(
                col().key("board").size(200.0, 120.0)
                    // 1. Bottom interactive button
                    .child(el().key("btn-bottom").pin(Some(10.0), Some(10.0), None, None).size(80.0, 80.0).on_press(|_: &mut S| {}))
                    // 2. Drop-only zone
                    .child(el().key("drop-mid").pin(Some(10.0), Some(10.0), None, None).size(80.0, 80.0).on_drop_files(|_: &mut S, _, _| {}))
                    // 3. Both interactive and drop target (must appear once, not twice)
                    .child(
                        el().key("both-layer")
                            .pin(Some(10.0), Some(10.0), None, None)
                            .size(80.0, 80.0)
                            .on_press(|_: &mut S| {})
                            .on_drop_files(|_: &mut S, _, _| {}),
                    )
                    // 4. Top interactive button
                    .child(el().key("btn-top").pin(Some(10.0), Some(10.0), None, None).size(80.0, 80.0).on_press(|_: &mut S| {}))
                    // 5. Passive cover on top of all of them
                    .child(el().key("passive").pin(Some(10.0), Some(10.0), None, None).size(80.0, 80.0))
                    // Inert interactive button
                    .child(
                        col().inert().pin(Some(120.0), Some(10.0), None, None).size(50.0, 50.0)
                            .child(el().key("inert-btn").size(50.0, 50.0).on_press(|_: &mut S| {})),
                    ),
            )
            .children(s.modal.then(|| {
                col().key("modal").modal_trap()
                    .pin(Some(0.0), Some(130.0), None, None).size(100.0, 40.0)
                    .child(el().key("modal-btn").size(100.0, 40.0).on_press(|_: &mut S| {}))
            }))
    }

    let keys = |v: Vec<rune::Picked>| -> Vec<String> {
        v.into_iter().filter_map(|p| p.key().map(str::to_owned)).collect()
    };

    let inter = rune::Pick::new().interactive(true);
    let drops = rune::Pick::new().drop_targets(true);
    let both = rune::Pick::new().interactive(true).drop_targets(true);

    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Interactive only skips passive cover and drop-only layer.
    let hi = rt.elements_at_with(40.0, 40.0, inter);
    assert_eq!(hi.first(), rt.element_at_with(40.0, 40.0, inter).as_ref());
    assert_eq!(keys(hi), ["btn-top", "both-layer", "btn-bottom"]);

    // Drop targets only skips passive cover and press-only layers.
    let hd = rt.elements_at_with(40.0, 40.0, drops);
    assert_eq!(hd.first(), rt.element_at_with(40.0, 40.0, drops).as_ref());
    assert_eq!(keys(hd), ["both-layer", "drop-mid"]);

    // Both merges hits and drop_hits in exact reverse paint order without duplicating both-layer.
    let hb = rt.elements_at_with(40.0, 40.0, both);
    assert_eq!(hb.first(), rt.element_at_with(40.0, 40.0, both).as_ref());
    assert_eq!(keys(hb), ["btn-top", "both-layer", "drop-mid", "btn-bottom"]);

    // Scoped with filter matches.
    assert_eq!(keys(rt.elements_at_in_with("board", 40.0, 40.0, both)), ["btn-top", "both-layer", "drop-mid", "btn-bottom"]);
    assert!(rt.elements_at_in_with("missing", 40.0, 40.0, both).is_empty());

    // Inert subtree skipped by interactive filter, still visible to default pick.
    assert!(rt.elements_at_with(140.0, 30.0, inter).is_empty());
    assert!(keys(rt.elements_at(140.0, 30.0)).contains(&"inert-btn".to_owned()));

    // Active modal blocks background interactive/drop picks, leaves modal interactive pickable.
    rt.update(|s, tx| { s.modal = true; tx.instant(); });
    rt.frame(0.0);
    assert!(rt.elements_at_with(40.0, 40.0, both).is_empty());
    assert_eq!(keys(rt.elements_at_with(40.0, 150.0, inter)), ["modal-btn", "modal"]);
}

#[test]
fn tx_elements_at_typed_and_any_find_targets_under_dragged_card() {
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Clone, Debug, PartialEq)]
    struct SlotId(u32);

    #[derive(Default)]
    struct S {
        drag_offset: [f32; 2],
        typed_under: Vec<String>,
        typed_slots: Vec<u32>,
        log: Vec<&'static str>,
        nested_seen: usize,
        any_under: Rc<RefCell<Vec<String>>>,
        any_with_under: Rc<RefCell<Vec<String>>>,
        any_all: Rc<RefCell<Vec<String>>>,
        any_all_with: Rc<RefCell<Vec<String>>>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let sink_in = s.any_under.clone();
        let sink_in_with = s.any_with_under.clone();
        let sink_all = s.any_all.clone();
        let sink_all_with = s.any_all_with.clone();

        col().key("root").size(300.0, 200.0)
            .child(
                col().key("board").size(240.0, 140.0)
                    .child(el().key("slot-1").data(SlotId(1)).pin(Some(10.0), Some(10.0), None, None).size(80.0, 60.0).on_drop_files(|_: &mut S, _, _| {}))
                    .child(el().key("slot-2").data(SlotId(2)).pin(Some(110.0), Some(10.0), None, None).size(80.0, 60.0).on_drop_files(|_: &mut S, _, _| {}))
                    .child(
                        el().key("card")
                            .pin(Some(10.0), Some(10.0), None, None)
                            .offset(s.drag_offset[0], s.drag_offset[1])
                            .size(80.0, 60.0)
                            .on_drag(move |s: &mut S, d, tx| {
                                s.drag_offset = [d.dx, d.dy];
                                if d.phase == rune::Phase::Move {
                                    let [wx, wy] = d.window_point();
                                    tx.element_at_in("board", wx, wy, |s: &mut S, _, _| {
                                        s.log.push("single");
                                    });
                                    tx.elements_at_in("board", wx, wy, move |s: &mut S, stack, tx| {
                                        s.log.push("stack");
                                        s.typed_under = stack.iter().filter_map(|p| p.key().map(str::to_owned)).collect();
                                        s.typed_slots = stack.iter().filter_map(|p| p.data::<SlotId>().map(|id| id.0)).collect();
                                        // Nested query waits until the next frame.
                                        tx.elements_at(wx, wy, |s: &mut S, nested, _| {
                                            s.nested_seen = nested.len();
                                        });
                                    });
                                    let sink_in = sink_in.clone();
                                    tx.elements_at_in_any("board", wx, wy, move |stack, _| {
                                        *sink_in.borrow_mut() = stack.iter().filter_map(|p| p.key().map(str::to_owned)).collect();
                                    });
                                    let sink_in_with = sink_in_with.clone();
                                    tx.elements_at_in_with_any("board", wx, wy, rune::Pick::new().drop_targets(true), move |stack, _| {
                                        *sink_in_with.borrow_mut() = stack.iter().filter_map(|p| p.key().map(str::to_owned)).collect();
                                    });
                                    let sink_all = sink_all.clone();
                                    tx.elements_at_any(wx, wy, move |stack, _| {
                                        *sink_all.borrow_mut() = stack.iter().filter_map(|p| p.key().map(str::to_owned)).collect();
                                    });
                                    let sink_all_with = sink_all_with.clone();
                                    tx.elements_at_with_any(wx, wy, rune::Pick::new().drop_targets(true), move |stack, _| {
                                        *sink_all_with.borrow_mut() = stack.iter().filter_map(|p| p.key().map(str::to_owned)).collect();
                                    });
                                }
                            }),
                    ),
            )
            .child(el().key("hud").pin(Some(0.0), Some(0.0), None, None).size(300.0, 200.0))
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Drag card from slot-1 (50, 40) over slot-2 (150, 40):
    // Move once to place the card over slot-2, drain its deferred nested read, then move again
    // so the presented frame has card over slot-2 and no stale pending read exists.
    rt.pointer_down(50.0, 40.0);
    rt.frame(0.0);
    rt.pointer_move(150.0, 40.0);
    rt.frame(0.0);
    rt.frame(0.0);
    rt.state.log.clear();
    rt.state.nested_seen = 0;
    rt.pointer_move(152.0, 40.0);
    rt.frame(0.0);

    // Card is topmost inside board, slot-2 is directly beneath it, board is below that.
    assert_eq!(rt.state.typed_under, ["card", "slot-2", "board"]);
    assert_eq!(rt.state.typed_slots, [2]);
    assert_eq!(rt.state.log, ["single", "stack"], "FIFO order with element_at");
    assert_eq!(*rt.state.any_under.borrow(), ["card", "slot-2", "board"]);
    assert_eq!(*rt.state.any_with_under.borrow(), ["slot-2"]);
    assert_eq!(*rt.state.any_all.borrow(), ["hud", "card", "slot-2", "board", "root"]);
    assert_eq!(*rt.state.any_all_with.borrow(), ["slot-2"]);
    assert_eq!(rt.state.nested_seen, 0, "nested query waits until next frame");

    // Next frame drains the nested query.
    rt.frame(0.0);
    assert!(rt.state.nested_seen >= 5);

    // Also verify Tx::elements_at_with and Tx::elements_at_in_with with typed state.
    rt.pointer_up(152.0, 40.0);
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.elements_at_with(152.0, 40.0, rune::Pick::new().drop_targets(true), |s: &mut S, stack, _| {
            s.typed_under = stack.iter().filter_map(|p| p.key().map(str::to_owned)).collect();
        });
        tx.elements_at_in_with("board", 152.0, 40.0, rune::Pick::new().interactive(true), |s: &mut S, stack, _| {
            s.typed_slots = vec![stack.len() as u32];
        });
    });
    rt.frame(0.0);
    assert_eq!(rt.state.typed_under, ["slot-2"]);
    assert_eq!(rt.state.typed_slots, [1]);
}

