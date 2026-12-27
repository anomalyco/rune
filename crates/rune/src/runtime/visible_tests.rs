use super::*;

#[derive(Default)]
struct Seen {
    log: Vec<bool>,
}

fn page(_: &Seen, _: &mut Cx<Seen>) -> El {
    crate::col().w_full()
        .child(crate::col().key("top").w_full().h(500.0))
        .child(crate::col().key("demo").w_full().h(100.0).on_visible(|s: &mut Seen, on, _| s.log.push(on)))
        .child(crate::col().key("bottom").w_full().h(600.0))
}

#[test]
fn an_element_hears_when_the_page_scrolls_it_on_screen_and_off() {
    let mut rt = Runtime::new(Seen::default(), page, (400.0, 200.0), Env::default());
    rt.page_mode();
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(rt.state.log.is_empty(), "off screen at first, and nothing to say");

    rt.set_page_scroll(330.0);
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(rt.state.log.is_empty(), "30 of its 100 points show: not yet");

    rt.set_page_scroll(360.0);
    rt.frame(0.0);
    rt.frame(0.0);
    assert_eq!(rt.state.log, [true], "60 points show");

    rt.set_page_scroll(450.0);
    rt.frame(0.0);
    rt.frame(0.0);
    assert_eq!(rt.state.log, [true], "still on screen: no second report");

    rt.set_page_scroll(800.0);
    rt.frame(0.0);
    rt.frame(0.0);
    assert_eq!(rt.state.log, [true, false]);
}

#[test]
fn half_of_it_or_half_the_window_counts() {
    let view = (400.0, 200.0);
    assert!(on_screen([0.0, 150.0, 400.0, 100.0], view));
    assert!(!on_screen([0.0, 151.0, 400.0, 100.0], view));
    assert!(on_screen([0.0, -400.0, 400.0, 1000.0], view), "taller than the window, covering it");
    assert!(on_screen([0.0, -400.0, 150.0, 1000.0], view), "taller than the window, narrower than half of it");
    assert!(!on_screen([0.0, 101.0, 150.0, 1000.0], view), "taller than the window, under half its height showing");
    assert!(on_screen([-400.0, 0.0, 1000.0, 80.0], view), "wider than the window, shorter than half of it");
    assert!(!on_screen([0.0, 200.0, 400.0, 100.0], view));
}

#[test]
fn on_screen_clipped_respects_ancestor_bounds_and_threshold() {
    let view = (400.0, 400.0);
    let scroller = [0.0, 0.0, 200.0, 120.0];

    assert!(!on_screen_clipped([0.0, 180.0, 200.0, 60.0], scroller, view), "clipped below scroller");
    assert!(!on_screen_clipped([0.0, 100.0, 200.0, 60.0], scroller, view), "20/60 visible (<50%)");
    assert!(on_screen_clipped([0.0, 90.0, 200.0, 60.0], scroller, view), "30/60 visible (50%)");
    assert!(on_screen_clipped([0.0, 60.0, 200.0, 60.0], scroller, view), "fully inside scroller");

    assert!(on_screen_clipped([0.0, -100.0, 200.0, 400.0], scroller, view), "taller than scroller, covering it");
    assert!(!on_screen_clipped([0.0, 70.0, 200.0, 400.0], scroller, view), "taller than scroller, 50/120 showing");
    assert!(on_screen_clipped([0.0, 60.0, 200.0, 400.0], scroller, view), "taller than scroller, 60/120 showing");

    // A 200x200 scroller peeking 20pt into the window bottom still requires 50pt of a 100pt child.
    let peeking = [0.0, 380.0, 200.0, 580.0];
    assert!(!on_screen_clipped([0.0, 380.0, 200.0, 100.0], peeking, view));
    let half_in = [0.0, 350.0, 200.0, 550.0];
    assert!(on_screen_clipped([0.0, 350.0, 200.0, 100.0], half_in, view));

    assert!(!on_screen_clipped([0.0, 0.0, 100.0, 60.0], [0.0, 0.0, 100.0, 0.0], view), "empty clip");
    assert!(!on_screen_clipped([0.0, 0.0, 100.0, 60.0], [50.0, 0.0, 10.0, 100.0], view), "inverted clip");
    assert!(!on_screen_clipped([0.0, 0.0, 0.0, 60.0], NO_CLIP, view), "zero-width rect");
}

#[test]
fn sub_viewport_scroller_clips_on_visible_and_tracks_scroll() {
    fn view(_: &Seen, _: &mut Cx<Seen>) -> El {
        crate::col()
            .size(400.0, 400.0)
            .child(
                crate::col()
                    .key("scroller")
                    .size(200.0, 120.0)
                    .scroll(crate::ScrollSpec { stick_bottom: false })
                    .child(crate::el().size(200.0, 180.0))
                    .child(
                        crate::el()
                            .key("target")
                            .size(200.0, 60.0)
                            .on_visible(|s: &mut Seen, on, _| s.log.push(on)),
                    )
                    .child(crate::el().size(200.0, 240.0)),
            )
    }

    for scale in [1.0_f32, 2.0] {
        let mut rt = Runtime::new(Seen::default(), view, (400.0, 400.0), Env::new(true, scale));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.log.is_empty(), "scale={scale}: clipped below 120pt scrollport inside 400pt window");

        // Scroll 80pt: child sits at y=100..160 (20/60pt visible < 50%).
        rt.update(|_, tx| tx.scroll_to_y("scroller", 80.0));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.log.is_empty(), "scale={scale}: 20 of 60pt visible is below 50%");

        // Scroll 90pt: child sits at y=90..150 (30/60pt visible == 50%).
        rt.update(|_, tx| tx.scroll_to_y("scroller", 90.0));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.log, [true], "scale={scale}: 30 of 60pt visible reports true");

        // Scroll 120pt: still fully inside scrollport, no duplicate report.
        rt.update(|_, tx| tx.scroll_to_y("scroller", 120.0));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.log, [true], "scale={scale}: remains visible without duplicate");

        // Scroll 250pt: child sits at y=-70..-10 (clipped above scrollport).
        rt.update(|_, tx| tx.scroll_to_y("scroller", 250.0));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.log, [true, false], "scale={scale}: scrolled past top reports false");

        // Scroll back into view.
        rt.update(|_, tx| tx.scroll_to_y("scroller", 120.0));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.log, [true, false, true], "scale={scale}: scrolled back in reports true");
    }
}

