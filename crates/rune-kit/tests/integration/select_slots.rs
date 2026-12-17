use rune::{Cx, El, Env, Runtime, col, el, icon, text};
use rune_kit::{Badge, Kit, Select, SelectAppearance, SelectOption, SelectOptionState, root};

#[derive(Clone, Copy)]
struct SlotSpec {
    appearance: SelectAppearance,
    width: Option<f32>,
    fill: bool,
    trigger_only: bool,
    open: bool,
    leading: bool,
    icon: bool,
    trailing: bool,
    long_label: bool,
    toggles: usize,
}

impl Default for SlotSpec {
    fn default() -> Self {
        Self {
            appearance: SelectAppearance::Field,
            width: None,
            fill: false,
            trigger_only: false,
            open: false,
            leading: false,
            icon: false,
            trailing: false,
            long_label: false,
            toggles: 0,
        }
    }
}

const LONG_LABEL: &str = "An extraordinarily long option label that must truncate between slots";

fn view(spec: &SlotSpec, _: &mut Cx<SlotSpec>) -> El {
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let current = if spec.long_label { LONG_LABEL } else { "Default" };
    let mut s = Select::new("origin", &["Default", "Custom", LONG_LABEL])
        .label("Origin")
        .current(Some(current))
        .appearance(spec.appearance)
        .open(spec.open)
        .on_toggle(|s: &mut SlotSpec| {
            s.open = !s.open;
            s.toggles += 1;
        })
        .on_close(|s: &mut SlotSpec| s.open = false);
    if let Some(w) = spec.width {
        s = s.width(w);
    }
    if spec.fill {
        s = s.fill();
    }
    if spec.leading {
        s = s.leading(
            el().key("swatch")
                .size(12.0, 12.0)
                .radius(6.0)
                .fill(k.c.bg_accent)
                .child(text("SW")),
        );
    }
    if spec.icon {
        s = s.icon(k.glyph.search);
    }
    if spec.trailing {
        s = s.trailing(Badge::new("Layer").build(&k));
    }
    let trigger = if spec.trigger_only {
        s.trigger(&k)
    } else {
        s.build(&k, &mut layer)
    };
    let container_w = if spec.fill { spec.width.unwrap_or(160.0) } else { 420.0 };
    let body = col().w(container_w).items_start().child(trigger);
    root(el().w_full().h_full().child(body), layer)
}

fn run(spec: SlotSpec) -> Runtime<SlotSpec> {
    let mut rt = Runtime::new(spec, view, (500.0, 300.0), Env::new(true, 1.0));
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    rt
}

fn find_rect(rt: &Runtime<SlotSpec>, key: &str) -> Option<[f32; 4]> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.rect)
}

fn rect(rt: &Runtime<SlotSpec>, key: &str) -> [f32; 4] {
    find_rect(rt, key).unwrap_or_else(|| panic!("missing element {key}"))
}

#[test]
fn plain_select_leaves_default_geometry_and_omits_slot_wrappers() {
    for appearance in [SelectAppearance::Inline, SelectAppearance::Field] {
        let rt = run(SlotSpec { appearance, ..SlotSpec::default() });
        let trig = rect(&rt, "origin-trigger");
        let val = rect(&rt, "value");
        let chev = rect(&rt, "chevron");
        assert!(find_rect(&rt, "leading").is_none(), "default {appearance:?} has no leading wrapper");
        assert!(find_rect(&rt, "icon").is_none(), "default {appearance:?} has no icon");
        assert!(find_rect(&rt, "trailing").is_none(), "default {appearance:?} has no trailing wrapper");
        match appearance {
            SelectAppearance::Inline => {
                assert_eq!(trig[3], 24.0);
                assert!((val[0] - (trig[0] + 8.0)).abs() < 0.5, "inline value starts 8pt in: val={val:?} trig={trig:?}");
            }
            SelectAppearance::Field => {
                assert_eq!(trig[2], 280.0);
                assert_eq!(trig[3], 28.0);
                assert!((val[0] - (trig[0] + 8.0)).abs() < 0.5, "field value starts 8pt in: val={val:?} trig={trig:?}");
            }
        }
        assert!(val[0] + val[2] <= chev[0] + 0.5, "value stays left of chevron: val={val:?} chev={chev:?}");
        assert!(chev[0] + chev[2] <= trig[0] + trig[2] + 0.5, "chevron stays inside trigger: chev={chev:?} trig={trig:?}");
    }
}

