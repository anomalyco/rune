use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use rune::{
    Color, Cx, El, Env, Key, KeyEvent, Mods, RetainedFallbackReason, RetainedRegion, Runtime, col,
    el, row,
};

use super::*;

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn states_of(node: &rune::rune_json::Value) -> Vec<&str> {
    let mut states: Vec<&str> = node["states"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str())
        .filter(|&s| s != "focused")
        .collect();
    states.sort_unstable();
    states
}

fn actions_of(node: &rune::rune_json::Value) -> Vec<&str> {
    let mut actions: Vec<&str> = node["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str())
        .collect();
    actions.sort_unstable();
    actions
}

fn assert_same_a11y(tree: &rune::rune_json::Value, a: &str, b: &str) {
    let na = find_a11y(tree, a).unwrap_or_else(|| panic!("missing {a}"));
    let nb = find_a11y(tree, b).unwrap_or_else(|| panic!("missing {b}"));
    assert_eq!(na["role"], nb["role"], "{a} vs {b} role");
    assert_eq!(na["name"], nb["name"], "{a} vs {b} name");
    assert_eq!(na["description"], nb["description"], "{a} vs {b} description");
    assert_eq!(states_of(na), states_of(nb), "{a} vs {b} states");
    assert_eq!(actions_of(na), actions_of(nb), "{a} vs {b} actions");
}

#[test]
fn styled_and_headless_switch_match_a11y_and_toggle_on_space_and_enter() {
    #[derive(Default)]
    struct App {
        styled_on: bool,
        headless_on: bool,
        no_return_on: bool,
        disabled_toggles: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut h_acts = Acts::new();
        h_acts.press(|s: &mut App| s.headless_on = !s.headless_on);
        col()
            .padding(8.0)
            .gap(6.0)
            .child(
                Switch::new(s.styled_on)
                    .label("Auto save")
                    .description("Save changes automatically")
                    .on_toggle(|s: &mut App| s.styled_on = !s.styled_on)
                    .build(&k)
                    .key("styled-sw"),
            )
            .child(
                headless::Switch::new(s.headless_on, el().size(80.0, 20.0))
                    .label("Auto save")
                    .description("Save changes automatically")
                    .with_acts(h_acts)
                    .build()
                    .key("headless-sw"),
            )
            .child(
                headless::Switch::new(s.no_return_on, el().size(80.0, 20.0))
                    .label("Space only")
                    .press_on_return(false)
                    .on_toggle(|s: &mut App| s.no_return_on = !s.no_return_on)
                    .build()
                    .key("headless-no-return"),
            )
            .child(
                Switch::new(true)
                    .label("Airplane mode")
                    .hide_label()
                    .disabled(true)
                    .on_toggle(|s: &mut App| s.disabled_toggles += 1)
                    .build(&k)
                    .key("styled-dis"),
            )
            .child(
                headless::Switch::new(true, el().size(80.0, 20.0))
                    .label("Airplane mode")
                    .disabled(true)
                    .on_toggle(|s: &mut App| s.disabled_toggles += 1)
                    .build()
                    .key("headless-dis"),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let send = |rt: &mut Runtime<App>, key: Key| {
        rt.key(KeyEvent { key, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    };

    let tree = rt.accessibility_json();
    assert_same_a11y(&tree, "styled-sw", "headless-sw");
    assert_eq!(find_a11y(&tree, "styled-sw").unwrap()["role"], "switch");
    assert_eq!(states_of(find_a11y(&tree, "styled-sw").unwrap()), vec!["unchecked"]);
    assert_same_a11y(&tree, "styled-dis", "headless-dis");
    assert_eq!(states_of(find_a11y(&tree, "styled-dis").unwrap()), vec!["checked", "disabled"]);
    assert!(actions_of(find_a11y(&tree, "styled-dis").unwrap()).is_empty());

    // Both styled and headless Switch toggle on Enter (reconciled drift) and Space.
    rt.update(|_, tx| tx.focus("styled-sw", true));
    rt.frame(0.0);
    send(&mut rt, Key::Enter);
    assert!(rt.state.styled_on, "styled Switch toggles on Enter");
    send(&mut rt, Key::Text(" ".into()));
    assert!(!rt.state.styled_on, "styled Switch toggles on Space");
    send(&mut rt, Key::Enter);
    assert!(rt.state.styled_on);

    rt.update(|_, tx| tx.focus("headless-sw", true));
    rt.frame(0.0);
    send(&mut rt, Key::Enter);
    assert!(rt.state.headless_on, "headless Switch toggles on Enter");
    send(&mut rt, Key::Text(" ".into()));
    assert!(!rt.state.headless_on, "headless Switch toggles on Space");
    send(&mut rt, Key::Enter);
    assert!(rt.state.headless_on);

    let tree = rt.accessibility_json();
    assert_same_a11y(&tree, "styled-sw", "headless-sw");
    assert_eq!(states_of(find_a11y(&tree, "styled-sw").unwrap()), vec!["checked"]);

    // headless::Switch::press_on_return(false) opts out of Enter while keeping Space.
    rt.update(|_, tx| tx.focus("headless-no-return", true));
    rt.frame(0.0);
    send(&mut rt, Key::Enter);
    assert!(!rt.state.no_return_on);
    send(&mut rt, Key::Text(" ".into()));
    assert!(rt.state.no_return_on);

    // Disabled switches cannot take focus and ignore pointer clicks.
    for key in ["styled-dis", "headless-dis"] {
        rt.update(move |_, tx| tx.focus(key, true));
        rt.frame(0.0);
        assert!(rt.elements().iter().find(|e| e.focused).and_then(|e| e.key.as_deref()) != Some(key));
        let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
        rt.pointer_down(r[0] + 4.0, r[1] + 4.0);
        rt.pointer_up(r[0] + 4.0, r[1] + 4.0);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.disabled_toggles, 0);
}

#[test]
fn track_on_color_overrides_checked_fill_across_appearances_while_preserving_off_and_disabled() {
    const CUSTOM: Color = Color { r: 0.14, g: 0.72, b: 0.36, a: 1.0 };

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .padding(8.0)
            .gap(6.0)
            .child(Switch::new(true).track_on_color(CUSTOM).build(&k).key("compact-on"))
            .child(Switch::new(false).track_on_color(CUSTOM).build(&k).key("compact-off"))
            .child(Switch::new(true).track_on_color(CUSTOM).disabled(true).build(&k).key("compact-dis"))
            .child(Switch::new(true).web().track_on_color(CUSTOM).build(&k).key("web-on"))
            .child(Switch::new(false).web().track_on_color(CUSTOM).build(&k).key("web-off"))
            .child(Switch::new(true).web().track_on_color(CUSTOM).disabled(true).build(&k).key("web-dis"))
            .child(Switch::new(true).standard().track_on_color(CUSTOM).build(&k).key("std-on"))
            .child(Switch::new(false).standard().track_on_color(CUSTOM).build(&k).key("std-off"))
            .child(
                Switch::new(true)
                    .standard()
                    .track_on_color(CUSTOM)
                    .disabled(true)
                    .build(&k)
                    .key("std-dis"),
            )
    }

    let k = Kit::neutral(true);
    let mut rt = Runtime::new((), view, (200.0, 280.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();

    let ctrl = |key: &str| {
        let suffix = format!("{key}/control");
        els.iter()
            .find(|e| e.path.ends_with(&suffix))
            .unwrap_or_else(|| panic!("missing {suffix}"))
    };

    assert_eq!(ctrl("compact-on").fill, CUSTOM);
    assert_eq!(ctrl("compact-off").fill, k.c.layer_04);
    assert_eq!(ctrl("compact-dis").fill, k.c.bg_accent);
    assert!(ctrl("compact-dis").layer_opacity < 0.7);
    assert_eq!(ctrl("web-on").fill, CUSTOM);
    assert_eq!(ctrl("web-off").fill, k.c.layer_04);
    assert_eq!(ctrl("web-dis").fill, k.c.bg_accent);
    assert!(ctrl("web-dis").layer_opacity < 0.7);
    assert_eq!(ctrl("std-on").fill, CUSTOM);
    assert_eq!(ctrl("std-on").border_color, Some(CUSTOM));
    assert_eq!(ctrl("std-off").fill, k.c.surface_base);
    assert_eq!(ctrl("std-dis").fill, k.c.surface_disabled);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SwitchRepairMode {
    Normal,
    Disabled,
    Unfocusable,
    Hidden,
    ZeroSize,
    Invisible,
    Inert,
    Removed,
    Replaced,
    RoleChanged,
    ParentDisabled,
    ParentInvisible,
    ParentInert,
    Modal,
    A11yHidden,
}

fn all_states_of(node: &rune::rune_json::Value) -> Vec<&str> {
    let mut states: Vec<&str> = node["states"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str())
        .collect();
    states.sort_unstable();
    states
}

fn focused_key_of<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn focused_path_of<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).map(|e| e.path)
}

fn boot_and_focus<S: 'static>(rt: &mut Runtime<S>, key: Option<&str>, dt: f64) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(dt);
    if let Some(key) = key {
        rt.update(|_, tx| tx.focus(key, true));
        rt.frame(dt);
        if rt.stale() {
            rt.frame(dt);
        }
    }
}

fn assert_focus_fallback<S: 'static>(
    iso: &Runtime<S>,
    full: &Runtime<S>,
    views: &AtomicUsize,
    v0: usize,
    label: &str,
) {
    assert!(views.load(Ordering::Relaxed) > v0, "{label}: expected outer rebuild");
    let stats = iso.retained_stats();
    assert_eq!(
        (stats.splices, stats.fallbacks, stats.last_fallback),
        (0, 1, Some(RetainedFallbackReason::FocusOrIme)),
        "{label}: expected FocusOrIme fallback",
    );
    assert_eq!(focused_path_of(iso), focused_path_of(full), "{label}: focused path");
    assert_eq!(iso.accessibility_json(), full.accessibility_json(), "{label}: a11y");
    assert_instances_eq(iso, full, label);
}

fn assert_instances_eq<S: 'static>(iso: &Runtime<S>, full: &Runtime<S>, ctx: &str) {
    let (a, b) = (iso.instances(), full.instances());
    assert_eq!(a.len(), b.len(), "{ctx}: instance count mismatch");
    for (i, (ia, ib)) in a.iter().zip(b.iter()).enumerate() {
        assert_eq!(ia.rect.map(f32::to_bits), ib.rect.map(f32::to_bits), "{ctx}: rect[{i}]");
        assert_eq!(ia.radii.map(f32::to_bits), ib.radii.map(f32::to_bits), "{ctx}: radii[{i}]");
        assert_eq!(ia.fill.map(f32::to_bits), ib.fill.map(f32::to_bits), "{ctx}: fill[{i}]");
        assert_eq!(ia.border.map(f32::to_bits), ib.border.map(f32::to_bits), "{ctx}: border[{i}]");
        assert_eq!(ia.params.map(f32::to_bits), ib.params.map(f32::to_bits), "{ctx}: params[{i}]");
        assert_eq!(ia.uv.map(f32::to_bits), ib.uv.map(f32::to_bits), "{ctx}: uv[{i}]");
        assert_eq!(ia.clip.map(f32::to_bits), ib.clip.map(f32::to_bits), "{ctx}: clip[{i}]");
        assert_eq!(ia.fade, ib.fade, "{ctx}: fade[{i}]");
    }
}

fn assert_switch_parity<S: 'static>(
    iso: &Runtime<S>,
    full: &Runtime<S>,
    checked: bool,
    focused: bool,
    focus_visible: bool,
    ctx: &str,
) {
    let find_el = |rt: &Runtime<S>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("{ctx}: missing element {key}"))
    };
    let (e_iso, e_full) = (find_el(iso, "toggle"), find_el(full, "toggle"));
    assert_eq!(e_iso.role, "switch", "{ctx}: role");
    assert_eq!(e_iso.focused, focused, "{ctx}: focused");
    assert_eq!(e_iso.focus_visible, focus_visible, "{ctx}: focus_visible");
    assert_eq!(e_iso.focused, e_full.focused, "{ctx}: focused parity");
    assert_eq!(e_iso.focus_visible, e_full.focus_visible, "{ctx}: focus_visible parity");
    assert_eq!(e_iso.rect.map(f32::to_bits), e_full.rect.map(f32::to_bits), "{ctx}: rect parity");
    assert_eq!(
        e_iso.target.map(f32::to_bits),
        e_full.target.map(f32::to_bits),
        "{ctx}: target parity"
    );

    let (t_iso, t_full) = (iso.accessibility_json(), full.accessibility_json());
    let n_iso = find_a11y(&t_iso, "toggle").unwrap_or_else(|| panic!("{ctx}: missing a11y toggle"));
    let n_full =
        find_a11y(&t_full, "toggle").unwrap_or_else(|| panic!("{ctx}: missing full a11y toggle"));
    assert_eq!(n_iso["role"], "switch", "{ctx}: a11y role");
    let states_iso = all_states_of(n_iso);
    let states_full = all_states_of(n_full);
    assert_eq!(states_iso, states_full, "{ctx}: a11y states parity");
    assert_eq!(states_iso.contains(&"checked"), checked, "{ctx}: a11y checked");
    assert_eq!(states_iso.contains(&"focused"), focused, "{ctx}: a11y focused");
    assert_eq!(focused_key_of(iso), focused_key_of(full), "{ctx}: focused key parity");
    assert_instances_eq(iso, full, ctx);
}