#[test]
fn ancestor_clip_container_hides_and_reveals_on_resize() {
    struct State {
        clip_h: f32,
        rounded: bool,
        log: Vec<bool>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let box_el = crate::el()
            .key("clipper")
            .size(200.0, s.clip_h)
            .child(
                crate::el()
                    .key("target")
                    .size(200.0, 60.0)
                    .absolute(0.0, 180.0)
                    .on_visible(|st: &mut State, on, _| st.log.push(on)),
            );
        let box_el = if s.rounded { box_el.clip_rounded(8.0) } else { box_el.clip_soft(0.0) };
        crate::col().size(400.0, 400.0).instant_changes().child(box_el)
    }

    for rounded in [false, true] {
        let mut rt = Runtime::new(
            State { clip_h: 120.0, rounded, log: Vec::new() },
            view,
            (400.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.log.is_empty(), "rounded={rounded}: clipped below ancestor bounds");

        // Grow clip to 200pt: only 20 of 60pt visible (<50%).
        rt.update(|st, _| st.clip_h = 200.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.log.is_empty(), "rounded={rounded}: 20/60pt still below 50%");

        // Grow clip to 240pt: full child revealed.
        rt.update(|st, _| st.clip_h = 240.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.log, [true], "rounded={rounded}: resizing back inside reports true");

        // Shrink clip back to 120pt: hidden again.
        rt.update(|st, _| st.clip_h = 120.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.log, [true, false], "rounded={rounded}: shrinking clip reports false");
    }
}

#[test]
fn zero_effective_opacity_suppresses_on_visible_until_positive() {
    struct State {
        ancestor_opacity: f32,
        self_opacity: f32,
        ancestor_layer_opacity: f32,
        live_ancestor: crate::Live<f32>,
        log: Vec<bool>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        crate::col()
            .size(300.0, 200.0)
            .instant_changes()
            .child(
                crate::col()
                    .key("outer")
                    .size(200.0, 100.0)
                    .opacity(s.ancestor_opacity)
                    .layer_opacity(s.ancestor_layer_opacity)
                    .child(
                        crate::col()
                            .key("live_wrap")
                            .size(200.0, 100.0)
                            .live_opacity(&s.live_ancestor)
                            .child(
                                crate::el()
                                    .key("target")
                                    .size(100.0, 40.0)
                                    .opacity(s.self_opacity)
                                    .on_visible(|st: &mut State, on, _| st.log.push(on)),
                            ),
                    ),
            )
    }

    let live = crate::Live::new(1.0_f32);
    let mut rt = Runtime::new(
        State {
            ancestor_opacity: 1.0,
            self_opacity: 0.0,
            ancestor_layer_opacity: 1.0,
            live_ancestor: live.clone(),
            log: Vec::new(),
        },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.log.is_empty(), "self opacity(0.0) starts not visible");

    // Self opacity > 0 -> visible.
    rt.update(|st, _| st.self_opacity = 0.5);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, [true]);

    // Ancestor opacity(0.0) -> hidden, then > 0 -> visible.
    rt.update(|st, _| st.ancestor_opacity = 0.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, [true, false]);

    rt.update(|st, _| st.ancestor_opacity = 0.25);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, [true, false, true]);

    // Ancestor live_opacity(0.0) -> hidden, then > 0 -> visible.
    live.set(0.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, [true, false, true, false]);

    live.set(0.1);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, [true, false, true, false, true]);

    // Ancestor layer_opacity(0.0) -> hidden, then > 0 -> visible.
    rt.update(|st, _| st.ancestor_layer_opacity = 0.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, [true, false, true, false, true, false]);

    rt.update(|st, _| st.ancestor_layer_opacity = 1.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, [true, false, true, false, true, false, true]);
}

#[test]
fn unclipped_opaque_element_reports_visible_unchanged() {
    struct State {
        y: f32,
        log: Vec<bool>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        crate::el()
            .size(300.0, 200.0)
            .instant_changes()
            .child(
                crate::el()
                    .key("card")
                    .size(100.0, 60.0)
                    .absolute(20.0, s.y)
                    .on_visible(|st: &mut State, on, _| st.log.push(on)),
            )
    }

    let mut rt = Runtime::new(State { y: 20.0, log: Vec::new() }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, [true]);

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, [true]);

    rt.update(|st, _| st.y = 260.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, [true, false]);

    rt.update(|st, _| st.y = 40.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, [true, false, true]);
}

#[test]
fn el_and_tx_sizes_remain_within_budget() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn intersection_spec_normalizes_thresholds_and_margins() {
    let def = crate::IntersectionSpec::default();
    assert_eq!((def.root, def.root_margin, def.thresholds), (None, [0.0; 4], vec![0.0]));

    let spec = crate::IntersectionSpec::new()
        .root("pane/scroller")
        .root_margin([10.0, f32::NAN, -0.0, f32::INFINITY])
        .thresholds(&[1.5, 0.5, f32::NAN, -0.25, 0.5, -0.0, f32::NEG_INFINITY, 0.25, 1.0]);
    assert_eq!(spec.root.as_deref(), Some("pane/scroller"));
    assert_eq!(spec.root_margin, [10.0, 0.0, 0.0, 0.0]);
    assert_eq!(spec.root_margin[2].to_bits(), 0.0_f32.to_bits());
    assert_eq!(spec.thresholds, vec![0.0, 0.25, 0.5, 1.0]);
    assert_eq!(spec.thresholds[0].to_bits(), 0.0_f32.to_bits());

    assert_eq!(crate::IntersectionSpec::new().thresholds(&[]).thresholds, vec![0.0]);
    assert_eq!(crate::IntersectionSpec::new().thresholds(&[f32::NAN, f32::INFINITY]).thresholds, vec![0.0]);
    assert_eq!(crate::IntersectionSpec::new().root_margin_all(24.0).root_margin, [24.0; 4]);
    assert_eq!(crate::IntersectionSpec::new().threshold(0.75).thresholds, vec![0.75]);
}