#[test]
fn slots_lay_out_in_order_for_inline_field_and_trigger_only() {
    for (appearance, trigger_only, open) in [
        (SelectAppearance::Inline, false, false),
        (SelectAppearance::Field, false, false),
        (SelectAppearance::Field, true, false),
        (SelectAppearance::Field, false, true),
    ] {
        let rt = run(SlotSpec {
            appearance,
            trigger_only,
            open,
            leading: true,
            icon: true,
            trailing: true,
            ..SlotSpec::default()
        });
        let trig = rect(&rt, "origin-trigger");
        let lead = rect(&rt, "leading");
        let icon = rect(&rt, "icon");
        let val = rect(&rt, "value");
        let trail = rect(&rt, "trailing");
        let chev = rect(&rt, "chevron");

        assert!((lead[0] - (trig[0] + 8.0)).abs() < 0.5, "leading inset 8pt ({appearance:?}): lead={lead:?} trig={trig:?}");
        assert_eq!(lead[2], 12.0, "leading keeps custom width");
        assert_eq!(icon[2], 14.0, "icon uses 14pt size");
        assert_eq!(icon[3], 14.0, "icon uses 14pt size");
        assert!(trail[2] > 0.0, "trailing badge renders non-zero width");

        assert!(lead[0] + lead[2] < icon[0], "leading before icon: {lead:?} vs {icon:?}");
        assert!(icon[0] + icon[2] < val[0], "icon before value: {icon:?} vs {val:?}");
        assert!(val[0] + val[2] < trail[0], "value before trailing: {val:?} vs {trail:?}");
        assert!(trail[0] + trail[2] < chev[0], "trailing before chevron: {trail:?} vs {chev:?}");
        assert!(chev[0] + chev[2] <= trig[0] + trig[2] + 0.5, "chevron inside trigger: {chev:?} vs {trig:?}");

        for (name, r) in [("leading", lead), ("icon", icon), ("trailing", trail)] {
            assert!(
                r[1] >= trig[1] - 0.5 && r[1] + r[3] <= trig[1] + trig[3] + 0.5,
                "{name} {r:?} stays vertically inside trigger {trig:?}",
            );
        }
    }
}

#[test]
fn narrow_field_truncates_value_without_shrinking_or_overflowing_slots() {
    for fill in [false, true] {
        let rt = run(SlotSpec {
            appearance: SelectAppearance::Field,
            width: Some(180.0),
            fill,
            leading: true,
            icon: true,
            trailing: true,
            long_label: true,
            ..SlotSpec::default()
        });
        let trig = rect(&rt, "origin-trigger");
        let lead = rect(&rt, "leading");
        let icon = rect(&rt, "icon");
        let val = rect(&rt, "value");
        let trail = rect(&rt, "trailing");
        let chev = rect(&rt, "chevron");

        assert_eq!(trig[2], 180.0, "narrow trigger must not grow past 180pt (fill={fill}): {trig:?}");
        assert_eq!(lead[2], 12.0, "leading swatch must not shrink (fill={fill}): {lead:?}");
        assert_eq!(icon[2], 14.0, "icon must not shrink (fill={fill}): {icon:?}");
        assert!(trail[2] >= 20.0, "trailing badge must not collapse (fill={fill}): {trail:?}");
        assert!(val[0] + val[2] <= trail[0] + 0.5, "truncated value {val:?} must stay clear of trailing {trail:?}");
        assert!(trail[0] + trail[2] <= chev[0] + 0.5, "trailing {trail:?} must stay clear of chevron {chev:?}");
        assert!(chev[0] + chev[2] <= trig[0] + trig[2] + 0.5, "chevron {chev:?} must stay inside trigger {trig:?}");
    }
}