#[test]
fn focused_switch_in_retained_region_splices_on_click_and_space() {
    const DT: f64 = 1.0 / 60.0;
    const BARS: usize = 260;

    struct Form {
        count: u32,
        after_presses: u32,
        use_retained: bool,
        handle: RetainedRegion,
        kit: Kit,
        views: Arc<AtomicUsize>,
        bar_builds: Arc<AtomicUsize>,
    }

    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        s.views.fetch_add(1, Ordering::Relaxed);
        let header = s
            .handle
            .view("header", |s: &Form, _| {
                let expected = s.count;
                Switch::new(expected % 2 != 0)
                    .key("toggle")
                    .label("Show records")
                    .on_toggle_tx(move |s: &mut Form, tx| {
                        assert_eq!(s.count, expected);
                        s.count += 1;
                        tx.instant();
                        if s.use_retained {
                            tx.retained_only(s.handle.token());
                        }
                    })
                    .build(&s.kit)
            })
            .size(200.0, 32.0);
        let after = el()
            .key("after")
            .role("button")
            .focusable(true)
            .size(80.0, 24.0)
            .on_press(|s: &mut Form| s.after_presses += 1);
        let bar_builds = Arc::clone(&s.bar_builds);
        let bars = (0..BARS).map(move |i| {
            bar_builds.fetch_add(1, Ordering::Relaxed);
            el().size(40.0 + ((i * 71) % 470) as f32, 1.0)
                .key(format!("value-{i}"))
                .fill(if i % 4 == 0 { Color::BLACK } else { Color::WHITE })
                .on_press(|_: &mut Form| {})
        });
        col().size(560.0, 640.0).child(header).child(after).children(bars)
    }

    let make = |use_retained: bool| {
        let views = Arc::new(AtomicUsize::new(0));
        let bar_builds = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            Form {
                count: 0,
                after_presses: 0,
                use_retained,
                handle: RetainedRegion::new(),
                kit: Kit::neutral(true),
                views: Arc::clone(&views),
                bar_builds: Arc::clone(&bar_builds),
            },
            view,
            (560.0, 640.0),
            Env::new(true, 1.333),
        );
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(DT);
        (rt, views, bar_builds)
    };

    // 1. Pointer clicks (first click focuses the switch; subsequent clicks toggle while focused).
    let (mut iso, iso_views, iso_bars) = make(true);
    let (mut full, full_views, _) = make(false);
    let (v0, b0) = (iso_views.load(Ordering::Relaxed), iso_bars.load(Ordering::Relaxed));
    let fv0 = full_views.load(Ordering::Relaxed);
    let (tx_x, tx_y) = iso.find("toggle").expect("toggle center");

    for k in 1..=4u32 {
        iso.pointer_move(tx_x, tx_y);
        iso.pointer_down(tx_x, tx_y);
        iso.pointer_up(tx_x, tx_y);
        iso.frame(DT);

        full.pointer_move(tx_x, tx_y);
        full.pointer_down(tx_x, tx_y);
        full.pointer_up(tx_x, tx_y);
        full.frame(DT);

        assert_eq!(iso.state.count, k);
        assert_eq!(full.state.count, k);
        assert_eq!(iso_views.load(Ordering::Relaxed), v0, "click {k} rebuilt outer view");
        assert_eq!(iso_bars.load(Ordering::Relaxed), b0, "click {k} rebuilt sibling bars");
        assert_eq!(full_views.load(Ordering::Relaxed), fv0 + k as usize);
        let stats = iso.retained_stats();
        assert_eq!((stats.splices, stats.fallbacks, stats.last_fallback), (u64::from(k), 0, None));
        assert_switch_parity(&iso, &full, k % 2 != 0, true, false, &format!("click {k}"));
    }

    // 2. Space toggles while keyboard-focused (keeps focus ring and skips outer view).
    let (mut iso, iso_views, iso_bars) = make(true);
    let (mut full, full_views, _) = make(false);
    iso.update(|_, tx| tx.focus("toggle", true));
    full.update(|_, tx| tx.focus("toggle", true));
    iso.frame(DT);
    full.frame(DT);
    if iso.stale() {
        iso.frame(DT);
    }
    if full.stale() {
        full.frame(DT);
    }
    let (v0, b0) = (iso_views.load(Ordering::Relaxed), iso_bars.load(Ordering::Relaxed));
    let fv0 = full_views.load(Ordering::Relaxed);
    let space = || KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() };

    for k in 1..=4u32 {
        iso.key(space());
        iso.frame(DT);
        full.key(space());
        full.frame(DT);

        assert_eq!(iso.state.count, k);
        assert_eq!(full.state.count, k);
        assert_eq!(iso_views.load(Ordering::Relaxed), v0, "space {k} rebuilt outer view");
        assert_eq!(iso_bars.load(Ordering::Relaxed), b0, "space {k} rebuilt sibling bars");
        assert_eq!(full_views.load(Ordering::Relaxed), fv0 + k as usize);
        let stats = iso.retained_stats();
        assert_eq!((stats.splices, stats.fallbacks, stats.last_fallback), (u64::from(k), 0, None));
        assert_switch_parity(&iso, &full, k % 2 != 0, true, true, &format!("space {k}"));
    }

    // 3. Moving focus out of the switch still updates focus, a11y, visuals, and next Space target.
    iso.update(|_, tx| tx.focus("after", true));
    full.update(|_, tx| tx.focus("after", true));
    iso.frame(DT);
    full.frame(DT);
    assert_eq!(focused_key_of(&iso).as_deref(), Some("after"));
    assert_switch_parity(&iso, &full, false, false, false, "focus moved out");
    iso.key(space());
    iso.frame(DT);
    full.key(space());
    full.frame(DT);
    assert_eq!((iso.state.count, iso.state.after_presses), (4, 1));
    assert_eq!((full.state.count, full.state.after_presses), (4, 1));

    // Requesting focus out alongside a retained invalidation falls back via FocusOrIme.
    iso.update(|_, tx| tx.focus("toggle", true));
    full.update(|_, tx| tx.focus("toggle", true));
    iso.frame(DT);
    full.frame(DT);
    let v_before = iso_views.load(Ordering::Relaxed);
    iso.update_retained(|s, tx| {
        s.count += 1;
        tx.instant();
        tx.focus("after", true);
        s.handle.invalidate();
    });
    full.update(|s, tx| {
        s.count += 1;
        tx.instant();
        tx.focus("after", true);
    });
    iso.frame(DT);
    full.frame(DT);
    assert!(iso_views.load(Ordering::Relaxed) > v_before);
    assert_eq!(iso.retained_stats().last_fallback, Some(RetainedFallbackReason::FocusOrIme));
    assert_eq!(focused_key_of(&iso).as_deref(), Some("after"));
    assert_switch_parity(&iso, &full, true, false, false, "retained invalidation moving focus");
}

