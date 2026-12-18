use std::rc::Rc;

use rune::{Cx, El, Env, Runtime, Transition, col, el, row, text};

use crate::{
    Combobox, ComboboxEvent, ComboboxOption, ComboboxState, DEFAULT_MARGIN, ErasedCombobox,
    FloatingPlacement, HoverCard, Lens, Menu, MenuItem, Placement, Popover, Select, SelectOption,
    Tooltip, pin_lens, root,
};

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn xywh_to_edges(r: [f32; 4]) -> [f32; 4] {
    [r[0], r[1], r[0] + r[2], r[1] + r[3]]
}

#[test]
fn floating_placement_apply_clamps_margin_and_matches_compute() {
    #[derive(Clone, Copy)]
    struct Case {
        anchor_x: f32,
        anchor_y: f32,
        margin: f32,
        fit: bool,
    }

    fn view(s: &Case, _: &mut Cx<Case>) -> El {
        let fp = FloatingPlacement::new(Placement::BottomStart)
            .margin(s.margin)
            .fit(s.fit);
        let panel = fp.apply(el().key("panel").size(100.0, 40.0), "anchor");
        col()
            .size(320.0, 240.0)
            .child(el().key("anchor").absolute(s.anchor_x, s.anchor_y).size(40.0, 10.0))
            .child(panel)
    }

    let run = |case: Case| {
        let mut rt = Runtime::new(case, view, (320.0, 240.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.presented("panel").expect("panel presented").0
    };

    assert_eq!(FloatingPlacement::new(Placement::BottomStart).margin_points(), DEFAULT_MARGIN);
    assert_eq!(FloatingPlacement::new(Placement::BottomStart).margin(24.0).margin_points(), 24.0);
    assert_eq!(FloatingPlacement::new(Placement::BottomStart).margin(0.0).margin_points(), 0.0);
    assert_eq!(FloatingPlacement::new(Placement::BottomStart).margin(-5.0).margin_points(), 0.0);
    assert_eq!(FloatingPlacement::new(Placement::BottomStart).margin(f32::NAN).margin_points(), 0.0);
    assert_eq!(FloatingPlacement::new(Placement::BottomStart).margin(f32::INFINITY).margin_points(), 0.0);

    // Near top-left edge: margin(24.0) clamps both x and y to 24.0 pt and matches compute().
    let fp24 = FloatingPlacement::new(Placement::BottomStart).margin(24.0);
    let expected24 = fp24.compute([0.0, 0.0, 40.0, 10.0], (100.0, 40.0), (320.0, 240.0)).rect;
    let r24 = run(Case { anchor_x: 0.0, anchor_y: 0.0, margin: 24.0, fit: true });
    assert_eq!(r24, [24.0, 24.0, 100.0, 40.0]);
    assert_eq!(xywh_to_edges(r24), expected24);

    // Near top-right edge with fit(false): margin(24.0) clamps right edge to 320 - 24 = 296.
    let expected_right = fp24.compute([280.0, 0.0, 320.0, 10.0], (100.0, 40.0), (320.0, 240.0)).rect;
    let r_right = run(Case { anchor_x: 280.0, anchor_y: 0.0, margin: 24.0, fit: false });
    assert_eq!(xywh_to_edges(r_right), expected_right);
    assert_eq!(r_right[0] + r_right[2], 296.0);

    // margin(0.0) allows flush 0.0 pt placement against the window edge.
    let r0 = run(Case { anchor_x: 0.0, anchor_y: 0.0, margin: 0.0, fit: true });
    assert_eq!(r0, [0.0, 14.0, 100.0, 40.0]);

    // margin(f32::NAN) sanitizes to 0.0 pt (not default 8.0 pt).
    let r_nan = run(Case { anchor_x: 0.0, anchor_y: 0.0, margin: f32::NAN, fit: true });
    assert_eq!(r_nan, [0.0, 14.0, 100.0, 40.0]);
}

#[derive(Clone, Copy)]
enum HookMode {
    TransitionNoneOnly,
    TransitionNoneThenWrapOpacity,
    TransitionOpacityThenWrapNone,
}

fn assert_overlay_margin_and_hooks<S: 'static>(
    init: S,
    view: fn(&S, &mut Cx<S>) -> El,
    set_open: fn(&mut S, bool),
    content_key: &str,
    expected_margin: f32,
    mode: HookMode,
) {
    let mut rt = Runtime::new(init, view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.update(|s, tx| {
        set_open(s, true);
        tx.animated();
    });
    rt.frame(1.0 / 60.0);

    let (rect, opacity) = rt
        .presented(content_key)
        .unwrap_or_else(|| panic!("missing presented overlay {content_key:?}"));
    assert_eq!(rect[0], expected_margin, "{content_key} left margin: {rect:?}");
    assert_eq!(rect[1], expected_margin, "{content_key} top margin: {rect:?}");

    let info = find_el(&rt, content_key);
    match mode {
        HookMode::TransitionNoneOnly => {
            assert!((opacity - 1.0).abs() < 1e-3, "{content_key}: Transition::none must open at opacity 1.0, got {opacity}");
            assert_eq!(info.test_id, None);
        }
        HookMode::TransitionNoneThenWrapOpacity => {
            assert!(opacity < 1.0, "{content_key}: wrap_anchored Transition::opacity must override .transition(none), got {opacity}");
            assert_eq!(info.test_id.as_deref(), Some("wrapped-opacity"));
        }
        HookMode::TransitionOpacityThenWrapNone => {
            assert!((opacity - 1.0).abs() < 1e-3, "{content_key}: wrap_anchored Transition::none must override .transition(opacity), got {opacity}");
            assert_eq!(info.test_id.as_deref(), Some("wrapped-none"));
        }
    }
}

#[test]
fn popover_margin_and_transition_wrap_order() {
    struct State {
        open: bool,
        mode: HookMode,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut pop = Popover::new("pop")
            .open(s.open)
            .margin(20.0)
            .placement(Placement::BottomStart)
            .trigger(row().size(40.0, 10.0))
            .content(col().size(120.0, 40.0));
        pop = match s.mode {
            HookMode::TransitionNoneOnly => pop.transition(Transition::none()),
            HookMode::TransitionNoneThenWrapOpacity => pop
                .transition(Transition::none())
                .wrap_anchored(|a| a.transition(Transition::opacity()).test_id("wrapped-opacity")),
            HookMode::TransitionOpacityThenWrapNone => pop
                .transition(Transition::opacity())
                .wrap_anchored(|a| a.transition(Transition::none()).test_id("wrapped-none")),
        };
        let mut layer = Vec::new();
        let trigger = pop.build(&mut layer);
        root(col().w_full().h_full().child(trigger), layer)
    }

    for mode in [
        HookMode::TransitionNoneOnly,
        HookMode::TransitionNoneThenWrapOpacity,
        HookMode::TransitionOpacityThenWrapNone,
    ] {
        assert_overlay_margin_and_hooks(
            State { open: false, mode },
            view,
            |s, open| s.open = open,
            "pop-content",
            20.0,
            mode,
        );
    }
}

#[test]
fn select_margin_and_transition_wrap_order_combined_and_split() {
    struct State {
        open: bool,
        split: bool,
        mode: HookMode,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let opts = [SelectOption::new("a", "Alpha")];
        let mut sel = Select::new("sel")
            .options(&opts)
            .open(s.open)
            .margin(20.0)
            .trigger(row().size(40.0, 10.0))
            .surface(col().size(120.0, 40.0))
            .render_option(|o| row().size(100.0, 20.0).child(text(o.label).a11y_hidden()));
        sel = match s.mode {
            HookMode::TransitionNoneOnly => sel.transition(Transition::none()),
            HookMode::TransitionNoneThenWrapOpacity => sel
                .transition(Transition::none())
                .wrap_anchored(|a| a.transition(Transition::opacity()).test_id("wrapped-opacity")),
            HookMode::TransitionOpacityThenWrapNone => sel
                .transition(Transition::opacity())
                .wrap_anchored(|a| a.transition(Transition::none()).test_id("wrapped-none")),
        };
        let mut layer = Vec::new();
        let trigger = if s.split {
            let t = Select::new("sel")
                .options(&opts)
                .open(s.open)
                .trigger(row().size(40.0, 10.0))
                .build_trigger();
            sel.build_overlay(&mut layer);
            t
        } else {
            sel.build(&mut layer)
        };
        root(col().w_full().h_full().child(trigger), layer)
    }

    for split in [false, true] {
        for mode in [
            HookMode::TransitionNoneOnly,
            HookMode::TransitionNoneThenWrapOpacity,
            HookMode::TransitionOpacityThenWrapNone,
        ] {
            assert_overlay_margin_and_hooks(
                State { open: false, split, mode },
                view,
                |s, open| s.open = open,
                "sel-content",
                20.0,
                mode,
            );
        }
    }
}

#[test]
fn combobox_and_erased_combobox_margin_and_transition_wrap_order() {
    struct State {
        combo: ComboboxState,
        split: bool,
        erased: bool,
        mode: HookMode,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let opts = [ComboboxOption::new("a", "Alpha")];
        let mut layer = Vec::new();
        let trigger = if s.erased {
            let lens: Lens<ComboboxState> =
                Rc::new(pin_lens(|st| &mut st.downcast::<State>().combo));
            let mut cb = ErasedCombobox::new("cb", &s.combo, &opts, Rc::clone(&lens))
                .margin(20.0)
                .trigger(row().size(40.0, 10.0))
                .surface(col().size(120.0, 60.0));
            cb = match s.mode {
                HookMode::TransitionNoneOnly => cb.transition(Transition::none()),
                HookMode::TransitionNoneThenWrapOpacity => cb
                    .transition(Transition::none())
                    .wrap_anchored(|a| a.transition(Transition::opacity()).test_id("wrapped-opacity")),
                HookMode::TransitionOpacityThenWrapNone => cb
                    .transition(Transition::opacity())
                    .wrap_anchored(|a| a.transition(Transition::none()).test_id("wrapped-none")),
            };
            if s.split {
                let t = ErasedCombobox::new("cb", &s.combo, &opts, lens)
                    .trigger(row().size(40.0, 10.0))
                    .build_trigger();
                cb.build_overlay(&mut layer);
                t
            } else {
                cb.build(&mut layer)
            }
        } else {
            let mut cb = Combobox::new("cb", &s.combo, &opts, |st: &mut State| &mut st.combo)
                .margin(20.0)
                .trigger(row().size(40.0, 10.0))
                .surface(col().size(120.0, 60.0));
            cb = match s.mode {
                HookMode::TransitionNoneOnly => cb.transition(Transition::none()),
                HookMode::TransitionNoneThenWrapOpacity => cb
                    .transition(Transition::none())
                    .wrap_anchored(|a| a.transition(Transition::opacity()).test_id("wrapped-opacity")),
                HookMode::TransitionOpacityThenWrapNone => cb
                    .transition(Transition::opacity())
                    .wrap_anchored(|a| a.transition(Transition::none()).test_id("wrapped-none")),
            };
            if s.split {
                let t = Combobox::new("cb", &s.combo, &opts, |st: &mut State| &mut st.combo)
                    .trigger(row().size(40.0, 10.0))
                    .build_trigger();
                cb.build_overlay(&mut layer);
                t
            } else {
                cb.build(&mut layer)
            }
        };
        root(col().w_full().h_full().child(trigger), layer)
    }

    for erased in [false, true] {
        for split in [false, true] {
            for mode in [
                HookMode::TransitionNoneOnly,
                HookMode::TransitionNoneThenWrapOpacity,
                HookMode::TransitionOpacityThenWrapNone,
            ] {
                assert_overlay_margin_and_hooks(
                    State { combo: ComboboxState::default(), split, erased, mode },
                    view,
                    |s, open| {
                        if open {
                            s.combo.step(ComboboxEvent::Toggle { current: None });
                        } else {
                            s.combo.close();
                        }
                    },
                    "cb-content",
                    20.0,
                    mode,
                );
            }
        }
    }
}

#[test]
fn tooltip_hover_card_and_menu_propagate_margin() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut layer = Vec::new();
        let tip = Tooltip::new("tip")
            .open(true)
            .placement(Placement::BottomStart)
            .margin(20.0)
            .trigger(row().size(40.0, 10.0))
            .content(col().size(80.0, 20.0))
            .build(&mut layer);
        let card = HoverCard::new("hc")
            .open(true)
            .placement(Placement::BottomStart)
            .margin(20.0)
            .trigger(row().size(40.0, 10.0))
            .content(col().size(80.0, 20.0))
            .build(&mut layer);
        let menu = Menu::new("mn")
            .open(true)
            .placement(Placement::BottomStart)
            .margin(20.0)
            .trigger(row().size(40.0, 10.0))
            .container(col().size(80.0, 24.0))
            .item(MenuItem::new("a", "Alpha"))
            .build_anchored(&mut layer);
        root(col().w_full().h_full().child(tip).child(card).child(menu), layer)
    }

    let mut rt = Runtime::new((), view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    for key in ["tip-tooltip", "hc-card", "mn-content"] {
        let (rect, _) = rt.presented(key).unwrap_or_else(|| panic!("missing {key:?}"));
        assert_eq!(rect[0], 20.0, "{key} left margin must clamp to 20.0: {rect:?}");
    }
}

#[test]
fn floating_placement_apply_rect_matches_compute_with_margin_round_and_boundary() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let pane = el().key("pane").absolute(40.0, 20.0).size(220.0, 180.0);
        let p_window = FloatingPlacement::new(Placement::BottomStart)
            .gap(6.0)
            .margin(12.0)
            .round(true)
            .fit(false)
            .apply_rect(el().key("p-win").size(80.0, 30.0), [4.5, 40.5, 20.0, 10.0]);
        let p_bounded = FloatingPlacement::new(Placement::RightStart)
            .gap(4.0)
            .margin(8.0)
            .boundary("pane")
            .apply_rect(el().key("p-bound").size(100.0, 40.0), [210.0, 60.0, 20.0, 20.0]);
        col().size(320.0, 240.0).child(pane).child(p_window).child(p_bounded)
    }

    let mut rt = Runtime::new((), view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let win_r = find_el(&rt, "p-win").target;
    assert_eq!(win_r, [12.0, 57.0, 80.0, 30.0]);

    // Pane is x=40..260 -> RightStart at 234..334 overflows 252, flips Left to 210 - 100 - 4 = 106.
    let bound_r = find_el(&rt, "p-bound").target;
    assert_eq!(bound_r, [106.0, 60.0, 100.0, 40.0]);
}

