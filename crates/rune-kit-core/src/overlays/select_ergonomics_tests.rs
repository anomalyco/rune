use rune::{Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, col};
use rune::rune_json::Value;

use super::{Select, SelectAppearance, SelectOption, listbox_max_height};
use crate::{Kit, Placement, PopupRowMetrics, root};

fn find_el<S>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing live element `{key}`"))
}

fn settled<S: 'static>(state: S, view: fn(&S, &mut Cx<S>) -> El, size: (f32, f32)) -> Runtime<S> {
    let mut rt = Runtime::new(state, view, size, Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    rt
}

fn find_a11y<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
    if node.get("key").and_then(Value::as_str) == Some(key) {
        return Some(node);
    }
    node.get("children")
        .and_then(Value::as_array)
        .and_then(|kids| kids.iter().find_map(|k| find_a11y(k, key)))
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn color_close(actual: Option<Color>, expected: Color) -> bool {
    actual.is_some_and(|c| {
        (c.r - expected.r).abs() < 1e-3
            && (c.g - expected.g).abs() < 1e-3
            && (c.b - expected.b).abs() < 1e-3
            && (c.a - expected.a).abs() < 1e-3
    })
}

#[test]
fn select_boundary_confines_listbox_and_handles_clear_missing_order_and_split() {
    #[derive(Clone, Copy)]
    struct Spec {
        boundary: Option<&'static str>,
        placement_after: bool,
        clear_after: bool,
        split: bool,
    }

    fn view(s: &Spec, _: &mut Cx<Spec>) -> El {
        let k = Kit::neutral(true);
        let opts = ["Alpha", "Beta", "Gamma"];
        let mut sel = Select::new("pick", &opts).current(Some("Alpha")).open(true);
        if !s.placement_after {
            sel = sel.placement(Placement::BottomStart);
        }
        if let Some(b) = s.boundary {
            sel = sel.boundary(b);
        }
        if s.placement_after {
            sel = sel.placement(Placement::BottomStart);
        }
        if s.clear_after {
            sel = sel.boundary("");
        }
        let mut layer = Vec::new();
        let trigger = if s.split {
            let t = Select::new("pick", &opts)
                .current(Some("Alpha"))
                .open(true)
                .build_trigger(&k);
            sel.build_overlay(&k, &mut layer);
            t
        } else {
            sel.build(&k, &mut layer)
        };
        let pane = col().key("pane").w_full().h(180.0).pt(120.0).pl(20.0).child(trigger);
        root(col().w_full().h_full().child(pane), layer)
    }

    let rect_of = |spec: Spec| find_el(&settled(spec, view, (360.0, 340.0)), "pick-content").rect;
    let base = Spec { boundary: None, placement_after: false, clear_after: false, split: false };

    let unbounded = rect_of(base);
    assert!(unbounded[1] + unbounded[3] > 180.5, "unbounded listbox should extend past 180pt pane: {unbounded:?}");

    let bounded = rect_of(Spec { boundary: Some("pane"), ..base });
    assert!(bounded[1] >= -0.5, "bounded listbox top stays inside pane: {bounded:?}");
    assert!(bounded[1] + bounded[3] <= 180.5, "bounded listbox bottom stays inside pane: {bounded:?}");
    assert!(bounded[1] < 120.0, "bounded listbox flips above trigger inside pane: {bounded:?}");

    let after_placement = rect_of(Spec { boundary: Some("pane"), placement_after: true, ..base });
    assert_eq!(after_placement, bounded, ".placement() must preserve .boundary()");

    let split_bounded = rect_of(Spec { boundary: Some("pane"), split: true, ..base });
    assert_eq!(split_bounded, bounded, "split build_overlay must apply the same boundary as build");

    let cleared = rect_of(Spec { boundary: Some("pane"), clear_after: true, ..base });
    assert_eq!(cleared, unbounded, "empty boundary restores full-window clamping");

    let missing = rect_of(Spec { boundary: Some("no-such-pane"), ..base });
    assert_eq!(missing, unbounded, "unmounted boundary key falls back to full window");
}