#[test]
fn compute_intersection_math_and_threshold_buckets() {
    let root = Some([100.0, 100.0, 200.0, 100.0]);

    let full = compute_intersection([120.0, 120.0, 80.0, 40.0], root, [0.0; 4], None, true);
    assert!((full.is_intersecting, full.intersection_ratio) == (true, 1.0));
    assert_eq!(full.intersection_rect, [120.0, 120.0, 80.0, 40.0]);
    assert_eq!(full.root_rect, [100.0, 100.0, 200.0, 100.0]);

    let q = compute_intersection([100.0, 175.0, 200.0, 100.0], root, [0.0; 4], None, true);
    assert_eq!((q.intersection_ratio, q.intersection_rect), (0.25, [100.0, 175.0, 200.0, 25.0]));
    assert_eq!(compute_intersection([100.0, 150.0, 200.0, 100.0], root, [0.0; 4], None, true).intersection_ratio, 0.5);
    assert_eq!(compute_intersection([100.0, 125.0, 200.0, 100.0], root, [0.0; 4], None, true).intersection_ratio, 0.75);

    // Edge-touching counts as non-intersecting.
    let touch = compute_intersection([100.0, 200.0, 200.0, 40.0], root, [0.0; 4], None, true);
    assert_eq!((touch.is_intersecting, touch.intersection_ratio, touch.intersection_rect), (false, 0.0, [0.0; 4]));

    // Asymmetric positive and negative margins [top, right, bottom, left].
    let expanded = compute_intersection([70.0, 90.0, 20.0, 20.0], root, [10.0, 20.0, 30.0, 40.0], None, true);
    assert_eq!((expanded.root_rect, expanded.is_intersecting, expanded.intersection_ratio), ([60.0, 90.0, 260.0, 140.0], true, 1.0));
    let inset = compute_intersection([140.0, 120.0, 150.0, 50.0], root, [-20.0, -10.0, -30.0, -40.0], None, true);
    assert_eq!((inset.root_rect, inset.is_intersecting, inset.intersection_ratio), ([140.0, 120.0, 150.0, 50.0], true, 1.0));

    // Collapsing negative margin, missing root, opacity == 0, zero-area sentinel, zero-sized root.
    let collapsed = compute_intersection([120.0, 120.0, 40.0, 40.0], root, [-60.0, 0.0, -60.0, 0.0], None, true);
    assert_eq!((collapsed.is_intersecting, collapsed.intersection_ratio, collapsed.root_rect), (false, 0.0, [0.0; 4]));
    let missing = compute_intersection([120.0, 120.0, 40.0, 40.0], None, [0.0; 4], None, true);
    assert_eq!((missing.is_intersecting, missing.root_rect), (false, [0.0; 4]));
    let hidden = compute_intersection([120.0, 120.0, 40.0, 40.0], root, [0.0; 4], None, false);
    assert_eq!((hidden.is_intersecting, hidden.intersection_ratio, hidden.intersection_rect, hidden.root_rect), (false, 0.0, [0.0; 4], [100.0, 100.0, 200.0, 100.0]));
    let v_sentinel = compute_intersection([120.0, 120.0, 0.0, 40.0], root, [0.0; 4], None, true);
    assert_eq!((v_sentinel.is_intersecting, v_sentinel.intersection_ratio, v_sentinel.intersection_rect), (true, 1.0, [120.0, 120.0, 0.0, 40.0]));
    assert!(!compute_intersection([120.0, 120.0, 40.0, 40.0], Some([0.0, 0.0, 200.0, 0.0]), [20.0; 4], None, true).is_intersecting);

    // Target taller than root reports true fraction of target area.
    assert_eq!(compute_intersection([100.0, 0.0, 200.0, 400.0], root, [0.0; 4], None, true).intersection_ratio, 0.25);

    let ts = [0.0, 0.25, 0.5, 0.75, 1.0];
    assert_eq!(threshold_bucket(false, 0.0, &ts), 0);
    assert_eq!(threshold_bucket(true, 0.0, &ts), 1);
    assert_eq!(threshold_bucket(true, 0.24, &ts), 1);
    assert_eq!(threshold_bucket(true, 0.25, &ts), 2);
    assert_eq!(threshold_bucket(true, 0.49, &ts), 2);
    assert_eq!(threshold_bucket(true, 0.5, &ts), 3);
    assert_eq!(threshold_bucket(true, 0.99, &ts), 4);
    assert_eq!(threshold_bucket(true, 1.0, &ts), 5);

    let mid = [0.25, 0.75];
    assert_eq!(threshold_bucket(false, 0.0, &mid), 0);
    assert_eq!(threshold_bucket(true, 0.24, &mid), 0);
    assert_eq!(threshold_bucket(true, 0.25, &mid), 1);
    assert_eq!(threshold_bucket(true, 0.74, &mid), 1);
    assert_eq!(threshold_bucket(true, 0.75, &mid), 2);
    assert_eq!(threshold_bucket(true, 1.0, &mid), 2);
}

