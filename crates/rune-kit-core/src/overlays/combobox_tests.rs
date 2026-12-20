use std::cell::Cell;
use std::rc::Rc;

use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el, row, text};

use super::{Combobox, ComboboxEvent, ComboboxOption, ComboboxState};
use crate::{Kit, Placement, root};

fn find_el<S>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing live element `{key}`"))
}

fn target_w<S>(rt: &Runtime<S>, key: &str) -> f32 {
    find_el(rt, key).target[2]
}

struct ComboSpec {
    combo: ComboboxState,
    width: Option<f32>,
    fill: bool,
    width_after_fill: bool,
    match_trigger: bool,
    min_width: Option<f32>,
    menu_width: Option<f32>,
    menu_width_first: bool,
    custom_trigger_w: Option<f32>,
    placement: Placement,
    container_w: Option<f32>,
    in_row: bool,
    split: bool,
    mount_trigger: bool,
}

impl Default for ComboSpec {
    fn default() -> Self {
        let mut combo = ComboboxState::default();
        combo.step(ComboboxEvent::Toggle { current: None });
        Self {
            combo,
            width: None,
            fill: false,
            width_after_fill: false,
            match_trigger: false,
            min_width: None,
            menu_width: None,
            menu_width_first: false,
            custom_trigger_w: None,
            placement: Placement::BottomEnd,
            container_w: Some(460.0),
            in_row: false,
            split: false,
            mount_trigger: true,
        }
    }
}

fn configure_combo(spec: &ComboSpec, opts: &[ComboboxOption]) -> Combobox<ComboSpec> {
    let mut c = Combobox::new("pick", &spec.combo, opts, |s: &mut ComboSpec| &mut s.combo)
        .placement(spec.placement)
        .placeholder("Pick");
    if spec.width_after_fill {
        if spec.fill { c = c.fill(); }
        if let Some(w) = spec.width { c = c.width(w); }
    } else {
        if let Some(w) = spec.width { c = c.width(w); }
        if spec.fill { c = c.fill(); }
    }
    if let Some(cw) = spec.custom_trigger_w {
        c = c.trigger(el().key("custom-btn").w(cw).h(28.0));
    }
    if spec.menu_width_first
        && let Some(w) = spec.menu_width
    {
        c = c.menu_width(w);
    }
    if spec.match_trigger {
        c = c.match_trigger_width();
    }
    if let Some(m) = spec.min_width {
        c = c.menu_min_width(m);
    }
    if !spec.menu_width_first
        && let Some(w) = spec.menu_width
    {
        c = c.menu_width(w);
    }
    c
}