#[test]
fn select_max_height_overrides_default_and_sanitizes_invalid_values() {
    #[derive(Clone, Copy)]
    struct Spec {
        first: Option<f32>,
        second: Option<f32>,
        split: bool,
    }

    fn view(s: &Spec, _: &mut Cx<Spec>) -> El {
        let k = Kit::neutral(true);
        let opts: Vec<String> = (0..16).map(|i| format!("Option {i:02}")).collect();
        let mut sel = Select::new("tall", &opts).current(Some("Option 00")).open(true);
        if let Some(h) = s.first {
            sel = sel.max_height(h);
        }
        if let Some(h) = s.second {
            sel = sel.max_height(h);
        }
        let mut layer = Vec::new();
        let trigger = if s.split {
            let t = Select::new("tall", &opts)
                .current(Some("Option 00"))
                .open(true)
                .build_trigger(&k);
            sel.build_overlay(&k, &mut layer);
            t
        } else {
            sel.build(&k, &mut layer)
        };
        root(col().w_full().h_full().padding(16.0).child(trigger), layer)
    }

    let height_of = |spec: Spec| {
        let rect = find_el(&settled(spec, view, (400.0, 600.0)), "tall-content").rect;
        assert!(rect.iter().all(|v| v.is_finite()), "listbox rect must stay finite: {rect:?}");
        rect[3]
    };

    let default_h = listbox_max_height(28.0);
    let unset = height_of(Spec { first: None, second: None, split: false });
    assert!((unset - default_h).abs() < 0.5, "default listbox height should be {default_h}, got {unset}");

    let taller = height_of(Spec { first: Some(340.0), second: None, split: false });
    assert!((taller - 340.0).abs() < 0.5, "max_height(340) should grow listbox to ~340pt, got {taller}");
    assert!(taller > unset + 100.0);

    let taller_split = height_of(Spec { first: Some(340.0), second: None, split: true });
    assert!((taller_split - taller).abs() < 0.5, "split build_overlay honours max_height: {taller_split}");

    let shorter = height_of(Spec { first: Some(110.0), second: None, split: false });
    assert!((shorter - 110.0).abs() < 0.5, "max_height(110) should cap listbox at ~110pt, got {shorter}");

    let overridden = height_of(Spec { first: Some(340.0), second: Some(130.0), split: false });
    assert!((overridden - 130.0).abs() < 0.5, "last valid max_height wins: {overridden}");

    for bad in [0.0, -0.0, -24.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let fallback = height_of(Spec { first: Some(340.0), second: Some(bad), split: false });
        assert!(
            (fallback - default_h).abs() < 0.5,
            "invalid max_height({bad:?}) must clear override and fall back to {default_h}, got {fallback}",
        );
    }
}

