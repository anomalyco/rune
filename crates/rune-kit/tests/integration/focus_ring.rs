use rune::{Color, Cx, El, Env, Key, KeyEvent, Mods, PaintCommand, Runtime, SystemAccent, TextEdit, col, el, text};
use rune_kit::diff::{DiffState, DiffView};
use rune_kit::shell::{PaneState, TabItem, TabOrientation};
use rune_kit::*;

fn view(s: &TextEdit, cx: &mut Cx<TextEdit>) -> El {
    let k = Kit::neutral(cx.system_dark());
    let mut layers = Vec::new();
    let body = col().gap(8.0).items_start()
        .child(Button::new("Button").on_press(|_: &mut TextEdit| {}).build(&k))
        .child(IconButton::new(k.glyph.copy).on_press(|_: &mut TextEdit| {}).build(&k))
        .child(Switch::new(true).label("Switch").build(&k))
        .child(Checkbox::new(false).label("Checkbox").build(&k))
        .child(RadioGroup::new().item(RadioItem::new("Radio", true)).build(&k))
        .child(SegmentedControl::new(&["One", "Two"], Some(0)).build(&k))
        .child(Select::new("select", &["One", "Two"]).current(Some("One")).build(&k, &mut layers))
        .child(TextInput::new(s).on_edit(|s: &mut TextEdit| s).build(&k));
    root(body, layers)
}