#[test]
fn focused_switch_in_retained_region_falls_back_when_focus_needs_repair() {
    const DT: f64 = 1.0 / 60.0;

    struct Form {
        count: u32,
        after_presses: u32,
        mode: SwitchRepairMode,
        use_retained: bool,
        focus_events: Vec<bool>,
        handle: RetainedRegion,
        kit: Kit,
        views: Arc<AtomicUsize>,
    }

    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        s.views.fetch_add(1, Ordering::Relaxed);
        let header = s
            .handle
            .view("header", |s: &Form, _| {
                let make_switch = |key: &str, disabled: bool| {
                    let expected = s.count;
                    Switch::new(expected % 2 != 0)
                        .key(key)
                        .label("Show records")
                        .disabled(disabled)
                        .on_toggle_tx(move |s: &mut Form, tx| {
                            assert_eq!(s.count, expected);
                            s.count += 1;
                            tx.instant();
                            if s.use_retained {
                                tx.retained_only(s.handle.token());
                            }
                        })
                        .build(&s.kit)
                        .on_focus_change(|s: &mut Form, focused, _: &mut rune::Tx| {
                            s.focus_events.push(focused);
                        })
                };
                let (mut parent_disabled, mut parent_opacity, mut parent_inert) = (false, 1.0, false);
                let mut extra = None;
                let inner = match s.mode {
                    SwitchRepairMode::Normal => Some(make_switch("toggle", false)),
                    SwitchRepairMode::Disabled => Some(make_switch("toggle", true)),
                    SwitchRepairMode::Unfocusable => {
                        Some(make_switch("toggle", false).focusable(false))
                    }
                    SwitchRepairMode::Hidden => Some(make_switch("toggle", false).hidden(true)),
                    SwitchRepairMode::ZeroSize => {
                        Some(el().key("toggle").role("switch").focusable(true).size(0.0, 0.0))
                    }
                    SwitchRepairMode::Invisible => Some(make_switch("toggle", false).opacity(0.0)),
                    SwitchRepairMode::Inert => Some(make_switch("toggle", false).inert()),
                    SwitchRepairMode::Removed => None,
                    SwitchRepairMode::Replaced => Some(make_switch("toggle-b", false)),
                    SwitchRepairMode::RoleChanged => {
                        Some(el().key("toggle").role("button").focusable(true).size(80.0, 24.0))
                    }
                    SwitchRepairMode::ParentDisabled => {
                        parent_disabled = true;
                        Some(make_switch("toggle", false))
                    }
                    SwitchRepairMode::ParentInvisible => {
                        parent_opacity = 0.0;
                        Some(make_switch("toggle", false))
                    }
                    SwitchRepairMode::ParentInert => {
                        parent_inert = true;
                        Some(make_switch("toggle", false))
                    }
                    SwitchRepairMode::Modal => {
                        let ok = el().key("dlg-ok").role("button").label("OK").focusable(true).size(40.0, 20.0);
                        extra = Some(el().key("dlg").role("dialog").label("Confirm").modal_trap().absolute(0.0, 0.0).size(80.0, 24.0).child(ok));
                        Some(make_switch("toggle", false))
                    }
                    SwitchRepairMode::A11yHidden => {
                        Some(make_switch("toggle", false).a11y_hidden())
                    }
                };
                let mut wrap = el()
                    .key("wrap")
                    .size(200.0, 32.0)
                    .disabled(parent_disabled)
                    .opacity(parent_opacity);
                if parent_inert {
                    wrap = wrap.inert();
                }
                if let Some(inner) = inner {
                    wrap = wrap.child(inner);
                }
                if let Some(extra) = extra {
                    wrap = wrap.child(extra);
                }
                wrap
            })
            .size(200.0, 32.0);
        let after = el()
            .key("after")
            .role("button")
            .focusable(true)
            .size(80.0, 24.0)
            .on_press(|s: &mut Form| s.after_presses += 1);
        col().size(320.0, 120.0).child(header).child(after)
    }

    let make = |use_retained: bool| {
        let views = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            Form {
                count: 0,
                after_presses: 0,
                mode: SwitchRepairMode::Normal,
                use_retained,
                focus_events: Vec::new(),
                handle: RetainedRegion::new(),
                kit: Kit::neutral(true),
                views: Arc::clone(&views),
            },
            view,
            (320.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(DT);
        rt.update(|_, tx| tx.focus("toggle", true));
        rt.frame(DT);
        if rt.stale() {
            rt.frame(DT);
        }
        assert_eq!(focused_key_of(&rt).as_deref(), Some("toggle"));
        (rt, views)
    };

    let space = || KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() };

    // Nested focused switch inside an enabled visible wrapper still splices with 0 outer rebuilds.
    let (mut iso, iso_views) = make(true);
    let (mut full, _) = make(false);
    let v0 = iso_views.load(Ordering::Relaxed);
    iso.key(space());
    iso.frame(DT);
    full.key(space());
    full.frame(DT);
    assert_eq!(iso_views.load(Ordering::Relaxed), v0);
    assert_eq!(iso.retained_stats().splices, 1);
    assert_eq!(iso.state.focus_events, vec![true]);
    assert_switch_parity(&iso, &full, true, true, true, "nested switch splice");

    for mode in [
        SwitchRepairMode::Disabled,
        SwitchRepairMode::Unfocusable,
        SwitchRepairMode::Hidden,
        SwitchRepairMode::ZeroSize,
        SwitchRepairMode::Invisible,
        SwitchRepairMode::Inert,
        SwitchRepairMode::Removed,
        SwitchRepairMode::Replaced,
        SwitchRepairMode::RoleChanged,
        SwitchRepairMode::ParentDisabled,
        SwitchRepairMode::ParentInvisible,
        SwitchRepairMode::ParentInert,
        SwitchRepairMode::Modal,
    ] {
        let label = format!("repair mode {mode:?}");
        let (mut iso, iso_views) = make(true);
        let (mut full, _) = make(false);
        let v0 = iso_views.load(Ordering::Relaxed);
        iso.update_retained(|s, tx| {
            s.mode = mode;
            tx.instant();
            s.handle.invalidate();
        });
        full.update(|s, tx| {
            s.mode = mode;
            tx.instant();
        });
        iso.frame(DT);
        full.frame(DT);
        assert_focus_fallback(&iso, &full, &iso_views, v0, &label);
        assert_eq!(focused_key_of(&iso), focused_key_of(&full), "{label}: focused key");
        assert_eq!(iso.state.focus_events, full.state.focus_events, "{label}: focus_events");

        iso.key(space());
        iso.frame(DT);
        full.key(space());
        full.frame(DT);
        assert_eq!(iso.state.count, full.state.count, "{label}: count after Space");
        assert_eq!(
            iso.state.after_presses, full.state.after_presses,
            "{label}: after_presses after Space"
        );
        assert_eq!(
            focused_key_of(&iso),
            focused_key_of(&full),
            "{label}: focused key after Space"
        );
        assert_eq!(
            iso.state.focus_events, full.state.focus_events,
            "{label}: focus_events after Space"
        );
    }

    // Opening a modal while focus sits outside the region still reports UnsupportedSubtree.
    let (mut iso, iso_views) = make(true);
    iso.update(|_, tx| tx.focus("after", true)); iso.frame(DT); if iso.stale() { iso.frame(DT); }
    let v0 = iso_views.load(Ordering::Relaxed);
    iso.update_retained(|s, tx| { s.mode = SwitchRepairMode::Modal; tx.instant(); s.handle.invalidate(); });
    iso.frame(DT);
    assert!(iso_views.load(Ordering::Relaxed) > v0);
    assert_eq!(iso.retained_stats().last_fallback, Some(RetainedFallbackReason::UnsupportedSubtree));

    // `a11y_hidden` omits the switch from accessibility without moving focus or forcing rebuild.
    let (mut iso, iso_views) = make(true);
    let (mut full, _) = make(false);
    assert_eq!(iso.accessibility_json(), full.accessibility_json());
    let v0 = iso_views.load(Ordering::Relaxed);
    iso.update_retained(|s, tx| { s.mode = SwitchRepairMode::A11yHidden; tx.instant(); s.handle.invalidate(); });
    full.update(|s, tx| { s.mode = SwitchRepairMode::A11yHidden; tx.instant(); });
    iso.frame(DT);
    full.frame(DT);
    assert_eq!(iso_views.load(Ordering::Relaxed), v0);
    let st = iso.retained_stats();
    assert_eq!((st.splices, st.fallbacks, st.last_fallback), (1, 0, None));
    assert_eq!(focused_key_of(&iso).as_deref(), Some("toggle"));
    assert!(find_a11y(&iso.accessibility_json(), "toggle").is_none());
    assert_eq!(iso.accessibility_json(), full.accessibility_json());
    assert_instances_eq(&iso, &full, "a11y_hidden");
    iso.key(space()); iso.frame(DT);
    full.key(space()); full.frame(DT);
    assert_eq!((iso.state.count, full.state.count), (1, 1));
    assert_eq!(iso.accessibility_json(), full.accessibility_json());
    assert_instances_eq(&iso, &full, "a11y_hidden after Space");
}