#[test]
fn intersection_multiple_thresholds_fire_strictly_on_crossings() {
    #[derive(Default)]
    struct State {
        full_log: Vec<crate::IntersectionEntry>,
        mid_log: Vec<crate::IntersectionEntry>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        let full = crate::IntersectionSpec::new().root("scroller").thresholds(&[0.0, 0.25, 0.5, 0.75, 1.0]);
        let mid = crate::IntersectionSpec::new().root("scroller").thresholds(&[0.25, 0.75]);
        crate::col().size(400.0, 400.0).child(
            crate::col().key("scroller").size(200.0, 120.0).scroll(crate::ScrollSpec { stick_bottom: false })
                .child(crate::el().size(200.0, 120.0))
                .child(
                    crate::el().key("row").size(200.0, 100.0)
                        .on_intersection(full, |s: &mut State, e, _| s.full_log.push(e))
                        .child(crate::el().key("inner").size(200.0, 100.0)
                            .on_intersection(mid, |s: &mut State, e, _| s.mid_log.push(e))),
                )
                .child(crate::el().size(200.0, 300.0)),
        )
    }

    let step = |rt: &mut Runtime<State>, y: f32| {
        rt.update(|_, tx| tx.scroll_to_y("scroller", y));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
    };

    for scale in [1.0_f32, 2.0] {
        let mut rt = Runtime::new(State::default(), view, (400.0, 400.0), Env::new(true, scale));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.full_log.is_empty() && rt.state.mid_log.is_empty(), "scale={scale}: edge touch silent");

        step(&mut rt, 10.0); // 0.10: crosses 0.0 only
        assert_eq!((rt.state.full_log.len(), rt.state.mid_log.len()), (1, 0));
        assert!(rt.state.full_log[0].is_intersecting && (rt.state.full_log[0].intersection_ratio - 0.10).abs() < 1e-4);

        step(&mut rt, 20.0); // 0.20 + idle frame: no spam between thresholds
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.full_log.len(), 1, "scale={scale}: no fire between 0.0 and 0.25");

        step(&mut rt, 25.0); // 0.25: both fire
        assert_eq!((rt.state.full_log.len(), rt.state.mid_log.len()), (2, 1));
        assert!((rt.state.full_log[1].intersection_ratio - 0.25).abs() < 1e-4);
        assert!((rt.state.mid_log[0].intersection_ratio - 0.25).abs() < 1e-4);

        step(&mut rt, 49.0); // 0.49: neither fires
        assert_eq!((rt.state.full_log.len(), rt.state.mid_log.len()), (2, 1));

        step(&mut rt, 50.0); // 0.50: full only
        assert_eq!((rt.state.full_log.len(), rt.state.mid_log.len()), (3, 1));
        assert!((rt.state.full_log[2].intersection_ratio - 0.50).abs() < 1e-4);

        step(&mut rt, 74.0); // 0.74: neither fires
        assert_eq!((rt.state.full_log.len(), rt.state.mid_log.len()), (3, 1));

        step(&mut rt, 80.0); // 0.80: both cross 0.75
        assert_eq!((rt.state.full_log.len(), rt.state.mid_log.len()), (4, 2));
        assert!((rt.state.full_log[3].intersection_ratio - 0.80).abs() < 1e-4);
        assert!((rt.state.mid_log[1].intersection_ratio - 0.80).abs() < 1e-4);

        step(&mut rt, 100.0); // 1.00: full only
        assert_eq!((rt.state.full_log.len(), rt.state.mid_log.len()), (5, 2));
        assert_eq!(rt.state.full_log[4].intersection_ratio, 1.0);

        step(&mut rt, 110.0); // still 1.00: no duplicate
        assert_eq!(rt.state.full_log.len(), 5, "scale={scale}: staying at 1.0 must not re-fire");

        step(&mut rt, 130.0); // 0.90: drops below 1.00
        assert_eq!((rt.state.full_log.len(), rt.state.mid_log.len()), (6, 2));
        assert!((rt.state.full_log[5].intersection_ratio - 0.90).abs() < 1e-4);

        step(&mut rt, 180.0); // 0.40: crosses 0.75 and 0.50 in one step -> single report each
        assert_eq!((rt.state.full_log.len(), rt.state.mid_log.len()), (7, 3));
        assert!((rt.state.full_log[6].intersection_ratio - 0.40).abs() < 1e-4);
        assert!((rt.state.mid_log[2].intersection_ratio - 0.40).abs() < 1e-4);

        step(&mut rt, 200.0); // 0.20: drops below 0.25
        assert_eq!((rt.state.full_log.len(), rt.state.mid_log.len()), (8, 4));
        assert!((rt.state.full_log[7].intersection_ratio - 0.20).abs() < 1e-4);
        assert!((rt.state.mid_log[3].intersection_ratio - 0.20).abs() < 1e-4);

        step(&mut rt, 220.0); // 0.0: full fires leave, mid already in bucket 0 stays silent
        assert_eq!((rt.state.full_log.len(), rt.state.mid_log.len()), (9, 4));
        assert_eq!(
            (rt.state.full_log[8].is_intersecting, rt.state.full_log[8].intersection_ratio, rt.state.full_log[8].intersection_rect),
            (false, 0.0, [0.0; 4]),
        );
    }
}

#[test]
fn intersection_custom_scroll_root_key_path_and_intermediate_clip() {
    #[derive(Default)]
    struct State {
        own_root: Vec<crate::IntersectionEntry>,
        wrong_root: Vec<crate::IntersectionEntry>,
        window_root: Vec<crate::IntersectionEntry>,
        mid_visible: Vec<crate::IntersectionEntry>,
        mid_clipped: Vec<crate::IntersectionEntry>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        let prefetch = crate::IntersectionSpec::new().root("feed/scroller").root_margin([0.0, 0.0, 120.0, 0.0]);
        crate::col().size(400.0, 400.0)
            // Outer clip is 100pt tall, clipping `left/scroller` (200pt tall); unkeyed wrapper tests key-path lookup.
            .child(
                crate::el().key("left").size(200.0, 100.0).clip_soft(0.0).child(
                    crate::el().size(200.0, 200.0).absolute(0.0, 0.0).child(
                        crate::col().key("scroller").size(200.0, 200.0).scroll(crate::ScrollSpec { stick_bottom: false })
                            .child(crate::el().size(200.0, 120.0))
                            .child(
                                crate::el().key("card").size(200.0, 40.0)
                                    .on_intersection(crate::IntersectionSpec::new().root("left/scroller"), |s: &mut State, e, _| s.own_root.push(e))
                                    .child(crate::el().size(200.0, 40.0).absolute(0.0, 0.0)
                                        .on_intersection(crate::IntersectionSpec::new().root("right/scroller"), |s: &mut State, e, _| s.wrong_root.push(e)))
                                    .child(crate::el().size(200.0, 40.0).absolute(0.0, 0.0)
                                        .on_intersection(crate::IntersectionSpec::new(), |s: &mut State, e, _| s.window_root.push(e))),
                            ),
                    ),
                ),
            )
            // Sibling pane reusing the inner key "scroller".
            .child(crate::el().key("right").size(200.0, 100.0).child(
                crate::col().key("scroller").size(200.0, 100.0).scroll(crate::ScrollSpec { stick_bottom: false }),
            ))
            // Intermediate clip strictly between custom root and targets inside a prefetch margin.
            .child(crate::el().key("feed").size(200.0, 100.0).child(
                crate::col().key("scroller").size(200.0, 100.0).scroll(crate::ScrollSpec { stick_bottom: false })
                    .child(crate::el().size(200.0, 120.0))
                    .child(
                        crate::el().key("mid_clip").size(200.0, 40.0).clip_soft(0.0)
                            .child(crate::el().key("inside_mid").size(200.0, 40.0).absolute(0.0, 0.0)
                                .on_intersection(prefetch.clone(), |s: &mut State, e, _| s.mid_visible.push(e)))
                            .child(crate::el().key("below_mid").size(200.0, 40.0).absolute(0.0, 60.0)
                                .on_intersection(prefetch, |s: &mut State, e, _| s.mid_clipped.push(e))),
                    ),
            ))
    }

    let mut rt = Runtime::new(State::default(), view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.own_root.len(), 1, "visible inside its own custom scroll root");
    assert_eq!((rt.state.own_root[0].is_intersecting, rt.state.own_root[0].intersection_ratio, rt.state.own_root[0].root_rect), (true, 1.0, [0.0, 0.0, 200.0, 200.0]));
    assert!(rt.state.wrong_root.is_empty(), "sibling key path is not an ancestor root");
    assert!(rt.state.window_root.is_empty(), "window observer is clipped by 100pt outer clip");
    assert_eq!(rt.state.mid_visible.len(), 1, "unclipped inside intermediate clipper in prefetch band");
    assert_eq!(rt.state.mid_visible[0].intersection_ratio, 1.0);
    assert!(rt.state.mid_clipped.is_empty(), "clipped by intermediate clipper despite root_margin");
}