/// Each control draws its own ring, so none adds the default one in the system focus colour.
#[test]
fn kit_controls_draw_one_ring_their_own() {
    let mut rt = Runtime::new(TextEdit::new(""), view, (400.0, 600.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    let pink = Color { r: 1.0, g: 0.0, b: 0.5, a: 1.0 };
    rt.set_system_accent(SystemAccent::new(pink, pink));
    rt.frame(0.0);
    let default_ring = pink.alpha(0.5).premul(1.0);
    let mut stops = Vec::new();
    for _ in 0..12 {
        rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        rt.frame(0.0);
        let Some(at) = rt.elements().into_iter().find(|e| e.focused).map(|e| e.path) else { continue };
        assert!(!rt.instances.iter().any(|i| i.border == default_ring), "{at} drew the default ring");
        if !stops.contains(&at) { stops.push(at); }
    }
    assert!(stops.len() >= 8, "Tab visited {stops:?}");
}

const FOCUS_SENTINEL: Color = Color { r: 0.9, g: 0.1, b: 0.8, a: 1.0 };

#[derive(Clone, Copy)]
enum ControlKind {
    Segmented,
    TextInputAction,
    Slider,
    SliderKnobless,
    SliderMixed,
    RangeSlider,
    ShortcutRecorder,
    ColorPicker,
    DatePicker,
}

struct Harness {
    ring: Option<FocusRingMetrics>,
    kind: ControlKind,
    edit: TextEdit,
    shortcut: ShortcutRecorderState,
    date: DatePickerState,
}

fn harness_view(s: &Harness, cx: &mut Cx<Harness>) -> El {
    if matches!(s.kind, ControlKind::TextInputAction) {
        // `action_button` omits `.focusable(true)` on desktop so presses keep editor focus;
        // enable `web_focus` so Tab visits the pressable `role="button"` copy action.
        cx.web_focus();
    }
    let mut k = Kit::neutral(true);
    k.c.border_focus = FOCUS_SENTINEL;
    k.metrics.focus_ring = s.ring;
    let control = match s.kind {
        ControlKind::Segmented => SegmentedControl::new(&["One", "Two"], Some(0)).key("seg").build(&k),
        ControlKind::TextInputAction => TextInput::new(&s.edit)
            .on_edit(|s: &mut Harness| &mut s.edit)
            .copy_button()
            .on_action(|_: &mut Harness, _| {})
            .build(&k)
            .key("ti"),
        ControlKind::Slider => Slider::new("sl", 0.5).build(&k),
        ControlKind::SliderKnobless => Slider::new("sl", 0.5).knobless().build(&k),
        ControlKind::SliderMixed => Slider::new("sl", 0.5).mixed(true).build(&k),
        ControlKind::RangeSlider => RangeSlider::new("rsl", 0.25, 0.75).build(&k),
        ControlKind::ShortcutRecorder => {
            ShortcutRecorder::new("sr", &s.shortcut, |s: &mut Harness| &mut s.shortcut).build(&k)
        }
        ControlKind::ColorPicker => ColorPicker::new(Hsv { h: 0.0, s: 1.0, v: 1.0 })
            .swatches([Hsv { h: 120.0, s: 1.0, v: 1.0 }])
            .build(&k),
        ControlKind::DatePicker => DatePicker::new(&s.date).key("cal").build(&k),
    };
    col().padding(16.0).items_start().child(control)
}

fn is_sentinel(c: Color) -> bool {
    (c.r - FOCUS_SENTINEL.r).abs() < 1e-4
        && (c.g - FOCUS_SENTINEL.g).abs() < 1e-4
        && (c.b - FOCUS_SENTINEL.b).abs() < 1e-4
        && (c.a - FOCUS_SENTINEL.a).abs() < 1e-4
}

fn tab_focus_rings(kind: ControlKind, ring: Option<FocusRingMetrics>) -> Vec<(String, Vec<(f32, f32)>)> {
    let state = Harness {
        ring,
        kind,
        edit: TextEdit::new("hello"),
        shortcut: ShortcutRecorderState::default(),
        date: DatePickerState::new(DateValue::new(2026, 4, 15)),
    };
    let mut rt = Runtime::new(state, harness_view, (480.0, 480.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    let mut visited = Vec::new();
    for _ in 0..16 {
        rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        let snap = rt.frame_snapshot(0.0);
        let els = rt.elements();
        let Some(focused) = els.into_iter().find(|e| e.focused) else { continue };
        if visited.iter().any(|(p, _)| p == &focused.path) {
            break;
        }
        let rings = snap
            .snapshot
            .commands
            .iter()
            .filter_map(|cmd| match cmd {
                PaintCommand::Outline { width, offset, color, .. } if is_sentinel(*color) => {
                    Some((*width, *offset))
                }
                _ => None,
            })
            .collect();
        visited.push((focused.path, rings));
    }
    visited
}

fn rings_for_suffix<'a>(stops: &'a [(String, Vec<(f32, f32)>)], suffix: &str) -> &'a [(f32, f32)] {
    stops
        .iter()
        .find(|(path, _)| path.ends_with(suffix))
        .map(|(_, rings)| rings.as_slice())
        .unwrap_or_else(|| panic!("Tab did not visit {suffix:?}; visited: {stops:?}"))
}

#[test]
fn controls_read_kit_focus_ring_metrics_and_preserve_defaults() {
    let custom = Some(FocusRingMetrics { width: 1.5, offset: 2.0 });

    let seg_default = tab_focus_rings(ControlKind::Segmented, None);
    let seg_custom = tab_focus_rings(ControlKind::Segmented, custom);
    assert_eq!(rings_for_suffix(&seg_default, "/segment0"), &[(2.0, -2.0)]);
    assert_eq!(rings_for_suffix(&seg_custom, "/segment0"), &[(1.5, 2.0)]);

    let ti_default = tab_focus_rings(ControlKind::TextInputAction, None);
    let ti_custom = tab_focus_rings(ControlKind::TextInputAction, custom);
    assert_eq!(rings_for_suffix(&ti_default, "/action"), &[(2.0, -2.0)]);
    assert_eq!(rings_for_suffix(&ti_custom, "/action"), &[(1.5, 2.0)]);
    // Outer TextInput shell remains governed by Kit::metrics.field (default 1.0, -1.0).
    assert_eq!(rings_for_suffix(&ti_custom, "/input"), &[(1.0, -1.0)]);

    for kind in [ControlKind::Slider, ControlKind::SliderKnobless, ControlKind::SliderMixed] {
        let def = tab_focus_rings(kind, None);
        let ovr = tab_focus_rings(kind, custom);
        assert_eq!(def.len(), 1, "expected one slider stop: {def:?}");
        assert_eq!(def[0].1, vec![(2.0, 2.0)]);
        assert_eq!(ovr[0].1, vec![(1.5, 2.0)]);
    }

    let rsl_default = tab_focus_rings(ControlKind::RangeSlider, None);
    let rsl_custom = tab_focus_rings(ControlKind::RangeSlider, custom);
    assert_eq!(rsl_default.len(), 2, "expected two RangeSlider stops: {rsl_default:?}");
    assert_eq!(rsl_custom.len(), 2, "expected two RangeSlider stops: {rsl_custom:?}");
    for (_, rings) in &rsl_default {
        assert_eq!(rings, &[(2.0, 2.0)]);
    }
    for (_, rings) in &rsl_custom {
        assert_eq!(rings, &[(1.5, 2.0)]);
    }

    let sr_default = tab_focus_rings(ControlKind::ShortcutRecorder, None);
    let sr_custom = tab_focus_rings(ControlKind::ShortcutRecorder, custom);
    assert_eq!(rings_for_suffix(&sr_default, "/sr"), &[(2.0, 2.0)]);
    assert_eq!(rings_for_suffix(&sr_custom, "/sr"), &[(1.5, 2.0)]);

    let cp_default = tab_focus_rings(ControlKind::ColorPicker, None);
    let cp_custom = tab_focus_rings(ControlKind::ColorPicker, custom);
    for suffix in ["/square", "/hue", "/swatch0"] {
        assert_eq!(rings_for_suffix(&cp_default, suffix), &[(2.0, 2.0)]);
        assert_eq!(rings_for_suffix(&cp_custom, suffix), &[(1.5, 2.0)]);
    }

    let dp_default = tab_focus_rings(ControlKind::DatePicker, None);
    let dp_custom = tab_focus_rings(ControlKind::DatePicker, custom);
    assert_eq!(rings_for_suffix(&dp_default, "/cal-day-2026-04-15"), &[(2.0, 1.0)]);
    assert_eq!(rings_for_suffix(&dp_custom, "/cal-day-2026-04-15"), &[(1.5, 2.0)]);
}

#[test]
fn focus_ring_metrics_sanitizes_negative_and_non_finite_values() {
    for bad_width in [-3.0, f32::NAN, f32::INFINITY] {
        let stops = tab_focus_rings(
            ControlKind::Segmented,
            Some(FocusRingMetrics { width: bad_width, offset: 2.0 }),
        );
        assert!(rings_for_suffix(&stops, "/segment0").is_empty(), "width={bad_width}");
    }
    for bad_offset in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let stops = tab_focus_rings(
            ControlKind::Segmented,
            Some(FocusRingMetrics { width: 1.5, offset: bad_offset }),
        );
        assert_eq!(rings_for_suffix(&stops, "/segment0"), &[(1.5, 0.0)], "offset={bad_offset}");
    }
}

#[test]
fn switch_key_builder_sets_root_key_and_ignores_blank() {
    let k = Kit::neutral(true);
    assert_eq!(Switch::new(true).key("my-switch").build(&k).key_ref(), Some("my-switch"));
    assert_eq!(Switch::new(true).key("   ").build(&k).key_ref(), None);
    assert_eq!(Switch::new(false).key("").build(&k).key_ref(), None);
    assert_eq!(Switch::new(false).build(&k).key_ref(), None);
}

const DANGER_SENTINEL: Color = Color { r: 0.85, g: 0.15, b: 0.15, a: 1.0 };

#[derive(Clone, Copy)]
enum ContainerKind {
    SelectInline,
    SelectField,
    SelectFieldFocused,
    SelectFieldInvalid,
    Accordion,
    CollapsibleDefault,
    CollapsibleInset,
    CollapsibleCustom,
    CollapsibleCustomThenInset,
    CollapsibleInsetThenCustom,
    ListRowPlain,
    ListRowTrailing,
    WheelPicker,
    WheelPickerForced,
    SplitView,
    SplitPane,
    TabStrip,
    DiffView,
}

struct ContainerHarness {
    ring: Option<FocusRingMetrics>,
    kind: ContainerKind,
    wheel: WheelPickerState,
    wheel_items: Vec<WheelOption<i32>>,
    sidebar: PaneState,
    diff: DiffState,
}

fn color_matches(a: Color, b: Color) -> bool {
    (a.r - b.r).abs() < 1e-4
        && (a.g - b.g).abs() < 1e-4
        && (a.b - b.b).abs() < 1e-4
        && (a.a - b.a).abs() < 1e-4
}

fn outlines_matching(commands: &[PaintCommand], target: Color) -> Vec<(f32, f32)> {
    commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCommand::Outline { width, offset, color, .. } if color_matches(*color, target) => {
                Some((*width, *offset))
            }
            _ => None,
        })
        .collect()
}

