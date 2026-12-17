use super::*;

#[test]
fn ratio_bounds_and_clamping_respect_per_side_minimums() {
    let (lo, hi) = ratio_bounds(600.0, 120.0, 150.0);
    assert!((lo - 0.2).abs() < 1e-6, "lo={lo}");
    assert!((hi - 0.75).abs() < 1e-6, "hi={hi}");
    assert!((clamp_ratio(0.05, 600.0, 120.0, 150.0) - 0.2).abs() < 1e-6);
    assert!((clamp_ratio(0.95, 600.0, 120.0, 150.0) - 0.75).abs() < 1e-6);
    assert!((clamp_ratio(0.5, 600.0, 120.0, 150.0) - 0.5).abs() < 1e-6);
}

#[test]
fn ratio_bounds_degrade_proportionally_when_minimums_exceed_container() {
    let (lo, hi) = ratio_bounds(200.0, 120.0, 180.0);
    assert!((lo - 0.4).abs() < 1e-6);
    assert!((hi - 0.4).abs() < 1e-6);
    assert!((clamp_ratio(0.1, 200.0, 120.0, 180.0) - 0.4).abs() < 1e-6);
    assert!((clamp_ratio(0.9, 200.0, 120.0, 180.0) - 0.4).abs() < 1e-6);
}

#[test]
fn ratio_bounds_handle_zero_and_non_finite_inputs() {
    assert_eq!(ratio_bounds(0.0, 120.0, 120.0), (0.0, 1.0));
    assert_eq!(ratio_bounds(f32::NAN, 120.0, 120.0), (0.0, 1.0));
    assert_eq!(clamp_ratio(f32::NAN, 600.0, 0.0, 0.0), 0.5);
    assert_eq!(clamp_ratio(0.3, 600.0, f32::NAN, -10.0), 0.3);
}

#[test]
fn split_drag_recovers_from_lost_release_on_unheard_pointer_moves() {
    let map = RefCell::new(SplitMap::default());
    let outer = kept(&map, "/outer", SplitAxis::Horizontal);
    let inner = kept(&map, "/outer/split-panes/split-second/inner", SplitAxis::Vertical);
    assert!(!outer.is_dragging() && !inner.is_dragging());
    assert_eq!(active_drag(&map), None);

    inner.press(0.5, 400.0, 0.0, 0.0, [350.0, 200.0]);
    assert!(inner.is_dragging());
    assert_eq!(active_drag(&map).map(|(_, a)| a), Some(SplitAxis::Vertical));

    // Normal drag: observer and drag hear the same point.
    assert!(!pointer_all(&map, [350.0, 220.0]));
    assert!(inner.moved([350.0, 220.0], 20.0, DragDirection::Forward).is_some());
    assert!(inner.is_dragging());

    // Lost release: pointer moves to two distinct points that Drag::Move never hears.
    assert!(!pointer_all(&map, [100.0, 100.0]), "first unheard move waits for drag");
    assert!(inner.is_dragging());
    assert!(pointer_all(&map, [110.0, 105.0]), "second unheard move releases stale grip");
    assert!(!inner.is_dragging());
    assert_eq!(active_drag(&map), None);
}

#[test]
fn path_contains_matches_self_and_descendants_only() {
    assert!(path_contains("/a/b", "/a/b"));
    assert!(path_contains("/a/b", "/a/b/c"));
    assert!(!path_contains("/a/b", "/a/b2"));
    assert!(!path_contains("/a/b", "/a"));
}

#[test]
fn overlay_span_requires_positive_finite_span_strictly_below_breakpoint() {
    assert!(!is_overlay_span(800.0, None));
    assert!(!is_overlay_span(800.0, Some(0.0)));
    assert!(!is_overlay_span(800.0, Some(-100.0)));
    assert!(!is_overlay_span(800.0, Some(f32::NAN)));
    assert!(!is_overlay_span(800.0, Some(f32::INFINITY)));
    assert!(!is_overlay_span(0.0, Some(1024.0)));
    assert!(!is_overlay_span(-10.0, Some(1024.0)));
    assert!(!is_overlay_span(f32::NAN, Some(1024.0)));
    assert!(!is_overlay_span(1024.0, Some(1024.0)), "exact breakpoint stays inline");
    assert!(!is_overlay_span(1200.0, Some(1024.0)));
    assert!(is_overlay_span(1023.5, Some(1024.0)));
    assert!(is_overlay_span(320.0, Some(1024.0)));
}