#[test]
fn select_help_attaches_tooltip_to_trigger_and_ignores_blank_values() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let body = col()
            .w_full()
            .h_full()
            .gap(4.0)
            .child(Select::new("plain", &["A", "B"]).current(Some("A")).build(&k, &mut layer))
            .child(
                Select::new("inline-tip", &["A", "B"])
                    .label("Model")
                    .current(Some("A"))
                    .help("Choose the active model")
                    .build(&k, &mut layer),
            )
            .child(
                Select::new("field-tip", &["A", "B"])
                    .appearance(SelectAppearance::Field)
                    .current(Some("B"))
                    .help("Select a theme")
                    .build(&k, &mut layer),
            )
            .child(
                Select::new("disabled-tip", &["A", "B"])
                    .disabled(true)
                    .help("Locked while syncing")
                    .build(&k, &mut layer),
            )
            .child(
                Select::new("split-tip", &["A", "B"])
                    .help("Split trigger tip")
                    .build_trigger(&k),
            )
            .child(
                Select::new("standalone-tip", &["A", "B"])
                    .help("Standalone trigger tip")
                    .trigger(&k),
            )
            .child(Select::new("empty-tip", &["A"]).help("").build(&k, &mut layer))
            .child(Select::new("spaces-tip", &["A"]).help("   \t\n").build(&k, &mut layer))
            .child(
                Select::new("cleared-tip", &["A"])
                    .help("Will be cleared")
                    .help("  ")
                    .build(&k, &mut layer),
            );
        root(body, layer)
    }

    let rt = settled((), view, (420.0, 420.0));

    assert_eq!(find_el(&rt, "plain-trigger").help, None);
    assert_eq!(find_el(&rt, "inline-tip-trigger").help.as_deref(), Some("Choose the active model"));
    assert_eq!(find_el(&rt, "field-tip-trigger").help.as_deref(), Some("Select a theme"));
    assert_eq!(find_el(&rt, "disabled-tip-trigger").help.as_deref(), Some("Locked while syncing"));
    assert_eq!(find_el(&rt, "split-tip-trigger").help.as_deref(), Some("Split trigger tip"));
    assert_eq!(find_el(&rt, "standalone-tip-trigger").help.as_deref(), Some("Standalone trigger tip"));
    assert_eq!(find_el(&rt, "empty-tip-trigger").help, None);
    assert_eq!(find_el(&rt, "spaces-tip-trigger").help, None);
    assert_eq!(find_el(&rt, "cleared-tip-trigger").help, None);

    // Accessible name and value stay intact alongside help.
    let tree = rt.accessibility_json();
    let node = find_a11y(&tree, "inline-tip-trigger").expect("inline-tip trigger in a11y");
    assert_eq!(node["name"], "Model");
    assert_eq!(node["value"], "A");
}

