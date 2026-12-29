use rune::{PointerButton, col, el};

use super::*;

fn elem_of<S: 'static>(rt: &rune::Runtime<S>, key: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element key {key:?}"))
}

fn rect_of<S: 'static>(rt: &rune::Runtime<S>, key: &str) -> [f32; 4] {
    elem_of(rt, key).rect
}

fn child_of<S: 'static>(rt: &rune::Runtime<S>, parent_key: &str, child_key: &str) -> rune::runtime::ElementInfo {
    let needle = format!("/{parent_key}/");
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(child_key) && e.path.contains(&needle))
        .unwrap_or_else(|| panic!("missing child {child_key:?} under {parent_key:?}"))
}

fn has_child<S: 'static>(rt: &rune::Runtime<S>, parent_key: &str, child_key: &str) -> bool {
    let needle = format!("/{parent_key}/");
    rt.elements().into_iter().any(|e| e.key.as_deref() == Some(child_key) && e.path.contains(&needle))
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

#[test]
fn saved_status_draws_keyed_check_in_close_slot_swaps_on_hover_and_speaks_description() {
    struct S {
        words: TabWords,
    }

    fn view(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .viewport_width(Some(600.0))
            .words(s.words)
            .tabs([
                TabItem::new("doc", "Document").status(Some(TabItemStatus::Saved)),
                TabItem::new("plain", "Plain"),
            ])
            .on_close(|_: &mut S, _, _| {})
            .build(&k);
        col().size(600.0, 80.0).child(strip)
    }

    let mut rt = rune::Runtime::new(
        S { words: TabWords::default() },
        view,
        (600.0, 80.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let tab = child_of(&rt, "t-doc", "pill");
    assert_eq!(tab.description.as_deref(), Some("Saved"));
    assert_eq!(child_of(&rt, "t-plain", "pill").description, None);

    let saved_icon = child_of(&rt, "t-doc", "tab-saved-doc");
    assert!(
        saved_icon.path.contains("/status/status-mark/tab-saved-doc"),
        "expected tab-saved-doc inside status/status-mark, got {}",
        saved_icon.path
    );
    assert!(!has_child(&rt, "t-doc", "badge"), "Saved must not draw an avatar badge dot");
    assert!(child_of(&rt, "t-doc", "status-mark").opacity > 0.99, "Saved mark visible at rest");
    assert!(child_of(&rt, "t-doc", "close").opacity < 0.01, "close button hidden at rest");

    // Verify tab-saved-doc stays inside the a11y_hidden status-mark and is not exposed as its own a11y node.
    let tree = rt.accessibility_json();
    assert!(find_a11y(&tree, "tab-saved-doc").is_none(), "tab-saved-doc must stay a11y_hidden");
    assert!(find_a11y(&tree, "t-doc").is_none(), "presentational wrapper t-doc must be omitted");
    let has_tab = |v: &rune::rune_json::Value, name: &str| -> bool {
        fn walk(v: &rune::rune_json::Value, name: &str) -> bool {
            (v["role"] == "tab" && v["name"] == name)
                || v["children"].as_array().is_some_and(|cs| cs.iter().any(|c| walk(c, name)))
        }
        walk(v, name)
    };
    assert!(has_tab(&tree, "Document"), "tab node must exist in the accessibility tree: {tree}");

    // Hover swaps the Saved mark out for the close button.
    let r = tab.rect;
    rt.pointer_move(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    rt.frame(1.0 / 60.0);
    assert!(child_of(&rt, "t-doc", "status-mark").opacity < 0.01, "Saved mark hides on hover");
    assert!(child_of(&rt, "t-doc", "close").opacity > 0.99, "close button shows on hover");

    // Custom TabWords::saved overrides the tab's accessible description.
    rt.update(|s, _| s.words = TabWords { saved: "Stored", ..TabWords::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(child_of(&rt, "t-doc", "pill").description.as_deref(), Some("Stored"));
}

#[test]
fn saved_status_stays_in_close_slot_for_icon_only_and_pinned_tabs() {
    struct S;

    fn view(_: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .overflow(TabOverflow::ShrinkThenScroll {
                min_width: 36.0,
                max_width: 40.0,
                pinned_width: 36.0,
                fade_width: 16.0,
            })
            .viewport_width(Some(300.0))
            .active(Some("act"))
            .tabs([
                TabItem::new("pin", "Pinned").pinned(true).status(Some(TabItemStatus::Saved)),
                TabItem::new("act", "Active").status(Some(TabItemStatus::Saved)),
                TabItem::new("bg", "Background").status(Some(TabItemStatus::Saved)),
            ])
            .on_close(|_: &mut S, _, _| {})
            .build(&k);
        col().size(300.0, 80.0).child(strip)
    }

    let mut rt = rune::Runtime::new(S, view, (300.0, 80.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    for (tab_key, saved_key) in [("t-pin", "tab-saved-pin"), ("t-act", "tab-saved-act"), ("t-bg", "tab-saved-bg")] {
        assert_eq!(child_of(&rt, tab_key, "pill").description.as_deref(), Some("Saved"));
        assert!(has_child(&rt, tab_key, saved_key), "{tab_key} must mount {saved_key}");
        assert!(!has_child(&rt, tab_key, "badge"), "{tab_key} must not draw an avatar corner dot");
        assert!(child_of(&rt, tab_key, "status").opacity > 0.99, "{tab_key} status slot must be visible at rest");
        assert!(child_of(&rt, tab_key, "status-mark").opacity > 0.99, "{tab_key} status-mark must be visible at rest");
    }

    // Pinned tab has no close button and keeps its Saved mark visible on hover.
    assert!(!has_child(&rt, "t-pin", "close"));
    let r_pin = rect_of(&rt, "t-pin");
    rt.pointer_move(r_pin[0] + r_pin[2] / 2.0, r_pin[1] + r_pin[3] / 2.0);
    rt.frame(1.0 / 60.0);
    assert!(child_of(&rt, "t-pin", "status-mark").opacity > 0.99);

    // Active closable IconOnly tab swaps Saved mark to close button on hover.
    let r_act = rect_of(&rt, "t-act");
    rt.pointer_move(r_act[0] + r_act[2] / 2.0, r_act[1] + r_act[3] / 2.0);
    rt.frame(1.0 / 60.0);
    assert!(child_of(&rt, "t-act", "status-mark").opacity < 0.01);
    assert!(child_of(&rt, "t-act", "close").opacity > 0.99);

    // Inactive IconOnly tab keeps its close button hidden (for AT/keyboard) and keeps Saved visible on hover.
    assert!(child_of(&rt, "t-bg", "close").opacity < 0.01);
    let r_bg = rect_of(&rt, "t-bg");
    rt.pointer_move(r_bg[0] + r_bg[2] / 2.0, r_bg[1] + r_bg[3] / 2.0);
    rt.frame(1.0 / 60.0);
    assert!(child_of(&rt, "t-bg", "close").opacity < 0.01);
    assert!(child_of(&rt, "t-bg", "status-mark").opacity > 0.99);
}

#[test]
fn shrink_then_scroll_intrinsic_widths_proportionally_shrink_hit_floor_together_and_keep_width_lock() {
    struct S {
        viewport: f32,
        intrinsic: bool,
        tabs: Vec<(&'static str, &'static str, bool)>,
        drag: TabDragState,
    }

    fn view(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let items = s.tabs.iter().map(|&(id, title, pinned)| TabItem::new(id, title).pinned(pinned));
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .overflow(TabOverflow::ShrinkThenScroll {
                min_width: 28.0,
                max_width: 224.0,
                pinned_width: 36.0,
                fade_width: 24.0,
            })
            .intrinsic_widths(s.intrinsic)
            .viewport_width(Some(s.viewport))
            .tabs(items)
            .drag_state(&s.drag, |s: &mut S| &mut s.drag)
            .on_close(|s: &mut S, id, _| s.tabs.retain(|t| t.0 != id))
            .build(&k);
        col().size(s.viewport.max(400.0), 140.0).child(strip)
    }

    let tabs = vec![
        ("pin", "Pinned", true),
        ("s", "A", false),
        ("m", "Settings", false),
        ("l", "Project Notes", false),
        ("xl", "Extremely Long Document Title That Should Clamp At Policy Max Width", false),
    ];

    // 1. Default (intrinsic_widths = false): all unpinned tabs remain equal-width.
    let mut rt_eq = rune::Runtime::new(
        S { viewport: 900.0, intrinsic: false, tabs: tabs.clone(), drag: TabDragState::new() },
        view,
        (900.0, 140.0),
        rune::Env::new(true, 1.0),
    );
    rt_eq.frame(0.0);
    rt_eq.settle_all();
    rt_eq.frame(1.0 / 60.0);
    assert_eq!(rect_of(&rt_eq, "t-s")[2], rect_of(&rt_eq, "t-xl")[2]);

    // 2. Opt-in intrinsic_widths(true) with plenty of room: natural widths clamped to [min, max].
    let mut rt = rune::Runtime::new(
        S { viewport: 900.0, intrinsic: true, tabs, drag: TabDragState::new() },
        view,
        (900.0, 140.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let w_pin = rect_of(&rt, "t-pin")[2];
    let nat_s = rect_of(&rt, "t-s")[2];
    let nat_m = rect_of(&rt, "t-m")[2];
    let nat_l = rect_of(&rt, "t-l")[2];
    let nat_xl = rect_of(&rt, "t-xl")[2];
    assert_eq!(w_pin, 36.0);
    assert!(nat_s >= 28.0 && nat_s < nat_m && nat_m < nat_l && nat_l < nat_xl);
    assert_eq!(nat_xl, 224.0, "long title clamps at max_width");

    // 3. Tight viewport: proportional excess shrinking `min + (nat - min) * ratio`.
    let gaps = 4.0 * 6.0;
    let total_nat = nat_s + nat_m + nat_l + nat_xl;
    let total_floor = 4.0 * 28.0;
    let target_ratio = 0.5;
    let target_budget = total_floor + (total_nat - total_floor) * target_ratio;
    let tight_vp = w_pin + gaps + target_budget;

    rt.update(|s, _| s.viewport = tight_vp);
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let shrunk_s = rect_of(&rt, "t-s")[2];
    let shrunk_m = rect_of(&rt, "t-m")[2];
    let shrunk_l = rect_of(&rt, "t-l")[2];
    let shrunk_xl = rect_of(&rt, "t-xl")[2];
    assert_eq!(rect_of(&rt, "t-pin")[2], 36.0, "pinned tab stays fixed");
    for (got, nat) in [(shrunk_s, nat_s), (shrunk_m, nat_m), (shrunk_l, nat_l), (shrunk_xl, nat_xl)] {
        let expected = 28.0 + (nat - 28.0) * target_ratio;
        assert!((got - expected).abs() < 0.05, "got {got} vs expected {expected}");
    }

    // 4. Pointer close locks widths (ratio + width_lock) until pointer leaves the strip.
    let close_r = child_of(&rt, "t-m", "close").rect;
    let (cx, cy) = (close_r[0] + close_r[2] / 2.0, close_r[1] + close_r[3] / 2.0);
    rt.pointer_move(cx, cy);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    assert!(rt.state.drag.width_lock.is_some(), "pointer close must set width_lock under ShrinkThenScroll");
    assert!((rect_of(&rt, "t-s")[2] - shrunk_s).abs() < 0.05, "t-s width stays locked");
    assert!((rect_of(&rt, "t-l")[2] - shrunk_l).abs() < 0.05, "t-l width stays locked");
    assert!((rect_of(&rt, "t-xl")[2] - shrunk_xl).abs() < 0.05, "t-xl width stays locked");

    // Middle-click close also keeps width_lock engaged while pointer remains over the strip.
    let r_l = rect_of(&rt, "t-l");
    rt.button_down(r_l[0] + 10.0, r_l[1] + r_l[3] / 2.0, PointerButton::Middle);
    rt.button_up(r_l[0] + 10.0, r_l[1] + r_l[3] / 2.0, PointerButton::Middle);
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drag.width_lock.is_some());
    assert!((rect_of(&rt, "t-s")[2] - shrunk_s).abs() < 0.05, "t-s stays locked after middle-click close");
    assert!((rect_of(&rt, "t-xl")[2] - shrunk_xl).abs() < 0.05, "t-xl stays locked after middle-click close");

    // Leaving the strip releases width_lock and tabs spring back toward their natural widths.
    rt.pointer_move(200.0, 120.0);
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drag.width_lock, None);
    assert!(rect_of(&rt, "t-xl")[2] > shrunk_xl + 20.0, "unlocked tab expands after pointer leaves");

    // 5. Overflowing viewport: all unpinned tabs reach min_width together and the strip scrolls.
    rt.update(|s, _| s.viewport = 80.0);
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert_eq!(rect_of(&rt, "t-s")[2], 28.0);
    assert_eq!(rect_of(&rt, "t-xl")[2], 28.0);
    assert!(rect_of(&rt, "strip-list")[2] > 80.0, "strip overflows once all unpinned tabs hit min_width");
}

#[test]
fn drag_threshold_controls_slop_and_click_slop_for_tabs_and_group_headers() {
    struct S {
        threshold: Option<f32>,
        drag: TabDragState,
        selected: Vec<String>,
        group_presses: Vec<String>,
        reorders: Vec<TabReorder>,
        group_reorders: Vec<TabGroupReorder>,
    }

    fn view(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .viewport_width(Some(600.0))
            .select_on_drag_start(false)
            .tabs([
                TabItem::new("t0", "Alpha"),
                TabItem::new("t1", "Beta"),
                TabItem::new("t2", "Gamma"),
            ])
            .groups([TabGroup::new("grp", 0..2, el().size(60.0, 24.0), 60.0)])
            .drag_state(&s.drag, |s: &mut S| &mut s.drag)
            .on_select(|s: &mut S, id, _| s.selected.push(id.to_owned()))
            .on_reorder(|s: &mut S, r, _| s.reorders.push(r))
            .on_group_press(|s: &mut S, id, _| s.group_presses.push(id.to_owned()))
            .on_group_reorder(|s: &mut S, r, _| s.group_reorders.push(r));
        if let Some(t) = s.threshold {
            strip = strip.drag_threshold(t);
        }
        col().size(600.0, 100.0).child(strip.build(&k))
    }

    let mut rt = rune::Runtime::new(
        S {
            threshold: Some(8.0),
            drag: TabDragState::new(),
            selected: Vec::new(),
            group_presses: Vec::new(),
            reorders: Vec::new(),
            group_reorders: Vec::new(),
        },
        view,
        (600.0, 100.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    // Tab: 6 pt move is past default 4 pt slop but below drag_threshold(8.0) -> stays Pressed and still clicks!
    let r_tab = rect_of(&rt, "t-t0");
    let (tx, ty) = (r_tab[0] + r_tab[2] / 2.0, r_tab[1] + r_tab[3] / 2.0);
    rt.pointer_move(tx, ty);
    rt.pointer_down(tx, ty);
    rt.pointer_move(tx + 6.0, ty);
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.state.drag.phase(), TabDragPhase::Pressed { index: 0, .. }));
    rt.pointer_up(tx + 6.0, ty);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected, ["t0"], "6 pt slip within drag_threshold(8.0) must still click");

    // Tab: 9 pt move crosses drag_threshold(8.0) -> promotes to Dragging and suppresses click.
    rt.state.selected.clear();
    rt.pointer_move(tx, ty);
    rt.pointer_down(tx, ty);
    rt.pointer_move(tx + 9.0, ty);
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.state.drag.phase(), TabDragPhase::Dragging(TabDragMode::Reorder { from: 0, .. })));
    rt.pointer_move(tx, ty);
    rt.pointer_up(tx, ty);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.selected.is_empty(), "drag past drag_threshold(8.0) suppresses click");

    // Group header: 6 pt move stays Pressed and fires on_group_press; 9 pt move promotes to group Dragging.
    let r_grp = rect_of(&rt, "g-grp");
    let (gx, gy) = (r_grp[0] + r_grp[2] / 2.0, r_grp[1] + r_grp[3] / 2.0);
    rt.pointer_move(gx, gy);
    rt.pointer_down(gx, gy);
    rt.pointer_move(gx + 6.0, gy);
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.state.drag.group_phase(), TabGroupDragPhase::Pressed { id } if id == "grp"));
    rt.pointer_up(gx + 6.0, gy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.group_presses, ["grp"], "6 pt slip on group header within drag_threshold(8.0) must still press");

    rt.state.group_presses.clear();
    rt.pointer_move(gx, gy);
    rt.pointer_down(gx, gy);
    rt.pointer_move(gx + 9.0, gy);
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.state.drag.group_phase(), TabGroupDragPhase::Dragging(TabGroupDragMode::Reorder { id, .. }) if id == "grp"));
    rt.pointer_move(gx, gy);
    rt.pointer_up(gx, gy);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.group_presses.is_empty(), "group drag past drag_threshold(8.0) suppresses group press");

    // Default (None): 4.5 pt still promotes at 4.0 pt.
    rt.update(|s, _| s.threshold = None);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(tx, ty);
    rt.pointer_down(tx, ty);
    rt.pointer_move(tx + 4.5, ty);
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.state.drag.phase(), TabDragPhase::Dragging(TabDragMode::Reorder { from: 0, .. })));
    rt.pointer_up(tx + 4.5, ty);
    rt.frame(1.0 / 60.0);

    // Non-finite and negative thresholds clamp safely to 0.0.
    for raw in [-5.0, f32::NAN, f32::INFINITY] {
        rt.update(|s, _| s.threshold = Some(raw));
        rt.frame(1.0 / 60.0);
        rt.pointer_move(tx, ty);
        rt.pointer_down(tx, ty);
        rt.pointer_move(tx + 0.5, ty);
        rt.frame(1.0 / 60.0);
        assert!(matches!(rt.state.drag.phase(), TabDragPhase::Dragging(TabDragMode::Reorder { from: 0, .. })));
        rt.pointer_up(tx + 0.5, ty);
        rt.frame(1.0 / 60.0);
    }
}