#[test]
fn effective_min_first_drops_only_in_overlay_mode_preserving_min_second() {
    // Inline: min_first applies.
    assert_eq!(effective_min_first(1024.0, 480.0, Some(1024.0)), 480.0);
    assert_eq!(effective_min_first(700.0, 480.0, None), 480.0);

    // Overlay: min_first relaxes to 0 so second still gets min_second = 320 out of 700
    // even though min_first + min_second = 800 > 700.
    let min_f = effective_min_first(701.0, 480.0, Some(1024.0));
    assert_eq!(min_f, 0.0);
    let (lo, hi) = ratio_bounds(700.0, min_f, 320.0);
    assert_eq!(lo, 0.0);
    assert!((hi - (1.0 - 320.0 / 700.0)).abs() < 1e-6);
    let clamped = clamp_ratio(0.80, 700.0, min_f, 320.0);
    assert!(((1.0 - clamped) * 700.0 - 320.0).abs() < 1e-3);

    // Narrower than min_second: drawer clamps to full available span (ratio = 0.0).
    let (lo_narrow, hi_narrow) = ratio_bounds(240.0, 0.0, 320.0);
    assert_eq!((lo_narrow, hi_narrow), (0.0, 0.0));
    assert_eq!(clamp_ratio(0.7, 240.0, 0.0, 320.0), 0.0);
}

#[test]
fn overlay_below_builder_ignores_non_positive_and_non_finite_values() {
    let k = Kit::neutral(true);
    let make = || SplitPane::horizontal(0.5, el().key("a"), el().key("b"));
    assert_eq!(make().overlay_below(0.0).overlay_below, None);
    assert_eq!(make().overlay_below(-50.0).overlay_below, None);
    assert_eq!(make().overlay_below(f32::NAN).overlay_below, None);
    assert_eq!(make().overlay_below(f32::INFINITY).overlay_below, None);
    assert_eq!(make().overlay_below(1024.0).overlay_below, Some(1024.0));
    let _built = make().overlay_below(1024.0).overlay_scrim(k.c.scrim).build(&k);
}

#[test]
fn cached_span_requires_unique_live_entry_with_matching_axis() {
    let map = RefCell::new(SplitMap::default());
    let first = kept(&map, "/a/shared", SplitAxis::Horizontal);
    first.key.get_or_init(|| "shared".to_owned());
    first.span.set(480.0);
    assert_eq!(cached_span(&map, "shared", SplitAxis::Horizontal), Some(480.0));
    assert_eq!(cached_span(&map, "shared", SplitAxis::Vertical), None);

    // A second live mounted split with the same short key forces fallback to layout read.
    let second = kept(&map, "/b/shared", SplitAxis::Horizontal);
    second.key.get_or_init(|| "shared".to_owned());
    second.span.set(320.0);
    assert_eq!(cached_span(&map, "shared", SplitAxis::Horizontal), None);

    // Dropping the first entry leaves a single live entry (strong_count > 1); stale unmounted
    // entries (strong_count == 1) are ignored.
    drop(first);
    assert_eq!(cached_span(&map, "shared", SplitAxis::Horizontal), Some(320.0));
    drop(second);
    assert_eq!(cached_span(&map, "shared", SplitAxis::Horizontal), None);
}