#[test]
fn intersection_positive_and_negative_root_margin() {
    #[derive(Default)]
    struct State {
        prefetch: Vec<crate::IntersectionEntry>,
        inset: Vec<crate::IntersectionEntry>,
        page_prefetch: Vec<crate::IntersectionEntry>,
    }

    fn scroll_view(_: &State, _: &mut Cx<State>) -> El {
        let pre = crate::IntersectionSpec::new().root("pre").root_margin([0.0, 0.0, 100.0, 0.0]).thresholds(&[0.0, 1.0]);
        let ins = crate::IntersectionSpec::new().root("ins").root_margin([-50.0, 0.0, -50.0, 0.0]).thresholds(&[0.0, 0.5, 1.0]);
        crate::row().size(400.0, 240.0)
            .child(
                crate::col().key("pre").size(200.0, 120.0).scroll(crate::ScrollSpec { stick_bottom: false })
                    .child(crate::el().size(200.0, 260.0))
                    .child(crate::el().key("sentinel").size(200.0, 20.0).on_intersection(pre, |s: &mut State, e, _| s.prefetch.push(e)))
                    .child(crate::el().size(200.0, 200.0)),
            )
            .child(
                crate::col().key("ins").size(200.0, 200.0).scroll(crate::ScrollSpec { stick_bottom: false })
                    .child(crate::el().size(200.0, 160.0))
                    .child(crate::el().key("card").size(200.0, 40.0).on_intersection(ins, |s: &mut State, e, _| s.inset.push(e)))
                    .child(crate::el().size(200.0, 400.0)),
            )
    }

    let mut rt = Runtime::new(State::default(), scroll_view, (400.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.prefetch.is_empty() && rt.state.inset.is_empty());

    // Positive prefetch margin fires while sentinel is still clipped below 120pt scrollport.
    rt.update(|_, tx| tx.scroll_to_y("pre", 50.0));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.prefetch.len(), 1);
    assert!(rt.state.prefetch[0].is_intersecting && (rt.state.prefetch[0].intersection_ratio - 0.5).abs() < 1e-4);
    assert_eq!((rt.state.prefetch[0].intersection_rect, rt.state.prefetch[0].root_rect), ([0.0, 210.0, 200.0, 10.0], [0.0, 0.0, 200.0, 220.0]));

    rt.update(|_, tx| tx.scroll_to_y("pre", 70.0));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.prefetch.len(), rt.state.prefetch[1].intersection_ratio), (2, 1.0));

    // Negative inset margin shrinks root to y=50..150.
    rt.update(|_, tx| tx.scroll_to_y("ins", 30.0));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.inset.len(), rt.state.inset[0].root_rect), (1, [200.0, 50.0, 200.0, 100.0]));
    assert!((rt.state.inset[0].intersection_ratio - 0.5).abs() < 1e-4);

    rt.update(|_, tx| tx.scroll_to_y("ins", 80.0));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.inset.len(), rt.state.inset[1].intersection_ratio), (2, 1.0));

    rt.update(|_, tx| tx.scroll_to_y("ins", 150.0));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.inset.len(), rt.state.inset[2].is_intersecting, rt.state.inset[2].intersection_ratio), (3, false, 0.0));

    // Positive prefetch margin against window viewport in web page_mode.
    fn page_view(_: &State, _: &mut Cx<State>) -> El {
        let spec = crate::IntersectionSpec::new().root_margin([0.0, 0.0, 100.0, 0.0]);
        crate::col().w_full()
            .child(crate::col().key("top").w_full().h(500.0))
            .child(crate::col().key("sentinel").w_full().h(20.0).on_intersection(spec, |s: &mut State, e, _| s.page_prefetch.push(e)))
            .child(crate::col().key("bot").w_full().h(600.0))
    }
    let mut prt = Runtime::new(State::default(), page_view, (400.0, 200.0), Env::default());
    prt.page_mode();
    prt.frame(0.0);
    prt.frame(0.0);
    assert!(prt.state.page_prefetch.is_empty());
    prt.set_page_scroll(180.0);
    prt.frame(0.0);
    prt.frame(0.0);
    assert!(prt.state.page_prefetch.is_empty(), "y=320..340 still past 200+100");
    prt.set_page_scroll(210.0);
    prt.frame(0.0);
    prt.frame(0.0);
    assert_eq!(prt.state.page_prefetch.len(), 1);
    assert!(prt.state.page_prefetch[0].is_intersecting && (prt.state.page_prefetch[0].intersection_ratio - 0.5).abs() < 1e-4);
}