#[test]
fn floating_placement_scope_accessor_empty_clear_and_modal_hit_scoping() {
    let default_fp = FloatingPlacement::new(Placement::BottomStart);
    assert_eq!(default_fp.scope_key(), None);

    let scoped_fp = default_fp.clone().scope("dlg-field");
    assert_eq!(scoped_fp.scope_key(), Some("dlg-field"));
    assert_eq!(
        scoped_fp.clone().gap(6.0).margin(12.0).boundary("pane").scope_key(),
        Some("dlg-field")
    );
    assert_eq!(scoped_fp.scope("").scope_key(), None);

    struct S {
        clicks: usize,
        open: bool,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        let mut layer = Vec::new();
        // Mount scoped rect-anchored surfaces before the modal to verify layer lift + live hits.
        let scoped_panel = FloatingPlacement::new(Placement::BottomStart)
            .gap(4.0)
            .fit(false)
            .scope("dlg-field")
            .apply_rect(
                col().key("scoped-pop").size(100.0, 40.0).child(
                    el().key("scoped-btn")
                        .size(100.0, 40.0)
                        .on_press(|s: &mut S| s.clicks += 1),
                ),
                [120.0, 80.0, 2.0, 16.0],
            );
        let unscoped_panel = FloatingPlacement::new(Placement::BottomStart)
            .gap(4.0)
            .fit(false)
            .apply_rect(
                col().key("unscoped-pop").size(60.0, 30.0).child(
                    el().key("unscoped-btn").size(60.0, 30.0).on_press(|_: &mut S| {}),
                ),
                [10.0, 10.0, 2.0, 16.0],
            );
        Tooltip::new("scoped-tip")
            .open(true)
            .anchor_rect([120.0, 80.0, 2.0, 16.0])
            .scope("dlg-field")
            .placement(Placement::TopStart)
            .content(el().size(80.0, 24.0))
            .build_overlay(&mut layer);
        HoverCard::new("scoped-hc")
            .open(true)
            .anchor_rect([120.0, 120.0, 2.0, 16.0])
            .scope("dlg-field")
            .content(el().size(80.0, 24.0))
            .build_overlay(&mut layer);
        let _pop = Popover::new("scoped-p")
            .scope("dlg-field")
            .trigger(el().size(10.0, 10.0))
            .content(el().size(10.0, 10.0))
            .build(&mut layer);

        let modal = col()
            .key("dlg")
            .absolute(80.0, 40.0)
            .size(240.0, 180.0)
            .role("dialog")
            .label("Modal")
            .modal(true, |s: &mut S| s.open = false)
            .child(el().key("dlg-field").size(160.0, 30.0));
        let base = col()
            .size(400.0, 300.0)
            .child(scoped_panel)
            .child(unscoped_panel)
            .child(modal);
        root(base, layer)
    }

    let mut rt = Runtime::new(S { clicks: 0, open: true }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    assert!(!find_el(&rt, "scoped-btn").inert, "scoped apply_rect overlay stays live inside modal");
    assert!(find_el(&rt, "unscoped-btn").inert, "unscoped apply_rect overlay stays inert outside modal");
    assert!(!find_el(&rt, "scoped-tip-tooltip").inert, "Tooltip::scope keeps anchor_rect tooltip live inside modal");
    assert!(!find_el(&rt, "scoped-hc-card").inert, "HoverCard::scope keeps anchor_rect hover card live inside modal");

    let r = find_el(&rt, "scoped-btn").target;
    rt.pointer_down(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1, "clicking scoped rect overlay inside modal must fire press");
    assert!(rt.state.open, "clicking scoped rect overlay must not dismiss enclosing modal");
}

#[test]
fn floating_builder_setters_and_combobox_facade_expose_scope() {
    #[derive(Default)]
    struct S {
        combo: ComboboxState,
    }
    let opts = [ComboboxOption::new("a", "Alpha")];
    let state = ComboboxState::default();
    let mut layer = Vec::new();
    let _cb = Combobox::<S>::new("cb-scope", &state, &opts, |s| &mut s.combo)
        .scope("modal-anchor")
        .placement(Placement::TopStart)
        .build(&mut layer);
    let _sel = Select::new("sel-scope")
        .scope("modal-anchor")
        .option(SelectOption::new("a", "Alpha"))
        .trigger(row().size(40.0, 20.0))
        .build(&mut layer);
    let _menu = Menu::new("mn-scope")
        .scope("modal-anchor")
        .trigger(row().size(40.0, 20.0))
        .item(MenuItem::new("a", "Alpha"))
        .build_anchored(&mut layer);
}

#[test]
fn floating_compute_in_sanitizes_non_finite_inputs_and_centers_in_f64() {
    let sanitized = FloatingPlacement::new(Placement::BottomStart).compute_in(
        [f32::NAN; 4],
        (f32::NAN, f32::INFINITY),
        [f32::NAN, f32::NEG_INFINITY, f32::INFINITY, f32::NAN],
    );
    assert_eq!(sanitized.rect, [8.0, 8.0, 8.0, 8.0]);

    let neg = FloatingPlacement::new(Placement::BottomStart).compute_in(
        [f32::INFINITY, 0.0, f32::NEG_INFINITY, 10.0],
        (-10.0, f32::NEG_INFINITY),
        [0.0, 0.0, 200.0, 200.0],
    );
    assert!(neg.rect.iter().all(|v| v.is_finite()));
    assert_eq!(neg.rect[2] - neg.rect[0], 0.0);
    assert_eq!(neg.rect[3] - neg.rect[1], 0.0);

    // Center alignment computes in f64 so large anchor coordinates do not overflow on lo + hi.
    let big = f32::MAX * 0.75;
    let centered = FloatingPlacement::new(Placement::Bottom)
        .margin(0.0)
        .gap(0.0)
        .flip(false)
        .shift(false)
        .compute_in(
            [big, 0.0, big, 10.0],
            (100.0, 20.0),
            [-f32::MAX, -f32::MAX, f32::MAX, f32::MAX],
        );
    assert!(centered.rect.iter().all(|v| v.is_finite()));
    assert_eq!(centered.rect[0], big);

    // Overflowing bounds + margin stays finite before clamping on both vertical and horizontal paths.
    let clamped_v = FloatingPlacement::new(Placement::BottomStart)
        .margin(f32::MAX)
        .compute_in([0.0, 0.0, 10.0, 10.0], (20.0, 20.0), [f32::MAX; 4]);
    assert_eq!(clamped_v.rect[0], f32::MAX);
    assert_eq!(clamped_v.rect[1], f32::MAX);

    let clamped_h = FloatingPlacement::new(Placement::RightStart)
        .margin(f32::MAX)
        .compute_in([0.0, 0.0, 10.0, 10.0], (20.0, 20.0), [f32::MAX; 4]);
    assert_eq!(clamped_h.rect[0], f32::MAX);
    assert_eq!(clamped_h.rect[1], f32::MAX);
}

#[test]
fn floating_apply_and_apply_rect_forward_flip_flip_align_and_shift() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let locked = FloatingPlacement::new(Placement::BottomStart)
            .gap(4.0)
            .margin(8.0)
            .flip(false)
            .flip_align(false)
            .shift(false)
            .fit(false);
        let default = FloatingPlacement::new(Placement::BottomStart)
            .gap(4.0)
            .margin(8.0)
            .fit(false);
        col()
            .size(400.0, 200.0)
            .child(el().key("btn").absolute(340.0, 170.0).size(40.0, 20.0))
            .child(locked.apply(el().key("p-key").size(100.0, 60.0), "btn"))
            .child(locked.apply_rect(el().key("p-rect").size(100.0, 60.0), [340.0, 170.0, 40.0, 20.0]))
            .child(default.apply(el().key("p-def").size(100.0, 60.0), "btn"))
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.presented("p-key").unwrap().0, [340.0, 194.0, 100.0, 60.0]);
    assert_eq!(rt.presented("p-rect").unwrap().0, [340.0, 194.0, 100.0, 60.0]);
    assert_eq!(rt.presented("p-def").unwrap().0, [280.0, 106.0, 100.0, 60.0]);
}