#[test]
fn drawn_ratio_enforces_minimums_only_for_layout_and_changes() {
    // Default LayoutAndChanges clamps initial ratio, shrink, narrow, and asymmetric bounds.
    assert_eq!(MinApplies::default(), MinApplies::LayoutAndChanges);
    assert!((drawn_ratio(0.10, 600.0, 160.0, 160.0, MinApplies::LayoutAndChanges) - 160.0 / 600.0).abs() < 1e-6);
    assert!((drawn_ratio(0.90, 600.0, 160.0, 160.0, MinApplies::LayoutAndChanges) - 440.0 / 600.0).abs() < 1e-6);
    assert!((drawn_ratio(0.30, 400.0, 160.0, 160.0, MinApplies::LayoutAndChanges) - 0.40).abs() < 1e-6);
    assert!((drawn_ratio(0.30, 249.0, 160.0, 160.0, MinApplies::LayoutAndChanges) - 0.50).abs() < 1e-6);
    assert!((drawn_ratio(0.25, 200.0, 120.0, 180.0, MinApplies::LayoutAndChanges) - 0.40).abs() < 1e-6);
    assert!((drawn_ratio(0.30, 0.0, 160.0, 160.0, MinApplies::LayoutAndChanges) - 0.30).abs() < 1e-6);
    assert!((drawn_ratio(0.30, -50.0, 160.0, 160.0, MinApplies::LayoutAndChanges) - 0.30).abs() < 1e-6);

    // MinApplies::Changes preserves caller ratio across wide, shrunk, narrow, and collapsed spans.
    assert!((drawn_ratio(0.10, 600.0, 160.0, 160.0, MinApplies::Changes) - 0.10).abs() < 1e-6);
    assert!((drawn_ratio(0.90, 600.0, 160.0, 160.0, MinApplies::Changes) - 0.90).abs() < 1e-6);
    assert!((drawn_ratio(0.30, 400.0, 160.0, 160.0, MinApplies::Changes) - 0.30).abs() < 1e-6);
    assert!((drawn_ratio(0.30, 249.0, 160.0, 160.0, MinApplies::Changes) - 0.30).abs() < 1e-6);
    assert!((drawn_ratio(0.50, 244.0, 160.0, 160.0, MinApplies::Changes) - 0.50).abs() < 1e-6);
    assert!((drawn_ratio(0.25, 200.0, 120.0, 180.0, MinApplies::Changes) - 0.25).abs() < 1e-6);
    assert!((drawn_ratio(0.30, 0.0, 160.0, 160.0, MinApplies::Changes) - 0.30).abs() < 1e-6);
    assert!((drawn_ratio(0.30, -50.0, 160.0, 160.0, MinApplies::Changes) - 0.30).abs() < 1e-6);

    // Raw ratio clamping and non-finite sanitization still hold under MinApplies::Changes.
    assert_eq!(drawn_ratio(-0.5, 250.0, 160.0, 160.0, MinApplies::Changes), 0.0);
    assert_eq!(drawn_ratio(1.5, 250.0, 160.0, 160.0, MinApplies::Changes), 1.0);
    assert_eq!(drawn_ratio(f32::NAN, 250.0, 160.0, 160.0, MinApplies::Changes), 0.5);
    assert_eq!(drawn_ratio(f32::INFINITY, 250.0, 160.0, 160.0, MinApplies::Changes), 0.5);
    assert_eq!(drawn_ratio(f32::NEG_INFINITY, 250.0, 160.0, 160.0, MinApplies::Changes), 0.5);
}

#[test]
fn min_applies_and_help_builders_sanitize_and_default_cleanly() {
    let make = || SplitPane::horizontal(0.5, el().key("a"), el().key("b"));
    assert_eq!(make().min_applies, MinApplies::LayoutAndChanges);
    assert_eq!(make().min_applies(MinApplies::Changes).min_applies, MinApplies::Changes);
    assert_eq!(make().help, None);
    assert_eq!(make().help("").help, None);
    assert_eq!(make().help("   \t\n").help, None);
    assert_eq!(
        make().help("Drag to resize the panes").help.as_deref(),
        Some("Drag to resize the panes"),
    );
}

struct MinApp {
    ratio: f32,
    width: f32,
    divider_width: f32,
    min_first: f32,
    min_second: f32,
    min_applies: MinApplies,
    overlay_below: Option<f32>,
    tab_stop: bool,
    help: Option<&'static str>,
    with_on_change: bool,
    changes: usize,
}