#[test]
fn shrink_then_scroll_intrinsic_widths_lazy_over_band_past_does_not_double_shrink() {
    const COUNT: usize = 50;

    struct S {
        viewport: f32,
        tick: u32,
    }

    fn view(s: &S, _: &mut rune::Cx<S>) -> El {
        let _ = s.tick;
        let k = Kit::neutral(true);
        let slots: Vec<TabSlot<'static>> = (0..COUNT)
            .map(|i| TabSlot::new(format!("t{i}")))
            .collect();
        let strip = TabStrip::new("lazy-strip", TabOrientation::Horizontal)
            .overflow(TabOverflow::ShrinkThenScroll {
                min_width: 28.0,
                max_width: 224.0,
                pinned_width: 36.0,
                fade_width: 24.0,
            })
            .intrinsic_widths(true)
            .viewport_width(Some(s.viewport))
            .lazy_tabs(slots, |i| {
                let title = if i % 2 == 0 { "A" } else { "Long Document Title" };
                TabItem::new(format!("t{i}"), title)
            })
            .on_close(|_: &mut S, _, _| {})
            .build(&k);
        col().size(800.0, 80.0).child(strip)
    }

    let mut rt = rune::Runtime::new(
        S { viewport: 3600.0, tick: 0 },
        view,
        (800.0, 80.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    // One rebuild after initial band measurement stabilizes natural cache for the visible band.
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let w_short_1 = rect_of(&rt, "t-t0")[2];
    let w_long_1 = rect_of(&rt, "t-t1")[2];
    assert!(w_short_1 > 28.0 && w_long_1 > w_short_1, "actively shrunk: short={w_short_1}, long={w_long_1}");

    // Repeated rebuilds must never reuse shrunk layout widths as natural widths or double-shrink.
    for _ in 0..8 {
        rt.update(|s, _| s.tick += 1);
        rt.frame(1.0 / 60.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
    }
    let w_short_2 = rect_of(&rt, "t-t0")[2];
    let w_long_2 = rect_of(&rt, "t-t1")[2];
    assert!((w_short_2 - w_short_1).abs() < 0.01, "short tab drifted: {w_short_1} -> {w_short_2}");
    assert!((w_long_2 - w_long_1).abs() < 0.01, "long tab drifted: {w_long_1} -> {w_long_2}");

    // Shrinking down to min_width and expanding back recovers full natural widths from the cache.
    rt.update(|s, _| s.viewport = 400.0);
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert_eq!(rect_of(&rt, "t-t0")[2], 28.0);
    assert_eq!(rect_of(&rt, "t-t1")[2], 28.0);

    rt.update(|s, _| s.viewport = 12_000.0);
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert!(rect_of(&rt, "t-t1")[2] > w_long_1 + 20.0, "cached natural width must recover when viewport widens");
}

#[test]
fn shrink_then_scroll_intrinsic_widths_sanitizes_non_finite_and_inverted_bounds() {
    struct S {
        viewport: f32,
        min_w: f32,
        max_w: f32,
        pinned_w: f32,
    }

    fn view(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let strip = TabStrip::new("bounds-strip", TabOrientation::Horizontal)
            .overflow(TabOverflow::ShrinkThenScroll {
                min_width: s.min_w,
                max_width: s.max_w,
                pinned_width: s.pinned_w,
                fade_width: 16.0,
            })
            .intrinsic_widths(true)
            .viewport_width(Some(s.viewport))
            .tabs([
                TabItem::new("pin", "P").pinned(true),
                TabItem::new("short", "Hi"),
                TabItem::new("long", "Long Document Name For Bounds Validation"),
            ])
            .on_close(|_: &mut S, _, _| {})
            .build(&k);
        col().size(800.0, 80.0).child(strip)
    }

    let mut rt = rune::Runtime::new(
        S { viewport: 800.0, min_w: 28.0, max_w: 224.0, pinned_w: 36.0 },
        view,
        (800.0, 80.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let cases = [
        (f32::INFINITY, 224.0, 36.0),
        (f32::NEG_INFINITY, 224.0, 36.0),
        (28.0, f32::INFINITY, 36.0),
        (28.0, f32::NAN, 36.0),
        (f32::NAN, 224.0, 36.0),
        (200.0, 100.0, 36.0),
        (-20.0, -5.0, f32::NAN),
        (f32::INFINITY, f32::NAN, f32::INFINITY),
    ];
    for (min_w, max_w, pinned_w) in cases {
        for viewport in [60.0, 800.0] {
            rt.update(|s, _| {
                s.viewport = viewport;
                s.min_w = min_w;
                s.max_w = max_w;
                s.pinned_w = pinned_w;
            });
            rt.frame(1.0 / 60.0);
            rt.settle_all();
            rt.frame(1.0 / 60.0);
            for key in ["t-pin", "t-short", "t-long"] {
                let w = rect_of(&rt, key)[2];
                assert!(
                    w.is_finite() && w >= 0.0,
                    "bounds ({min_w:?}, {max_w:?}, {pinned_w:?}) vp={viewport} {key} produced non-finite width {w}"
                );
            }
            if min_w == 200.0 && max_w == 100.0 {
                assert_eq!(rect_of(&rt, "t-short")[2], 200.0, "min_width wins when inverted");
                assert_eq!(rect_of(&rt, "t-long")[2], 200.0, "min_width wins when inverted");
            }
        }
    }
}

#[test]
fn drag_threshold_gates_tear_out_for_tabs_and_group_headers() {
    struct S {
        drag: TabDragState,
    }

    fn view(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let strip = TabStrip::new("tear-strip", TabOrientation::Horizontal)
            .viewport_width(Some(600.0))
            .drag_threshold(50.0)
            .tear_out(Some(TearOutSpec::default()))
            .tabs([
                TabItem::new("t0", "Alpha"),
                TabItem::new("t1", "Beta"),
                TabItem::new("t2", "Gamma"),
            ])
            .groups([TabGroup::new("grp", 0..2, el().size(60.0, 24.0), 60.0)])
            .drag_state(&s.drag, |s: &mut S| &mut s.drag)
            .on_reorder(|_: &mut S, _, _| {})
            .on_group_reorder(|_: &mut S, _, _| {})
            .build(&k);
        col().size(600.0, 200.0).child(strip)
    }

    let mut rt = rune::Runtime::new(
        S { drag: TabDragState::new() },
        view,
        (600.0, 200.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    // Tab: 40 pt across exceeds default 36 pt detach_distance but stays below drag_threshold(50.0).
    let r_tab = rect_of(&rt, "t-t0");
    let (tx, ty) = (r_tab[0] + r_tab[2] / 2.0, r_tab[1] + r_tab[3] / 2.0);
    rt.pointer_move(tx, ty);
    rt.pointer_down(tx, ty);
    rt.pointer_move(tx, ty + 40.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.drag.torn_out(), "40 pt travel below drag_threshold(50.0) must not tear out tab");
    assert!(matches!(rt.state.drag.phase(), TabDragPhase::Pressed { index: 0, .. }));

    rt.pointer_move(tx, ty + 52.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drag.torn_out(), "52 pt travel past drag_threshold(50.0) tears out tab");
    rt.pointer_up(tx, ty + 52.0);
    rt.frame(1.0 / 60.0);

    // Group header: same gate applies before detaching a tab group.
    let r_grp = rect_of(&rt, "g-grp");
    let (gx, gy) = (r_grp[0] + r_grp[2] / 2.0, r_grp[1] + r_grp[3] / 2.0);
    rt.pointer_move(gx, gy);
    rt.pointer_down(gx, gy);
    rt.pointer_move(gx, gy + 40.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.drag.torn_out(), "40 pt travel below drag_threshold(50.0) must not tear out group");
    assert!(matches!(rt.state.drag.group_phase(), TabGroupDragPhase::Pressed { id } if id == "grp"));

    rt.pointer_move(gx, gy + 52.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drag.torn_out(), "52 pt travel past drag_threshold(50.0) tears out group");
    assert_eq!(rt.state.drag.torn_out_group(), Some("grp"));
    rt.pointer_up(gx, gy + 52.0);
    rt.frame(1.0 / 60.0);
}

#[test]
fn italic_tab_item_styles_and_measures_only_its_title() {
    const TITLE: &str = "PreviewDocumentTitle.rs";

    fn view(_: &(), _: &mut rune::Cx<()>) -> El {
        let k = Kit::neutral(true);
        let horiz = TabStrip::<()>::new("h", TabOrientation::Horizontal)
            .overflow(TabOverflow::Scroll { fade_width: 16.0 })
            .tab_max_width(400.0)
            .viewport_width(Some(900.0))
            .overflow_chevrons(false)
            .on_close(|_, _, _| {})
            .tabs([
                TabItem::new("plain", TITLE),
                TabItem::new("preview", TITLE).italic(true),
                TabItem::new("explicit-off", TITLE).italic(true).italic(false),
            ])
            .build(&k);
        let vert = TabStrip::<()>::new("v", TabOrientation::Vertical)
            .tabs([
                TabItem::new("v-preview", TITLE).subtitle("workspace").italic(true),
                TabItem::new("v-plain", TITLE).subtitle("workspace"),
            ])
            .build(&k);
        col().size(900.0, 300.0).child(horiz).child(vert)
    }

    let k = Kit::neutral(true);
    let mut rt = rune::Runtime::new((), view, (900.0, 300.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let title_labels = |tab_key: &str| -> Vec<bool> {
        let needle = format!("/{tab_key}/");
        rt.elements()
            .into_iter()
            .filter(|e| matches!(e.key.as_deref(), Some("label" | "label-rest")) && e.path.contains(&needle))
            .map(|e| e.text_style.expect("title label text_style").italic)
            .collect()
    };

    // Content-width closable tabs mount both `label-rest` and `label`; both match `italic`.
    assert_eq!(title_labels("t-plain"), vec![false, false]);
    assert_eq!(title_labels("t-preview"), vec![true, true]);
    assert_eq!(title_labels("t-explicit-off"), vec![false, false]);

    // Intrinsic width uses the italic title font for preview tabs and the upright font otherwise.
    let base_font = tab::title_font(&k);
    let want_plain = tab::intrinsic_width(TITLE, true, false, base_font, &k);
    let want_italic = tab::intrinsic_width(TITLE, true, false, base_font.italic(), &k);
    assert!((rect_of(&rt, "t-plain")[2] - want_plain).abs() < 0.01);
    assert!((rect_of(&rt, "t-preview")[2] - want_italic).abs() < 0.01);
    assert!((rect_of(&rt, "t-explicit-off")[2] - want_plain).abs() < 0.01);

    // Vertical two-line tabs italicize only the title, keeping the subtitle upright.
    assert_eq!(title_labels("t-v-preview"), vec![true]);
    assert!(!child_of(&rt, "t-v-preview", "subtitle").text_style.expect("subtitle text_style").italic);
    assert_eq!(title_labels("t-v-plain"), vec![false]);
    assert!(!child_of(&rt, "t-v-plain", "subtitle").text_style.expect("subtitle text_style").italic);
}

#[test]
fn title_font_styles_and_measures_titles_and_composes_with_italic() {
    const TITLE: &str = "TitlebarDocumentTab.rs";
    const CUSTOM: rune::TextStyle = rune::TextStyle::new(12.0, 400.0).lh(16.0);

    fn view(_: &(), _: &mut rune::Cx<()>) -> El {
        let k = Kit::neutral(true);
        let default_strip = TabStrip::<()>::new("def", TabOrientation::Horizontal)
            .overflow(TabOverflow::Scroll { fade_width: 16.0 })
            .tab_max_width(400.0)
            .viewport_width(Some(900.0))
            .overflow_chevrons(false)
            .on_close(|_, _, _| {})
            .tabs([TabItem::new("def-plain", TITLE)])
            .build(&k);
        let custom_horiz = TabStrip::<()>::new("cust-h", TabOrientation::Horizontal)
            .overflow(TabOverflow::Scroll { fade_width: 16.0 })
            .tab_max_width(400.0)
            .viewport_width(Some(900.0))
            .overflow_chevrons(false)
            .title_font(CUSTOM)
            .on_close(|_, _, _| {})
            .tabs([
                TabItem::new("cust-plain", TITLE),
                TabItem::new("cust-italic", TITLE).italic(true),
            ])
            .build(&k);
        let custom_vert = TabStrip::<()>::new("cust-v", TabOrientation::Vertical)
            .title_font(CUSTOM)
            .tabs([
                TabItem::new("cust-v-plain", TITLE).subtitle("workspace"),
                TabItem::new("cust-v-italic", TITLE).subtitle("workspace").italic(true),
            ])
            .build(&k);
        col().size(900.0, 400.0).child(default_strip).child(custom_horiz).child(custom_vert)
    }

    let k = Kit::neutral(true);
    let mut rt = rune::Runtime::new((), view, (900.0, 400.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let want = |f: rune::TextStyle| (f.size, f.weight, f.line_px(), f.tracking, f.italic);
    let title_styles = |tab_key: &str| -> Vec<(f32, f32, f32, f32, bool)> {
        let needle = format!("/{tab_key}/");
        rt.elements()
            .into_iter()
            .filter(|e| matches!(e.key.as_deref(), Some("label" | "label-rest")) && e.path.contains(&needle))
            .map(|e| {
                let s = e.text_style.expect("title label text_style");
                (s.size, s.weight, s.line_height, s.tracking, s.italic)
            })
            .collect()
    };

    // Unset title_font keeps the kit's default title font and measured width.
    let default_font = tab::title_font(&k);
    assert_eq!(title_styles("t-def-plain"), vec![want(default_font), want(default_font)]);

    // Custom title_font applies to drawn labels (both rest and hover) and composes with italic.
    assert_eq!(title_styles("t-cust-plain"), vec![want(CUSTOM), want(CUSTOM)]);
    assert_eq!(title_styles("t-cust-italic"), vec![want(CUSTOM.italic()), want(CUSTOM.italic())]);

    // Intrinsic measurement uses the custom font (and its italic variant) and differs from default.
    let want_def = tab::intrinsic_width(TITLE, true, false, default_font, &k);
    let want_custom = tab::intrinsic_width(TITLE, true, false, CUSTOM, &k);
    let want_custom_italic = tab::intrinsic_width(TITLE, true, false, CUSTOM.italic(), &k);
    assert_ne!(want_custom, want_def);
    let got_def = rect_of(&rt, "t-def-plain")[2];
    let got_custom = rect_of(&rt, "t-cust-plain")[2];
    let got_custom_italic = rect_of(&rt, "t-cust-italic")[2];
    assert!((got_def - want_def).abs() < 0.01, "default tab width got {got_def}, want {want_def}");
    assert!((got_custom - want_custom).abs() < 0.01, "custom tab width got {got_custom}, want {want_custom}");
    assert!(
        (got_custom_italic - want_custom_italic).abs() < 0.01,
        "custom italic tab width got {got_custom_italic}, want {want_custom_italic}",
    );

    // Vertical two-line tabs apply title_font only to titles; subtitles stay on k.ty.ui_compact.
    assert_eq!(title_styles("t-cust-v-plain"), vec![want(CUSTOM)]);
    assert_eq!(title_styles("t-cust-v-italic"), vec![want(CUSTOM.italic())]);
    let sub_metrics = |tab_key: &str| {
        let s = child_of(&rt, tab_key, "subtitle").text_style.expect("subtitle text_style");
        (s.size, s.weight, s.line_height, s.tracking, s.italic)
    };
    assert_eq!(sub_metrics("t-cust-v-plain"), want(k.ty.ui_compact));
    assert_eq!(sub_metrics("t-cust-v-italic"), want(k.ty.ui_compact));
}