#[test]
fn intersection_zero_effective_opacity_reports_zero_ratio() {
    struct State {
        ancestor_opacity: f32,
        self_opacity: f32,
        ancestor_layer_opacity: f32,
        live_ancestor: crate::Live<f32>,
        log: Vec<(bool, f32)>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let spec = crate::IntersectionSpec::new().thresholds(&[0.0, 1.0]);
        crate::col().size(300.0, 200.0).instant_changes().child(
            crate::col().key("outer").size(200.0, 100.0).opacity(s.ancestor_opacity).layer_opacity(s.ancestor_layer_opacity).child(
                crate::col().key("live_wrap").size(200.0, 100.0).live_opacity(&s.live_ancestor).child(
                    crate::el().key("target").size(100.0, 40.0).opacity(s.self_opacity)
                        .on_intersection(spec, |st: &mut State, e, _| st.log.push((e.is_intersecting, e.intersection_ratio))),
                ),
            ),
        )
    }

    let live = crate::Live::new(1.0_f32);
    let mut rt = Runtime::new(
        State { ancestor_opacity: 1.0, self_opacity: 0.0, ancestor_layer_opacity: 1.0, live_ancestor: live.clone(), log: Vec::new() },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    let tick = |rt: &mut Runtime<State>| { rt.frame(1.0 / 60.0); rt.frame(1.0 / 60.0); };
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.log.is_empty());

    rt.update(|st, _| st.self_opacity = 0.5); tick(&mut rt);
    rt.update(|st, _| st.ancestor_opacity = 0.0); tick(&mut rt);
    rt.update(|st, _| st.ancestor_opacity = 1.0); tick(&mut rt);
    live.set(0.0); tick(&mut rt);
    live.set(0.2); tick(&mut rt);
    rt.update(|st, _| st.ancestor_layer_opacity = 0.0); tick(&mut rt);
    assert_eq!(rt.state.log, [(true, 1.0), (false, 0.0), (true, 1.0), (false, 0.0), (true, 1.0), (false, 0.0)]);
}

#[test]
fn intersection_coexists_with_on_visible_and_supports_live_only_and_remount() {
    struct State { show: bool, y: f32, vis_log: Vec<bool>, int_log: Vec<f32>, live_ratio: crate::Live<f32> }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let lr = s.live_ratio.clone();
        let mut root = crate::el().size(200.0, 100.0).instant_changes();
        if s.show {
            root = root
                .child(
                    crate::el().key("both").size(100.0, 40.0).absolute(0.0, s.y)
                        .on_visible(|st: &mut State, on, _| st.vis_log.push(on))
                        .on_intersection(
                            crate::IntersectionSpec::new().thresholds(&[0.0, 0.25, 1.0]),
                            |st: &mut State, e, _| st.int_log.push(e.intersection_ratio),
                        ),
                )
                .child(
                    crate::el().key("live_only_target").size(100.0, 40.0).absolute(100.0, 10.0)
                        .on_intersection_any(crate::IntersectionSpec::new().threshold(0.5), move |e, tx| {
                            lr.set(e.intersection_ratio);
                            tx.live_only();
                        }),
                );
        }
        root
    }

    let live_ratio = crate::Live::new(-1.0_f32);
    let mut rt = Runtime::new(
        State { show: true, y: 90.0, vis_log: Vec::new(), int_log: Vec::new(), live_ratio: live_ratio.clone() },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.vis_log.is_empty());
    assert_eq!((rt.state.int_log.as_slice(), live_ratio.get()), (&[0.25][..], 1.0));

    rt.update(|st, _| st.y = 60.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.vis_log.as_slice(), rt.state.int_log.as_slice()), (&[true][..], &[0.25, 1.0][..]));

    rt.update(|st, _| st.show = false);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    rt.update(|st, _| st.show = true);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.vis_log.as_slice(), rt.state.int_log.as_slice()), (&[true, false, true][..], &[0.25, 1.0, 1.0][..]));
}

#[test]
fn on_intersection_any_live_only_skips_view_rebuild() {
    struct State { ratio: crate::Live<f32>, builds: std::cell::Cell<usize> }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.builds.set(s.builds.get() + 1);
        let r = s.ratio.clone();
        crate::el().size(200.0, 100.0).child(
            crate::el().key("card").size(100.0, 40.0).on_intersection_any(
                crate::IntersectionSpec::new().threshold(0.5),
                move |e, tx| { r.set(e.intersection_ratio); tx.live_only(); },
            ),
        )
    }

    let ratio = crate::Live::new(0.0_f32);
    let mut rt = Runtime::new(State { ratio: ratio.clone(), builds: std::cell::Cell::new(0) }, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let after_first = rt.state.builds.get();
    rt.frame(1.0 / 60.0);
    assert_eq!(ratio.get(), 1.0);
    assert_eq!(rt.state.builds.get(), after_first, "live_only intersection must not rebuild view");
}