impl Default for MinApp {
    fn default() -> Self {
        Self {
            ratio: 0.5,
            width: 601.0,
            divider_width: 1.0,
            min_first: 160.0,
            min_second: 160.0,
            min_applies: MinApplies::LayoutAndChanges,
            overlay_below: None,
            tab_stop: false,
            help: None,
            with_on_change: true,
            changes: 0,
        }
    }
}

fn min_view(s: &MinApp, _: &mut rune::Cx<MinApp>) -> El {
    let k = Kit::neutral(true);
    let mut split = SplitPane::horizontal(
        s.ratio,
        el().key("pane-first").fill(Color::TRANSPARENT),
        el().key("pane-second").fill(Color::TRANSPARENT),
    )
    .key("min-split")
    .divider_width(s.divider_width)
    .min_sizes(s.min_first, s.min_second)
    .min_applies(s.min_applies)
    .step(0.05, 0.20)
    .tab_stop(s.tab_stop);
    if let Some(bp) = s.overlay_below {
        split = split.overlay_below(bp);
    }
    if let Some(h) = s.help {
        split = split.help(h);
    }
    if s.with_on_change {
        split = split.on_change(|st: &mut MinApp, r| {
            st.ratio = r;
            st.changes += 1;
        });
    }
    let stage = el().key("stage").w(s.width).h(240.0).child(split.build(&k));
    el().key("root").items_start().child(stage)
}

fn rect_of(rt: &rune::Runtime<MinApp>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key}"))
        .rect
}

fn find_a11y_node<'a>(node: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if node.get("key").and_then(|v| v.as_str()) == Some(key) {
        return Some(node);
    }
    node.get("children")
        .and_then(|c| c.as_array())
        .into_iter()
        .flatten()
        .find_map(|child| find_a11y_node(child, key))
}