fn container_harness_view(s: &ContainerHarness, cx: &mut Cx<ContainerHarness>) -> El {
    cx.web_focus();
    let mut k = Kit::neutral(true);
    k.c.border_focus = FOCUS_SENTINEL;
    k.c.danger.fg = DANGER_SENTINEL;
    k.metrics.focus_ring = s.ring;
    if matches!(s.kind, ContainerKind::WheelPickerForced) {
        k.forced = Some(FOCUS_SENTINEL);
    }
    let mut layers = Vec::new();
    let control = match s.kind {
        ContainerKind::SelectInline => Select::new("sel", &["One", "Two"])
            .current(Some("One"))
            .appearance(SelectAppearance::Inline)
            .build(&k, &mut layers),
        ContainerKind::SelectField => Select::new("sel", &["One", "Two"])
            .current(Some("One"))
            .appearance(SelectAppearance::Field)
            .build(&k, &mut layers),
        ContainerKind::SelectFieldFocused => Select::new("sel", &["One", "Two"])
            .current(Some("One"))
            .appearance(SelectAppearance::Field)
            .state(State::Focus)
            .build(&k, &mut layers),
        ContainerKind::SelectFieldInvalid => Select::new("sel", &["One", "Two"])
            .current(Some("One"))
            .appearance(SelectAppearance::Field)
            .invalid(true)
            .build(&k, &mut layers),
        ContainerKind::Accordion => Accordion::new()
            .item(AccordionItem::new("Plain").on_toggle(|_: &mut ContainerHarness| {}))
            .item(AccordionItem::new("WithTrailing").trailing(text("tag")).on_toggle(|_: &mut ContainerHarness| {}))
            .build(&k),
        ContainerKind::CollapsibleDefault => Collapsible::new("Section", false)
            .key("col")
            .on_toggle(|_: &mut ContainerHarness| {})
            .build(&k),
        ContainerKind::CollapsibleInset => Collapsible::new("Section", false)
            .key("col")
            .focus_ring_inset()
            .on_toggle(|_: &mut ContainerHarness| {})
            .build(&k),
        ContainerKind::CollapsibleCustom => Collapsible::new("Section", false)
            .key("col")
            .focus_ring(3.0, 1.0)
            .on_toggle(|_: &mut ContainerHarness| {})
            .build(&k),
        ContainerKind::CollapsibleCustomThenInset => Collapsible::new("Section", false)
            .key("col")
            .focus_ring(3.0, 1.0)
            .focus_ring_inset()
            .on_toggle(|_: &mut ContainerHarness| {})
            .build(&k),
        ContainerKind::CollapsibleInsetThenCustom => Collapsible::new("Section", false)
            .key("col")
            .focus_ring_inset()
            .focus_ring(3.0, 1.0)
            .on_toggle(|_: &mut ContainerHarness| {})
            .build(&k),
        ContainerKind::ListRowPlain => ListRow::new("Plain")
            .key("lr")
            .on_press(|_: &mut ContainerHarness| {})
            .build(&k),
        ContainerKind::ListRowTrailing => ListRow::new("Trailing")
            .key("lr")
            .on_press(|_: &mut ContainerHarness| {})
            .trailing(text("tag"))
            .build(&k),
        ContainerKind::WheelPicker | ContainerKind::WheelPickerForced => {
            WheelPicker::new(&s.wheel, &s.wheel_items)
                .key("wp")
                .value(Some(10))
                .width(120.0)
                .item_height(40.0)
                .visible_count(3)
                .on_edit(|st: &mut ContainerHarness| &mut st.wheel)
                .build(&k)
        }
        ContainerKind::SplitView => SplitView::new(col().key("main").w_full().h_full())
            .reduced_motion(true)
            .grip_tab_stop(true)
            .sidebar(&s.sidebar, |st: &mut ContainerHarness| &mut st.sidebar, col().key("side"))
            .build(&k),
        ContainerKind::SplitPane => SplitPane::horizontal(0.5, el().key("a"), el().key("b"))
            .key("sp")
            .tab_stop(true)
            .on_change(|_: &mut ContainerHarness, _| {})
            .build(&k),
        ContainerKind::TabStrip => TabStrip::<ContainerHarness>::new("tabs", TabOrientation::Horizontal)
            .tabs([TabItem::new("t0", "Tab 0")])
            .viewport_width(Some(400.0))
            .active(Some("t0"))
            .build(&k),
        ContainerKind::DiffView => DiffView::new(
            |st: &ContainerHarness| &st.diff,
            |st: &mut ContainerHarness| &mut st.diff,
        )
        .key("dv")
        .focusable(true)
        .build(s, &k),
    };
    root(col().w_full().h_full().padding(16.0).child(control), layers)
}

