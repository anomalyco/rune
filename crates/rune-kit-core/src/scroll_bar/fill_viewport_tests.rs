use super::tests::{frames, rect};
use super::*;

#[test]
fn filled_timeline_remount_matches_root_solved_scroll_bar() {
    fn view(reference: &bool, cx: &mut rune::Cx<bool>) -> El {
        let _ = rune::memo::layout_with("timeline", |rect| (rect[2] / 8.0) as u32);
        if *reference {
            // A whole-rect subscription always requires the normal root solve.
            let _ = cx.layout("timeline");
        }
        let list = col().key("timeline").w_full().growth(rune::GrowthSpec::default()).virtual_rows(
            300,
            28.0,
            |_: &bool, i| format!("row-{i}").into(),
            |_: &bool, _| el().w_full().h(28.0),
        );
        let vp = col()
            .key("scroll")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(rune::ScrollSpec { stick_bottom: false })
            .child(list);
        let style = ScrollBarStyle::native(Color::BLACK, Color::WHITE).inside();
        let wrapped = if *reference { vp.scroll_bar_styled(style) } else { style.fill_viewport(vp) };
        col().size(400.0, 300.0).child(el().key("header").h(36.0)).child(wrapped)
    }

    let make = |reference| rune::Runtime::new(reference, view, (400.0, 300.0), rune::Env::new(true, 1.25));
    let geometry = |rt: &rune::Runtime<bool>| {
        rt.elements()
            .into_iter()
            .map(|e| (e.path, e.rect.map(f32::to_bits), e.target.map(f32::to_bits), e.visible.map(f32::to_bits)))
            .collect::<Vec<_>>()
    };
    let (mut candidate, mut reference) = (make(false), make(true));
    let dt = 1.0 / 120.0;
    candidate.frame(0.0);
    reference.frame(0.0);
    while candidate.frame(dt) | reference.frame(dt) {}
    assert_eq!(geometry(&candidate), geometry(&reference));
    for _ in 0..16 {
        for rt in [&mut candidate, &mut reference] {
            rt.wheel(190.0, 150.0, -110.0);
            rt.frame(dt);
        }
        assert_eq!(geometry(&candidate), geometry(&reference));
    }
    assert!(reference.stats.remounts > 0);
    assert_eq!(reference.stats.bounded_remounts, 0);
    // The baseline layout engine has no subtree solver and rejects both before inspecting reads.
    if reference.stats.remount_cross_boundary_reasons.layout_read > 0 {
        assert!(candidate.stats.bounded_remounts > 0, "{:?}", candidate.stats);
    } else {
        assert!(reference.stats.remount_blocked_sizing_or_epoch > 0);
    }
}

#[test]
fn filled_native_gutter_keeps_its_track_and_hit_area_inside_the_wrapper() {
    fn view(fill: &bool, _: &mut rune::Cx<bool>) -> El {
        let style = ScrollBarStyle::native(Color::BLACK, Color::WHITE).always_visible();
        let vp = col()
            .key("scroll")
            .w_full()
            .h(120.0)
            .scroll(rune::ScrollSpec { stick_bottom: false })
            .child(el().key("content").w_full().h(960.0));
        let area = if *fill { style.fill_viewport(vp) } else { vp.scroll_bar_styled(style) };
        col().size(400.0, 120.0).child(area.pr(8.0))
    }

    let sample = |fill| {
        let mut rt = rune::Runtime::new(fill, view, (400.0, 120.0), rune::Env::new(true, 1.0));
        rt.frame(0.0);
        frames(&mut rt, 3);
        let viewport = rect(&rt, "scroll");
        let track = rect(&rt, "scroll-bar");
        assert_eq!((viewport[2], track[0], track[2]), (392.0, 392.0, 8.0));
        let (x, y) = (396.0, 90.0);
        let hit = rt.element_at_with(x, y, rune::Pick::new().interactive(true)).unwrap();
        assert_eq!(hit.key(), Some("scroll-bar"));
        let before = rect(&rt, "content")[1];
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x, y);
        frames(&mut rt, 20);
        let after = rect(&rt, "content")[1];
        assert!(after < before, "pressing the gutter must scroll the viewport");
        (viewport, track, after)
    };
    assert_eq!(sample(true), sample(false));
}