#[test]
fn default_layout_and_changes_clamps_initial_ratio_shrink_and_narrow_container() {
    let mut rt = rune::Runtime::new(
        MinApp { ratio: 0.15, width: 601.0, ..MinApp::default() },
        min_view,
        (800.0, 300.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    // Initial ratio 0.15 is below min_first (160/600); drawn layout clamps to 160 | 440.
    assert!((rect_of(&rt, "pane-first")[2] - 160.0).abs() < 0.5);
    assert!((rect_of(&rt, "pane-second")[2] - 440.0).abs() < 0.5);
    assert!((rt.state.ratio - 0.15).abs() < 1e-6, "stored ratio stays untouched");

    // Ratio above 1 - min_second (440/600) clamps second pane to 160.
    rt.update(|s, tx| { s.ratio = 0.92; tx.instant(); });
    rt.frame(0.0);
    assert!((rect_of(&rt, "pane-first")[2] - 440.0).abs() < 0.5);
    assert!((rect_of(&rt, "pane-second")[2] - 160.0).abs() < 0.5);

    // Shrink to 401 (avail 400): clamps to 160 | 240.
    rt.update(|s, tx| { s.ratio = 0.30; s.width = 401.0; tx.instant(); });
    rt.frame(0.0);
    rt.frame(0.0);
    let r1 = rect_of(&rt, "pane-first");
    let r2 = rect_of(&rt, "pane-second");
    assert!((r1[2] - 160.0).abs() < 0.5, "401 shrink: first={r1:?} second={r2:?}");
    assert!((r2[2] - 240.0).abs() < 0.5, "401 shrink: first={r1:?} second={r2:?}");

    // Narrower than min_first + min_second (251, avail 250 < 320): splits proportionally 125 | 125.
    rt.update(|s, tx| { s.width = 251.0; tx.instant(); });
    rt.frame(0.0);
    rt.frame(0.0);
    let r1 = rect_of(&rt, "pane-first");
    let r2 = rect_of(&rt, "pane-second");
    assert!((r1[2] - 125.0).abs() < 0.5, "251 shrink: first={r1:?} second={r2:?}");
    assert!((r2[2] - 125.0).abs() < 0.5, "251 shrink: first={r1:?} second={r2:?}");

    // Collapsed container (0 pt) and divider wider than container (4 pt < 6 pt): finite, non-negative.
    for (w, dw) in [(0.0, 1.0), (4.0, 6.0)] {
        rt.update(|s, tx| { s.width = w; s.divider_width = dw; tx.instant(); });
        rt.frame(0.0);
        let a = rect_of(&rt, "pane-first")[2];
        let b = rect_of(&rt, "pane-second")[2];
        assert!(a.is_finite() && a >= 0.0, "a={a} for w={w}, dw={dw}");
        assert!(b.is_finite() && b >= 0.0, "b={b} for w={w}, dw={dw}");
    }
}

#[test]
fn min_applies_changes_draws_given_ratio_in_narrow_shrunk_and_wide_stages() {
    // Issue #4111 scenario: 250 pt stage, 6 pt divider (244 available), 160 pt minimums, ratio 0.5 -> 122 pt each.
    let mut rt = rune::Runtime::new(
        MinApp {
            ratio: 0.5,
            width: 250.0,
            divider_width: 6.0,
            min_first: 160.0,
            min_second: 160.0,
            min_applies: MinApplies::Changes,
            ..MinApp::default()
        },
        min_view,
        (800.0, 300.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!((rect_of(&rt, "pane-first")[2] - 122.0).abs() < 0.5);
    assert!((rect_of(&rt, "pane-second")[2] - 122.0).abs() < 0.5);

    // Asymmetric ratio 0.30 in the same 250 pt narrow stage stays at 0.30 (not forced to 0.50).
    rt.update(|s, tx| { s.ratio = 0.30; tx.instant(); });
    rt.frame(0.0);
    assert!((rect_of(&rt, "pane-first")[2] - 73.2).abs() < 0.5);
    assert!((rect_of(&rt, "pane-second")[2] - 170.8).abs() < 0.5);

    // Wide stage with ratio outside [160/600, 440/600] draws unclamped (0.15 * 600 = 90 pt).
    rt.update(|s, tx| { s.divider_width = 1.0; s.width = 601.0; s.ratio = 0.15; tx.instant(); });
    rt.frame(0.0);
    assert!((rect_of(&rt, "pane-first")[2] - 90.0).abs() < 0.5);
    assert!((rect_of(&rt, "pane-second")[2] - 510.0).abs() < 0.5);

    // Shrinking through 401 -> 251 -> 0 preserves ratio 0.30 and stays finite/non-negative.
    rt.update(|s, tx| { s.ratio = 0.30; tx.instant(); });
    rt.frame(0.0);
    for (w, exp_a, exp_b) in [(401.0, 120.0, 280.0), (251.0, 75.0, 175.0), (0.0, 0.0, 0.0)] {
        rt.update(|s, tx| { s.width = w; tx.instant(); });
        rt.frame(0.0);
        let a = rect_of(&rt, "pane-first")[2];
        let b = rect_of(&rt, "pane-second")[2];
        assert!(a.is_finite() && a >= 0.0 && (a - exp_a).abs() < 0.5, "w={w} a={a} exp={exp_a}");
        assert!(b.is_finite() && b >= 0.0 && (b - exp_b).abs() < 0.5, "w={w} b={b} exp={exp_b}");
    }
    assert_eq!(rt.state.changes, 0, "layout resizing must never emit on_change");
}

#[test]
fn min_applies_changes_still_clamps_drag_keyboard_and_assistive_changes() {
    use rune::a11y::{Action, ActionData};

    let mut rt = rune::Runtime::new(
        MinApp {
            ratio: 0.5,
            width: 601.0,
            min_first: 160.0,
            min_second: 160.0,
            min_applies: MinApplies::Changes,
            tab_stop: true,
            ..MinApp::default()
        },
        min_view,
        (800.0, 300.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let min_r = 160.0 / 600.0;
    let max_r = 440.0 / 600.0;

    // Pointer drag in a wide stage clamps to both per-side minimums.
    let (hx, hy) = rt.find("min-split-handle").expect("handle");
    rt.pointer_down(hx, hy);
    rt.frame(0.0);
    rt.pointer_move(hx - 400.0, hy);
    rt.frame(0.0);
    assert!((rt.state.ratio - min_r).abs() < 1e-3, "drag min={}", rt.state.ratio);
    assert!((rect_of(&rt, "pane-first")[2] - 160.0).abs() < 0.5);

    rt.pointer_move(hx + 400.0, hy);
    rt.frame(0.0);
    assert!((rt.state.ratio - max_r).abs() < 1e-3, "drag max={}", rt.state.ratio);
    assert!((rect_of(&rt, "pane-second")[2] - 160.0).abs() < 0.5);
    rt.pointer_up(hx + 400.0, hy);
    rt.frame(0.0);

    // Starting a drag from an unclamped drawn ratio (0.15) tracks from 0.15 and Escape restores 0.15.
    rt.update(|s, tx| { s.ratio = 0.15; s.changes = 0; tx.instant(); });
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let node = find_a11y_node(&tree, "min-split-handle").expect("a11y handle");
    let range = node["range"].as_array().expect("range");
    assert!((range[0].as_f64().unwrap() - 0.15).abs() < 1e-3, "a11y value matches drawn ratio");
    assert!((range[1].as_f64().unwrap() - f64::from(min_r)).abs() < 1e-3);
    assert!((range[2].as_f64().unwrap() - f64::from(max_r)).abs() < 1e-3);

    // Plain click without moving does not snap or emit on_change.
    let (hx, hy) = rt.find("min-split-handle").expect("handle at 0.15");
    assert!((hx - 90.5).abs() < 1.0, "handle at drawn position: {hx}");
    rt.pointer_down(hx, hy);
    rt.frame(0.0);
    rt.pointer_up(hx, hy);
    rt.frame(0.0);
    assert_eq!(rt.state.changes, 0);
    assert!((rt.state.ratio - 0.15).abs() < 1e-6);

    // Drag +210 pt from 0.15 -> 0.15 + 0.35 = 0.50 (exact cursor tracking), Escape restores 0.15.
    rt.pointer_down(hx, hy);
    rt.frame(0.0);
    rt.pointer_move(hx + 210.0, hy);
    rt.frame(0.0);
    assert!((rt.state.ratio - 0.50).abs() < 1e-3, "tracked ratio={}", rt.state.ratio);
    rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods::default() });
    rt.frame(0.0);
    assert!((rt.state.ratio - 0.15).abs() < 1e-3, "Escape restored exact start ratio");

    // Keyboard End/Home and arrow steps clamp to [min_r, max_r].
    assert!(rt.accessibility_action("min-split-handle", Action::Focus, None));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::End, mods: rune::Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!((rt.state.ratio - max_r).abs() < 1e-3);
    rt.key(KeyEvent { key: Key::Home, mods: rune::Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!((rt.state.ratio - min_r).abs() < 1e-3);

    // Assistive SetValue clamps to [min_r, max_r].
    assert!(rt.accessibility_action("min-split-handle", Action::SetValue, Some(ActionData::NumericValue(0.95))));
    rt.frame(0.0);
    assert!((rt.state.ratio - max_r).abs() < 1e-3);
    assert!(rt.accessibility_action("min-split-handle", Action::SetValue, Some(ActionData::NumericValue(0.02))));
    rt.frame(0.0);
    assert!((rt.state.ratio - min_r).abs() < 1e-3);
}

#[test]
fn min_applies_changes_composes_with_overlay_below() {
    let mut rt = rune::Runtime::new(
        MinApp {
            ratio: 0.80,
            width: 801.0,
            min_first: 480.0,
            min_second: 320.0,
            min_applies: MinApplies::Changes,
            overlay_below: Some(1024.0),
            ..MinApp::default()
        },
        min_view,
        (1200.0, 300.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    // Below breakpoint (801 < 1024): drawn drawer width follows ratio 0.80 -> 160 pt (< 320 pt min_second).
    assert!((rect_of(&rt, "pane-first")[2] - 801.0).abs() < 0.5);
    assert!((rect_of(&rt, "pane-second")[2] - 160.0).abs() < 0.5);

    // Dragging right clamps to min_second = 320 pt (max ratio 0.60); dragging left relaxes min_first to 0.
    let (hx, hy) = rt.find("min-split-handle").expect("overlay handle");
    rt.pointer_down(hx, hy);
    rt.frame(0.0);
    rt.pointer_move(hx + 20.0, hy);
    rt.frame(0.0);
    assert!((rt.state.ratio - 0.60).abs() < 1e-3, "overlay max ratio={}", rt.state.ratio);
    rt.pointer_move(hx - 700.0, hy);
    rt.frame(0.0);
    assert!((rt.state.ratio - 0.0).abs() < 1e-3, "overlay min ratio={}", rt.state.ratio);
    rt.pointer_up(hx - 700.0, hy);
    rt.frame(0.0);
}

#[test]
fn help_passthrough_sets_handle_tooltip_and_ignores_blank_strings() {
    let tip = "Drag to resize the panes";
    let mut rt = rune::Runtime::new(
        MinApp { help: None, ..MinApp::default() },
        min_view,
        (800.0, 300.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let handle_help = |rt: &rune::Runtime<MinApp>| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("min-split-handle"))
            .and_then(|e| e.help)
    };
    assert_eq!(handle_help(&rt), None);

    rt.update(|s, _| s.help = Some("   "));
    rt.frame(0.0);
    assert_eq!(handle_help(&rt), None);

    rt.update(|s, _| s.help = Some(tip));
    rt.frame(0.0);
    assert_eq!(handle_help(&rt).as_deref(), Some(tip));

    let (hx, hy) = rt.find("min-split-handle").expect("handle");
    rt.pointer_move(hx, hy);
    rt.frame(0.0);
    rt.frame(rt.help_delay + 0.05);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some(tip));

    // Still attaches when on_change is omitted.
    rt.update(|s, _| s.with_on_change = false);
    rt.frame(0.0);
    assert_eq!(handle_help(&rt).as_deref(), Some(tip));
}

#[test]
fn disabled_suppresses_interactions_and_cancels_active_drag_without_orphaned_shield() {
    use rune::a11y::{Action, ActionData};

    struct LockApp {
        ratio: f32,
        disabled: bool,
        changes: u32,
        doubles: u32,
    }
    const HOVER_C: Color = Color { r: 0.25, g: 0.65, b: 0.95, a: 1.0 };

    fn lock_view(s: &LockApp, _: &mut rune::Cx<LockApp>) -> El {
        let k = Kit::neutral(true);
        let split = SplitPane::horizontal(
            s.ratio,
            el().key("pane-a").fill(Color::TRANSPARENT),
            el().key("pane-b").fill(Color::TRANSPARENT),
        )
        .key("lock-split")
        .disabled(s.disabled)
        .hover_color(HOVER_C)
        .tab_stop(true)
        .handle_overlay_with(|axis, dis| {
            el().key(if dis { "grip-pill-disabled" } else { "grip-pill-enabled" })
                .size(if axis == SplitAxis::Horizontal { 4.0 } else { 20.0 }, if axis == SplitAxis::Horizontal { 20.0 } else { 4.0 })
                .a11y_hidden()
        })
        .on_change(|st: &mut LockApp, r| { st.ratio = r; st.changes += 1; })
        .on_double_press(|st: &mut LockApp| { st.ratio = 0.5; st.doubles += 1; })
        .build(&k);
        el().key("stage").w(601.0).h(240.0).child(split)
    }

    let mut rt = rune::Runtime::new(
        LockApp { ratio: 0.5, disabled: false, changes: 0, doubles: 0 },
        lock_view,
        (700.0, 300.0),
        rune::Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);

    // Enabled: hover_color lights split-divider-hover, resize cursor active, overlay receives (Horizontal, false).
    let (hx, hy) = rt.find("lock-split-handle").expect("handle");
    rt.pointer_move(hx, hy);
    rt.frame(1.0);
    assert_eq!(rt.cursor(), Cursor::ResizeEw);
    let hover_el = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("split-divider-hover")).expect("hover el");
    assert_eq!(hover_el.effective_fill, Some(HOVER_C));
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("grip-pill-enabled")));

    // Start dragging -> shield mounts; disable mid-drag -> drag cancels and shield disappears immediately.
    rt.pointer_down(hx, hy);
    rt.frame(0.0);
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("split-drag-shield")));
    rt.update(|s, tx| { s.disabled = true; tx.instant(); });
    rt.frame(0.0);
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("split-drag-shield")), "disabling mid-drag must clear shield");
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("split-divider-hover")));
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("grip-pill-disabled")));

    // Disabled handle suppresses cursor, drag, double-press, keyboard, and AccessKit SetValue.
    rt.pointer_up(hx, hy);
    rt.frame(0.0);
    rt.pointer_move(hx, hy);
    rt.frame(1.0);
    assert_ne!(rt.cursor(), Cursor::ResizeEw);
    let h_info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("lock-split-handle")).unwrap();
    assert!(h_info.disabled && !h_info.focusable);

    rt.pointer_down(hx, hy);
    rt.pointer_move(hx + 120.0, hy);
    rt.pointer_up(hx + 120.0, hy);
    rt.pointer_down(hx, hy);
    rt.pointer_up(hx, hy);
    rt.frame(0.02);
    rt.pointer_down(hx, hy);
    rt.pointer_up(hx, hy);
    rt.frame(0.02);
    rt.key(KeyEvent { key: Key::Right, mods: rune::Mods::default() });
    let _ = rt.accessibility_action("lock-split-handle", Action::SetValue, Some(ActionData::NumericValue(0.8)));
    rt.frame(0.0);
    assert_eq!((rt.state.changes, rt.state.doubles), (0, 0));
    assert!((rt.state.ratio - 0.5).abs() < 1e-6);

    // Static handle_overlay(El) mounts inside handle.
    fn static_overlay_view(_: &(), _: &mut rune::Cx<()>) -> El {
        let k = Kit::neutral(true);
        SplitPane::vertical(0.5, el().key("t"), el().key("b"))
            .key("vsplit")
            .handle_overlay(el().key("static-pill").size(24.0, 4.0).a11y_hidden())
            .build(&k)
    }
    let mut rt2 = rune::Runtime::new((), static_overlay_view, (400.0, 300.0), rune::Env::new(true, 1.0));
    rt2.frame(0.0);
    assert!(rt2.elements().iter().any(|e| e.key.as_deref() == Some("static-pill")));
}