#[test]
fn retained_switch_guards_keys_return_anchor_and_focus_follows() {
    const DT: f64 = 1.0 / 60.0;

    // 1. Keyed sibling insertion and removal around a keyed focused switch still splices cleanly.
    struct Keyed { on: bool, lead: bool, trail: bool, handle: RetainedRegion, kit: Kit, views: Arc<AtomicUsize> }
    fn keyed_view(s: &Keyed, _: &mut Cx<Keyed>) -> El {
        s.views.fetch_add(1, Ordering::Relaxed);
        let header = s.handle.view("header", |s: &Keyed, _| {
            let mut r = row().key("wrap").size(260.0, 32.0);
            if s.lead { r = r.child(el().key("lead").size(20.0, 20.0)); }
            r = r.child(Switch::new(s.on).key("toggle").label("Show").build(&s.kit));
            if s.trail { r = r.child(el().key("trail").size(20.0, 20.0)); }
            r
        }).size(260.0, 32.0);
        col().size(320.0, 120.0).child(header)
    }
    let make_keyed = || {
        let views = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            Keyed { on: false, lead: false, trail: false, handle: RetainedRegion::new(), kit: Kit::neutral(true), views: Arc::clone(&views) },
            keyed_view, (320.0, 120.0), Env::new(true, 1.0),
        );
        boot_and_focus(&mut rt, Some("toggle"), DT);
        (rt, views)
    };
    let (mut iso, iso_views) = make_keyed();
    let (mut full, _) = make_keyed();
    let v0 = iso_views.load(Ordering::Relaxed);
    for (i, (lead, trail, on)) in [(true, false, true), (true, true, false), (false, true, true), (false, false, false)].into_iter().enumerate() {
        iso.update_retained(|s, tx| { (s.lead, s.trail, s.on) = (lead, trail, on); tx.instant(); s.handle.invalidate(); });
        full.update(|s, tx| { (s.lead, s.trail, s.on) = (lead, trail, on); tx.instant(); });
        iso.frame(DT); full.frame(DT);
        assert_eq!(iso_views.load(Ordering::Relaxed), v0, "keyed shift {i} rebuilt outer");
        let st = iso.retained_stats();
        assert_eq!((st.splices, st.fallbacks, st.last_fallback), (i as u64 + 1, 0, None));
        assert_switch_parity(&iso, &full, on, true, true, &format!("keyed shift {i}"));
    }

    // 2. Unkeyed switches (replacement or sibling shift) and unkeyed wrappers fall back.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum UnkeyedCase { Replace, InsertBefore, RemoveBefore, UnkeyedWrap }
    struct Unkeyed { case: UnkeyedCase, step: u8, toggles: u32, handle: RetainedRegion, kit: Kit, views: Arc<AtomicUsize> }
    fn unkeyed_view(s: &Unkeyed, _: &mut Cx<Unkeyed>) -> El {
        s.views.fetch_add(1, Ordering::Relaxed);
        let header = s.handle.view("header", |s: &Unkeyed, _| {
            let sw = Switch::new(s.case == UnkeyedCase::UnkeyedWrap && s.step != 0)
                .label(if s.step == 0 { "First" } else { "Second" })
                .on_toggle(|s: &mut Unkeyed| s.toggles += 1);
            if s.case == UnkeyedCase::UnkeyedWrap {
                return row().size(260.0, 32.0).child(sw.key("toggle").build(&s.kit));
            }
            let mut r = row().key("wrap").size(260.0, 32.0);
            let lead = matches!((s.case, s.step != 0), (UnkeyedCase::InsertBefore, true) | (UnkeyedCase::RemoveBefore, false));
            if lead { r = r.child(el().key("lead").size(20.0, 20.0)); }
            r.child(sw.build(&s.kit))
        }).size(260.0, 32.0);
        col().size(320.0, 120.0).child(header)
    }
    for case in [UnkeyedCase::Replace, UnkeyedCase::InsertBefore, UnkeyedCase::RemoveBefore, UnkeyedCase::UnkeyedWrap] {
        let make = || {
            let views = Arc::new(AtomicUsize::new(0));
            let mut rt = Runtime::new(
                Unkeyed { case, step: 0, toggles: 0, handle: RetainedRegion::new(), kit: Kit::neutral(true), views: Arc::clone(&views) },
                unkeyed_view, (320.0, 120.0), Env::new(true, 1.0),
            );
            if case == UnkeyedCase::UnkeyedWrap {
                boot_and_focus(&mut rt, Some("toggle"), DT);
            } else {
                boot_and_focus(&mut rt, None, DT);
                let sw = rt.elements().into_iter().find(|e| e.role == "switch").expect("unkeyed switch");
                assert!(sw.key.is_none(), "{case:?}: expected unkeyed switch");
                let (x, y) = (sw.rect[0] + sw.rect[2] * 0.5, sw.rect[1] + sw.rect[3] * 0.5);
                rt.pointer_move(x, y); rt.pointer_down(x, y); rt.pointer_up(x, y);
                rt.frame(DT);
                if rt.stale() { rt.frame(DT); }
            }
            assert!(rt.elements().into_iter().any(|e| e.focused && e.role == "switch"), "{case:?}: not focused");
            (rt, views)
        };
        let (mut iso, iso_views) = make();
        let (mut full, _) = make();
        assert_eq!(iso.state.toggles, full.state.toggles);
        let v0 = iso_views.load(Ordering::Relaxed);
        iso.update_retained(|s, tx| { s.step = 1; tx.instant(); s.handle.invalidate(); });
        full.update(|s, tx| { s.step = 1; tx.instant(); });
        iso.frame(DT); full.frame(DT);
        assert_focus_fallback(&iso, &full, &iso_views, v0, &format!("unkeyed {case:?}"));
    }

    // 3. Host `focus_return` anchors and `focus_follows()` groups (inner, outer, dynamic) fall back.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum GuardCase { HostReturnAnchor, InnerFollows, OuterFollows, DynamicFollows }
    struct Guard { case: GuardCase, triggered: bool, handle: RetainedRegion, kit: Kit, views: Arc<AtomicUsize> }
    fn guard_view(s: &Guard, _: &mut Cx<Guard>) -> El {
        s.views.fetch_add(1, Ordering::Relaxed);
        let mut header = s.handle.view("header", |s: &Guard, _| {
            let toggle = Switch::new(s.case == GuardCase::HostReturnAnchor && s.triggered).key("toggle").label("Show").build(&s.kit);
            let mut wrap = row().key("wrap").size(220.0, 32.0);
            if s.case == GuardCase::HostReturnAnchor { return wrap.child(toggle); }
            if s.case == GuardCase::InnerFollows || (s.case == GuardCase::DynamicFollows && s.triggered) {
                wrap = wrap.focus_group().focus_follows();
            } else if s.case == GuardCase::DynamicFollows {
                wrap = wrap.focus_group();
            }
            let sib = el().key("sib").role("button").label("Other").focusable(true).focus_selected(s.triggered).size(60.0, 24.0);
            wrap.child(toggle).child(sib)
        }).size(220.0, 32.0);
        if s.case == GuardCase::HostReturnAnchor { header = header.focus_return("after"); }
        let mut root = col().key("root").size(320.0, 120.0);
        if s.case == GuardCase::OuterFollows { root = root.focus_group().focus_follows(); }
        root.child(header).child(el().key("after").role("button").label("After").focusable(true).size(60.0, 24.0))
    }
    for case in [GuardCase::HostReturnAnchor, GuardCase::InnerFollows, GuardCase::OuterFollows, GuardCase::DynamicFollows] {
        let make = || {
            let views = Arc::new(AtomicUsize::new(0));
            let mut rt = Runtime::new(
                Guard { case, triggered: false, handle: RetainedRegion::new(), kit: Kit::neutral(true), views: Arc::clone(&views) },
                guard_view, (320.0, 120.0), Env::new(true, 1.0),
            );
            boot_and_focus(&mut rt, Some("toggle"), DT);
            assert_eq!(focused_key_of(&rt).as_deref(), Some("toggle"));
            (rt, views)
        };
        let (mut iso, iso_views) = make();
        let (mut full, _) = make();
        let v0 = iso_views.load(Ordering::Relaxed);
        iso.update_retained(|s, tx| { s.triggered = true; tx.instant(); s.handle.invalidate(); });
        full.update(|s, tx| { s.triggered = true; tx.instant(); });
        iso.frame(DT); full.frame(DT);
        let label = format!("guard {case:?}");
        assert_focus_fallback(&iso, &full, &iso_views, v0, &label);
        if case != GuardCase::HostReturnAnchor {
            assert_eq!(focused_key_of(&iso).as_deref(), Some("sib"), "{label}: redirected focus");
        }
    }
}

#[test]
fn switch_thumb_inherits_motion_and_avoids_visual_rare_extra() {
    let mut k = Kit::neutral(true);
    assert_ne!(k.motion.control, Spring::NONE);
    for track in [Switch::new(false).compact_control(&k), Switch::new(false).standard_control(&k, false)] {
        let thumb = &track.children[0];
        assert_eq!(track.cold.motion, Some(k.motion.control));
        assert!(thumb.cold.is_empty(), "thumb should inherit motion without allocating ElColdSlot/ElRare");
        assert!(thumb.vis.cold.rare_extra_get().is_none(), "thumb gradient must stay out of VisualRareExtra");
        assert!(track.vis.cold.rare_extra_get().is_none(), "track gradient must stay out of VisualRareExtra");
    }

    k.motion.control = Spring::NONE;
    for track in [Switch::new(false).compact_control(&k), Switch::new(false).standard_control(&k, false)] {
        let thumb = &track.children[0];
        assert_eq!(thumb.cold.motion, Some(Spring::NONE));
        assert!(thumb.vis.cold.instant_motion, "Spring::NONE must keep authored instant_motion on thumb");
    }
}