fn new_container_rt(kind: ContainerKind, ring: Option<FocusRingMetrics>) -> Runtime<ContainerHarness> {
    let state = ContainerHarness {
        ring,
        kind,
        wheel: WheelPickerState::new(),
        wheel_items: vec![WheelOption::new(10, "10"), WheelOption::new(20, "20")],
        sidebar: PaneState::new(200.0).range(150.0, 300.0),
        diff: DiffState::default(),
    };
    let mut rt = Runtime::new(state, container_harness_view, (800.0, 480.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    rt.set_system_reduced_motion(true);
    rt
}

fn container_tab_rings(kind: ContainerKind, ring: Option<FocusRingMetrics>) -> Vec<(String, Vec<(f32, f32)>)> {
    let mut rt = new_container_rt(kind, ring);
    rt.frame(0.0);
    let mut visited = Vec::new();
    for _ in 0..16 {
        rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        let snap = rt.frame_snapshot(0.0);
        let Some(focused) = rt.elements().into_iter().find(|e| e.focused) else { continue };
        if visited.iter().any(|(p, _)| p == &focused.path) {
            break;
        }
        visited.push((focused.path, outlines_matching(&snap.snapshot.commands, FOCUS_SENTINEL)));
    }
    visited
}

#[test]
fn select_containers_and_shell_read_kit_focus_ring_metrics() {
    let custom = Some(FocusRingMetrics { width: 1.5, offset: 2.0 });

    let single_stop_cases = [
        ("SelectInline", ContainerKind::SelectInline, (2.0, 2.0), (1.5, 2.0)),
        ("SelectField", ContainerKind::SelectField, (1.0, -1.0), (1.5, 2.0)),
        ("CollapsibleDefault", ContainerKind::CollapsibleDefault, (2.0, 2.0), (1.5, 2.0)),
        ("CollapsibleInset", ContainerKind::CollapsibleInset, (2.0, -2.0), (1.5, -1.5)),
        ("CollapsibleCustom", ContainerKind::CollapsibleCustom, (3.0, 1.0), (3.0, 1.0)),
        ("CollapsibleCustomThenInset", ContainerKind::CollapsibleCustomThenInset, (3.0, -3.0), (3.0, -3.0)),
        ("CollapsibleInsetThenCustom", ContainerKind::CollapsibleInsetThenCustom, (3.0, 1.0), (3.0, 1.0)),
        ("ListRowPlain", ContainerKind::ListRowPlain, (2.0, -2.0), (1.5, 2.0)),
        ("ListRowTrailing", ContainerKind::ListRowTrailing, (2.0, -2.0), (1.5, 2.0)),
    ];
    for (name, kind, expected_default, expected_custom) in single_stop_cases {
        let def = container_tab_rings(kind, None);
        let ovr = container_tab_rings(kind, custom);
        assert_eq!(def.len(), 1, "{name}: expected 1 Tab stop (default), got {def:?}");
        assert_eq!(def[0].1, vec![expected_default], "{name} default");
        assert_eq!(ovr.len(), 1, "{name}: expected 1 Tab stop (custom), got {ovr:?}");
        assert_eq!(ovr[0].1, vec![expected_custom], "{name} custom");
    }

    // Controls that can expose additional focusable descendants (e.g. WheelPicker rows or
    // internal scroll containers under `web_focus`): match the target stop by suffix.
    let suffix_cases = [
        ("WheelPicker", ContainerKind::WheelPicker, "/wp", (2.0, 2.0), (1.5, 2.0)),
        ("WheelPickerForced", ContainerKind::WheelPickerForced, "/wp", (2.0, 2.0), (1.5, 2.0)),
        ("SplitView", ContainerKind::SplitView, "/sidebar-grip", (2.0, -2.0), (1.5, 2.0)),
        ("SplitPane", ContainerKind::SplitPane, "/sp-handle", (2.0, -2.0), (1.5, 2.0)),
        ("TabStrip", ContainerKind::TabStrip, "/t-t0/pill", (2.0, -2.0), (1.5, 2.0)),
        ("DiffView", ContainerKind::DiffView, "/dv", (2.0, -2.0), (1.5, 2.0)),
    ];
    for (name, kind, suffix, expected_default, expected_custom) in suffix_cases {
        let def = container_tab_rings(kind, None);
        let ovr = container_tab_rings(kind, custom);
        assert_eq!(rings_for_suffix(&def, suffix), &[expected_default], "{name} default: {def:?}");
        assert_eq!(rings_for_suffix(&ovr, suffix), &[expected_custom], "{name} custom: {ovr:?}");
    }

    // Accordion plain trigger (L323) and trigger with trailing content (L342).
    let acc_def = container_tab_rings(ContainerKind::Accordion, None);
    let acc_ovr = container_tab_rings(ContainerKind::Accordion, custom);
    assert_eq!(acc_def.len(), 2, "Accordion default stops: {acc_def:?}");
    assert_eq!(acc_ovr.len(), 2, "Accordion custom stops: {acc_ovr:?}");
    for (_, rings) in &acc_def {
        assert_eq!(rings, &[(2.0, -2.0)]);
    }
    for (_, rings) in &acc_ovr {
        assert_eq!(rings, &[(1.5, 2.0)]);
    }

    // Select Field preview `State::Focus` uses `outline` (L686) with `focus_ring_metrics_or`.
    let mut rt_def = new_container_rt(ContainerKind::SelectFieldFocused, None);
    assert_eq!(outlines_matching(&rt_def.frame_snapshot(0.0).snapshot.commands, FOCUS_SENTINEL), vec![(1.0, -1.0)]);
    let mut rt_ovr = new_container_rt(ContainerKind::SelectFieldFocused, custom);
    assert_eq!(outlines_matching(&rt_ovr.frame_snapshot(0.0).snapshot.commands, FOCUS_SENTINEL), vec![(1.5, 2.0)]);

    // Select Field invalid danger outline stays hardcoded at (1.0, -1.0) under custom focus_ring.
    let mut rt_inv = new_container_rt(ContainerKind::SelectFieldInvalid, custom);
    let snap_inv = rt_inv.frame_snapshot(0.0);
    assert_eq!(outlines_matching(&snap_inv.snapshot.commands, DANGER_SENTINEL), vec![(1.0, -1.0)]);
    assert!(outlines_matching(&snap_inv.snapshot.commands, FOCUS_SENTINEL).is_empty());
}
