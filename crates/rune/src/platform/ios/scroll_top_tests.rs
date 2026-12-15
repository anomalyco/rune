use crate::{Cx, El, Env, Runtime, ScrollSpec, col, el, row};

fn list_view(id: &'static str, width: f32, height: f32, rows: usize) -> El {
    let mut inner = col().w(width);
    for i in 0..rows {
        inner = inner.child(
            el().key(format!("{id}-row-{i}"))
                .focusable(true)
                .w(width)
                .h(40.0),
        );
    }
    col().key(id)
        .size(width, height)
        .scroll(ScrollSpec::default())
        .child(inner)
}

fn scroll_y<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let core = rt.core();
    let i = core
        .tree
        .nodes
        .iter()
        .position(|n| n.named(key))
        .unwrap_or_else(|| panic!("no scroll node named {key}"));
    let id = core.tree.nodes[i].id;
    core.semantic_view()
        .scroll_state(id)
        .unwrap_or_else(|| panic!("no scroll state for {key}"))
        .offset
}

#[test]
fn status_bar_scroll_to_top_glides_primary_list_and_returns_false_at_top() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| list_view("feed", 390.0, 400.0, 40),
        (390.0, 400.0),
        Env::new(true, 3.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);

    // Already at top: no-op returning false.
    assert!(!rt.scroll_to_top());

    // Scroll down to y = 600.
    rt.update(|_, tx| tx.scroll_to_instant("feed", 0.0, 600.0));
    rt.frame(0.0);
    assert!((scroll_y(&rt, "feed") - 600.0).abs() < 1.0);

    // Tap status bar -> glides smoothly back to top.
    assert!(rt.scroll_to_top());
    rt.frame(1.0 / 60.0);
    let mid = scroll_y(&rt, "feed");
    assert!(mid < 600.0, "expected glide toward 0, got {mid}");

    for _ in 0..180 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert!(
        scroll_y(&rt, "feed").abs() < 0.5,
        "expected feed to land at 0, got {}",
        scroll_y(&rt, "feed")
    );
    assert!(!rt.scroll_to_top());
}

#[test]
fn status_bar_scroll_to_top_jumps_immediately_under_reduce_motion() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| list_view("feed", 390.0, 400.0, 40),
        (390.0, 400.0),
        Env::new(true, 3.0),
    );
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);

    rt.update(|_, tx| tx.scroll_to_instant("feed", 0.0, 500.0));
    rt.frame(0.0);
    assert!((scroll_y(&rt, "feed") - 500.0).abs() < 1.0);

    assert!(rt.scroll_to_top());
    assert!(
        scroll_y(&rt, "feed").abs() < 0.5,
        "reduce motion must jump to top immediately, got {}",
        scroll_y(&rt, "feed")
    );
}

#[test]
fn status_bar_scroll_to_top_prefers_focused_list_then_largest_primary_list() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            row()
                .size(800.0, 400.0)
                .child(list_view("sidebar", 200.0, 400.0, 40))
                .child(list_view("main", 600.0, 400.0, 40))
        },
        (800.0, 400.0),
        Env::new(true, 2.0),
    );
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);

    // Scroll both lists down.
    rt.update(|_, tx| {
        tx.scroll_to_instant("sidebar", 0.0, 320.0);
        tx.scroll_to_instant("main", 0.0, 480.0);
    });
    rt.frame(0.0);
    assert!((scroll_y(&rt, "sidebar") - 320.0).abs() < 1.0);
    assert!((scroll_y(&rt, "main") - 480.0).abs() < 1.0);

    // With focus inside the narrower sidebar, status-bar tap scrolls the focused sidebar first.
    rt.update(|_, tx| tx.focus("sidebar-row-10", true));
    rt.frame(0.0);
    assert!(rt.scroll_to_top());
    assert!(scroll_y(&rt, "sidebar").abs() < 0.5);
    assert!(
        (scroll_y(&rt, "main") - 480.0).abs() < 1.0,
        "unfocused main list must stay put while focused sidebar scrolls"
    );

    // Next tap (focused sidebar is now already at top) falls back to the largest scrolled list.
    assert!(rt.scroll_to_top());
    assert!(scroll_y(&rt, "main").abs() < 0.5);
    assert!(!rt.scroll_to_top());
}

#[test]
fn status_bar_scroll_to_top_ignores_horizontal_only_scrollers() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let mut strip = row().h(100.0);
            for i in 0..20 {
                strip = strip.child(el().key(format!("chip-{i}")).size(100.0, 100.0));
            }
            el().key("chips").size(300.0, 100.0).scroll_x().child(strip)
        },
        (300.0, 100.0),
        Env::new(true, 2.0),
    );
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);

    rt.update(|_, tx| tx.scroll_to_instant("chips", 400.0, 0.0));
    rt.frame(0.0);
    assert!(!rt.scroll_to_top());
}

#[test]
fn status_bar_scroll_to_top_glides_back_to_zero_on_repeated_taps() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| list_view("feed", 390.0, 400.0, 40),
        (390.0, 400.0),
        Env::new(true, 3.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);

    for (tap, start_y) in [(1usize, 600.0f32), (2usize, 720.0f32)] {
        rt.update(move |_, tx| tx.scroll_to_instant("feed", 0.0, start_y));
        rt.frame(0.0);
        assert!(
            (scroll_y(&rt, "feed") - f64::from(start_y)).abs() < 1.0,
            "tap {tap}: expected feed at {start_y}, got {}",
            scroll_y(&rt, "feed")
        );

        assert!(
            rt.scroll_to_top(),
            "tap {tap}: expected scroll_to_top to engage"
        );
        rt.frame(1.0 / 60.0);
        let mid = scroll_y(&rt, "feed");
        assert!(
            mid < f64::from(start_y),
            "tap {tap}: expected glide toward 0 from {start_y}, got {mid}"
        );

        for _ in 0..180 {
            if !rt.frame(1.0 / 60.0) {
                break;
            }
        }
        assert!(
            scroll_y(&rt, "feed").abs() < 0.5,
            "tap {tap}: expected feed to land at 0, got {}",
            scroll_y(&rt, "feed")
        );
        assert!(
            !rt.scroll_to_top(),
            "tap {tap}: expected false once already at top"
        );
    }
}