#[test]
fn compute_intersection_zero_area_sentinels_and_invalid_inputs() {
    let root = Some([100.0, 100.0, 200.0, 100.0]); // x: 100..300, y: 100..200

    // Horizontal line sentinel (h == 0): inside, top/bottom edges, partial X overlap.
    let h_in = compute_intersection([100.0, 150.0, 200.0, 0.0], root, [0.0; 4], None, true);
    assert_eq!((h_in.is_intersecting, h_in.intersection_ratio, h_in.intersection_rect), (true, 1.0, [100.0, 150.0, 200.0, 0.0]));
    let h_top = compute_intersection([100.0, 100.0, 200.0, 0.0], root, [0.0; 4], None, true);
    assert_eq!((h_top.is_intersecting, h_top.intersection_ratio, h_top.intersection_rect), (true, 1.0, [100.0, 100.0, 200.0, 0.0]));
    let h_bot = compute_intersection([100.0, 200.0, 200.0, 0.0], root, [0.0; 4], None, true);
    assert_eq!((h_bot.is_intersecting, h_bot.intersection_ratio, h_bot.intersection_rect), (true, 1.0, [100.0, 200.0, 200.0, 0.0]));
    let h_part = compute_intersection([50.0, 150.0, 100.0, 0.0], root, [0.0; 4], None, true);
    assert_eq!((h_part.is_intersecting, h_part.intersection_ratio, h_part.intersection_rect), (true, 1.0, [100.0, 150.0, 50.0, 0.0]));
    // Outside vertically or edge-touching on its positive X extent -> non-intersecting.
    assert!(!compute_intersection([100.0, 99.0, 200.0, 0.0], root, [0.0; 4], None, true).is_intersecting);
    assert!(!compute_intersection([100.0, 201.0, 200.0, 0.0], root, [0.0; 4], None, true).is_intersecting);
    assert!(!compute_intersection([0.0, 150.0, 100.0, 0.0], root, [0.0; 4], None, true).is_intersecting);

    // Vertical line sentinel (w == 0): left/right edges inside, outside horizontally, edge-touching on positive Y.
    let v_edge = compute_intersection([300.0, 120.0, 0.0, 40.0], root, [0.0; 4], None, true);
    assert_eq!((v_edge.is_intersecting, v_edge.intersection_ratio, v_edge.intersection_rect), (true, 1.0, [300.0, 120.0, 0.0, 40.0]));
    assert!(!compute_intersection([99.0, 120.0, 0.0, 40.0], root, [0.0; 4], None, true).is_intersecting);
    assert!(!compute_intersection([301.0, 120.0, 0.0, 40.0], root, [0.0; 4], None, true).is_intersecting);
    assert!(!compute_intersection([120.0, 200.0, 0.0, 40.0], root, [0.0; 4], None, true).is_intersecting);

    // 0x0 point sentinel: inside, on corner, outside.
    let pt = compute_intersection([150.0, 150.0, 0.0, 0.0], root, [0.0; 4], None, true);
    assert_eq!((pt.is_intersecting, pt.intersection_ratio, pt.intersection_rect), (true, 1.0, [150.0, 150.0, 0.0, 0.0]));
    let pt_corner = compute_intersection([100.0, 200.0, 0.0, 0.0], root, [0.0; 4], None, true);
    assert_eq!((pt_corner.is_intersecting, pt_corner.intersection_ratio, pt_corner.intersection_rect), (true, 1.0, [100.0, 200.0, 0.0, 0.0]));
    assert!(!compute_intersection([301.0, 150.0, 0.0, 0.0], root, [0.0; 4], None, true).is_intersecting);

    // Clipping, collapsed clip, opacity == 0, zero-sized root, negative/NaN/infinite targets stay rejected.
    assert!(!compute_intersection([100.0, 150.0, 200.0, 0.0], root, [0.0; 4], Some([100.0, 100.0, 300.0, 140.0]), true).is_intersecting);
    assert!(!compute_intersection([100.0, 150.0, 200.0, 0.0], root, [0.0; 4], Some([100.0, 150.0, 300.0, 150.0]), true).is_intersecting);
    assert!(!compute_intersection([100.0, 150.0, 200.0, 0.0], root, [0.0; 4], Some([f32::NAN, 100.0, 300.0, 200.0]), true).is_intersecting);
    assert!(!compute_intersection([100.0, 150.0, 200.0, 0.0], root, [0.0; 4], None, false).is_intersecting);
    assert!(!compute_intersection([150.0, 150.0, 0.0, 0.0], Some([100.0, 100.0, 200.0, 0.0]), [0.0; 4], None, true).is_intersecting);
    for bad in [
        [120.0, 120.0, -1.0, 40.0],
        [120.0, 120.0, 40.0, -0.5],
        [120.0, 120.0, f32::NAN, 40.0],
        [120.0, 120.0, 40.0, f32::NAN],
        [f32::NAN, 120.0, 0.0, 0.0],
        [120.0, f32::INFINITY, 0.0, 0.0],
        [120.0, 120.0, f32::INFINITY, 0.0],
        [120.0, 120.0, 0.0, f32::NEG_INFINITY],
    ] {
        let out = compute_intersection(bad, root, [0.0; 4], None, true);
        assert_eq!((out.is_intersecting, out.intersection_ratio), (false, 0.0), "bad target {bad:?}");
    }
}

