use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune::render::{KIND_LAYER, KIND_LAYER_END};
use rune::{Cx, El, Env, Runtime, col, el, icon, text};
use rune::rune_json::Value;

use super::{Select, SelectAppearance, SelectOption, SelectOptionState};
use crate::{Kit, root};

fn find_el<S>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing live element `{key}`"))
}

fn try_find_under<S>(rt: &Runtime<S>, ancestor_key: &str, key: &str) -> Option<rune::ElementInfo> {
    let prefix = format!("{}/", find_el(rt, ancestor_key).path);
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && e.path.starts_with(&prefix) && !e.exiting)
}

fn find_under<S>(rt: &Runtime<S>, ancestor_key: &str, key: &str) -> rune::ElementInfo {
    try_find_under(rt, ancestor_key, key)
        .unwrap_or_else(|| panic!("missing `{key}` under `{ancestor_key}`"))
}

fn find_a11y<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
    if node.get("key").and_then(Value::as_str) == Some(key) {
        return Some(node);
    }
    node.get("children")
        .and_then(Value::as_array)
        .and_then(|kids| kids.iter().find_map(|k| find_a11y(k, key)))
}

fn click_rect<S: 'static>(rt: &mut Runtime<S>, rect: [f32; 4]) {
    let (x, y) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

#[test]
fn select_option_state_reexport_matches_headless_and_select_option_keeps_traits() {
    let state: rune_headless::SelectOptionState<'_> = SelectOptionState {
        index: 0,
        id: "ocean",
        label: "Ocean",
        group: Some("Themes"),
        detail: Some("Cool blue"),
        selected: true,
        highlighted: false,
        disabled: false,
        after_group_header: true,
    };
    assert_eq!(state.id, "ocean");
    assert_eq!(state.label, "Ocean");

    fn assert_option_traits<T: Clone + PartialEq + Eq + std::fmt::Debug>(_: &T) {}
    let a = SelectOption::new("ocean", "Ocean").group("Themes").detail("Cool blue");
    assert_option_traits(&a);
    let b = a.clone();
    assert_eq!(a, b);
    assert_eq!(SelectOption::from(&a), a);
}

#[test]
fn default_select_without_option_leading_is_unchanged() {
    fn view(with_none_cb: &bool, _: &mut Cx<bool>) -> El {
        let k = Kit::neutral(true);
        let options = [
            SelectOption::new("system", "System"),
            SelectOption::new("ocean", "Ocean"),
            SelectOption::new("forest", "Forest"),
        ];
        let mut layer = Vec::new();
        let mut sel = Select::options("theme", &options)
            .label("Theme")
            .current(Some("ocean"))
            .open(true);
        if *with_none_cb {
            sel = sel.option_leading(|_| None);
        }
        let trigger = sel.build(&k, &mut layer);
        root(col().w_full().h_full().child(trigger), layer)
    }

    let mut plain = Runtime::new(false, view, (400.0, 300.0), Env::new(true, 1.0));
    plain.frame(0.0);
    let mut none_cb = Runtime::new(true, view, (400.0, 300.0), Env::new(true, 1.0));
    none_cb.frame(0.0);

    assert_eq!(none_cb.accessibility_json(), plain.accessibility_json());

    let snapshot = |rt: &Runtime<bool>| {
        rt.elements()
            .into_iter()
            .map(|e| (e.path, e.key, e.rect))
            .collect::<Vec<_>>()
    };
    assert_eq!(snapshot(&none_cb), snapshot(&plain));

    for id in ["system", "ocean", "forest"] {
        let opt_key = format!("theme-option-{id}");
        assert!(
            try_find_under(&plain, &opt_key, "leading").is_none(),
            "default Select must omit leading wrapper on `{opt_key}`",
        );
        let row_rect = find_el(&plain, &opt_key).rect;
        let label_rect = find_under(&plain, &opt_key, "label").rect;
        assert!(
            (label_rect[0] - (row_rect[0] + 12.0)).abs() < 0.5,
            "default label starts 12pt in on `{opt_key}`: label={label_rect:?} row={row_rect:?}",
        );
    }
}