#[test]
fn popup_row_metrics_selected_fill_paints_selected_option_without_clobbering_highlight() {
    const SEL_FILL: Color = Color { r: 0.15, g: 0.35, b: 0.75, a: 0.25 };

    #[derive(Clone, Copy)]
    struct App {
        selected_fill: Option<Color>,
        highlighted: Option<&'static str>,
        current: &'static str,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut k = Kit::neutral(true);
        if let Some(fill) = s.selected_fill {
            k.metrics.popup_row = Some(PopupRowMetrics {
                selected_fill: Some(fill),
                ..PopupRowMetrics::kit(&k)
            });
        }
        let opts = [
            SelectOption::new("alpha", "Alpha"),
            SelectOption::new("beta", "Beta"),
            SelectOption::new("gamma", "Gamma"),
            SelectOption::new("legacy", "Legacy").disabled(true),
        ];
        let mut layer = Vec::new();
        let trigger = Select::options("pick", &opts)
            .current(Some(s.current))
            .highlighted(s.highlighted)
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(trigger), layer)
    }

    let k = Kit::neutral(true);
    assert_eq!(PopupRowMetrics::kit(&k).selected_fill, None);

    // Text-scale transformation preserves selected_fill.
    let mut scaled_kit = k.clone();
    scaled_kit.metrics.popup_row = Some(PopupRowMetrics {
        selected_fill: Some(SEL_FILL),
        ..PopupRowMetrics::kit(&scaled_kit)
    });
    assert_eq!(scaled_kit.with_text_scale(1.25).popup_row_metrics().selected_fill, Some(SEL_FILL));

    // Default (selected_fill = None): selected row keeps transparent rest fill; opening visibly
    // highlights the current option, and hovering another row clears it back to transparent.
    let mut rt_default = settled(
        App { selected_fill: None, highlighted: None, current: "beta" },
        view,
        (360.0, 300.0),
    );
    let default_beta = find_el(&rt_default, "pick-option-beta");
    assert_eq!(default_beta.fill, Color::TRANSPARENT);
    assert!(default_beta.focused && default_beta.focus_visible);
    assert!(color_close(default_beta.effective_fill, k.c.hover));
    let default_alpha = find_el(&rt_default, "pick-option-alpha");
    rt_default.pointer_move(
        default_alpha.rect[0] + default_alpha.rect[2] * 0.5,
        default_alpha.rect[1] + default_alpha.rect[3] * 0.5,
    );
    rt_default.frame(1.0 / 60.0);
    assert_eq!(find_el(&rt_default, "pick-option-beta").effective_fill, None);

    // With selected_fill = Some(SEL_FILL): selected row keeps SEL_FILL as its rest fill (with the
    // initial open highlight composited on top) while unselected rows stay clear.
    let mut rt = settled(
        App { selected_fill: Some(SEL_FILL), highlighted: None, current: "beta" },
        view,
        (360.0, 300.0),
    );
    let alpha = find_el(&rt, "pick-option-alpha");
    let beta = find_el(&rt, "pick-option-beta");
    assert_eq!(alpha.fill, Color::TRANSPARENT);
    assert_eq!(alpha.effective_fill, None);
    assert_eq!(beta.fill, SEL_FILL);
    assert!(beta.focused && beta.focus_visible);
    assert!(beta.effective_fill.is_some() && !color_close(beta.effective_fill, SEL_FILL));

    // Hovering the selected row still composites focus_highlight(hover) on top of SEL_FILL.
    let (bx, by) = (beta.rect[0] + beta.rect[2] * 0.5, beta.rect[1] + beta.rect[3] * 0.5);
    rt.pointer_move(bx, by);
    rt.frame(1.0 / 60.0);
    let beta_hovered = find_el(&rt, "pick-option-beta");
    assert!(beta_hovered.effective_fill.is_some());
    assert!(
        !color_close(beta_hovered.effective_fill, SEL_FILL),
        "hovering a selected option must composite hover highlight rather than staying flat",
    );

    // Moving hover to an unselected option highlights that option while selected option keeps SEL_FILL.
    let (ax, ay) = (alpha.rect[0] + alpha.rect[2] * 0.5, alpha.rect[1] + alpha.rect[3] * 0.5);
    rt.pointer_move(ax, ay);
    rt.frame(1.0 / 60.0);
    assert!(color_close(find_el(&rt, "pick-option-alpha").effective_fill, k.c.hover));
    assert!(color_close(find_el(&rt, "pick-option-beta").effective_fill, SEL_FILL));

    // Keyboard Down onto selected option highlights it on top of SEL_FILL; moving away restores SEL_FILL.
    press_key(&mut rt, Key::Down);
    let beta_kbd = find_el(&rt, "pick-option-beta");
    assert!(beta_kbd.focused && beta_kbd.focus_visible);
    assert!(beta_kbd.effective_fill.is_some() && !color_close(beta_kbd.effective_fill, SEL_FILL));
    press_key(&mut rt, Key::Down);
    assert!(color_close(find_el(&rt, "pick-option-gamma").effective_fill, k.c.hover));
    assert!(color_close(find_el(&rt, "pick-option-beta").effective_fill, SEL_FILL));

    // Explicit highlighted() on the selected option is never clobbered by selected_fill.
    let rt_hl = settled(
        App { selected_fill: Some(SEL_FILL), highlighted: Some("beta"), current: "beta" },
        view,
        (360.0, 300.0),
    );
    let beta_hl = find_el(&rt_hl, "pick-option-beta");
    assert_eq!(beta_hl.fill, k.c.hover);
    assert_eq!(beta_hl.effective_fill, Some(k.c.hover));

    // Disabled selected option keeps selected_fill and 0.5 layer opacity.
    let rt_dis = settled(
        App { selected_fill: Some(SEL_FILL), highlighted: None, current: "legacy" },
        view,
        (360.0, 300.0),
    );
    let legacy = find_el(&rt_dis, "pick-option-legacy");
    assert_eq!(legacy.fill, SEL_FILL);
    assert!((legacy.layer_opacity - 0.5).abs() < 0.01);
}