#[test]
fn slots_are_hidden_from_accessibility_and_presses_toggle_the_select() {
    let mut rt = run(SlotSpec {
        appearance: SelectAppearance::Field,
        leading: true,
        icon: true,
        trailing: true,
        ..SlotSpec::default()
    });

    let tree = rt.accessibility_json();
    let dump = tree.to_string();
    assert!(!dump.contains("\"Layer\""), "trailing Badge must be pruned from combobox a11y tree: {dump}");
    assert!(!dump.contains("\"SW\""), "leading text must be pruned from combobox a11y tree: {dump}");

    fn find_a11y<'a>(node: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
        if node.get("key").and_then(|v| v.as_str()) == Some(key) {
            return Some(node);
        }
        node.get("children")
            .and_then(|c| c.as_array())
            .and_then(|arr| arr.iter().find_map(|child| find_a11y(child, key)))
    }
    let combo = find_a11y(&tree, "origin-trigger").expect("combobox node present");
    assert_eq!(combo["role"], "combo-box");
    assert_eq!(combo["name"], "Origin");
    assert_eq!(combo["value"], "Default");
    assert!(
        combo.get("children").and_then(|c| c.as_array()).is_none_or(|a| a.is_empty()),
        "combobox exposes no decorative child nodes: {combo}",
    );

    // Pressing the leading slot opens the select.
    let lead = rect(&rt, "leading");
    let (lx, ly) = (lead[0] + lead[2] * 0.5, lead[1] + lead[3] * 0.5);
    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.open, "pressing leading slot toggles select open");
    assert_eq!(rt.state.toggles, 1);

    // Dismiss via scrim, then verify pressing the trailing slot also opens the select.
    rt.pointer_down(490.0, 290.0);
    rt.pointer_up(490.0, 290.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.open, "outside press closes the open listbox");

    let trail = rect(&rt, "trailing");
    let (tx, ty) = (trail[0] + trail[2] * 0.5, trail[1] + trail[3] * 0.5);
    rt.pointer_down(tx, ty);
    rt.pointer_up(tx, ty);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.open, "pressing trailing slot toggles select open");
    assert_eq!(rt.state.toggles, 2);

    // Dismiss again, then verify pressing the icon slot also opens the select.
    rt.pointer_down(490.0, 290.0);
    rt.pointer_up(490.0, 290.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.open);

    let ic = rect(&rt, "icon");
    let (ix, iy) = (ic[0] + ic[2] * 0.5, ic[1] + ic[3] * 0.5);
    rt.pointer_down(ix, iy);
    rt.pointer_up(ix, iy);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.open, "pressing icon slot toggles select open");
    assert_eq!(rt.state.toggles, 3);
}

#[test]
fn select_option_leading_renders_per_option_visuals_through_rune_kit_facade() {
    struct App {
        current: String,
        open: bool,
    }

    fn leading_for(opt: SelectOptionState<'_>, k: &Kit) -> Option<El> {
        match opt.id {
            "ocean" => Some(el().key("opt-swatch").size(10.0, 10.0).radius(5.0).fill(k.c.bg_accent)),
            "plain" => None,
            "search" => Some(icon(k.glyph.search, 14.0).key("opt-icon").color(k.c.icon_base)),
            _ => None,
        }
    }

    fn opt_view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let options = [
            SelectOption::new("ocean", "Ocean"),
            SelectOption::new("plain", "Plain"),
            SelectOption::new("search", "Search"),
        ];
        let k_cb = k.clone();
        let mut layer = Vec::new();
        let trigger = Select::options("theme", &options)
            .label("Theme")
            .current(Some(&s.current))
            .open(s.open)
            .on_choose(|s: &mut App, id, _| {
                s.current = id.to_owned();
                s.open = false;
            })
            .option_leading(move |opt| leading_for(opt, &k_cb))
            .build(&k, &mut layer);
        root(col().w_full().h_full().child(trigger), layer)
    }

    let mut rt = Runtime::new(
        App { current: "ocean".into(), open: true },
        opt_view,
        (420.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let find_under = |rt: &Runtime<App>, parent: &str, key: &str| {
        let p = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(parent) && !e.exiting)
            .unwrap_or_else(|| panic!("missing {parent}"));
        let prefix = format!("{}/", p.path);
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key) && e.path.starts_with(&prefix) && !e.exiting)
    };

    let swatch = find_under(&rt, "theme-option-ocean", "opt-swatch").expect("swatch mounted");
    let ocean_label = find_under(&rt, "theme-option-ocean", "label").expect("ocean label");
    assert!(swatch.rect[0] + swatch.rect[2] < ocean_label.rect[0]);

    assert!(
        find_under(&rt, "theme-option-plain", "leading").is_none(),
        "None callback omits leading slot",
    );

    let ic = find_under(&rt, "theme-option-search", "opt-icon").expect("icon mounted");
    let search_label = find_under(&rt, "theme-option-search", "label").expect("search label");
    assert!(ic.rect[0] + ic.rect[2] < search_label.rect[0]);

    let (x, y) = (ic.rect[0] + ic.rect[2] * 0.5, ic.rect[1] + ic.rect[3] * 0.5);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.current, "search");
    assert!(!rt.state.open);
}