#[test]
fn option_leading_renders_swatches_and_icons_alongside_none_options() {
    #[derive(Debug, PartialEq, Eq)]
    struct SeenOption {
        index: usize,
        id: String,
        label: String,
        group: Option<String>,
        detail: Option<String>,
        selected: bool,
        highlighted: bool,
        disabled: bool,
        after_group_header: bool,
    }

    struct App {
        current: Option<String>,
        open: bool,
        chooses: Vec<String>,
        seen: Rc<RefCell<Vec<SeenOption>>>,
    }

    fn view(s: &App, cx: &mut Cx<App>) -> El {
        let k = Kit::neutral(cx.system_dark());
        let options = [
            SelectOption::new("ocean", "Ocean").group("Themes").detail("Blue"),
            SelectOption::new("system", "System").group("Themes"),
            SelectOption::new("spark", "Spark").group("Themes"),
            SelectOption::new("legacy", "Legacy").group("Themes").disabled(true),
        ];
        s.seen.borrow_mut().clear();
        let seen = s.seen.clone();
        let accent = k.c.bg_accent;
        let icon_ink = k.c.icon_base;
        let danger = k.c.danger.fg;
        let search_glyph = k.glyph.search;

        let mut layer = Vec::new();
        let trigger = Select::options("theme", &options)
            .label("Theme")
            .appearance(SelectAppearance::Field)
            .current(s.current.as_deref())
            .highlighted(Some("spark"))
            .open(s.open)
            .on_close(|s: &mut App| s.open = false)
            .on_choose(|s: &mut App, id, _| {
                s.current = Some(id.to_owned());
                s.chooses.push(id.to_owned());
                s.open = false;
            })
            .option_leading(move |opt| {
                seen.borrow_mut().push(SeenOption {
                    index: opt.index,
                    id: opt.id.to_owned(),
                    label: opt.label.to_owned(),
                    group: opt.group.map(str::to_owned),
                    detail: opt.detail.map(str::to_owned),
                    selected: opt.selected,
                    highlighted: opt.highlighted,
                    disabled: opt.disabled,
                    after_group_header: opt.after_group_header,
                });
                match opt.id {
                    "ocean" => Some(el().key("swatch-ocean").size(10.0, 10.0).radius(5.0).fill(accent)),
                    "system" => None,
                    "spark" => Some(icon(search_glyph, 14.0).key("icon-spark").color(icon_ink)),
                    "legacy" => Some(el().key("swatch-legacy").size(12.0, 12.0).radius(6.0).fill(danger)),
                    _ => None,
                }
            })
            .build(&k, &mut layer);
        root(col().w_full().h_full().child(trigger), layer)
    }

    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        App {
            current: Some("ocean".into()),
            open: true,
            chooses: Vec::new(),
            seen: seen.clone(),
        },
        view,
        (420.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Callback receives accurate SelectOptionState for every option.
    assert_eq!(
        *seen.borrow(),
        vec![
            SeenOption {
                index: 0,
                id: "ocean".into(),
                label: "Ocean".into(),
                group: Some("Themes".into()),
                detail: Some("Blue".into()),
                selected: true,
                highlighted: false,
                disabled: false,
                after_group_header: true,
            },
            SeenOption {
                index: 1,
                id: "system".into(),
                label: "System".into(),
                group: Some("Themes".into()),
                detail: None,
                selected: false,
                highlighted: false,
                disabled: false,
                after_group_header: false,
            },
            SeenOption {
                index: 2,
                id: "spark".into(),
                label: "Spark".into(),
                group: Some("Themes".into()),
                detail: None,
                selected: false,
                highlighted: true,
                disabled: false,
                after_group_header: false,
            },
            SeenOption {
                index: 3,
                id: "legacy".into(),
                label: "Legacy".into(),
                group: Some("Themes".into()),
                detail: None,
                selected: false,
                highlighted: false,
                disabled: true,
                after_group_header: false,
            },
        ]
    );

    // Swatch option: 12pt inset, 10x10 swatch vertically centered, 8pt gap before label, indicator trailing.
    let ocean_row = find_el(&rt, "theme-option-ocean").rect;
    let ocean_lead = find_under(&rt, "theme-option-ocean", "leading").rect;
    let ocean_swatch = find_under(&rt, "theme-option-ocean", "swatch-ocean").rect;
    let ocean_label = find_under(&rt, "theme-option-ocean", "label").rect;
    let ocean_ind = find_under(&rt, "theme-option-ocean", "indicator").rect;
    assert!((ocean_lead[0] - (ocean_row[0] + 12.0)).abs() < 0.5);
    assert!((ocean_swatch[2] - 10.0).abs() < 0.5 && (ocean_swatch[3] - 10.0).abs() < 0.5);
    assert!(((ocean_lead[1] + ocean_lead[3] * 0.5) - (ocean_row[1] + ocean_row[3] * 0.5)).abs() < 0.5);
    assert!((ocean_label[0] - (ocean_lead[0] + ocean_lead[2] + 8.0)).abs() < 0.5);
    assert!(ocean_label[0] + ocean_label[2] <= ocean_ind[0] + 0.5);

    // Icon option: 14x14 icon vertically centered, 8pt gap before label.
    let spark_row = find_el(&rt, "theme-option-spark").rect;
    let spark_lead = find_under(&rt, "theme-option-spark", "leading").rect;
    let spark_icon = find_under(&rt, "theme-option-spark", "icon-spark").rect;
    let spark_label = find_under(&rt, "theme-option-spark", "label").rect;
    assert!((spark_lead[0] - (spark_row[0] + 12.0)).abs() < 0.5);
    assert!((spark_icon[2] - 14.0).abs() < 0.5 && (spark_icon[3] - 14.0).abs() < 0.5);
    assert!(((spark_lead[1] + spark_lead[3] * 0.5) - (spark_row[1] + spark_row[3] * 0.5)).abs() < 0.5);
    assert!((spark_label[0] - (spark_lead[0] + spark_lead[2] + 8.0)).abs() < 0.5);

    // Option returning None omits leading wrapper and keeps label at 12pt inset.
    let system_row = find_el(&rt, "theme-option-system").rect;
    let system_label = find_under(&rt, "theme-option-system", "label").rect;
    assert!(try_find_under(&rt, "theme-option-system", "leading").is_none());
    assert!((system_label[0] - (system_row[0] + 12.0)).abs() < 0.5);

    // Disabled option keeps 0.5 layer opacity and balanced compositing layers.
    let legacy_el = find_el(&rt, "theme-option-legacy");
    assert!((legacy_el.layer_opacity - 0.5).abs() < 0.01);
    let legacy_swatch = find_under(&rt, "theme-option-legacy", "swatch-legacy").rect;
    assert!((legacy_swatch[2] - 12.0).abs() < 0.5);
    let mut depth = 0i32;
    for inst in &rt.instances {
        if inst.params[1] == KIND_LAYER {
            depth += 1;
        }
        if inst.params[1] == KIND_LAYER_END {
            depth -= 1;
        }
        assert!(depth >= 0, "unmatched layer end");
    }
    assert_eq!(depth, 0, "unclosed compositing layer");

    // Clicking a disabled option's leading swatch keeps the listbox open.
    click_rect(&mut rt, legacy_swatch);
    assert!(rt.state.open && rt.state.chooses.is_empty());

    // Clicking an enabled option's leading icon chooses that option.
    click_rect(&mut rt, spark_icon);
    assert!(!rt.state.open);
    assert_eq!(rt.state.current.as_deref(), Some("spark"));
    assert_eq!(rt.state.chooses, ["spark"]);
}

#[test]
fn option_leading_keeps_accessible_name_clean_and_truncates_narrow_labels() {
    const LONG_LABEL: &str = "An extraordinarily long theme option name that must truncate cleanly";

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let options = [
            SelectOption::new("long", LONG_LABEL),
            SelectOption::new("plain", "Plain"),
        ];
        let accent = k.c.bg_accent;
        let mut layer = Vec::new();
        let trigger = Select::options("pick", &options)
            .label("Theme")
            .current(Some("long"))
            .open(true)
            .menu_width(150.0)
            .option_leading(move |opt| {
                (opt.id == "long").then(|| {
                    el().key("badge-swatch")
                        .size(14.0, 14.0)
                        .radius(7.0)
                        .fill(accent)
                        .child(text("SW"))
                })
            })
            .build(&k, &mut layer);
        root(col().w_full().h_full().child(trigger), layer)
    }

    let mut rt = Runtime::new((), view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Leading visual text is pruned from the accessibility tree and option name stays clean.
    let tree = rt.accessibility_json();
    let dump = tree.to_string();
    assert!(!dump.contains("\"SW\""), "leading decorative text must be hidden from a11y: {dump}");
    let opt = find_a11y(&tree, "pick-option-long").expect("option in a11y");
    assert_eq!(opt["role"], "list-box-option");
    assert_eq!(opt["name"], LONG_LABEL);
    assert!(
        opt.get("children").and_then(Value::as_array).is_none_or(|a| a.is_empty()),
        "option exposes no decorative child nodes: {opt}",
    );

    // Leading swatch keeps its full width while label shrinks/truncates before the indicator.
    let row_rect = find_el(&rt, "pick-option-long").rect;
    let lead_rect = find_under(&rt, "pick-option-long", "leading").rect;
    let label_rect = find_under(&rt, "pick-option-long", "label").rect;
    let ind_rect = find_under(&rt, "pick-option-long", "indicator").rect;
    assert!((lead_rect[2] - 14.0).abs() < 0.5, "leading must not shrink: {lead_rect:?}");
    assert!((label_rect[0] - (lead_rect[0] + lead_rect[2] + 8.0)).abs() < 0.5);
    assert!(label_rect[0] + label_rect[2] <= ind_rect[0] + 0.5);
    assert!(ind_rect[0] + ind_rect[2] <= row_rect[0] + row_rect[2] + 0.5);
}

#[test]
fn option_leading_is_lazy_when_closed_and_works_with_split_overlay_grouped_and_override() {
    struct App {
        open: bool,
        disabled: bool,
        total_calls: Rc<Cell<usize>>,
        pass_calls: Rc<Cell<usize>>,
    }

    fn lazy_view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        s.pass_calls.set(0);
        let total_calls = s.total_calls.clone();
        let pass_calls = s.pass_calls.clone();
        let accent = k.c.bg_accent;
        let mut layer = Vec::new();
        let trigger = Select::new("lazy", &["One", "Two"])
            .open(s.open)
            .disabled(s.disabled)
            .option_leading(move |_| {
                total_calls.set(total_calls.get() + 1);
                pass_calls.set(pass_calls.get() + 1);
                Some(el().size(8.0, 8.0).fill(accent))
            })
            .build(&k, &mut layer);
        root(col().w_full().h_full().child(trigger), layer)
    }

    let total_calls = Rc::new(Cell::new(0));
    let pass_calls = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        App {
            open: false,
            disabled: false,
            total_calls: total_calls.clone(),
            pass_calls: pass_calls.clone(),
        },
        lazy_view,
        (400.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(total_calls.get(), 0, "closed select must not invoke option_leading");

    rt.update(|s, _| {
        s.open = true;
        s.disabled = true;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(total_calls.get(), 0, "disabled open select must not invoke option_leading");

    rt.update(|s, _| s.disabled = false);
    rt.frame(1.0 / 60.0);
    assert_eq!(pass_calls.get(), 2, "open enabled select invokes option_leading once per option");

    // Split build_trigger + build_overlay with grouped options and last-call-wins override.
    fn split_grouped_view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let accent = k.c.bg_accent;
        let opts = [("Light", "Day"), ("Dark", "Night")];
        let trigger = Select::grouped("grp", &opts)
            .current(Some("Night"))
            .open(true)
            .option_leading(move |_| Some(el().key("stale").size(6.0, 6.0).fill(accent)))
            .build_trigger(&k);
        let mut layer = Vec::new();
        Select::grouped("grp", &opts)
            .current(Some("Night"))
            .open(true)
            .option_leading(move |_| Some(el().key("stale").size(6.0, 6.0).fill(accent)))
            .option_leading(move |opt| {
                (opt.group == Some("Dark") && opt.after_group_header)
                    .then(|| el().key("moon-dot").size(8.0, 8.0).radius(4.0).fill(accent))
            })
            .build_overlay(&k, &mut layer);
        root(col().w_full().h_full().child(trigger), layer)
    }

    let mut grp_rt = Runtime::new((), split_grouped_view, (400.0, 260.0), Env::new(true, 1.0));
    grp_rt.frame(0.0);
    assert!(try_find_under(&grp_rt, "option0", "leading").is_none());
    assert!(try_find_under(&grp_rt, "option1", "stale").is_none(), "second option_leading replaces first");
    let dot = find_under(&grp_rt, "option1", "moon-dot").rect;
    assert!((dot[2] - 8.0).abs() < 0.5 && (dot[3] - 8.0).abs() < 0.5);
}