#[test]
fn select_focus_highlight_and_behavior_forwards_across_inline_and_field() {
    use rune::{PhysicalInput, PhysicalKeyCode};

    const HL: Color = Color { r: 0.18, g: 0.48, b: 0.92, a: 0.35 };

    struct App {
        state: crate::SelectState,
        current: String,
        appearance: SelectAppearance,
        use_hl: bool,
        custom_hl: Option<Color>,
        force_focus: bool,
        autofocus: bool,
        web_focus: bool,
    }

    fn view(s: &App, cx: &mut Cx<App>) -> El {
        if s.web_focus {
            cx.web_focus();
        }
        let k = Kit::neutral(true);
        let opts = [
            SelectOption::new("alpha", "Alpha"),
            SelectOption::new("beta", "Beta"),
            SelectOption::new("gamma", "Gamma"),
        ];
        let mut layer = Vec::new();
        let mut sel = Select::options("pick", &opts)
            .appearance(s.appearance)
            .current(Some(&s.current))
            .open_state(&s.state, |a: &mut App| &mut a.state)
            .step_closed(true)
            .key_repeat(false)
            .press_on_return(true)
            .autofocus(s.autofocus)
            .popup_autofocus(true)
            .emit_position_in_set(false)
            .on_choose(|a: &mut App, id, _| a.current = id.to_owned());
        if s.force_focus {
            sel = sel.state(crate::State::Focus);
        }
        if s.use_hl {
            sel = sel.focus_highlight(true);
        }
        if let Some(col) = s.custom_hl {
            sel = sel.focus_highlight_color(col);
        }
        let trigger = sel.build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(trigger), layer)
    }

    let k = Kit::neutral(true);
    for appearance in [SelectAppearance::Inline, SelectAppearance::Field] {
        // Static State::Focus with focus_highlight_color paints custom highlight fill (no border_focus outline).
        let rt_static = settled(
            App {
                state: crate::SelectState::new(),
                current: "beta".into(),
                appearance,
                use_hl: false,
                custom_hl: Some(HL),
                force_focus: true,
                autofocus: false,
                web_focus: false,
            },
            view,
            (400.0, 300.0),
        );
        let trig = find_el(&rt_static, "pick-trigger");
        let expected_fill = match appearance {
            SelectAppearance::Inline => HL,
            SelectAppearance::Field => crate::over(HL, k.c.bg_base),
        };
        assert!(
            color_close(trig.effective_fill, expected_fill),
            "appearance={appearance:?}: expected focus highlight fill {expected_fill:?}, got {:?}",
            trig.effective_fill,
        );

        // Keyboard focus + Enter opens popup; popup_autofocus focuses "beta" under web_focus;
        // emit_position_in_set(false) omits position/setSize; option uses custom HL color.
        let mut rt = settled(
            App {
                state: crate::SelectState::new(),
                current: "beta".into(),
                appearance,
                use_hl: true,
                custom_hl: Some(HL),
                force_focus: false,
                autofocus: true,
                web_focus: true,
            },
            view,
            (400.0, 300.0),
        );
        rt.update(|_, tx| tx.focus("pick-trigger", true));
        rt.frame(0.0);

        // Held Down repeat while closed is blocked by key_repeat(false).
        let mods = Mods::default();
        rt.physical_key_input(
            PhysicalInput::Key {
                key: PhysicalKeyCode::ArrowDown,
                mods,
                pressed: true,
                repeat: true,
                text: None,
                consumed_mods: Mods::default(),
            },
            KeyEvent { key: Key::Down, mods },
            None,
        );
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.current, "beta");

        // Non-repeat Enter opens via press_on_return(true).
        press_key(&mut rt, Key::Enter);
        assert!(rt.state.state.is_open(), "appearance={appearance:?}: Enter must open select");
        let opt_beta = find_el(&rt, "pick-option-beta");
        assert!(opt_beta.focused, "appearance={appearance:?}: popup_autofocus must focus active option");
        assert!(
            color_close(opt_beta.effective_fill, HL),
            "appearance={appearance:?}: focused option must use custom focus_highlight_color, got {:?}",
            opt_beta.effective_fill,
        );
        let tree = rt.accessibility_json();
        let a11y_beta = find_a11y(&tree, "pick-option-beta").expect("pick-option-beta");
        assert!(a11y_beta["position"].is_null());
        assert!(a11y_beta["setSize"].is_null());
    }
}