#[test]
fn intersection_zero_area_sentinels_scroll_clip_and_hidden() {
    #[derive(Default)]
    struct State {
        opacity: f32,
        show_anchor: bool,
        end_log: Vec<crate::IntersectionEntry>,
        pt_log: Vec<crate::IntersectionEntry>,
        vert_log: Vec<crate::IntersectionEntry>,
        clipped_log: Vec<crate::IntersectionEntry>,
        hidden_log: Vec<(bool, f32)>,
        anchored_log: Vec<(bool, f32)>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let v_spec = crate::IntersectionSpec::new().root("v_scroll");
        let h_spec = crate::IntersectionSpec::new().root("h_scroll");
        let mut root = crate::col().size(400.0, 400.0).instant_changes()
            // Infinite-scroll bottom h(0) sentinel + 0x0 point sentinel at the end of v_scroll.
            .child(
                crate::col().key("v_scroll").size(200.0, 120.0).scroll(crate::ScrollSpec { stick_bottom: false })
                    .child(crate::el().size(200.0, 200.0))
                    .child(crate::el().key("end_sentinel").w_full().h(0.0)
                        .on_intersection(v_spec.clone(), |st: &mut State, e, _| st.end_log.push(e)))
                    .child(crate::el().key("pt_sentinel").size(0.0, 0.0)
                        .on_intersection(v_spec, |st: &mut State, e, _| st.pt_log.push(e))),
            )
            // Horizontal scroller with vertical w(0).h_full() sentinel.
            .child(
                crate::row().key("h_scroll").size(200.0, 120.0).scroll_x()
                    .child(crate::el().size(240.0, 120.0))
                    .child(crate::el().key("vert_sentinel").w(0.0).h_full()
                        .on_intersection(h_spec, |st: &mut State, e, _| st.vert_log.push(e)))
                    .child(crate::el().size(240.0, 120.0)),
            )
            // Zero-area sentinel clipped outside an ancestor clipper stays silent.
            .child(
                crate::el().key("clipper").size(200.0, 40.0).clip_soft(0.0).child(
                    crate::el().key("outside_clip").w_full().h(0.0).absolute(0.0, 80.0)
                        .on_intersection(crate::IntersectionSpec::new(), |st: &mut State, e, _| st.clipped_log.push(e)),
                ),
            )
            // Zero-area sentinel gated by effective opacity.
            .child(
                crate::el().key("hidden_sentinel").w_full().h(0.0).opacity(s.opacity)
                    .on_intersection(crate::IntersectionSpec::new(), |st: &mut State, e, _| {
                        st.hidden_log.push((e.is_intersecting, e.intersection_ratio));
                    }),
            );
        if s.show_anchor {
            root = root.child(crate::el().key("anchor_target").size(60.0, 20.0));
        }
        root.child(
            crate::el().key("anchored_sentinel").size(0.0, 0.0).above("anchor_target", 4.0)
                .on_intersection(crate::IntersectionSpec::new(), |st: &mut State, e, _| {
                    st.anchored_log.push((e.is_intersecting, e.intersection_ratio));
                }),
        )
    }

    let mut rt = Runtime::new(State { show_anchor: true, ..State::default() }, view, (400.0, 400.0), Env::new(true, 1.0));
    let tick = |rt: &mut Runtime<State>| { rt.frame(1.0 / 60.0); rt.frame(1.0 / 60.0); };
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    assert!(rt.state.end_log.is_empty() && rt.state.pt_log.is_empty(), "sentinels start below scrollport");
    assert!(rt.state.vert_log.is_empty() && rt.state.clipped_log.is_empty() && rt.state.hidden_log.is_empty());
    assert_eq!(rt.state.anchored_log, [(true, 1.0)], "resolved anchored 0x0 sentinel intersects");

    // Vertical infinite-scroll bottom sentinel: 1pt short stays silent, exact max scroll (80pt) fires.
    rt.update(|_, tx| tx.scroll_to_y("v_scroll", 79.0)); tick(&mut rt);
    assert!(rt.state.end_log.is_empty() && rt.state.pt_log.is_empty());

    rt.update(|_, tx| tx.scroll_to_y("v_scroll", 80.0)); tick(&mut rt);
    assert_eq!(rt.state.end_log.len(), 1);
    assert_eq!((rt.state.end_log[0].is_intersecting, rt.state.end_log[0].intersection_ratio, rt.state.end_log[0].intersection_rect), (true, 1.0, [0.0, 120.0, 200.0, 0.0]));
    assert_eq!(rt.state.pt_log.len(), 1);
    assert_eq!((rt.state.pt_log[0].is_intersecting, rt.state.pt_log[0].intersection_ratio, rt.state.pt_log[0].intersection_rect), (true, 1.0, [0.0, 120.0, 0.0, 0.0]));

    rt.update(|_, tx| tx.scroll_to_y("v_scroll", 40.0)); tick(&mut rt);
    assert_eq!((rt.state.end_log.len(), rt.state.end_log[1].is_intersecting, rt.state.end_log[1].intersection_ratio), (2, false, 0.0));
    assert_eq!((rt.state.pt_log.len(), rt.state.pt_log[1].is_intersecting, rt.state.pt_log[1].intersection_ratio), (2, false, 0.0));

    // Horizontal vertical-line sentinel scrolled into view, across viewport, and out left edge.
    rt.update(|_, tx| tx.scroll_to_x("h_scroll", 40.0)); tick(&mut rt);
    assert_eq!((rt.state.vert_log.len(), rt.state.vert_log[0].is_intersecting, rt.state.vert_log[0].intersection_ratio, rt.state.vert_log[0].intersection_rect), (1, true, 1.0, [200.0, 120.0, 0.0, 120.0]));
    rt.update(|_, tx| tx.scroll_to_x("h_scroll", 140.0)); tick(&mut rt);
    assert_eq!(rt.state.vert_log.len(), 1, "staying inside horizontal scrollport must not duplicate");
    rt.update(|_, tx| tx.scroll_to_x("h_scroll", 250.0)); tick(&mut rt);
    assert_eq!((rt.state.vert_log.len(), rt.state.vert_log[1].is_intersecting, rt.state.vert_log[1].intersection_ratio), (2, false, 0.0));

    // Revealing/hiding opacity-gated sentinel and suppressing anchor-hidden 0x0 sentinel.
    rt.update(|st, _| st.opacity = 1.0); tick(&mut rt);
    rt.update(|st, _| st.opacity = 0.0); tick(&mut rt);
    assert_eq!(rt.state.hidden_log, [(true, 1.0), (false, 0.0)]);

    rt.update(|st, _| st.show_anchor = false); tick(&mut rt);
    assert_eq!(rt.state.anchored_log, [(true, 1.0), (false, 0.0)]);
    assert!(rt.state.clipped_log.is_empty());
}

#[test]
fn compute_intersection_and_threshold_bucket_guard_non_finite_and_overflow() {
    let target = [100.0, 100.0, 50.0, 50.0];
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        for slot in 0..4 {
            let mut root = [0.0, 0.0, 200.0, 200.0];
            root[slot] = bad;
            let e = compute_intersection(target, Some(root), [0.0; 4], None, true);
            assert_eq!((e.is_intersecting, e.intersection_ratio, e.root_rect), (false, 0.0, [0.0; 4]));
        }
    }

    let ok = compute_intersection(
        target,
        Some([100.0, 100.0, 200.0, 100.0]),
        [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 10.0],
        None,
        true,
    );
    assert_eq!((ok.is_intersecting, ok.intersection_ratio, ok.root_rect), (true, 1.0, [90.0, 100.0, 210.0, 100.0]));

    for (root, margin) in [
        ([0.0, 0.0, f32::MAX, 100.0], [0.0, f32::MAX, 0.0, 0.0]),
        ([-1e38, 0.0, 2e38, 100.0], [0.0, 0.0, 0.0, 2e38]),
        ([f32::MAX, 0.0, 1e35, 100.0], [0.0; 4]),
        ([0.0, 0.0, 100.0, f32::MAX], [0.0, 0.0, f32::MAX, 0.0]),
    ] {
        let e = compute_intersection(target, Some(root), margin, None, true);
        assert_eq!((e.is_intersecting, e.root_rect), (false, [0.0; 4]));
    }

    assert_eq!(threshold_bucket(true, f32::NAN, &[0.0, 0.5]), 0);
    assert_eq!(threshold_bucket(true, f32::INFINITY, &[0.0, 0.5]), 0);
    assert_eq!(threshold_bucket(true, f32::NEG_INFINITY, &[0.0, 0.5]), 0);
    assert_eq!(threshold_bucket(true, 0.5, &[f32::NAN, 0.0, f32::NEG_INFINITY, 0.25, f32::INFINITY, 0.5, 0.75]), 3);
}

#[test]
fn removed_visible_element_reports_false_with_latest_handler() {
    struct State { show: bool, rev: u32, log: Vec<(u32, bool)> }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = crate::el().size(200.0, 100.0).instant_changes();
        if s.show {
            let r = s.rev;
            root = root.child(
                crate::el().key("row").size(100.0, 40.0)
                    .on_visible(move |st: &mut State, on, _| st.log.push((r, on))),
            );
        }
        root
    }
    let mut rt = Runtime::new(State { show: true, rev: 1, log: Vec::new() }, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0); rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, [(1, true)]);
    rt.update(|st, _| st.rev = 2);
    rt.frame(1.0 / 60.0); rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, [(1, true)]);
    rt.update(|st, _| st.show = false);
    rt.frame(1.0 / 60.0); rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, [(1, true), (2, false)]);
}
