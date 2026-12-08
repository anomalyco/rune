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