#[test]
fn disabling_nested_split_mid_drag_clears_earlier_sibling_pane_shield() {
    struct NestedApp {
        outer: f32,
        inner: f32,
        inner_disabled: bool,
    }
    fn nested_view(s: &NestedApp, _: &mut rune::Cx<NestedApp>) -> El {
        let k = Kit::neutral(true);
        let inner = SplitPane::vertical(
            s.inner,
            el().key("pane-b").fill(Color::TRANSPARENT),
            el().key("pane-c").fill(Color::TRANSPARENT),
        )
        .key("inner-split")
        .disabled(s.inner_disabled)
        .on_change(|st: &mut NestedApp, r| st.inner = r)
        .build(&k);
        SplitPane::horizontal(s.outer, el().key("pane-a").fill(Color::TRANSPARENT), inner)
            .key("outer-split")
            .on_change(|st: &mut NestedApp, r| st.outer = r)
            .build(&k)
    }

    let mut rt = rune::Runtime::new(
        NestedApp { outer: 0.4, inner: 0.5, inner_disabled: false },
        nested_view,
        (600.0, 400.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Dragging the nested vertical split shields the earlier sibling pane (pane-a / split-first).
    let (hx, hy) = rt.find("inner-split-handle").expect("inner handle");
    rt.pointer_down(hx, hy);
    rt.frame(0.0);
    assert!(
        rt.elements().iter().any(|e| e.path.contains("outer-split/split-panes/split-first/split-drag-shield")),
        "earlier sibling pane-a must be shielded while nested split drags",
    );

    // Disabling the nested split mid-drag clears every shield on the same frame — zero orphan on split-first.
    rt.update(|s, tx| { s.inner_disabled = true; tx.instant(); });
    rt.frame(0.0);
    assert!(
        !rt.elements().iter().any(|e| e.key.as_deref() == Some("split-drag-shield")),
        "disabling nested split mid-drag must not orphan split-drag-shield on earlier sibling panes",
    );
}