#[test]
fn select_pointer_open_highlights_enabled_current_option_and_advances_on_first_arrow() {
    struct App {
        state: crate::SelectState,
        current: Option<String>,
        keyed: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let sel = if s.keyed {
            let opts = [
                SelectOption::new("legacy", "Legacy").disabled(true),
                SelectOption::new("small", "Small"),
                SelectOption::new("large", "Large"),
            ];
            Select::options("size", &opts)
        } else {
            Select::new("size", &["Small", "Medium", "Large", "Huge", "Giant"])
        };
        let trigger = sel
            .label("Size")
            .placeholder("Choose size")
            .current(s.current.as_deref())
            .open_state(&s.state, |a: &mut App| &mut a.state)
            .on_choose(|a: &mut App, v, _| a.current = Some(v.to_owned()))
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(trigger), layer)
    }

    fn click_key(rt: &mut Runtime<App>, key: &str) {
        let r = find_el(rt, key).rect;
        let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }

    let k = Kit::neutral(true);
    let mut rt = settled(
        App { state: crate::SelectState::new(), current: Some("Large".into()), keyed: false },
        view,
        (400.0, 320.0),
    );

    // Click to open: current option "Large" (option2) is highlighted right away.
    click_key(&mut rt, "size-trigger");
    assert!(rt.state.state.is_open());
    let large = find_el(&rt, "option2");
    assert!(large.focused && large.focus_visible, "current option must be visibly focused on pointer open");
    assert!(color_close(large.effective_fill, k.c.hover));
    assert_eq!(find_el(&rt, "option0").effective_fill, None);
    assert_eq!(find_el(&rt, "option3").effective_fill, None);

    // First Down advances straight to "Huge" (option3); Enter picks it and restores trigger focus
    // without a focus ring because the pointer opened the listbox.
    press_key(&mut rt, Key::Down);
    let huge = find_el(&rt, "option3");
    assert!(huge.focused && huge.focus_visible);
    press_key(&mut rt, Key::Enter);
    assert!(!rt.state.state.is_open());
    assert_eq!(rt.state.current.as_deref(), Some("Huge"));
    let trig = find_el(&rt, "size-trigger");
    assert!(trig.focused && !trig.focus_visible, "pointer-opened select must restore focus without a ring");

    // Reopen with the pointer: first Up advances straight from "Huge" to "Large"; Escape closes
    // without a ring on the trigger.
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "size-trigger");
    assert!(find_el(&rt, "option3").focus_visible);
    press_key(&mut rt, Key::Up);
    assert!(find_el(&rt, "option2").focused && find_el(&rt, "option2").focus_visible);
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.state.is_open());
    assert_eq!(rt.state.current.as_deref(), Some("Huge"));
    let trig = find_el(&rt, "size-trigger");
    assert!(trig.focused && !trig.focus_visible);

    // Placeholder (None), out-of-list, and disabled current values stay unhighlighted on pointer open.
    for current in [None, Some("missing"), Some("legacy")] {
        let mut rt_unmatched = settled(
            App {
                state: crate::SelectState::new(),
                current: current.map(str::to_owned),
                keyed: true,
            },
            view,
            (400.0, 320.0),
        );
        click_key(&mut rt_unmatched, "size-trigger");
        assert!(rt_unmatched.state.state.is_open());
        let first_enabled = find_el(&rt_unmatched, "size-option-small");
        assert!(first_enabled.focused, "current={current:?}: fallback option takes focus");
        assert!(!first_enabled.focus_visible, "current={current:?}: must stay unhighlighted on pointer open");
        assert_eq!(first_enabled.effective_fill, None, "current={current:?}: no highlight fill");
    }
}