fn run_combo(spec: ComboSpec, window: (f32, f32)) -> Runtime<ComboSpec> {
    fn view(spec: &ComboSpec, _: &mut Cx<ComboSpec>) -> El {
        let k = Kit::neutral(true);
        let opts = [
            ComboboxOption::new("a", "Alpha"),
            ComboboxOption::new("b", "Beta"),
        ];
        let mut layer = Vec::new();
        let trigger = if spec.split {
            configure_combo(spec, &opts).build_overlay(&k, &mut layer);
            spec.mount_trigger.then(|| configure_combo(spec, &opts).build_trigger(&k))
        } else {
            Some(configure_combo(spec, &opts).build(&k, &mut layer))
        };
        let mut host = if spec.in_row {
            let mut r = row().gap(12.0).center_y().child(text("Model").w(80.0));
            if let Some(t) = trigger { r = r.child(t); }
            r
        } else {
            let mut c = col();
            if spec.custom_trigger_w.is_some() { c = c.items_start(); }
            if let Some(t) = trigger { c = c.child(t); }
            c
        };
        host = match spec.container_w {
            Some(w) => host.w(w).ml(20.0),
            None => host.w_full().px(60.0),
        };
        root(col().w_full().h_full().items_start().child(host), layer)
    }
    let mut rt = Runtime::new(spec, view, window, Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

#[test]
fn default_width_behavior_is_unchanged() {
    let default_rt = run_combo(ComboSpec { container_w: Some(500.0), ..ComboSpec::default() }, (800.0, 400.0));
    assert_eq!(find_el(&default_rt, "pick-value-trigger").target[2], 280.0);
    assert_eq!(find_el(&default_rt, "pick-content").target[2], 280.0);

    let custom_w = run_combo(ComboSpec { width: Some(320.0), container_w: Some(500.0), ..ComboSpec::default() }, (800.0, 400.0));
    assert_eq!(find_el(&custom_w, "pick-value-trigger").target[2], 320.0);
    assert_eq!(find_el(&custom_w, "pick-content").target[2], 320.0);
}

#[test]
fn fill_and_match_trigger_width_cover_narrow_wide_row_custom_and_clamp() {
    // Narrow filled trigger (< 280 default) matches exact width.
    let narrow = run_combo(ComboSpec { fill: true, match_trigger: true, container_w: Some(120.0), ..ComboSpec::default() }, (800.0, 400.0));
    assert_eq!(target_w(&narrow, "pick-value-trigger"), 120.0);
    assert_eq!(target_w(&narrow, "pick-content"), 120.0);

    // Wide filled trigger matches width and aligns both edges under BottomEnd (both target and settled rect).
    let mut wide = run_combo(ComboSpec { fill: true, match_trigger: true, container_w: Some(460.0), ..ComboSpec::default() }, (800.0, 400.0));
    assert_eq!(target_w(&wide, "pick-content"), 460.0);
    wide.settle_all();
    wide.frame(0.0);
    let trig = find_el(&wide, "pick-value-trigger").rect;
    let menu = find_el(&wide, "pick-content").rect;
    assert_eq!(trig[2], 460.0);
    assert_eq!(menu[2], 460.0);
    assert!((menu[0] - trig[0]).abs() < 0.5 && ((menu[0] + menu[2]) - (trig[0] + trig[2])).abs() < 0.5);

    // fill() overrides width() regardless of call order.
    for width_after_fill in [false, true] {
        let rt = run_combo(
            ComboSpec { fill: true, width: Some(180.0), width_after_fill, match_trigger: true, container_w: Some(410.0), ..ComboSpec::default() },
            (800.0, 400.0),
        );
        assert_eq!(find_el(&rt, "pick-value-trigger").target[2], 410.0);
        assert_eq!(find_el(&rt, "pick-content").target[2], 410.0);
    }

    // Horizontal row beside label: 360 - 80 - 12 = 268.
    let row_rt = run_combo(ComboSpec { fill: true, match_trigger: true, container_w: Some(360.0), in_row: true, ..ComboSpec::default() }, (800.0, 400.0));
    assert_eq!(find_el(&row_rt, "pick-value-trigger").target[2], 268.0);
    assert_eq!(find_el(&row_rt, "pick-content").target[2], 268.0);

    // Fixed default field trigger inside a stretched 500pt column measures the field (220), not the 500pt wrapper.
    let fixed_rt = run_combo(ComboSpec { width: Some(220.0), match_trigger: true, container_w: Some(500.0), ..ComboSpec::default() }, (800.0, 400.0));
    assert_eq!(find_el(&fixed_rt, "pick-value-trigger").target[2], 220.0);
    assert_eq!(find_el(&fixed_rt, "pick-content").target[2], 220.0);

    // Custom trigger falls back to `{key}-trigger` anchor measurement.
    let custom_rt = run_combo(ComboSpec { custom_trigger_w: Some(350.0), match_trigger: true, container_w: Some(500.0), ..ComboSpec::default() }, (800.0, 400.0));
    assert_eq!(find_el(&custom_rt, "pick-content").target[2], 350.0);

    // Trigger wider than viewport clamps popover to viewport minus 16pt margins.
    let clamped_rt = run_combo(ComboSpec { fill: true, match_trigger: true, container_w: Some(1000.0), ..ComboSpec::default() }, (500.0, 400.0));
    let clamped = find_el(&clamped_rt, "pick-content").target;
    assert_eq!(clamped[2], 484.0);
    assert!(clamped[0] >= 8.0 && clamped[0] + clamped[2] <= 492.0 + 0.5);
}

#[test]
fn menu_min_width_floor_and_menu_width_override_precedence() {
    let below = run_combo(ComboSpec { fill: true, match_trigger: true, min_width: Some(200.0), container_w: Some(120.0), ..ComboSpec::default() }, (800.0, 400.0));
    assert_eq!(find_el(&below, "pick-content").target[2], 200.0);
    let above = run_combo(ComboSpec { fill: true, match_trigger: true, min_width: Some(200.0), container_w: Some(350.0), ..ComboSpec::default() }, (800.0, 400.0));
    assert_eq!(find_el(&above, "pick-content").target[2], 350.0);

    // Standalone menu_min_width floors default width (280 -> 340).
    let floor_only = run_combo(ComboSpec { min_width: Some(340.0), ..ComboSpec::default() }, (800.0, 400.0));
    assert_eq!(find_el(&floor_only, "pick-content").target[2], 340.0);

    // Explicit menu_width overrides match_trigger_width, menu_min_width, and width regardless of order.
    for menu_width_first in [false, true] {
        let ov = run_combo(
            ComboSpec { fill: true, match_trigger: true, min_width: Some(240.0), menu_width: Some(130.0), menu_width_first, container_w: Some(440.0), ..ComboSpec::default() },
            (800.0, 400.0),
        );
        assert_eq!(find_el(&ov, "pick-value-trigger").target[2], 440.0);
        assert_eq!(find_el(&ov, "pick-content").target[2], 130.0);
    }

    // Negative floor clamps to 0.0; non-finite menu_width and menu_min_width clear cleanly.
    let neg = run_combo(ComboSpec { fill: true, match_trigger: true, min_width: Some(-10.0), container_w: Some(120.0), ..ComboSpec::default() }, (800.0, 400.0));
    assert_eq!(find_el(&neg, "pick-content").target[2], 120.0);
    let nan_ov = run_combo(
        ComboSpec { fill: true, match_trigger: true, min_width: Some(f32::NAN), menu_width: Some(f32::INFINITY), container_w: Some(330.0), ..ComboSpec::default() },
        (800.0, 400.0),
    );
    assert_eq!(find_el(&nan_ov, "pick-content").target[2], 330.0);
}

#[test]
fn unmeasured_and_zero_width_trigger_fall_back_without_collapsing() {
    // True 0-width custom trigger (no padding) falls back cleanly to width/280 without collapsing.
    let zero_rt = run_combo(ComboSpec { custom_trigger_w: Some(0.0), match_trigger: true, ..ComboSpec::default() }, (800.0, 400.0));
    assert_eq!(find_el(&zero_rt, "pick-trigger").target[2], 0.0);
    assert_eq!(find_el(&zero_rt, "pick-content").target[2], 280.0);

    let zero_w = run_combo(ComboSpec { width: Some(0.0), custom_trigger_w: Some(0.0), match_trigger: true, ..ComboSpec::default() }, (800.0, 400.0));
    assert_eq!(find_el(&zero_w, "pick-content").target[2], 280.0);

    let zero_floor = run_combo(ComboSpec { custom_trigger_w: Some(0.0), match_trigger: true, min_width: Some(340.0), ..ComboSpec::default() }, (800.0, 400.0));
    assert_eq!(find_el(&zero_floor, "pick-content").target[2], 340.0);

    // Unmounted trigger resolves the 280pt fallback width without collapsing; Rune suppresses
    // the unresolved anchored overlay (never drawn at origin) until the trigger mounts.
    assert_eq!(
        super::MenuWidth::default()
            .match_trigger()
            .resolve_fixed(Some(("missing-value-trigger", "missing-trigger")), 0.0, 280.0),
        280.0,
    );
    let mut unmounted = run_combo(ComboSpec { fill: true, split: true, mount_trigger: false, match_trigger: true, ..ComboSpec::default() }, (800.0, 400.0));
    let hidden = find_el(&unmounted, "pick-content");
    assert_eq!(hidden.rect, [0.0; 4]);
    assert_eq!(hidden.opacity, 0.0);
    unmounted.update(|s, _| s.mount_trigger = true);
    unmounted.frame(1.0 / 60.0);
    assert_eq!(target_w(&unmounted, "pick-content"), 460.0);
}

#[test]
fn split_build_inside_memo_and_resize_tracking() {
    // Standard build tracks unclamped viewport resize via Runtime::set_viewport (w_full with px(60)).
    let mut std_rt = run_combo(ComboSpec { fill: true, match_trigger: true, min_width: Some(180.0), container_w: None, ..ComboSpec::default() }, (600.0, 400.0));
    assert_eq!(target_w(&std_rt, "pick-content"), 480.0);
    std_rt.set_viewport((360.0, 400.0), 1.0);
    std_rt.frame(1.0 / 60.0);
    assert_eq!(target_w(&std_rt, "pick-content"), 240.0);
    std_rt.set_viewport((260.0, 400.0), 1.0);
    std_rt.frame(1.0 / 60.0);
    assert_eq!(target_w(&std_rt, "pick-content"), 180.0);
    std_rt.set_viewport((520.0, 400.0), 1.0);
    std_rt.frame(1.0 / 60.0);
    assert_eq!(target_w(&std_rt, "pick-content"), 400.0);

    // Split build tracks custom trigger when build_overlay is not passed `.trigger(...)`.
    struct MemoApp { combo: ComboboxState, panel_w: f32, custom: bool, memo_builds: Rc<Cell<usize>> }
    fn memo_view(s: &MemoApp, _: &mut Cx<MemoApp>) -> El {
        let k = Kit::neutral(true);
        let opts = [ComboboxOption::new("wgs84", "WGS 84"), ComboboxOption::new("etrs89", "ETRS 89")];
        let builds = s.memo_builds.clone();
        let snap = s.combo.clone();
        let custom = s.custom;
        let km = k.clone();
        let panel = rune::memo("cb-panel", (s.combo.is_open(), custom), move || {
            builds.set(builds.get() + 1);
            let mut cb = Combobox::new("mcb", &snap, &[], |s: &mut MemoApp| &mut s.combo).fill();
            if custom {
                cb = cb.trigger(el().key("mcb-custom").w_full().h(28.0));
            }
            col().w_full().clip_soft(0.0).child(cb.build_trigger(&km))
        });
        let mut layer = Vec::new();
        Combobox::new("mcb", &s.combo, &opts, |s: &mut MemoApp| &mut s.combo)
            .match_trigger_width()
            .menu_min_width(180.0)
            .build_overlay(&k, &mut layer);
        root(col().w_full().h_full().items_start().child(col().w(s.panel_w).child(panel)), layer)
    }

    for custom in [false, true] {
        let mut combo = ComboboxState::default();
        combo.step(ComboboxEvent::Toggle { current: None });
        let builds = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(MemoApp { combo, panel_w: 420.0, custom, memo_builds: builds.clone() }, memo_view, (800.0, 400.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(find_el(&rt, "mcb-content").target[2], 420.0);
        let settled_builds = builds.get();

        // Typing filters without rebuilding memoized trigger.
        rt.key(KeyEvent { key: Key::Text("etrs".into()), mods: Mods::default() });
        rt.frame(0.0);
        assert_eq!(builds.get(), settled_builds);
        assert_eq!(find_el(&rt, "mcb-content").target[2], 420.0);

        // Shrink below floor -> 180; collapse container to 0 (unpadded custom trigger hits 0 ->
        // fallback 280; padded default field trigger hits 14 -> floored at 180); grow to 360 -> 360.
        rt.update(|s, _| s.panel_w = 120.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(target_w(&rt, "mcb-content"), 180.0);
        rt.update(|s, _| s.panel_w = 0.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(target_w(&rt, "mcb-content"), if custom { 280.0 } else { 180.0 });
        rt.update(|s, _| s.panel_w = 360.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(target_w(&rt, "mcb-content"), 360.0);
        assert_eq!(builds.get(), settled_builds);
    }
}

#[test]
fn styled_combobox_shares_headless_state_types_and_filter_contract() {
    // Re-exports in rune-kit must be type-identical to rune_headless.
    let mut state: crate::headless::ComboboxState = ComboboxState::default();
    let opts: Vec<crate::headless::ComboboxOption> = vec![
        ComboboxOption::new("fast", "Fast").detail("Low latency"),
        ComboboxOption::new("off", "Off").disabled(true),
        ComboboxOption::new("smart", "Smart").detail("Reasoning"),
    ];
    state.step(ComboboxEvent::Toggle { current: Some("fast") });
    assert_eq!(state.active(), Some("fast"));
    let ranked = crate::headless::filter_combobox_options(&opts, "reason");
    assert_eq!(ranked, vec![2]);
    struct Parity { combo: crate::headless::ComboboxState, opts: Vec<crate::headless::ComboboxOption> }
    fn view(s: &Parity, _: &mut Cx<Parity>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let trigger = Combobox::new("p", &s.combo, &s.opts, |s: &mut Parity| &mut s.combo)
            .label("Model")
            .current(Some("fast"))
            .build(&k, &mut layer);
        root(col().w_full().h_full().child(trigger), layer)
    }
    let rt = Runtime::new(Parity { combo: state, opts }, view, (400.0, 320.0), Env::new(true, 1.0));
    assert!(rt.state.combo.is_open());
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn search_active_descendant<S>(rt: &Runtime<S>) -> Option<String> {
    let tree = rt.accessibility_json();
    let search = find_a11y(&tree, "search")?;
    let input = find_a11y(search, "input").unwrap_or(search);
    input.get("activeDescendant").and_then(|v| v.as_str()).map(str::to_owned)
}

fn send_key<S>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
}

#[test]
fn combobox_hover_and_wheel_scroll_zero_commits_and_decoupled_from_keyboard_active() {
    struct App {
        combo: ComboboxState,
        options: Vec<ComboboxOption>,
        current: Option<String>,
        chosen: Vec<String>,
        builds: Rc<Cell<usize>>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.builds.set(s.builds.get() + 1);
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let trigger = Combobox::new("hc", &s.combo, &s.options, |s: &mut App| &mut s.combo)
            .label("Model")
            .current(s.current.as_deref())
            .max_height(168.0)
            .on_choose(|s: &mut App, id, _| {
                s.current = Some(id.to_owned());
                s.chosen.push(id.to_owned());
            })
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(trigger), layer)
    }

    let options: Vec<_> = (0..25)
        .map(|i| ComboboxOption::new(format!("opt-{i}"), format!("Option {i}")).disabled(i == 2))
        .collect();
    let builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        App {
            combo: ComboboxState::default(),
            options,
            current: Some("opt-0".into()),
            chosen: Vec::new(),
            builds: builds.clone(),
        },
        view,
        (480.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (tx, ty) = rt.find("hc-value-trigger").expect("trigger");
    rt.pointer_down(tx, ty);
    rt.pointer_up(tx, ty);
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.state.combo.is_open());
    assert_eq!(rt.state.combo.active(), Some("opt-0"));
    assert_eq!(search_active_descendant(&rt).as_deref(), Some("hc-option-opt-0"));

    rt.check_live_only(false);
    let settled = builds.get();

    // Sweeping the pointer across enabled and disabled options causes zero view commits and leaves
    // keyboard active + aria-activedescendant untouched.
    for i in [1, 2, 3, 4, 5, 3] {
        let (x, y) = rt.find(&format!("hc-option-opt-{i}")).unwrap_or_else(|| panic!("opt-{i}"));
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(builds.get(), settled, "Combobox pointer hover must not commit the view");
    assert_eq!(rt.state.combo.active(), Some("opt-0"));
    assert_eq!(search_active_descendant(&rt).as_deref(), Some("hc-option-opt-0"));

    // Wheel scrolling under a stationary pointer also triggers zero view commits.
    let (wx, wy) = rt.find("hc-option-opt-3").expect("opt-3");
    let before_y = find_el(&rt, "hc-option-opt-0").rect[1];
    rt.wheel(wx, wy, -200.0);
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    let scrolled = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("hc-option-opt-0") && !e.exiting)
        .is_none_or(|e| e.rect[1] < before_y - 10.0);
    assert!(scrolled, "wheel scroll should scroll the combobox list");
    assert_eq!(builds.get(), settled, "Combobox wheel scroll must not commit the view");
    assert_eq!(rt.state.combo.active(), Some("opt-0"));
    rt.check_live_only(true);

    // Keyboard navigation updates active + aria-activedescendant cleanly while pointer rests.
    send_key(&mut rt, Key::Down);
    assert_eq!(rt.state.combo.active(), Some("opt-1"));
    assert_eq!(search_active_descendant(&rt).as_deref(), Some("hc-option-opt-1"));
    send_key(&mut rt, Key::Down);
    assert_eq!(rt.state.combo.active(), Some("opt-3"), "skips disabled opt-2");
    send_key(&mut rt, Key::Up);
    assert_eq!(rt.state.combo.active(), Some("opt-1"));
    send_key(&mut rt, Key::End);
    assert_eq!(rt.state.combo.active(), Some("opt-24"));
    send_key(&mut rt, Key::Home);
    assert_eq!(rt.state.combo.active(), Some("opt-0"));
    send_key(&mut rt, Key::Down);
    assert_eq!(rt.state.combo.active(), Some("opt-1"));

    // Hovering a different row before pressing Enter does not hijack Enter's selection.
    let before_hover = builds.get();
    let (x4, y4) = rt.find("hc-option-opt-4").expect("opt-4");
    rt.pointer_move(x4, y4);
    rt.frame(1.0 / 60.0);
    assert_eq!(builds.get(), before_hover);
    send_key(&mut rt, Key::Enter);
    assert!(!rt.state.combo.is_open());
    assert_eq!(rt.state.chosen, vec!["opt-1"]);

    // Reopen, rest pointer on opt-4, and type a filter: stationary cursor must not hijack active.
    rt.pointer_down(tx, ty);
    rt.pointer_up(tx, ty);
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    let (x4, y4) = rt.find("hc-option-opt-4").expect("opt-4 reopened");
    rt.pointer_move(x4, y4);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.combo.active(), Some("opt-1"));
    send_key(&mut rt, Key::Text("Option 2".into()));
    assert_eq!(rt.state.combo.active(), None, "stationary cursor must not set active after filtering");
    assert_eq!(search_active_descendant(&rt).as_deref(), Some("hc-option-opt-20"));

    // Clicking a hovered option still picks that clicked option even when distinct from active.
    let (x23, y23) = rt.find("hc-option-opt-23").expect("opt-23");
    rt.pointer_move(x23, y23);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.combo.active(), None);
    assert_eq!(search_active_descendant(&rt).as_deref(), Some("hc-option-opt-20"));
    rt.pointer_down(x23, y23);
    rt.pointer_up(x23, y23);
    rt.frame(0.0);
    assert!(!rt.state.combo.is_open());
    assert_eq!(rt.state.chosen, vec!["opt-1", "opt-23"]);
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}

#[test]
fn multi_select_chips_wrap_preserve_filter_and_remove_by_button_and_backspace() {
    struct MultiKitApp {
        combo: ComboboxState,
        options: Vec<ComboboxOption>,
        selected: Vec<String>,
        selected_labels: Option<Vec<String>>,
        external_filter: bool,
        use_on_remove: bool,
        removed: Vec<String>,
    }

    fn toggle(list: &mut Vec<String>, id: &str) {
        if let Some(pos) = list.iter().position(|x| x == id) {
            list.remove(pos);
        } else {
            list.push(id.to_owned());
        }
    }

    fn view(s: &MultiKitApp, _: &mut Cx<MultiKitApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut cb = Combobox::new("tags", &s.combo, &s.options, |s: &mut MultiKitApp| &mut s.combo)
            .label("Tags")
            .placeholder("Choose tags")
            .width(180.0)
            .multiple(true)
            .selected(&s.selected)
            .external_filter(s.external_filter)
            .on_choose(|s: &mut MultiKitApp, id, _| toggle(&mut s.selected, id));
        if let Some(labels) = &s.selected_labels {
            cb = cb.selected_labels(labels);
        }
        if s.use_on_remove {
            cb = cb.on_remove(|s: &mut MultiKitApp, id, _| {
                s.selected.retain(|x| x != id);
                s.removed.push(id.to_owned());
            });
        }
        let trigger = cb.build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(trigger), layer)
    }

    let options = vec![
        ComboboxOption::new("alpha", "Alpha Kit"),
        ComboboxOption::new("gamma", "Gamma Kit"),
        ComboboxOption::new("delta", "Delta Kit"),
        ComboboxOption::new("sigma", "Sigma Kit"),
        ComboboxOption::new("off", "Omega Kit").disabled(true),
    ];

    let mut rt = Runtime::new(
        MultiKitApp {
            combo: ComboboxState::default(),
            options,
            selected: Vec::new(),
            selected_labels: None,
            external_filter: false,
            use_on_remove: false,
            removed: Vec::new(),
        },
        view,
        (480.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let empty_h = find_el(&rt, "tags-value-trigger").rect[3];
    assert!((empty_h - 28.0).abs() < 0.5, "empty multi-select trigger keeps 28pt height: {empty_h}");

    // Open popover by clicking trigger.
    let (tx, ty) = rt.find("tags-value-trigger").expect("trigger");
    rt.pointer_down(tx, ty);
    rt.pointer_up(tx, ty);
    rt.settle_all();
    rt.frame(0.0);
    assert!(rt.state.combo.is_open());

    // Listbox is multiselectable; active option starts unselected.
    let has_state = |n: &rune::rune_json::Value, st: &str| {
        n["states"].as_array().is_some_and(|arr| arr.iter().any(|v| v == st))
    };
    let tree = rt.accessibility_json();
    assert!(has_state(find_a11y(&tree, "viewport").expect("listbox"), "multiselectable"));
    assert!(has_state(find_a11y(&tree, "tags-option-alpha").expect("alpha"), "unselected"));

    // Type filter "kit", choose 4 items via Enter and click without closing popover.
    send_key(&mut rt, Key::Text("kit".into()));
    send_key(&mut rt, Key::Enter);
    assert!(rt.state.combo.is_open());
    assert_eq!(rt.state.combo.search().text, "kit");
    assert_eq!(rt.state.selected, vec!["alpha"]);

    send_key(&mut rt, Key::Down);
    send_key(&mut rt, Key::Enter);
    assert!(rt.state.combo.is_open());
    assert_eq!(rt.state.combo.search().text, "kit");
    assert_eq!(rt.state.combo.active(), Some("gamma"));
    assert_eq!(rt.state.selected, vec!["alpha", "gamma"]);

    let (dx, dy) = rt.find("tags-option-delta").expect("delta option");
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(0.0);
    let (sx, sy) = rt.find("tags-option-sigma").expect("sigma option");
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(rt.state.combo.is_open(), "pointer toggle must keep popover open");
    assert_eq!(rt.state.combo.search().text, "kit");
    assert_eq!(rt.state.selected, vec!["alpha", "gamma", "delta", "sigma"]);

    // 4 wide chips inside a 180pt field wrap onto multiple lines and grow trigger height.
    let wrapped_h = find_el(&rt, "tags-value-trigger").rect[3];
    assert!(
        wrapped_h > empty_h + 16.0,
        "wrapping chips must expand trigger height: {empty_h} -> {wrapped_h}"
    );
    let chip_a = find_el(&rt, &crate::headless::combobox_chip_key("tags", "alpha")).rect;
    let chip_s = find_el(&rt, &crate::headless::combobox_chip_key("tags", "sigma")).rect;
    assert!(chip_s[1] > chip_a[1] + 10.0, "later chip wraps onto a lower row: {chip_a:?} vs {chip_s:?}");

    // ARIA selected state matches chosen set independently of active highlight.
    let tree = rt.accessibility_json();
    for id in ["alpha", "gamma", "delta", "sigma"] {
        let opt = find_a11y(&tree, &format!("tags-option-{id}")).expect(id);
        assert!(has_state(opt, "selected"), "{id} must report selected: {opt}");
    }

    // Backspace deletes search chars first without removing chips.
    for expected in ["ki", "k", ""] {
        send_key(&mut rt, Key::Backspace);
        assert_eq!(rt.state.combo.search().text, expected);
        assert_eq!(rt.state.selected, vec!["alpha", "gamma", "delta", "sigma"]);
    }

    // Key-repeat Backspace on empty search is ignored; discrete Backspace removes last chip.
    rt.repeat_key(KeyEvent { key: Key::Backspace, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.selected, vec!["alpha", "gamma", "delta", "sigma"]);
    send_key(&mut rt, Key::Backspace);
    assert!(rt.state.combo.is_open());
    assert_eq!(rt.state.selected, vec!["alpha", "gamma", "delta"]);

    // Enable explicit on_remove, close popover, and remove "gamma" via its chip button.
    rt.update(|s, _| s.use_on_remove = true);
    rt.frame(0.0);
    send_key(&mut rt, Key::Escape);
    rt.settle_all();
    rt.frame(0.0);
    assert!(!rt.state.combo.is_open());

    let (rx, ry) = rt
        .find(&crate::headless::combobox_chip_remove_key("tags", "gamma"))
        .expect("gamma remove button");
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    rt.frame(0.0);
    assert!(!rt.state.combo.is_open(), "chip remove must not reopen popover");
    assert_eq!(rt.state.selected, vec!["alpha", "delta"]);
    assert_eq!(rt.state.removed, vec!["gamma"]);

    // external_filter + selected_labels keeps chip labels when selected options are filtered out.
    rt.update(|s, _| {
        s.external_filter = true;
        s.options.clear();
        s.selected_labels = Some(vec!["Custom Alpha".into(), "Custom Delta".into()]);
    });
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "tags-value-trigger").unwrap()["value"], "Custom Alpha, Custom Delta");
    assert_eq!(
        find_a11y(&tree, &crate::headless::combobox_chip_remove_key("tags", "alpha")).unwrap()["name"],
        "Remove Custom Alpha"
    );
}

#[test]
fn combobox_trigger_and_search_expose_aria_popup_and_controls_including_empty() {
    struct App {
        combo: ComboboxState,
        split: bool,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let opts = [ComboboxOption::new("a", "Alpha"), ComboboxOption::new("b", "Beta")];
        let trigger = if s.split {
            let t = Combobox::new("model", &s.combo, &opts, |s: &mut App| &mut s.combo)
                .label("Model")
                .current(Some("a"))
                .build_trigger(&k);
            Combobox::new("model", &s.combo, &opts, |s: &mut App| &mut s.combo)
                .label("Model")
                .current(Some("a"))
                .build_overlay(&k, &mut layer);
            t
        } else {
            Combobox::new("model", &s.combo, &opts, |s: &mut App| &mut s.combo)
                .label("Model")
                .current(Some("a"))
                .build(&k, &mut layer)
        };
        root(col().w_full().h_full().child(trigger), layer)
    }
    let has_state = |n: &rune::rune_json::Value, st: &str| {
        n["states"].as_array().is_some_and(|arr| arr.iter().any(|v| v == st))
    };
    for split in [false, true] {
        let mut rt = Runtime::new(App { combo: ComboboxState::default(), split }, view, (480.0, 360.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let closed = rt.accessibility_json();
        let trig = find_a11y(&closed, "model-value-trigger").expect("closed trigger");
        assert_eq!(trig["hasPopup"], "dialog");
        assert!(trig["controls"].is_null());

        let (tx, ty) = rt.find("model-value-trigger").expect("trigger");
        rt.pointer_down(tx, ty);
        rt.pointer_up(tx, ty);
        rt.settle_all();
        rt.frame(0.0);
        assert!(rt.state.combo.is_open());
        let open = rt.accessibility_json();
        let trig = find_a11y(&open, "model-value-trigger").expect("open trigger");
        assert_eq!(trig["hasPopup"], "dialog");
        assert_eq!(trig["controls"], rune::rune_json::json!(["model-content"]));
        assert_eq!(find_a11y(&open, "model-content").expect("dialog")["role"], "dialog");
        let search = find_a11y(find_a11y(&open, "search").expect("search"), "input").expect("input");
        assert_eq!(search["role"], "editable-combo-box");
        assert!(has_state(search, "expanded"));
        assert_eq!(search["autoComplete"], "list");
        assert_eq!(search["controls"], rune::rune_json::json!(["viewport"]));
        assert_eq!(search["activeDescendant"], "model-option-a");

        // Zero filtered matches keeps live listbox controls wired and clears activeDescendant.
        send_key(&mut rt, Key::Text("zzz".into()));
        rt.settle_all();
        rt.frame(0.0);
        let empty = rt.accessibility_json();
        let search = find_a11y(find_a11y(&empty, "search").expect("search"), "input").expect("input");
        assert!(has_state(search, "expanded"));
        assert_eq!(search["controls"], rune::rune_json::json!(["viewport"]));
        assert!(search["activeDescendant"].is_null());
        assert_eq!(find_a11y(&empty, "viewport").expect("empty listbox")["role"], "list-box");
    }
}

#[test]
fn multi_combobox_chips_expose_button_or_listitem_roles_and_copy_on_activate() {
    use rune::a11y::Role;
    use rune::{A11yAuditOptions, A11yAuditRule};

    struct App {
        combo: ComboboxState,
        selected: Vec<String>,
        read_only: bool,
        disabled: bool,
        chip_tab_stops: bool,
        custom_with: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let opts = [ComboboxOption::new("alpha", "Alpha"), ComboboxOption::new("beta", "Beta")];
        let mut layer = Vec::new();
        let mut cb = Combobox::new("tags", &s.combo, &opts, |s: &mut App| &mut s.combo)
            .label("Tags")
            .multiple(true)
            .read_only(s.read_only)
            .disabled(s.disabled)
            .chip_tab_stops(s.chip_tab_stops)
            .selected(&s.selected);
        if s.custom_with {
            cb = cb.render_chip_with(|st, remove| {
                row()
                    .h(24.0)
                    .center_y()
                    .child(text(st.label).a11y_hidden())
                    .child(remove.bind(el().size(16.0, 16.0).child(text("x").a11y_hidden())))
            });
        }
        let picker = cb.build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(picker), layer)
    }

    fn has_nested_button(node: &rune::rune_json::Value, in_button: bool) -> bool {
        let is_button = matches!(node["role"].as_str(), Some("button" | "default-button"));
        if in_button && is_button {
            return true;
        }
        node["children"]
            .as_array()
            .is_some_and(|kids| kids.iter().any(|c| has_nested_button(c, in_button || is_button)))
    }

    fn assert_no_focus_role_mismatch(rt: &Runtime<App>, label: &str) {
        let issues: Vec<_> = rt
            .a11y_audit_with(&A11yAuditOptions::all())
            .into_iter()
            .filter(|i| i.rule == A11yAuditRule::FocusRoleMismatch)
            .collect();
        assert!(issues.is_empty(), "{label}: unexpected FocusRoleMismatch: {issues:?}");
    }

    let app = App {
        combo: ComboboxState::default(),
        selected: vec!["alpha".into(), "beta".into()],
        read_only: true,
        disabled: false,
        chip_tab_stops: true,
        custom_with: false,
    };
    let mut rt = Runtime::new(app, view, (480.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Read-only default chips expose Role::Button (not Role::List), zero FocusRoleMismatch, and copy on Enter/Space/click.
    let tree = rt.accessibility_tree();
    let role_of = |t: &rune::a11y::TreeUpdate, key: &str| {
        t.nodes.iter().find(|(_, n)| n.author_id() == Some(key)).map(|(_, n)| n.role())
    };
    assert_eq!(role_of(&tree, "tags-chip-alpha"), Some(Role::Button));
    assert_eq!(role_of(&tree, "tags-chip-beta"), Some(Role::Button));
    assert_ne!(role_of(&tree, "chips"), Some(Role::List));
    assert!(!has_nested_button(&rt.accessibility_json(), false));
    assert_no_focus_role_mismatch(&rt, "read-only");

    rt.update(|_, tx| tx.focus("tags-chip-alpha", true));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.take_copy_request().expect("enter copies label").content().text(), "Alpha");
    assert!(!rt.state.combo.is_open());

    rt.update(|_, tx| tx.focus("tags-chip-beta", true));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.take_copy_request().expect("space copies label").content().text(), "Beta");
    assert!(!rt.state.combo.is_open());

    let r = find_el(&rt, "tags-chip-alpha").rect;
    rt.pointer_down(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.take_copy_request().expect("click copies label").content().text(), "Alpha");
    assert!(!rt.state.combo.is_open());
    let focused = rt.elements().into_iter().find(|e| e.focused && !e.exiting).and_then(|e| e.key);
    assert_ne!(focused.as_deref(), Some("tags-chip-alpha"));

    // Editable, read-only render_chip_with, editable render_chip_with, and disabled read-only (which
    // keeps its disabled remove button) all expose Role::ListItem inside Role::List with no nested buttons.
    for (label, read_only, disabled, custom_with) in [
        ("editable", false, false, false),
        ("read-only custom", true, false, true),
        ("editable custom", false, false, true),
        ("disabled read-only", true, true, false),
    ] {
        rt.update(|s, _| {
            s.read_only = read_only;
            s.disabled = disabled;
            s.custom_with = custom_with;
            s.combo.close();
        });
        rt.frame(0.0);
        let tree = rt.accessibility_tree();
        assert_eq!(role_of(&tree, "chips"), Some(Role::List), "{label}");
        assert_eq!(role_of(&tree, "tags-chip-alpha"), Some(Role::ListItem), "{label}");
        assert_eq!(role_of(&tree, "tags-chip-beta"), Some(Role::ListItem), "{label}");
        let json = rt.accessibility_json();
        let kids = find_a11y(&json, "chips").expect("chips")["children"].as_array().expect("children");
        assert_eq!(kids.len(), 2, "{label}");
        assert!(kids.iter().all(|c| c["role"] == "list-item"), "{label}: {kids:?}");
        assert!(!has_nested_button(&json, false), "{label}: nested button in {json}");
        assert_no_focus_role_mismatch(&rt, label);
    }

    // Empty selection does not mark the placeholder container as Role::List.
    rt.update(|s, _| {
        s.read_only = false;
        s.disabled = false;
        s.custom_with = false;
        s.selected.clear();
    });
    rt.frame(0.0);
    assert_ne!(role_of(&rt.accessibility_tree(), "chips"), Some(Role::List));
    assert_no_focus_role_mismatch(&rt, "empty");
}
