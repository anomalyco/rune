use std::rc::Rc;

use crate::{
    Color, Cx, El, Env, IntersectionSpec, Live, OverlayTarget, Runtime, ScrollSpec, Transition,
    col, el, row, text,
};
use crate::runtime::motion::props::P_HOVER;

#[test]
fn interaction_stamp_skips_static_animation_and_updates_on_move_or_unkeyed_hover_motion() {
    struct S {
        spinner_angle: Live<f32>,
        unkeyed_offset: Live<[f32; 2]>,
        slanted_offset: Live<[f32; 2]>,
        hovers: Vec<bool>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let btn = el()
            .key("btn")
            .absolute(10.0, 10.0)
            .size(80.0, 32.0)
            .fill(Color::WHITE)
            .hover(Color::BLACK)
            .press_scale(0.95)
            .on_hover_change(|st: &mut S, inside, _| st.hovers.push(inside))
            .on_press(|_: &mut S| {});
        // Unkeyed node with hover paint (no hit handler): moving it via live_offset must still
        // advance `hit_geom_gen` and trigger `update_interaction`.
        let unkeyed = el()
            .absolute(120.0, 10.0)
            .size(40.0, 32.0)
            .fill(Color::WHITE)
            .hover(Color::BLACK)
            .live_offset(&s.unkeyed_offset);
        // Unkeyed slanted hit target behind a narrow clip: sliding it can keep its clipped hit
        // rect identical while its slanted edges move across the pointer.
        let slanted_host = el()
            .absolute(10.0, 120.0)
            .size(20.0, 24.0)
            .clip_rounded(0.0)
            .child(
                el().absolute(-20.0, 0.0)
                    .size(80.0, 24.0)
                    .slant(0.35)
                    .live_offset(&s.slanted_offset)
                    .on_hover_change(|_: &mut S, _, _| {}),
            );
        let spinner = el()
            .absolute(10.0, 80.0)
            .size(20.0, 20.0)
            .fill(Color::WHITE)
            .live_rotation(&s.spinner_angle);
        col().size(240.0, 160.0).child(btn).child(unkeyed).child(slanted_host).child(spinner)
    }

    let state = S {
        spinner_angle: Live::new(0.0),
        unkeyed_offset: Live::new([0.0, 0.0]),
        slanted_offset: Live::new([0.0, 0.0]),
        hovers: Vec::new(),
    };
    let mut rt = Runtime::new(state, view, (240.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Warm `last_interaction`, then leave the window so steady pointer-away spinner frames run 0 passes.
    rt.pointer_move(30.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_leave();
    rt.frame(1.0 / 60.0);
    assert!(rt.core().pointer.last_interaction.is_some(), "last_interaction warmed before leave");
    let passes_away0 = rt.core().pointer.hover_hold().interaction_passes;
    rt.state.spinner_angle.set(0.5);
    rt.frame(1.0 / 60.0);
    rt.state.spinner_angle.set(1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().pointer.hover_hold().interaction_passes, passes_away0, "pointer away skips update_interaction");

    // Hover button and warm hover_snapshot (as polled apps do via transaction()).
    rt.state.hovers.clear();
    rt.pointer_move(30.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let snap = rt.core().hover_snapshot().expect("hovering btn");
    assert_eq!(snap.key.as_deref(), Some("btn"));
    assert_eq!(rt.state.hovers, vec![true]);

    // Pure spinner animation frame: build_gen advances, hit_geom_gen stays flat, 0 interaction passes.
    let build0 = rt.core().tree.build_gen;
    let geom0 = rt.core().tree.hit_geom_gen;
    let passes0 = rt.core().pointer.hover_hold().interaction_passes;
    rt.state.spinner_angle.set(2.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().tree.build_gen > build0, "paint ran");
    assert_eq!(rt.core().tree.hit_geom_gen, geom0, "spinner rotation kept hit_geom_gen");
    assert_eq!(rt.core().pointer.hover_hold().interaction_passes, passes0, "static animation skipped update_interaction");

    // Sliding a slanted hit target behind a narrow clip bumps hit_geom_gen even if clipped hit rect matches.
    let geom_before_slant = rt.core().tree.hit_geom_gen;
    rt.state.slanted_offset.set([6.0, 0.0]);
    rt.frame(1.0 / 60.0);
    assert_ne!(rt.core().tree.hit_geom_gen, geom_before_slant, "slanted hit target motion bumps hit_geom_gen");
    let _ = rt.core().hover_snapshot();

    // Same-leaf pointer move + non-geometry build skips update_interaction completely (0 passes).
    rt.pointer_move(35.0, 20.0);
    rt.state.spinner_angle.set(2.5);
    let passes_before_same = rt.core().pointer.hover_hold().interaction_passes;
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.core().pointer.hover_hold().interaction_passes - passes_before_same,
        0,
        "same-leaf pointer move on non-geometry frame skips update_interaction"
    );

    // Empty-space pointer move (raw-pos stamp) + non-geometry build runs update_interaction ONCE
    // (pre-build), not twice; settle at (105, 20), warm hover_snapshot, then slide unkeyed box on.
    rt.pointer_move(108.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(105.0, 20.0);
    rt.state.spinner_angle.set(3.0);
    let passes_before_move = rt.core().pointer.hover_hold().interaction_passes;
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.core().pointer.hover_hold().interaction_passes - passes_before_move,
        1,
        "pointer move on non-geometry frame runs update_interaction once, not twice"
    );
    let _ = rt.core().hover_snapshot();
    let geom_before_slide = rt.core().tree.hit_geom_gen;
    let unkeyed_id = rt.core().tree.nodes.iter().find(|n| n.key.is_none() && n.vis.tracks_hover_paint()).unwrap().id;
    assert_eq!(rt.core().scene.store().target(unkeyed_id, P_HOVER).unwrap_or(0.0), 0.0);

    rt.state.unkeyed_offset.set([-25.0, 0.0]);
    rt.frame(1.0 / 60.0);
    assert_ne!(rt.core().tree.hit_geom_gen, geom_before_slide, "unkeyed hover node motion bumps hit_geom_gen");
    assert_eq!(rt.core().scene.store().target(unkeyed_id, P_HOVER), Some(1.0), "unkeyed hover node lit immediately");

    // Window blur -> refocus clears `hover_paused` and marks `hover_dirty` so delayed hover re-arms.
    rt.pointer_move(30.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.window_focus(false);
    rt.frame(1.0 / 60.0);
    rt.window_focus(true);
    assert!(!rt.core().pointer.hover_paused);
    assert!(rt.core().pointer.hover_dirty, "refocus marks hover_dirty when clearing hover_paused");
}

#[test]
fn steady_text_rows_keep_hit_and_drag_gens_flat_and_bump_hit_gen_on_change() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false); // EG1-PR6 follow-up: still bumps hit_geom_gen on steady spatial frame; needs runner trace
    struct S {
        spinner_opacity: Live<f32>,
        body: String,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let bar = row()
            .key("bar")
            .size(280.0, 32.0)
            .window_drag();
        let target = el()
            .key("target")
            .size(120.0, 32.0)
            .fill(Color::WHITE)
            .on_press(|_: &mut S| {});
        let spinner = el()
            .key("spinner")
            .size(16.0, 16.0)
            .fill(Color::WHITE)
            .live_opacity(&s.spinner_opacity);
        let doc = col()
            .key("doc-scroll")
            .size(280.0, 100.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                text(s.body.as_str())
                    .key("doc")
                    .font(crate::TextStyle::new(12.0, 400.0).mono())
                    .w(260.0)
                    .wrap()
                    .by_line(),
            );
        col().size(280.0, 200.0).child(bar).child(target).child(spinner).child(doc)
    }

    // 220 plain ASCII lines (> LAZY_MIN) inside a 100 pt scroller keep off-screen lines deferred,
    // genuinely populating `paint.text_rows` across steady animation frames.
    let body = (0..220)
        .map(|i| format!("line {i:03} plain ascii content"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut rt = Runtime::new(
        S { spinner_opacity: Live::new(0.5), body },
        view,
        (280.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    // Let initial visible + margin fill settle while off-screen lines stay deferred.
    assert!((0..256).any(|_| {
        rt.frame(1.0 / 60.0); !rt.core().tree.text_fill_due(&rt.core().paint.text_rows)
    }));
    assert!(!rt.core().paint.text_rows.is_empty(), "lazy by_line block keeps paint.text_rows non-empty");

    rt.pointer_move(20.0, 48.0);
    rt.frame(1.0 / 60.0);
    let snap0 = rt.core().hover_snapshot().expect("hovering target");
    assert_eq!(snap0.key.as_deref(), Some("target"));
    let recomputes0 = rt.core().pointer.hover_cache.borrow().recomputes;
    let hit0 = rt.core().tree.hit_geom_gen;
    let drag0 = rt.core().tree.drag_hit_gen;
    let fill0 = rt.core().tree.text_fill_gen;

    // Non-geometry repaint with real non-empty steady `text_rows`: both gens stay flat and hover_snapshot hits cache.
    rt.state.spinner_opacity.set(0.85);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().paint.text_rows.is_empty(), "paint.text_rows stayed non-empty on steady frame");
    assert_eq!(rt.core().tree.hit_geom_gen, hit0, "steady text_rows must not bump hit_geom_gen");
    assert_eq!(rt.core().tree.drag_hit_gen, drag0, "steady text_rows must not bump drag_hit_gen");
    let snap1 = rt.core().hover_snapshot().expect("cached hover snapshot");
    assert_eq!(rt.core().pointer.hover_cache.borrow().recomputes, recomputes0, "hover_snapshot stayed cached");
    assert!(Rc::ptr_eq(&snap0, &snap1));

    // Scrolling deep into the unshaped waiting lines changes `text_rows` and runs a real lazy fill,
    // advancing `text_fill_gen` and `hit_geom_gen` while leaving titlebar `drag_hit_gen` steady.
    let doc_scroll_id = rt.core().tree.nodes.iter().find(|n| n.named("doc-scroll")).unwrap().id;
    rt.core_mut().scroll.scrolls.get_mut(&doc_scroll_id).unwrap().offset = 1200.0;
    rt.frame(1.0 / 60.0);
    assert!(rt.core().tree.text_fill_gen > fill0, "scrolling into deferred lines ran a real lazy fill");
    assert_ne!(rt.core().tree.hit_geom_gen, hit0, "changed text_rows / fill bumps hit_geom_gen");
    assert_eq!(rt.core().tree.drag_hit_gen, drag0, "doc scroll / lazy fill does not poison drag_hit_gen");
}

#[test]
fn node_lists_tracks_drawn_rect_observers_and_updates_in_o_k() {
    struct S {
        show_second: bool,
        offset: Live<[f32; 2]>,
        rect_a: Live<[f32; 4]>,
        rect_b: Live<[f32; 4]>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().size(240.0, 240.0);
        for i in 0..20 {
            root = root.child(el().key(format!("filler-{i}")).size(20.0, 4.0));
        }
        root = root.child(
            el().key("obs-a")
                .size(50.0, 20.0)
                .live_offset(&s.offset)
                .drawn_rect_into(&s.rect_a),
        );
        if s.show_second {
            root = root.child(
                el().key("obs-b")
                    .size(40.0, 20.0)
                    .transition(Transition::opacity())
                    .drawn_rect_into(&s.rect_b),
            );
        }
        root
    }

    let state = S {
        show_second: true,
        offset: Live::new([0.0, 0.0]),
        rect_a: Live::new([0.0; 4]),
        rect_b: Live::new([0.0; 4]),
    };
    let mut rt = Runtime::new(state, view, (240.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let lists = rt.core_mut().node_lists();
    let expected: Vec<usize> = rt.core().tree.nodes.iter().enumerate()
        .filter(|(_, n)| matches!(n.key.as_deref(), Some("obs-a" | "obs-b")))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(lists.drawn_rect, expected);
    let r0 = rt.state.rect_a.get();
    assert!((r0[2] - 50.0).abs() < 0.5 && (r0[3] - 20.0).abs() < 0.5);

    // Moving obs-a via live_offset updates rect_a via the O(K) drawn_rect list.
    rt.state.offset.set([15.0, 7.0]);
    rt.frame(1.0 / 60.0);
    let r1 = rt.state.rect_a.get();
    assert!((r1[0] - (r0[0] + 15.0)).abs() < 0.5 && (r1[1] - (r0[1] + 7.0)).abs() < 0.5);

    // Removing obs-b prunes it from drawn_rect once its exit settles.
    rt.update(|s, tx| {
        s.show_second = false;
        tx.instant();
    });
    rt.frame(0.0);
    let lists2 = rt.core_mut().node_lists();
    assert_eq!(lists2.drawn_rect.len(), 1);
    assert_eq!(rt.core().tree.nodes[lists2.drawn_rect[0]].key.as_deref(), Some("obs-a"));
}

#[test]
fn far_from_bottom_frame_walk_picks_nearest_ancestor_and_ignores_siblings() {
    const OVERLAY: OverlayTarget = OverlayTarget::new("far-overlay");

    #[derive(Default)]
    struct S {
        nested_far: Vec<bool>,
        missing_far: Vec<bool>,
        self_far: Vec<bool>,
        portal_far: Vec<bool>,
    }

    fn scroll_content() -> El {
        col().w_full().h(2000.0).child(text("content"))
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        // Outer "pane" (h=600) wraps inner "pane" (h=250) and sibling "pane2" (h=900).
        // Nearest ancestor "pane" gives threshold = max(100, 250) = 250.
        let nested = col()
            .key("pane")
            .size(100.0, 600.0)
            .child(el().key("pane2").size(100.0, 900.0))
            .child(
                col()
                    .key("pane")
                    .size(100.0, 250.0)
                    .child(
                        col()
                            .key("s-nested")
                            .size(100.0, 150.0)
                            .scroll(ScrollSpec { stick_bottom: true })
                            .on_far_from_bottom_under(100.0, "pane", |s: &mut S, far| s.nested_far.push(far))
                            .child(scroll_content()),
                    ),
            );
        // Missing frame key falls back to viewport height (h=150 -> threshold 150).
        let missing = col()
            .key("s-missing")
            .size(100.0, 150.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .on_far_from_bottom_under(100.0, "no-such-frame", |s: &mut S, far| s.missing_far.push(far))
            .child(scroll_content());
        // Self-keyed scroll starts ancestor search at parent(), falling back to its own local.h (150).
        let self_frame = col()
            .key("self-frame")
            .size(100.0, 150.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .on_far_from_bottom_under(100.0, "self-frame", |s: &mut S, far| s.self_far.push(far))
            .child(scroll_content());
        // Portaled scroller relocated into root OVERLAY whose logical owner sits inside
        // "portal-pane" (h=260): walk crosses portal boundary back to "portal-pane" (threshold 260).
        let portal_scroller = col()
            .key("s-portal")
            .size(100.0, 150.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .on_far_from_bottom_under(100.0, "portal-pane", |s: &mut S, far| s.portal_far.push(far))
            .child(scroll_content());
        let portal_pane = col()
            .key("portal-pane")
            .size(100.0, 260.0)
            .child(el().key("portal-host-owner").size(20.0, 20.0).portal(OVERLAY, portal_scroller));
        let host = el()
            .key("overlay-host")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .overlay_target(OVERLAY);
        row()
            .size(420.0, 600.0)
            .child(nested)
            .child(missing)
            .child(self_frame)
            .child(portal_pane)
            .child(host)
    }

    let mut rt = Runtime::new(S::default(), view, (420.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nested_far, vec![false]);
    assert_eq!(rt.state.missing_far, vec![false]);
    assert_eq!(rt.state.self_far, vec![false]);
    assert_eq!(rt.state.portal_far, vec![false]);

    // Scroll each viewport up by 200 pt from its bottom:
    // - s-nested: threshold 250 (inner "pane") -> still NOT far
    // - s-portal: threshold 260 (logical owner's "portal-pane") -> still NOT far
    // - s-missing / self-frame: threshold 150 -> FAR
    for key in ["s-nested", "s-missing", "self-frame", "s-portal"] {
        let id = rt.core().tree.nodes.iter().find(|n| n.named(key)).unwrap().id;
        let st = rt.core_mut().scroll.scrolls.get_mut(&id).unwrap();
        st.unpin();
        st.offset = (st.max - 200.0).max(0.0);
    }
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nested_far, vec![false], "200 pt is within inner pane height 250");
    assert_eq!(rt.state.portal_far, vec![false], "200 pt is within portaled logical pane height 260");
    assert_eq!(rt.state.missing_far, vec![false, true], "200 pt exceeds fallback viewport height 150");
    assert_eq!(rt.state.self_far, vec![false, true], "200 pt exceeds self viewport height 150");

    // Scroll s-nested and s-portal up by 300 pt (> 250 and > 260) -> both become far.
    for key in ["s-nested", "s-portal"] {
        let id = rt.core().tree.nodes.iter().find(|n| n.named(key)).unwrap().id;
        let st = rt.core_mut().scroll.scrolls.get_mut(&id).unwrap();
        st.offset = (st.max - 300.0).max(0.0);
    }
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nested_far, vec![false, true], "300 pt exceeds inner pane height 250");
    assert_eq!(rt.state.portal_far, vec![false, true], "300 pt exceeds portaled logical pane height 260");
}

#[test]
fn observer_reports_gate_static_frames_and_shared_hover_reuses_scratch() {
    struct S {
        spinner_opacity: Live<f32>,
        drawn_offset: Live<[f32; 2]>,
        vis_opacity: Live<f32>,
        shift_spring: bool,
        layouts: Vec<[f32; 4]>,
        screen_layouts: Vec<[f32; 4]>,
        drawns: Vec<[f32; 4]>,
        visibles: Vec<bool>,
        intersections: Vec<bool>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let spacer_h = if s.shift_spring { 40.0 } else { 0.0 };
        let scrolled = col()
            .key("scroller")
            .size(200.0, 100.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col().w_full().h(400.0)
                    .child(el().key("spacer").size(100.0, spacer_h))
                    .child(
                        el().key("laid")
                            .size(100.0, 20.0)
                            .on_layout(|st: &mut S, r| st.layouts.push(r))
                            .on_screen_layout(|st: &mut S, r| st.screen_layouts.push(r)),
                    )
                    .child(
                        el().key("drawn")
                            .size(100.0, 20.0)
                            .live_offset(&s.drawn_offset)
                            .on_drawn_layout(|st: &mut S, r| st.drawns.push(r)),
                    )
                    .child(
                        el().key("vis")
                            .size(100.0, 20.0)
                            .live_opacity(&s.vis_opacity)
                            .on_visible(|st: &mut S, on, _| st.visibles.push(on))
                            .on_intersection(IntersectionSpec::new(), |st: &mut S, e, _| {
                                st.intersections.push(e.is_intersecting);
                            }),
                    ),
            );
        let shared_a = el()
            .key("shared-a")
            .size(60.0, 24.0)
            .hover_group_shared("pair")
            .hover(Color::BLACK);
        let shared_b = el()
            .key("shared-b")
            .size(60.0, 24.0)
            .hover_group_shared("pair")
            .hover(Color::BLACK);
        let spinner = el()
            .key("spinner")
            .size(16.0, 16.0)
            .fill(Color::WHITE)
            .live_opacity(&s.spinner_opacity);
        col().size(240.0, 220.0).child(scrolled).child(shared_a).child(shared_b).child(spinner)
    }

    let state = S {
        spinner_opacity: Live::new(0.5),
        drawn_offset: Live::new([0.0, 0.0]),
        vis_opacity: Live::new(1.0),
        shift_spring: false,
        layouts: Vec::new(),
        screen_layouts: Vec::new(),
        drawns: Vec::new(),
        visibles: Vec::new(),
        intersections: Vec::new(),
    };
    let mut rt = Runtime::new(state, view, (240.0, 220.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.layouts.is_empty());
    assert!(!rt.state.screen_layouts.is_empty());
    assert!(!rt.state.drawns.is_empty());
    assert_eq!(rt.state.visibles, vec![true]);
    assert_eq!(rt.state.intersections, vec![true]);

    // Pure spinner animation frames skip all four observer HashMap rebuilds.
    let g0 = (
        rt.core().tree.report_gates.layout_passes,
        rt.core().tree.report_gates.screen_layout_passes,
        rt.core().tree.report_gates.drawn_passes,
        rt.core().tree.report_gates.visible_passes,
    );
    for op in [0.6, 0.7, 0.8] {
        rt.state.spinner_opacity.set(op);
        rt.frame(1.0 / 60.0);
    }
    let g1 = (
        rt.core().tree.report_gates.layout_passes,
        rt.core().tree.report_gates.screen_layout_passes,
        rt.core().tree.report_gates.drawn_passes,
        rt.core().tree.report_gates.visible_passes,
    );
    assert_eq!(g1, g0, "static animation frames must skip layout/screen/drawn/visible rebuilds");

    // Window origin change invalidates screen layout immediately.
    let screen_count0 = rt.state.screen_layouts.len();
    assert!(rt.core_mut().set_window_origin((120.0, 80.0)));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.screen_layouts.len() > screen_count0, "window origin move fires on_screen_layout");

    // Live offset on drawn observer invalidates report_drawn without a commit.
    let drawn_count0 = rt.state.drawns.len();
    let drawn_passes0 = rt.core().tree.report_gates.drawn_passes;
    rt.state.drawn_offset.set([12.0, 5.0]);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().tree.report_gates.drawn_passes > drawn_passes0);
    assert!(rt.state.drawns.len() > drawn_count0, "live_offset fires on_drawn_layout");

    // Live opacity to 0.0 invalidates report_visible without a commit.
    let vis_passes0 = rt.core().tree.report_gates.visible_passes;
    rt.state.vis_opacity.set(0.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().tree.report_gates.visible_passes > vis_passes0);
    assert_eq!(rt.state.visibles.last(), Some(&false), "live_opacity(0) fires on_visible(false)");
    assert_eq!(rt.state.intersections.last(), Some(&false), "live_opacity(0) fires on_intersection(false)");

    // Scroll change invalidates report_layout without a commit.
    let layout_count0 = rt.state.layouts.len();
    let layout_passes0 = rt.core().tree.report_gates.layout_passes;
    let scroller_id = rt.core().tree.nodes.iter().find(|n| n.named("scroller")).unwrap().id;
    rt.core_mut().scroll.scrolls.get_mut(&scroller_id).unwrap().offset = 30.0;
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().tree.report_gates.layout_passes > layout_passes0);
    assert!(rt.state.layouts.len() > layout_count0, "scroll offset change fires on_layout");

    // Springing layout waits while springing, then fires on_drawn_layout once settled.
    let drawn_before_spring = rt.state.drawns.len();
    rt.update(|s, _| s.shift_spring = true);
    rt.frame(1.0 / 60.0);
    for _ in 0..45 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.state.drawns.len() > drawn_before_spring, "on_drawn_layout fired once spring settled");

    // Shared hover reuses hover_hold.shared_hovered scratch and leaves it cleared (0 retained Rc<str>).
    let shared_a_y = rt.core().node_target(rt.core().tree.nodes.iter().position(|n| n.named("shared-a")).unwrap())[1] + 5.0;
    rt.pointer_move(20.0, shared_a_y);
    rt.frame(1.0 / 60.0);
    let cap0 = rt.core().pointer.hover_hold().shared_hovered.capacity();
    assert!(cap0 >= 1, "shared_hovered scratch allocated once");
    assert!(rt.core().pointer.hover_hold().shared_hovered.is_empty(), "shared_hovered cleared after pass");
    rt.pointer_move(25.0, shared_a_y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().pointer.hover_hold().shared_hovered.capacity(), cap0, "shared_hovered scratch capacity reused");
    assert!(rt.core().pointer.hover_hold().shared_hovered.is_empty(), "shared_hovered cleared after second pass");
}

#[test]
fn retained_splice_preserves_exterior_observer_gates_and_fires_for_interior_observers() {
    use crate::RetainedRegion;

    struct ObsState {
        clean_tick: u32,
        inner_h: f32,
        inner_visible: bool,
        clean_region: RetainedRegion,
        obs_region: RetainedRegion,
        ext_layouts: usize,
        ext_screen: usize,
        ext_drawn: usize,
        ext_vis: usize,
        int_layouts: Vec<f32>,
        int_drawn: Vec<f32>,
        int_vis: Vec<bool>,
    }

    fn view(s: &ObsState, _: &mut Cx<ObsState>) -> El {
        let clean_pane = s
            .clean_region
            .view("clean-pane", |s: &ObsState, _| {
                el().key("clean-inner")
                    .size(120.0, 24.0)
                    .child(text(format!("t={}", s.clean_tick)).color(Color::WHITE))
            })
            .size(140.0, 28.0);
        let obs_pane = s
            .obs_region
            .view("obs-pane", |s: &ObsState, _| {
                let mut box_el = el()
                    .key("int-box")
                    .size(100.0, s.inner_h)
                    .fill(Color::WHITE)
                    .on_layout(|st: &mut ObsState, r| st.int_layouts.push(r[3]))
                    .on_drawn_layout(|st: &mut ObsState, r| st.int_drawn.push(r[3]))
                    .on_visible(|st: &mut ObsState, v, _| st.int_vis.push(v));
                if !s.inner_visible {
                    box_el = box_el.opacity(0.0);
                }
                col().key("obs-wrap").w_full().h_full().child(box_el)
            })
            .size(140.0, 60.0);
        col()
            .key("root")
            .size(280.0, 220.0)
            .child(
                el().key("ext-obs")
                    .size(140.0, 24.0)
                    .fill(Color::WHITE)
                    .on_layout(|st: &mut ObsState, _| st.ext_layouts += 1)
                    .on_screen_layout(|st: &mut ObsState, _| st.ext_screen += 1)
                    .on_drawn_layout(|st: &mut ObsState, _| st.ext_drawn += 1)
                    .on_visible(|st: &mut ObsState, _, _| st.ext_vis += 1),
            )
            .child(clean_pane)
            .child(obs_pane)
    }

    let mut rt = Runtime::new(
        ObsState {
            clean_tick: 0,
            inner_h: 20.0,
            inner_visible: true,
            clean_region: RetainedRegion::new(),
            obs_region: RetainedRegion::new(),
            ext_layouts: 0,
            ext_screen: 0,
            ext_drawn: 0,
            ext_vis: 0,
            int_layouts: Vec::new(),
            int_drawn: Vec::new(),
            int_vis: Vec::new(),
        },
        view,
        (280.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let g0 = (
        rt.core().tree.report_gates.layout_passes,
        rt.core().tree.report_gates.screen_layout_passes,
        rt.core().tree.report_gates.drawn_passes,
        rt.core().tree.report_gates.visible_passes,
    );

    // 1. Splicing `clean_region` (zero observers inside) keeps all 4 observer gates warm.
    rt.update_retained(|s, tx| {
        s.clean_tick = 1;
        tx.instant();
        s.clean_region.invalidate();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.retained_stats().splices, 1);
    assert_eq!(rt.retained_stats().fallbacks, 0);
    let g1 = (
        rt.core().tree.report_gates.layout_passes,
        rt.core().tree.report_gates.screen_layout_passes,
        rt.core().tree.report_gates.drawn_passes,
        rt.core().tree.report_gates.visible_passes,
    );
    assert_eq!(g1, g0, "observer-free Retained splice must preserve all 4 observer gates");

    // 2. Splicing `obs_region` (with observers inside) invalidates gates and fires interior callbacks.
    rt.update_retained(|s, tx| {
        s.inner_h = 44.0;
        s.inner_visible = false;
        tx.instant();
        s.obs_region.invalidate();
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.retained_stats().splices, 2);
    assert_eq!(rt.state.int_layouts.last(), Some(&44.0));
    assert_eq!(rt.state.int_drawn.last(), Some(&44.0));
    assert_eq!(rt.state.int_vis.last(), Some(&false));
}

#[test]
fn incremental_observer_gates_scroll_isolation_animated_opacity_and_quiet_transitions() {
    struct GateState {
        anc_opacity: Live<f32>,
        shift_spring: bool,
        chrome_layouts: usize,
        chrome_drawns: usize,
        chrome_vis: Vec<bool>,
        b_layouts: Vec<[f32; 4]>,
        b_drawns: Vec<[f32; 4]>,
        b_vis: Vec<bool>,
        b_inter_plain: Vec<bool>,
        b_inter_clipped: Vec<bool>,
        anc_vis: Vec<bool>,
        anc_inter: Vec<bool>,
        spring_drawns: Vec<[f32; 4]>,
    }

    fn view(s: &GateState, _: &mut Cx<GateState>) -> El {
        let spacer_h = if s.shift_spring { 36.0 } else { 8.0 };
        let chrome = el()
            .key("chrome")
            .size(120.0, 20.0)
            .fill(Color::WHITE)
            .on_layout(|st: &mut GateState, _| st.chrome_layouts += 1)
            .on_drawn_layout(|st: &mut GateState, _| st.chrome_drawns += 1)
            .on_visible(|st: &mut GateState, on, _| st.chrome_vis.push(on));

        // Viewport A has zero observers inside it: scrolling it must skip LayoutGate in O(1).
        let scroll_a = col()
            .key("scroll_a")
            .size(120.0, 60.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().size(100.0, 240.0));

        // Viewport B encloses layout, drawn, visible, and custom-root intersection observers.
        let root_b = IntersectionSpec::new().root("scroll_b");
        let scroll_b = col()
            .key("scroll_b")
            .size(140.0, 60.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .w_full()
                    .h(300.0)
                    .child(
                        el().key("b_item")
                            .size(100.0, 20.0)
                            .fill(Color::WHITE)
                            .on_layout(|st: &mut GateState, r| st.b_layouts.push(r))
                            .on_drawn_layout(|st: &mut GateState, r| st.b_drawns.push(r))
                            .on_visible(|st: &mut GateState, on, _| st.b_vis.push(on))
                            .on_intersection(root_b.clone(), |st: &mut GateState, e, _| {
                                st.b_inter_plain.push(e.is_intersecting);
                            }),
                    )
                    .child(
                        el().key("b_mid_clip")
                            .size(100.0, 20.0)
                            .clip_soft(0.0)
                            .child(
                                el().key("b_clipped")
                                    .size(100.0, 20.0)
                                    .fill(Color::WHITE)
                                    .on_intersection(root_b, |st: &mut GateState, e, _| {
                                        st.b_inter_clipped.push(e.is_intersecting);
                                    }),
                            ),
                    ),
            );

        // Animated ancestor live_opacity must remain visible to VisibleGate on exact_tree frames.
        let anc_group = el()
            .key("anc_group")
            .size(120.0, 24.0)
            .live_opacity(&s.anc_opacity)
            .child(
                el().key("anc_child")
                    .size(80.0, 20.0)
                    .fill(Color::WHITE)
                    .on_visible(|st: &mut GateState, on, _| st.anc_vis.push(on))
                    .on_intersection(IntersectionSpec::new(), |st: &mut GateState, e, _| {
                        st.anc_inter.push(e.is_intersecting);
                    }),
            );

        let spring_box = col()
            .key("spring_wrap")
            .size(120.0, 80.0)
            .child(el().key("spring_spacer").size(80.0, spacer_h))
            .child(
                el().key("spring_obs")
                    .size(80.0, 20.0)
                    .fill(Color::WHITE)
                    .on_drawn_layout(|st: &mut GateState, r| st.spring_drawns.push(r)),
            );

        col()
            .key("root")
            .size(280.0, 320.0)
            .child(chrome)
            .child(scroll_a)
            .child(scroll_b)
            .child(anc_group)
            .child(spring_box)
    }

    let mut rt = Runtime::new(
        GateState {
            anc_opacity: Live::new(1.0),
            shift_spring: false,
            chrome_layouts: 0,
            chrome_drawns: 0,
            chrome_vis: Vec::new(),
            b_layouts: Vec::new(),
            b_drawns: Vec::new(),
            b_vis: Vec::new(),
            b_inter_plain: Vec::new(),
            b_inter_clipped: Vec::new(),
            anc_vis: Vec::new(),
            anc_inter: Vec::new(),
            spring_drawns: Vec::new(),
        },
        view,
        (280.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.chrome_layouts, 1);
    assert_eq!(rt.state.chrome_drawns, 1);
    assert_eq!(rt.state.chrome_vis, vec![true]);
    assert_eq!(rt.state.anc_vis, vec![true]);
    assert_eq!(rt.state.anc_inter, vec![true]);
    assert_eq!(rt.state.b_inter_plain, vec![true]);
    assert_eq!(rt.state.b_inter_clipped, vec![true]);

    let scroll_a_id = rt.core().tree.nodes.iter().find(|n| n.named("scroll_a")).unwrap().id;
    let scroll_b_id = rt.core().tree.nodes.iter().find(|n| n.named("scroll_b")).unwrap().id;

    // 1. Scrolling observer-free viewport A must NOT trigger a LayoutGate pass or chrome reports.
    let layout_passes0 = rt.core().tree.report_gates.layout_passes;
    rt.core_mut().scroll.scrolls.entry(scroll_a_id).or_default().offset = 40.0;
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.core().tree.report_gates.layout_passes, layout_passes0,
        "scrolling an observer-free viewport must skip LayoutGate completely"
    );
    assert_eq!(rt.state.chrome_layouts, 1);

    // 1b. Exact scroll comparison never drops FxHash-colliding offsets (e.g. (0, 0) -> (5.27943046846707, 3.55)).
    let b_layouts_collision0 = rt.state.b_layouts.len();
    {
        let st = rt.core_mut().scroll.scrolls.entry(scroll_b_id).or_default();
        st.offset = 5.27943046846707;
        st.x.offset = 3.55;
    }
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state.b_layouts.len() > b_layouts_collision0,
        "exact scroll-offset comparison must fire on_layout even on 64-bit hash collisions"
    );

    // 2. Scrolling viewport B updates B's observers in place while stationary chrome stays silent.
    let b_layouts0 = rt.state.b_layouts.len();
    let b_drawns0 = rt.state.b_drawns.len();
    rt.core_mut().scroll.scrolls.entry(scroll_b_id).or_default().offset = 100.0;
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.b_layouts.len() > b_layouts0, "scroll_b observer layout must fire");
    assert!(rt.state.b_drawns.len() > b_drawns0, "scroll_b observer drawn must fire");
    assert_eq!(rt.state.b_vis.last(), Some(&false), "b_item scrolled out of scroll_b");
    assert_eq!(rt.state.b_inter_plain.last(), Some(&false));
    assert_eq!(rt.state.b_inter_clipped.last(), Some(&false));
    assert_eq!(rt.state.chrome_layouts, 1, "stationary chrome layout must stay silent");
    assert_eq!(rt.state.chrome_drawns, 1, "stationary chrome drawn must stay silent");
    assert_eq!(rt.state.chrome_vis, vec![true], "stationary chrome visibility must stay silent");

    // 3. Animated ancestor live_opacity updates on exact_tree frames must fire on_visible / on_intersection.
    rt.state.anc_opacity.set(0.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.anc_vis.last(), Some(&false), "animated ancestor opacity 0 hides child");
    assert_eq!(rt.state.anc_inter.last(), Some(&false), "animated ancestor opacity 0 clears intersection");
    rt.state.anc_opacity.set(1.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.anc_vis.last(), Some(&true), "animated ancestor opacity 1 restores child");
    assert_eq!(rt.state.anc_inter.last(), Some(&true), "animated ancestor opacity 1 restores intersection");

    // 4. Quiet transition suppresses layout feedback while updating baselines, then reopening fires again.
    for _ in 0..4 {
        rt.core_mut()
            .commit
            .step_feedback(super::super::FeedbackEvent::Commit {
                feedback: true,
                other: false,
            });
    }
    assert!(!rt.core().layout_feedback_open(), "layout feedback should now be quiet");
    let b_layouts_quiet = rt.state.b_layouts.len();
    rt.core_mut().scroll.scrolls.get_mut(&scroll_b_id).unwrap().offset = 120.0;
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.b_layouts.len(), b_layouts_quiet,
        "quiet mode must suppress layout callback delivery while refreshing baseline"
    );
    rt.core_mut()
        .commit
        .step_feedback(super::super::FeedbackEvent::Reopened);
    rt.core_mut().scroll.scrolls.get_mut(&scroll_b_id).unwrap().offset = 140.0;
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state.b_layouts.len() > b_layouts_quiet,
        "reopening layout feedback must resume on_layout delivery"
    );

    // 5. Per-observer DrawnGate springing waits for spring_obs without disturbing stationary chrome.
    let spring_before = rt.state.spring_drawns.len();
    rt.update(|s, _| s.shift_spring = true);
    rt.frame(1.0 / 60.0);
    for _ in 0..45 {
        rt.frame(1.0 / 60.0);
    }
    assert!(
        rt.state.spring_drawns.len() > spring_before,
        "springing observer must fire once settled"
    );
    assert_eq!(rt.state.chrome_drawns, 1, "stationary chrome must not re-fire during sibling spring");
}
