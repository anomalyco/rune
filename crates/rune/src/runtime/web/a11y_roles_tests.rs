#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use super::*;

#[test]
fn checked_state_maps_to_role_appropriate_aria_attributes() {
    fn view(on: &bool, _: &mut Cx<bool>) -> El {
        let on = *on;
        crate::col().w_full().gap(4.0)
            .child(crate::row().key("wrap").role("button").label("Wrap").checked(on)
                .focusable(true).on_press(|s: &mut bool| *s = !*s).size(80.0, 24.0))
            .child(crate::row().key("mixed-btn").role("button").label("Bold").checked_mixed()
                .focusable(true).on_press(|_: &mut bool| {}).size(80.0, 24.0))
            .child(crate::row().key("plain-btn").role("button").label("Run")
                .focusable(true).on_press(|_: &mut bool| {}).size(80.0, 24.0))
            .child(crate::row().key("check").role("checkbox").label("All").checked_mixed()
                .focusable(true).on_press(|_: &mut bool| {}).size(80.0, 24.0))
            .child(crate::row().key("switch").role("switch").label("Lights").checked(on)
                .focusable(true).on_press(|s: &mut bool| *s = !*s).size(80.0, 24.0))
            .child(crate::row().key("radio-checked").role("radio").label("Fast").checked(true)
                .focusable(true).on_press(|_: &mut bool| {}).size(80.0, 24.0))
            .child(crate::row().key("radio-sel").role("radio").label("Slow").focus_selected(true)
                .focusable(true).on_press(|_: &mut bool| {}).size(80.0, 24.0))
            .child(crate::row().key("menu-check").role("menuitemcheckbox").label("Minimap").checked(true)
                .focusable(true).on_press(|_: &mut bool| {}).size(80.0, 24.0))
            .child(crate::row().key("menu-radio").role("menuitemradio").label("Dark").checked(false)
                .focusable(true).on_press(|_: &mut bool| {}).size(80.0, 24.0))
            .child(crate::row().key("menu-plain").role("menuitem").label("Wrap item").checked(true)
                .focusable(true).on_press(|_: &mut bool| {}).size(80.0, 24.0))
            .child(crate::row().key("tab-checked").role("tab").label("Files").checked(true)
                .focusable(true).on_press(|_: &mut bool| {}).size(80.0, 24.0))
            .child(crate::row().key("tab-sel").role("tab").label("Search").focus_selected(true)
                .focusable(true).on_press(|_: &mut bool| {}).size(80.0, 24.0))
            .child(crate::row().key("opt-checked").role("option").label("Item A").checked(true)
                .focusable(true).on_press(|_: &mut bool| {}).size(80.0, 24.0))
            .child(crate::row().key("opt-off").role("option").label("Item B").checked(false)
                .focusable(true).on_press(|_: &mut bool| {}).size(80.0, 24.0))
    }

    let mut rt = Runtime::new(false, view, (480.0, 600.0), Env::default());
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    let parse_items = |json: &str| -> Vec<rune_json::Value> { rune_json::parse_owned(json).unwrap().into_array().unwrap() };
    let find = |items: &[rune_json::Value], label: &str| -> rune_json::Value {
        items.iter().find(|v| v["t"] == label).unwrap_or_else(|| panic!("missing {label}: {items:?}")).clone()
    };

    let items = parse_items(rt.web_a11y(&mut mirror).expect("initial mirror"));
    let wrap = find(&items, "Wrap");
    assert_eq!(wrap.get("o"), None);
    assert_eq!(wrap.get("pr"), Some(&json!("false")));
    assert_eq!(wrap.get("c"), None);
    assert_eq!(wrap.get("se"), None);

    let mixed_btn = find(&items, "Bold");
    assert_eq!(mixed_btn.get("pr"), Some(&json!("mixed")));
    assert_eq!(mixed_btn.get("c"), None);

    let plain_btn = find(&items, "Run");
    assert_eq!(plain_btn.get("pr"), None);
    assert_eq!(plain_btn.get("c"), None);
    assert_eq!(plain_btn.get("se"), None);

    for (label, role, val) in [
        ("All", "checkbox", "mixed"),
        ("Lights", "switch", "false"),
        ("Fast", "radio", "true"),
        ("Slow", "radio", "true"),
        ("Minimap", "menuitemcheckbox", "true"),
        ("Dark", "menuitemradio", "false"),
        ("Wrap item", "menuitem", "true"),
    ] {
        let it = find(&items, label);
        assert_eq!(it.get("o"), Some(&json!(role)), "{label} role");
        assert_eq!(it.get("c"), Some(&json!(val)), "{label} checked");
        assert_eq!(it.get("pr"), None, "{label} must not emit pressed");
    }

    for (label, role, val) in [
        ("Files", "tab", true),
        ("Search", "tab", true),
        ("Item A", "option", true),
        ("Item B", "option", false),
    ] {
        let it = find(&items, label);
        assert_eq!(it.get("o"), Some(&json!(role)), "{label} role");
        assert_eq!(it.get("se"), Some(&json!(val)), "{label} selected");
        assert_eq!(it.get("c"), None, "{label} must not emit checked");
        assert_eq!(it.get("pr"), None, "{label} must not emit pressed");
    }

    // Activating the toggle button flips both aria-pressed on the button and aria-checked on the switch.
    let wrap_path = wrap["p"].as_str().unwrap().to_owned();
    assert!(rt.web_a11y_action(&json!({"kind": "a11y_press", "path": wrap_path})));
    rt.frame(0.0);
    let after = parse_items(rt.web_a11y(&mut mirror).expect("toggle updates mirror"));
    assert_eq!(find(&after, "Wrap").get("pr"), Some(&json!("true")));
    assert_eq!(find(&after, "Wrap").get("c"), None);
    assert_eq!(find(&after, "Lights").get("c"), Some(&json!("true")));

    // The focus proxy uses the same role-specific attributes.
    let focus_json = |rt: &mut Runtime<bool>, mirror: &mut A11yMirror, key: &str| -> rune_json::Value {
        let key = key.to_owned();
        rt.update(move |_, tx| tx.focus(key, true));
        rt.frame(0.0);
        rune_json::parse_owned(rt.core().web_a11y_focus(mirror).expect("focus proxy update")).unwrap()
    };
    let f_wrap = focus_json(&mut rt, &mut mirror, "wrap");
    assert_eq!((f_wrap.get("o"), f_wrap.get("pr"), f_wrap.get("c")), (Some(&json!("button")), Some(&json!("true")), None));
    let f_mixed = focus_json(&mut rt, &mut mirror, "mixed-btn");
    assert_eq!((f_mixed.get("o"), f_mixed.get("pr"), f_mixed.get("c")), (Some(&json!("button")), Some(&json!("mixed")), None));
    let f_check = focus_json(&mut rt, &mut mirror, "check");
    assert_eq!((f_check.get("o"), f_check.get("c"), f_check.get("pr")), (Some(&json!("checkbox")), Some(&json!("mixed")), None));
    let f_tab = focus_json(&mut rt, &mut mirror, "tab-checked");
    assert_eq!((f_tab.get("o"), f_tab.get("s"), f_tab.get("c"), f_tab.get("pr")), (Some(&json!("tab")), Some(&json!(true)), None, None));
    let f_opt = focus_json(&mut rt, &mut mirror, "opt-checked");
    assert_eq!((f_opt.get("o"), f_opt.get("s"), f_opt.get("c"), f_opt.get("pr")), (Some(&json!("option")), Some(&json!(true)), None, None));
}

#[test]
fn tablist_and_closable_tabs_mirror_with_sibling_close_buttons() {
    #[derive(Default)]
    struct State {
        active: usize,
        closed: usize,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let tab_a = crate::row().key("t-a").role("tab").label("Alpha")
            .focus_selected(s.active == 0).position_in_set(1, 2).size(120.0, 28.0)
            .on_press(|s: &mut State| s.active = 0)
            .child(crate::text("Alpha").font(crate::tok::type_::BODY))
            .child(crate::row().key("close-a").role("button").label("Close Alpha").size(20.0, 20.0)
                .on_press(|s: &mut State| s.closed += 1));
        let tab_b = crate::row().key("t-b").role("tab")
            .focus_selected(s.active == 1).position_in_set(2, 2).size(120.0, 28.0)
            .on_press(|s: &mut State| s.active = 1)
            .child(crate::text("Beta").font(crate::tok::type_::BODY))
            .child(crate::row().key("close-b").role("button").label("Close Beta").size(20.0, 20.0)
                .on_press(|s: &mut State| s.closed += 10));
        crate::row().key("tabs").role("tablist").label("Tabs").focus_group().size(300.0, 28.0)
            .child(tab_a)
            .child(tab_b)
    }
    let mut rt = Runtime::new(State::default(), view, (400.0, 100.0), Env::default());
    rt.frame(0.0);

    let items = rt.web_a11y_items();
    let summary: Vec<_> = items.iter().map(|i| (i.kind, i.tag, i.role, i.text.as_str(), i.selected, i.set, i.parent)).collect();
    assert_eq!(summary, [
        ("group", Some("div"), Some("tablist"), "Tabs", None, None, None),
        ("button", None, Some("tab"), "Alpha", Some(true), Some((1, Some(2))), Some(0)),
        ("button", None, None, "Close Alpha", None, None, None),
        ("button", None, Some("tab"), "Beta", Some(false), Some((2, Some(2))), Some(0)),
        ("button", None, None, "Close Beta", None, None, None),
    ]);

    let tab_b_path = items[3].path.clone();
    let close_a_path = items[2].path.clone();
    assert!(rt.web_a11y_action(&json!({"kind": "a11y_press", "path": tab_b_path})));
    rt.frame(0.0);
    assert_eq!(rt.state.active, 1);
    let updated = rt.web_a11y_items();
    assert_eq!((updated[1].selected, updated[3].selected), (Some(false), Some(true)));

    assert!(rt.web_a11y_action(&json!({"kind": "a11y_press", "path": close_a_path})));
    rt.frame(0.0);
    assert_eq!(rt.state.closed, 1);
}

#[test]
fn web_a11y_mirror_omits_secure_fields_labels_and_containers() {
    struct S {
        pw: crate::TextEdit,
        revealed: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        crate::col().w_full().role("main")
            .child(crate::text_input(&s.pw, crate::tok::type_::BODY).key("pw").single_line().label("Password").w(200.0)
                .on_edit(|s: &mut S| &mut s.pw))
            .child(crate::text("mirror-label-secret").key("lbl").secure().revealed(s.revealed))
            .child(crate::col().key("box").secure().child(crate::text("mirror-boxed-secret")))
            .child(crate::row().key("btn").role("button").on_press(|_: &mut S| {})
                .child(crate::text("Reveal"))
                .child(crate::col().secure().child(crate::text("mirror-btn-secret"))))
    }
    let mut pw = crate::TextEdit::new("hunter2secret").secure();
    pw.focused = true;
    let mut rt = Runtime::new(S { pw, revealed: false }, view, (400.0, 300.0), Env::default());
    let mut mirror = A11yMirror::default();
    for revealed in [false, true] {
        rt.update(|s, _| {
            s.revealed = revealed;
            s.pw.set_revealed(revealed);
        });
        rt.frame(0.0);
        let a11y_json = rt.a11y_json();
        let focus_json = rt.core().web_a11y_focus(&mut mirror).map(str::to_owned).unwrap_or_default();
        for out in [&a11y_json, &focus_json] {
            assert!(!out.contains('•'), "web mirror leaked mask: {out}");
            for secret in ["hunter2secret", "mirror-label-secret", "mirror-boxed-secret", "mirror-btn-secret"] {
                assert!(!out.contains(secret), "web mirror leaked {secret}: {out}");
            }
        }
        let items = rt.web_a11y_items();
        let btn = items.iter().find(|it| it.kind == "button").expect("button present");
        assert_eq!(btn.text, "Reveal", "button label must omit secure descendant text");
    }
}

#[test]
fn status_alert_and_live_regions_preserve_role_politeness_and_skip_unchanged_repaints() {
    struct State {
        status: &'static str,
        empty_status: &'static str,
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        crate::col().w_full().gap(4.0)
            .child(crate::text(s.status).key("save-status").role("status").live_region(crate::LiveRegion::Polite))
            .child(crate::text(s.empty_status).key("empty-status").role("status"))
            .child(crate::text("Save failed").key("save-alert").role("alert"))
            .child(crate::text("Muted alert").key("muted-alert").role("alert").live_region(crate::LiveRegion::Off))
            .child(crate::text("Field error").key("field-err").live_region(crate::LiveRegion::Assertive))
            .child(crate::text("Activity log").key("log-line").role("log"))
            .child(crate::row().key("inline-row").gap(4.0)
                .child(crate::text("State:").key("prefix"))
                .child(crate::text("Ready").key("inline-status").role("status")))
            .child(crate::col().key("toast").role("status").label("Saved").size(240.0, 40.0)
                .child(crate::text("3 files written").key("toast-body")))
            .child(crate::col().key("live-box").live_region(crate::LiveRegion::Polite).size(240.0, 24.0)
                .child(crate::text("Updated").key("live-body")))
            .child(crate::text("top-secret-status").key("sec-status").secure().role("status").live_region(crate::LiveRegion::Assertive))
            .child(crate::el().key("tint").size(10.0, 10.0).fill(crate::Color::WHITE.alpha((s.tick % 2) as f32 * 0.25)))
    }

    let mut rt = Runtime::new(
        State { status: "Changes saved", empty_status: "", tick: 0 },
        view,
        (320.0, 320.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);

    let mut mirror = A11yMirror::default();
    let json = rt.web_a11y(&mut mirror).expect("initial mirror").to_owned();
    assert!(!json.contains("top-secret-status"), "secure status text must never reach the mirror: {json}");
    let items: Vec<rune_json::Value> = rune_json::parse_owned(&json).unwrap().into_array().unwrap();
    let by_key = |items: &[rune_json::Value], key: &str| -> rune_json::Value {
        let suffix = format!("/{key}");
        items.iter().find(|v| v["p"].as_str().is_some_and(|p| p.ends_with(&suffix)))
            .unwrap_or_else(|| panic!("missing {key}: {items:?}")).clone()
    };

    let status = by_key(&items, "save-status");
    assert_eq!((&status["k"], status.get("o"), status.get("lv"), &status["t"]),
        (&json!("text"), Some(&json!("status")), Some(&json!("polite")), &json!("Changes saved")));

    let empty = by_key(&items, "empty-status");
    assert_eq!((&empty["k"], empty.get("o"), empty.get("lv"), empty.get("t")),
        (&json!("text"), Some(&json!("status")), Some(&json!("polite")), None));

    let alert = by_key(&items, "save-alert");
    assert_eq!((&alert["k"], alert.get("o"), alert.get("lv"), &alert["t"]),
        (&json!("text"), Some(&json!("alert")), Some(&json!("assertive")), &json!("Save failed")));

    let muted = by_key(&items, "muted-alert");
    assert_eq!((&muted["k"], muted.get("o"), muted.get("lv")),
        (&json!("text"), Some(&json!("alert")), Some(&json!("off"))));

    let field_err = by_key(&items, "field-err");
    assert_eq!((&field_err["k"], field_err.get("o"), field_err.get("lv"), &field_err["t"]),
        (&json!("text"), None, Some(&json!("assertive")), &json!("Field error")));

    let log_line = by_key(&items, "log-line");
    assert_eq!((&log_line["k"], log_line.get("o"), log_line.get("lv")),
        (&json!("text"), Some(&json!("log")), Some(&json!("polite"))));

    let prefix = by_key(&items, "prefix");
    assert_eq!(prefix["t"], json!("State:"));
    assert_eq!(prefix.get("o"), None);
    let inline_status = by_key(&items, "inline-status");
    assert_eq!((&inline_status["t"], inline_status.get("o"), inline_status.get("lv")),
        (&json!("Ready"), Some(&json!("status")), Some(&json!("polite"))));

    let toast_idx = items.iter().position(|v| v["p"].as_str().is_some_and(|p| p.ends_with("/toast"))).expect("toast");
    assert_eq!((&items[toast_idx]["k"], &items[toast_idx]["g"], items[toast_idx].get("o"), items[toast_idx].get("lv"), &items[toast_idx]["t"]),
        (&json!("group"), &json!("div"), Some(&json!("status")), Some(&json!("polite")), &json!("Saved")));
    let toast_body = by_key(&items, "toast-body");
    assert_eq!(toast_body["a"], json!(toast_idx));

    let live_idx = items.iter().position(|v| v["p"].as_str().is_some_and(|p| p.ends_with("/live-box"))).expect("live-box");
    assert_eq!((&items[live_idx]["k"], &items[live_idx]["g"], items[live_idx].get("o"), items[live_idx].get("lv")),
        (&json!("group"), &json!("div"), None, Some(&json!("polite"))));
    assert_eq!(by_key(&items, "live-body")["a"], json!(live_idx));

    // A repaint that does not change any mirrored item emits nothing.
    rt.update(|s, _| s.tick += 1);
    rt.frame(0.0);
    assert!(rt.web_a11y(&mut mirror).is_none(), "repaint with unchanged status emits nothing");

    // Updating the status text keeps the same path/key and live attributes.
    let status_path = status["p"].clone();
    let empty_path = empty["p"].clone();
    rt.update(|s, _| {
        s.status = "All changes saved";
        s.empty_status = "Connected";
    });
    rt.frame(0.0);
    let updated: Vec<rune_json::Value> = rune_json::parse_owned(rt.web_a11y(&mut mirror).expect("status update")).unwrap().into_array().unwrap();
    let status2 = by_key(&updated, "save-status");
    assert_eq!(status2["p"], status_path);
    assert_eq!((status2.get("o"), status2.get("lv"), &status2["t"]),
        (Some(&json!("status")), Some(&json!("polite")), &json!("All changes saved")));
    let empty2 = by_key(&updated, "empty-status");
    assert_eq!(empty2["p"], empty_path);
    assert_eq!((empty2.get("o"), empty2.get("lv"), &empty2["t"]),
        (Some(&json!("status")), Some(&json!("polite")), &json!("Connected")));
}

#[test]
fn radiogroup_mirrors_named_container_around_radio_children() {
    fn view(selected: &usize, _: &mut Cx<usize>) -> El {
        let sel = *selected;
        crate::col().key("theme").role("radiogroup").label("Theme").description("How windows look").focus_group().size(200.0, 80.0)
            .child(crate::row().key("r0").role("radio").label("Light").focus_selected(sel == 0).position_in_set(1, 2)
                .focusable(true).on_press(|s: &mut usize| *s = 0).size(120.0, 24.0))
            .child(crate::row().key("r1").role("radio").label("Dark").focus_selected(sel == 1).position_in_set(2, 2)
                .focusable(true).on_press(|s: &mut usize| *s = 1).size(120.0, 24.0))
    }

    let mut rt = Runtime::new(0usize, view, (320.0, 200.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let items: Vec<rune_json::Value> = rune_json::parse_owned(&rt.a11y_json()).unwrap().into_array().unwrap();
    let group_idx = items.iter().position(|v| v["k"] == "group" && v.get("o") == Some(&json!("radiogroup")))
        .unwrap_or_else(|| panic!("missing radiogroup container: {items:?}"));
    assert_eq!(items[group_idx]["g"], json!("div"));
    assert_eq!(items[group_idx]["t"], json!("Theme"));
    assert_eq!(items[group_idx]["d"], json!("How windows look"));

    let radios: Vec<_> = items.iter().filter(|v| v["k"] == "button" && v.get("o") == Some(&json!("radio"))).collect();
    assert_eq!(radios.len(), 2, "expected two radio children: {items:?}");
    assert_eq!((&radios[0]["t"], &radios[0]["c"], &radios[0]["a"], &radios[0]["n"]),
        (&json!("Light"), &json!("true"), &json!(group_idx), &json!([1, 2])));
    assert_eq!((&radios[1]["t"], &radios[1]["c"], &radios[1]["a"], &radios[1]["n"]),
        (&json!("Dark"), &json!("false"), &json!(group_idx), &json!([2, 2])));
}

#[test]
fn named_progressbar_mirrors_role_range_and_value_text() {
    fn view(progress: &Option<f64>, _: &mut Cx<Option<f64>>) -> El {
        let mut usage = crate::col().key("usage").role("progressbar").label("5 hours plan usage").size(240.0, 24.0)
            .child(crate::row().key("header").a11y_hidden().child(crate::text("5 hours plan usage")))
            .child(crate::row().key("track").a11y_hidden().size(240.0, 8.0));
        if let Some(v) = *progress {
            usage = usage.range_value(v, 0.0, 1.0).a11y_value(format!("{}%", (v * 100.0).round()));
        }
        crate::col().w_full().gap(8.0)
            .child(usage)
            .child(crate::el().key("plain-range").role("progressbar").label("Download").range_value(42.0, 0.0, 100.0).size(200.0, 8.0))
            .child(crate::el().key("indeterminate").role("progressbar").label("Syncing").size(200.0, 8.0))
            .child(crate::el().key("unnamed").role("progressbar").range_value(0.5, 0.0, 1.0).size(200.0, 8.0))
    }

    let mut rt = Runtime::new(Some(0.42), view, (320.0, 200.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let items: Vec<rune_json::Value> = rune_json::parse_owned(&rt.a11y_json()).unwrap().into_array().unwrap();
    let bars: Vec<_> = items.iter().filter(|v| v["k"] == "progressbar").collect();
    assert_eq!(bars.len(), 3, "expected 3 named progressbars (unnamed omitted): {items:?}");

    assert_eq!(bars[0]["o"], json!("progressbar"));
    assert_eq!(bars[0]["t"], json!("5 hours plan usage"));
    assert_eq!(bars[0]["rg"], json!([0.0, 1.0, 0.42]));
    assert_eq!(bars[0]["vt"], json!("42%"));

    assert_eq!(bars[1]["o"], json!("progressbar"));
    assert_eq!(bars[1]["t"], json!("Download"));
    assert_eq!(bars[1]["rg"], json!([0.0, 100.0, 42.0]));
    assert_eq!(bars[1].get("vt"), None);

    assert_eq!(bars[2]["o"], json!("progressbar"));
    assert_eq!(bars[2]["t"], json!("Syncing"));
    assert_eq!(bars[2].get("rg"), None);
    assert_eq!(bars[2].get("vt"), None);

    // Updating to indeterminate keeps the same path and drops range/value text.
    let usage_path = bars[0]["p"].clone();
    rt.update(|p, _| *p = None);
    rt.frame(0.0);
    let after: Vec<rune_json::Value> = rune_json::parse_owned(&rt.a11y_json()).unwrap().into_array().unwrap();
    let usage2 = after.iter().find(|v| v["p"] == usage_path).expect("usage progressbar kept");
    assert_eq!((&usage2["k"], &usage2["o"], &usage2["t"], usage2.get("rg"), usage2.get("vt")),
        (&json!("progressbar"), &json!("progressbar"), &json!("5 hours plan usage"), None, None));
}

#[test]
fn combobox_and_a11y_value_project_to_web_mirror_and_focus_proxy() {
    struct State {
        value: Option<String>,
        open: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut preset = crate::row().key("preset").role("combobox").label("Message content preset")
            .expanded(s.open).focusable(true).size(140.0, 28.0)
            .child(crate::text(s.value.as_deref().unwrap_or("Choose")).a11y_hidden());
        if let Some(v) = &s.value {
            preset = preset.a11y_value(v.clone());
        }
        crate::col().w_full().gap(4.0)
            .child(preset)
            .child(crate::row().key("empty-combo").role("combobox").label("Empty preset")
                .expanded(false).focusable(true).size(140.0, 28.0))
            .child(crate::row().key("slider").role("slider").label("Volume")
                .range_value(0.5, 0.0, 1.0).a11y_value("50%").focusable(true).size(120.0, 20.0))
            .child(crate::row().key("secret-ctrl").role("combobox").label("Secret")
                .a11y_value("top-secret").secure().focusable(true).size(120.0, 24.0))
            .child(crate::col().key("secret-box").secure()
                .child(crate::row().key("boxed-ctrl").role("combobox").label("Boxed")
                    .a11y_value("boxed-secret").focusable(true).size(120.0, 24.0)))
    }

    let mut rt = Runtime::new(State { value: Some("Balanced".into()), open: false }, view, (400.0, 300.0), Env::default());
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();

    let parse_items = |json: &str| -> Vec<rune_json::Value> { rune_json::parse_owned(json).unwrap().into_array().unwrap() };
    let items = parse_items(rt.web_a11y(&mut mirror).expect("initial mirror"));
    let preset = items.iter().find(|it| it["t"] == "Message content preset").expect("combobox mirrored");
    assert_eq!(preset.get("o"), Some(&json!("combobox")));
    assert_eq!(preset.get("x"), Some(&json!(false)));
    assert_eq!(preset.get("v"), Some(&json!("Balanced")));
    let empty_combo = items.iter().find(|it| it["t"] == "Empty preset").expect("empty combobox mirrored");
    assert_eq!(empty_combo.get("o"), Some(&json!("combobox")));
    assert_eq!(empty_combo.get("v"), None);

    let focus = |rt: &mut Runtime<State>, mirror: &mut A11yMirror, key: &str| -> rune_json::Value {
        let key = key.to_owned();
        rt.update(move |_, tx| tx.focus(key, true));
        rt.frame(0.0);
        rune_json::parse_owned(rt.core().web_a11y_focus(mirror).expect("focus proxy update")).unwrap()
    };

    let f_preset = focus(&mut rt, &mut mirror, "preset");
    assert_eq!(f_preset.get("o"), Some(&json!("combobox")));
    assert_eq!(f_preset.get("t"), Some(&json!("Message content preset")));
    assert_eq!(f_preset.get("x"), Some(&json!(false)));
    assert_eq!(f_preset.get("v"), Some(&json!("Balanced")));

    // Updating the selected value while focus remains on the combobox refreshes both focus proxy and mirror.
    rt.update(|s, _| s.value = Some("Everything".into()));
    rt.frame(0.0);
    let f_updated: rune_json::Value = rune_json::parse_owned(
        rt.core().web_a11y_focus(&mut mirror).expect("focus proxy updates when value changes"),
    ).unwrap();
    assert_eq!(f_updated.get("v"), Some(&json!("Everything")));
    let after = parse_items(rt.web_a11y(&mut mirror).expect("mirror updates when value changes"));
    assert_eq!(after.iter().find(|it| it["t"] == "Message content preset").unwrap().get("v"), Some(&json!("Everything")));

    // Range controls also forward a11y_value to the focus proxy.
    let f_slider = focus(&mut rt, &mut mirror, "slider");
    assert_eq!((f_slider.get("o"), f_slider.get("v")), (Some(&json!("slider")), Some(&json!("50%"))));

    // Empty value is omitted.
    let f_empty = focus(&mut rt, &mut mirror, "empty-combo");
    assert_eq!((f_empty.get("o"), f_empty.get("v")), (Some(&json!("combobox")), None));

    // Secure controls and descendants of secure containers never leak a11y_value.
    for key in ["secret-ctrl", "boxed-ctrl"] {
        let f_sec = focus(&mut rt, &mut mirror, key);
        assert_eq!(f_sec.get("v"), None, "secure {key} must omit value");
        let raw = f_sec.to_string();
        assert!(!raw.contains("top-secret") && !raw.contains("boxed-secret"), "leaked secret: {raw}");
    }
}

#[test]
fn web_a11y_scales_rects_insets_and_font_metrics_under_cx_zoom() {
    fn view(zoom: &f32, cx: &mut Cx<f32>) -> El {
        cx.zoom(*zoom);
        let styled = crate::tok::TextStyle { size: 14.0, line_height: 20.0, tracking: 0.25, ..crate::tok::type_::BODY };
        let auto_lh = crate::tok::TextStyle { size: 12.0, line_height: 0.0, tracking: -0.02, ..crate::tok::type_::BODY };
        let token = crate::tok::TextStyle { size: 12.0, line_height: 16.0, ..crate::tok::type_::BODY };
        crate::col().w_full().h_full()
            .child(crate::col().key("panel").role("group").label("Panel").absolute(12.0, 16.0).size(240.0, 210.0)
                .child(crate::row().key("btn").role("button").label("Save").on_press(|_: &mut f32| {}).absolute(8.0, 8.0).size(80.0, 32.0))
                .child(crate::row().key("lnk").href("https://example.com").label("Docs").absolute(8.0, 48.0).size(64.0, 20.0))
                .child(crate::text("Hello world").key("styled").font(styled).padding(8.0).absolute(8.0, 76.0).size(120.0, 40.0))
                .child(crate::text("Caption").key("caption").font(auto_lh).absolute(8.0, 124.0).size(100.0, 24.0))
                .child(crate::el().key("named-h").role("heading").level(3).label("Section").absolute(8.0, 152.0).size(100.0, 24.0))
                .child(crate::row().key("inline").gap(4.0).absolute(8.0, 180.0).size(120.0, 20.0)
                    .child(crate::text("let").key("tok-a").font(token))
                    .child(crate::text("x").key("tok-b").font(token))))
    }
    let by_key = |items: &[A11yItem], key: &str| {
        let suffix = format!("/{key}");
        items.iter().position(|it| it.path.ends_with(&suffix)).unwrap_or_else(|| panic!("missing {key}: {items:?}"))
    };
    let mut rt = Runtime::new(1.25f32, view, (400.0, 300.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let items = rt.web_a11y_items();

    assert_eq!((items[by_key(&items, "panel")].kind, items[by_key(&items, "panel")].rect), ("group", [15.0, 20.0, 300.0, 262.5]));
    assert_eq!((items[by_key(&items, "btn")].kind, items[by_key(&items, "btn")].rect), ("button", [25.0, 30.0, 100.0, 40.0]));
    assert_eq!((items[by_key(&items, "lnk")].kind, items[by_key(&items, "lnk")].rect), ("link", [25.0, 80.0, 80.0, 25.0]));

    let styled = &items[by_key(&items, "styled")];
    let sf = styled.font.as_ref().expect("styled text font");
    assert_eq!((styled.rect, styled.font_size, sf.line_height, sf.tracking), ([35.0, 125.0, 130.0, 30.0], 17.5, 25.0, 0.3125));

    let caption = &items[by_key(&items, "caption")];
    let cf = caption.font.as_ref().expect("caption text font");
    assert_eq!((caption.font_size, cf.line_height), (15.0, 18.8));
    assert!((cf.tracking - -0.025).abs() < 1e-6, "fine tracking scales unrounded: {}", cf.tracking);

    let named_h = &items[by_key(&items, "named-h")];
    assert_eq!((named_h.kind, named_h.rect, named_h.font_size), ("heading", [25.0, 210.0, 125.0, 30.0], 20.0));
    assert_eq!(items[by_key(&items, "tok-a")].text, "let x", "Inline::gap stays in view points under zoom");
    assert!(items.iter().all(|it| !it.path.ends_with("/tok-b")));
}

#[test]
fn web_a11y_invalidates_mirror_when_zoom_changes() {
    fn view(zoom: &f32, cx: &mut Cx<f32>) -> El {
        cx.zoom(*zoom);
        crate::col().w_full().h_full()
            .child(crate::row().key("btn").role("button").label("Go").on_press(|_: &mut f32| {}).absolute(20.0, 24.0).size(80.0, 32.0))
    }
    let mut rt = Runtime::new(1.0f32, view, (400.0, 300.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    let at_1 = rt.web_a11y(&mut mirror).expect("initial mirror at 1.0").to_owned();
    assert_eq!(mirror.zoom, 1.0f32.to_bits());
    assert!(rt.web_a11y(&mut mirror).is_none(), "unchanged zoom emits nothing");

    // Scale window viewport alongside zoom so view-space viewport stays (400, 300).
    rt.set_viewport((500.0, 375.0), 1.0);
    rt.update(|z, _| *z = 1.25);
    rt.frame(0.0);
    let at_125 = rt.web_a11y(&mut mirror).expect("zoom change invalidates mirror").to_owned();
    assert_eq!(mirror.zoom, 1.25f32.to_bits());
    assert_ne!(at_1, at_125);
    let items_125: Vec<rune_json::Value> = rune_json::parse_owned(&at_125).unwrap().into_array().unwrap();
    assert_eq!(items_125[0]["r"], json!([25.0, 30.0, 100.0, 40.0]));
    assert!(rt.web_a11y(&mut mirror).is_none(), "second read at 1.25 emits nothing");

    // Even with matching commits, viewport and scroll digest, a mismatched mirror.zoom rebuilds.
    mirror.zoom = 1.0f32.to_bits();
    mirror.json = at_1.clone();
    assert_eq!(rt.web_a11y(&mut mirror), Some(at_125.as_str()));
    assert_eq!(mirror.zoom, 1.25f32.to_bits());

    // Returning to zoom 1.0 rebuilds and matches the original unzoomed output bit-for-bit.
    rt.set_viewport((400.0, 300.0), 1.0);
    rt.update(|z, _| *z = 1.0);
    rt.frame(0.0);
    assert_eq!(rt.web_a11y(&mut mirror).expect("returning to 1.0 invalidates mirror"), at_1);
}

#[test]
fn scrollbar_mirrors_to_web_a11y_json_patches_focus_proxy_and_static_export() {
    fn view(pos: &f64, _: &mut Cx<f64>) -> El {
        let pos = *pos;
        crate::col()
            .key("root")
            .size(300.0, 200.0)
            .child(
                crate::el()
                    .key("bar-plain")
                    .role("scrollbar")
                    .label("Document position")
                    .a11y_value(format!("Line {} of 100", pos.round()))
                    .range_value(pos, 0.0, 100.0)
                    .range_step(1.0)
                    .orientation(crate::Orientation::Vertical)
                    .controls("content")
                    .role_description("position bar")
                    .size(12.0, 160.0),
            )
            .child(
                crate::el()
                    .key("bar-interactive")
                    .role("scrollbar")
                    .label("Code position")
                    .a11y_value(format!("Line {} of 100", pos.round()))
                    .range_value(pos, 0.0, 100.0)
                    .orientation(crate::Orientation::Vertical)
                    .controls("content")
                    .focusable(true)
                    .on_drag(|_: &mut f64, _, _| {})
                    .size(12.0, 160.0),
            )
            .child(
                crate::el()
                    .key("bar-unlabelled")
                    .role("scrollbar")
                    .range_value(pos, 0.0, 100.0)
                    .orientation(crate::Orientation::Horizontal)
                    .controls("content")
                    .size(160.0, 12.0),
            )
            .child(crate::el().key("content").role("document").size(200.0, 160.0))
    }

    let mut rt = Runtime::new(25.0f64, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let items: Vec<rune_json::Value> = rune_json::parse_owned(&rt.a11y_json()).expect("valid a11y_json").into_array().expect("a11y_json array");
    let find_key = |items: &[rune_json::Value], key: &str| -> rune_json::Value {
        let suffix = format!("/{key}");
        items
            .iter()
            .find(|v| v["p"].as_str().is_some_and(|p| p.ends_with(&suffix)))
            .unwrap_or_else(|| panic!("missing {key} in {items:?}"))
            .clone()
    };

    let plain = find_key(&items, "bar-plain");
    assert_eq!(plain["k"], json!("button"));
    assert_eq!(plain["o"], json!("scrollbar"));
    assert_eq!(plain["t"], json!("Document position"));
    assert_eq!(plain["rg"], json!([0.0, 100.0, 25.0]));
    assert_eq!(plain["vt"], json!("Line 25 of 100"));
    assert_eq!(plain.get("v"), None);
    assert_eq!(plain["or"], json!("vertical"));
    assert_eq!(plain["ct"], json!("content"));
    assert_eq!(plain["rd"], json!("position bar"));

    let interactive = find_key(&items, "bar-interactive");
    assert_eq!(interactive["k"], json!("button"));
    assert_eq!(interactive["o"], json!("scrollbar"));
    assert_eq!(interactive["t"], json!("Code position"));
    assert_eq!(interactive["rg"], json!([0.0, 100.0, 25.0]));
    assert_eq!(interactive["vt"], json!("Line 25 of 100"));
    assert_eq!(interactive["or"], json!("vertical"));
    assert_eq!(interactive["ct"], json!("content"));

    let unlabelled = find_key(&items, "bar-unlabelled");
    assert_eq!(unlabelled["k"], json!("button"));
    assert_eq!(unlabelled["o"], json!("scrollbar"));
    assert_eq!(unlabelled.get("t"), None);
    assert_eq!(unlabelled["rg"], json!([0.0, 100.0, 25.0]));
    assert_eq!(unlabelled["or"], json!("horizontal"));
    assert_eq!(unlabelled["ct"], json!("content"));

    // Focus proxy exposes ARIA role "scrollbar" along with range, value, orientation and controls.
    let mut mirror = A11yMirror::default();
    let _ = rt.core().web_a11y_patch(&mut mirror).expect("initial patch");
    rt.update(|_, tx| tx.focus("bar-interactive", true));
    rt.frame(0.0);
    let focus: rune_json::Value =
        rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("focus proxy")).unwrap();
    assert_eq!(focus["o"], json!("scrollbar"));
    assert_eq!(focus["t"], json!("Code position"));
    assert_eq!(focus["rg"], json!([0.0, 100.0, 25.0]));
    assert_eq!(focus["v"], json!("Line 25 of 100"));
    assert_eq!(focus["or"], json!("vertical"));
    assert_eq!(focus["ct"], json!("content"));

    // Updating the range value produces an incremental patch with updated rg/vt.
    rt.update(|pos, _| *pos = 60.0);
    rt.frame(0.0);
    let patch: rune_json::Value =
        rune_json::parse_owned(rt.core().web_a11y_patch(&mut mirror).expect("range patch")).unwrap();
    let upserts = patch["u"].as_array().expect("patch upserts");
    let patched_plain = find_key(upserts, "bar-plain");
    assert_eq!(patched_plain["o"], json!("scrollbar"));
    assert_eq!(patched_plain["rg"], json!([0.0, 100.0, 60.0]));
    assert_eq!(patched_plain["vt"], json!("Line 60 of 100"));

    // Static HTML export assigns role="scrollbar" alongside aria-roledescription.
    let exported = rt.core().export_nodes();
    let bar_node = exported
        .iter()
        .find(|n| n.path.ends_with("/bar-plain"))
        .expect("bar-plain in static export");
    assert!(bar_node.attrs.contains("role=\"scrollbar\""), "expected role=scrollbar in {}", bar_node.attrs);
    assert!(
        bar_node.attrs.contains("aria-roledescription=\"position bar\""),
        "expected aria-roledescription in {}",
        bar_node.attrs
    );
}

#[test]
fn container_and_leaf_gridcell_mirror_selected_state_without_polluting_listitem_or_group() {
    fn view(sel: &bool, _: &mut Cx<bool>) -> El {
        let sel = *sel;
        crate::col()
            .w_full()
            .child(
                crate::col()
                    .key("grid")
                    .role("grid")
                    .size(240.0, 60.0)
                    .child(
                        crate::row()
                            .key("row-a")
                            .role("row")
                            .focus_selected(sel)
                            .size(240.0, 24.0)
                            .child(
                                crate::row()
                                    .key("cell-wrap")
                                    .role("gridcell")
                                    .focus_selected(!sel)
                                    .size(120.0, 24.0)
                                    .child(crate::text("Wrap")),
                            )
                            .child(
                                crate::text("Leaf")
                                    .key("cell-leaf")
                                    .role("gridcell")
                                    .focus_selected(sel)
                                    .size(120.0, 24.0),
                            ),
                    ),
            )
            .child(
                crate::col()
                    .key("list")
                    .role("list")
                    .size(240.0, 30.0)
                    .child(
                        crate::row()
                            .key("li-a")
                            .role("listitem")
                            .focus_selected(true)
                            .size(240.0, 24.0)
                            .child(crate::text("Item")),
                    ),
            )
            .child(
                crate::row()
                    .key("grp")
                    .role("group")
                    .label("Box")
                    .focus_selected(true)
                    .checked(true)
                    .size(120.0, 24.0),
            )
    }

    let mut rt = Runtime::new(true, view, (320.0, 200.0), Env::default());
    rt.frame(0.0);
    let find_key = |items: &[rune_json::Value], key: &str| -> rune_json::Value {
        let suffix = format!("/{key}");
        items
            .iter()
            .find(|v| v["p"].as_str().is_some_and(|p| p.ends_with(&suffix)))
            .unwrap_or_else(|| panic!("missing {key} in {items:?}"))
            .clone()
    };
    let items: Vec<rune_json::Value> = rune_json::parse_owned(&rt.a11y_json())
        .expect("valid a11y_json")
        .into_array()
        .expect("a11y_json array");

    let row_a = find_key(&items, "row-a");
    let cell_wrap = find_key(&items, "cell-wrap");
    let cell_leaf = find_key(&items, "cell-leaf");
    let li_a = find_key(&items, "li-a");
    let grp = find_key(&items, "grp");
    assert_eq!(row_a.get("se"), Some(&json!(true)));
    assert_eq!(cell_wrap.get("se"), Some(&json!(false)));
    assert_eq!(cell_leaf.get("se"), Some(&json!(true)));
    assert_eq!(
        li_a.get("se"),
        None,
        "listitem <li> must not emit aria-selected"
    );
    assert_eq!(
        grp.get("se"),
        None,
        "plain group must not emit aria-selected"
    );
    assert_eq!(grp.get("c"), None);
    assert_eq!(grp.get("pr"), None);

    let mut mirror = A11yMirror::default();
    let _init = rt
        .core()
        .web_a11y_patch(&mut mirror)
        .expect("initial patch");
    rt.update(|sel, _| *sel = false);
    rt.frame(0.0);
    let patch =
        rune_json::parse_owned(rt.core().web_a11y_patch(&mut mirror).expect("patch")).unwrap();
    let upserts = patch["u"].as_array().expect("patch upserts");
    assert_eq!(find_key(upserts, "row-a").get("se"), Some(&json!(false)));
    assert_eq!(find_key(upserts, "cell-wrap").get("se"), Some(&json!(true)));
    assert_eq!(
        find_key(upserts, "cell-leaf").get("se"),
        Some(&json!(false))
    );
}

#[test]
fn web_a11y_focus_does_not_dedup_identical_payload_across_different_owner_fields() {
    use crate::{TextEdit, text_input};

    struct State {
        a: TextEdit,
        b: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        crate::col()
            .size(320.0, 200.0)
            .child(
                text_input(&s.a, crate::tok::type_::BODY)
                    .single_line()
                    .key("field-a")
                    .label("Email")
                    .active_descendant("shared-opt")
                    .size(200.0, 28.0)
                    .on_edit(|s: &mut State| &mut s.a),
            )
            .child(
                text_input(&s.b, crate::tok::type_::BODY)
                    .single_line()
                    .key("field-b")
                    .label("Email")
                    .active_descendant("shared-opt")
                    .size(200.0, 28.0)
                    .on_edit(|s: &mut State| &mut s.b),
            )
            .child(
                crate::col()
                    .key("shared-list")
                    .role("listbox")
                    .label("Matches")
                    .size(200.0, 40.0)
                    .child(
                        crate::el()
                            .key("shared-opt")
                            .role("option")
                            .label("Run")
                            .size(160.0, 24.0),
                    ),
            )
    }

    let mut rt = Runtime::new(
        State {
            a: TextEdit::new(""),
            b: TextEdit::new(""),
        },
        view,
        (320.0, 200.0),
        Env::default(),
    );
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();

    rt.update(|_, tx| tx.focus("field-a", false));
    rt.frame(0.0);
    let first = rt
        .core()
        .web_a11y_focus(&mut mirror)
        .expect("initial focus payload")
        .to_owned();
    assert!(
        rt.core().web_a11y_focus(&mut mirror).is_none(),
        "unchanged owner must still dedup"
    );

    // Switch to a different field pointing to the same active descendant with an identical payload.
    rt.update(|_, tx| tx.focus("field-b", false));
    rt.frame(0.0);
    let second = rt
        .core()
        .web_a11y_focus(&mut mirror)
        .expect("changing owning field must re-emit even when focus_json is identical")
        .to_owned();
    assert_eq!(second, first);
    assert!(
        rt.core().web_a11y_focus(&mut mirror).is_none(),
        "subsequent idle frame on field-b must dedup again"
    );
}

#[test]
fn web_a11y_wraps_child_controls_in_heading_container_without_duplicate_leaf() {
    fn view(show_btn: &bool, _: &mut Cx<bool>) -> El {
        let mut dyn_h = crate::col().key("dyn-h").role("heading").level(3).label("Dynamic").size(200.0, 28.0);
        if *show_btn {
            dyn_h = dyn_h.child(
                crate::row().key("dyn-btn").role("button").label("Open").on_press(|_: &mut bool| {}).size(120.0, 24.0),
            );
        }
        crate::col().w_full().h_full().gap(4.0)
            .child(
                crate::col().key("acc-h").role("heading").level(3).size(200.0, 28.0)
                    .child(crate::row().key("acc-btn").role("button").label("Details").on_press(|_: &mut bool| {}).size(120.0, 24.0)),
            )
            .child(
                crate::col().key("def-h").role("heading").size(200.0, 28.0)
                    .child(crate::row().key("def-lnk").href("https://example.com").label("Docs").size(120.0, 24.0)),
            )
            .child(
                crate::col().key("clamp-h").role("heading").level(9).size(200.0, 28.0)
                    .child(crate::row().key("clamp-btn").role("button").label("Deep").on_press(|_: &mut bool| {}).size(120.0, 24.0)),
            )
            .child(dyn_h)
            .child(
                crate::col().key("hid-h").role("heading").level(3).label("Only label").size(200.0, 28.0)
                    .child(crate::row().key("hid-btn").role("button").label("Hidden").a11y_hidden().on_press(|_: &mut bool| {}).size(120.0, 24.0)),
            )
            .child(crate::el().key("leaf-h").role("heading").level(3).label("Plain").size(200.0, 28.0))
            .child(crate::text("Title").key("txt-h").role("heading").level(1).size(200.0, 28.0))
    }
    let idx_of = |items: &[A11yItem], key: &str| {
        let suffix = format!("/{key}");
        items.iter().position(|it| it.path.ends_with(&suffix)).unwrap_or_else(|| panic!("missing {key}: {items:?}"))
    };
    let mut rt = Runtime::new(true, view, (400.0, 400.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let items = rt.web_a11y_items();

    let acc_h = idx_of(&items, "acc-h");
    assert_eq!((items[acc_h].kind, items[acc_h].tag, items[acc_h].role, items[acc_h].level), ("group", Some("h3"), None, None));
    assert_eq!(items[acc_h].text, "");
    assert_eq!(items[acc_h].id.as_deref(), Some("acc-h"));
    assert_eq!(items[idx_of(&items, "acc-btn")].parent, Some(acc_h));

    let def_h = idx_of(&items, "def-h");
    assert_eq!((items[def_h].kind, items[def_h].tag), ("group", Some("h2")));
    assert_eq!(items[idx_of(&items, "def-lnk")].parent, Some(def_h));

    let clamp_h = idx_of(&items, "clamp-h");
    assert_eq!((items[clamp_h].kind, items[clamp_h].tag, items[clamp_h].level), ("group", Some("h6"), None));

    let dyn_h = idx_of(&items, "dyn-h");
    assert_eq!((items[dyn_h].kind, items[dyn_h].tag, items[dyn_h].text.as_str()), ("group", Some("h3"), "Dynamic"));
    assert_eq!(items[idx_of(&items, "dyn-btn")].parent, Some(dyn_h));
    assert_eq!(items.iter().filter(|it| it.path.ends_with("/dyn-h")).count(), 1);

    let hid_h = &items[idx_of(&items, "hid-h")];
    assert_eq!((hid_h.kind, hid_h.level, hid_h.text.as_str()), ("heading", Some(3), "Only label"));
    let leaf_h = &items[idx_of(&items, "leaf-h")];
    assert_eq!((leaf_h.kind, leaf_h.level, leaf_h.text.as_str()), ("heading", Some(3), "Plain"));
    let txt_h = &items[idx_of(&items, "txt-h")];
    assert_eq!((txt_h.kind, txt_h.level, txt_h.text.as_str()), ("heading", Some(1), "Title"));

    // Incremental mirror cache updates when the wrapped control is removed.
    let mut mirror = A11yMirror::default();
    let _ = rt.core().web_a11y_patch(&mut mirror).expect("initial patch");
    rt.update(|show, _| *show = false);
    rt.frame(0.0);
    let patch = rt.core().web_a11y_patch(&mut mirror).expect("removal patch");
    assert!(patch.contains("\"k\":\"heading\""), "expected leaf heading after removing button: {patch}");
    let after = rt.web_a11y_items();
    let dyn_after = &after[idx_of(&after, "dyn-h")];
    assert_eq!((dyn_after.kind, dyn_after.level, dyn_after.text.as_str()), ("heading", Some(3), "Dynamic"));
}

#[test]
fn combobox_input_omits_textbox_only_aria_attributes() {
    use crate::{Color, TextEdit, text_input};

    struct State {
        bio: TextEdit,
        search: TextEdit,
        combo: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let ph = Color::WHITE;
        crate::col().size(400.0, 260.0)
            .child(
                text_input(&s.bio, crate::tok::type_::BODY)
                    .key("bio").label("Bio").placeholder("Write bio", ph).size(240.0, 64.0)
                    .on_edit(|s: &mut State| &mut s.bio),
            )
            .child(
                text_input(&s.search, crate::tok::type_::BODY)
                    .key("search").single_line().role("searchbox").label("Search")
                    .placeholder("Find", ph).size(240.0, 32.0)
                    .on_edit(|s: &mut State| &mut s.search),
            )
            .child(
                text_input(&s.combo, crate::tok::type_::BODY)
                    .key("combo").role("combobox").label("Country")
                    .placeholder("Pick", ph).size(240.0, 48.0)
                    .on_edit(|s: &mut State| &mut s.combo),
            )
    }

    let state = State { bio: TextEdit::default(), search: TextEdit::default(), combo: TextEdit::default() };
    let mut rt = Runtime::new(state, view, (400.0, 260.0), Env::default());
    rt.frame(0.0);
    let items = rune_json::parse_owned(&rt.a11y_json()).unwrap().into_array().unwrap();
    let bio = items.iter().find(|v| v["p"].as_str().is_some_and(|p| p.ends_with("/bio"))).expect("bio");
    let search = items.iter().find(|v| v["p"].as_str().is_some_and(|p| p.ends_with("/search"))).expect("search");
    let combo = items.iter().find(|v| v["p"].as_str().is_some_and(|p| p.ends_with("/combo"))).expect("combo");

    assert_eq!((&bio["o"], bio.get("ml"), bio.get("ph")), (&json!("textbox"), Some(&json!(true)), Some(&json!("Write bio"))));
    assert_eq!((&search["o"], search.get("ml"), search.get("ph")), (&json!("searchbox"), None, Some(&json!("Find"))));
    assert_eq!((&combo["o"], combo.get("ml"), combo.get("ph"), combo.get("iph")), (&json!("combobox"), None, None, None));

    let mut mirror = A11yMirror::default();
    let _ = rt.core().web_a11y_patch(&mut mirror);
    let combo_path = combo["p"].as_str().expect("combo path");
    assert!(rt.web_a11y_action(&json!({"kind": "a11y_press", "path": combo_path})));
    rt.frame(0.0);
    let combo_focus: rune_json::Value =
        rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("combobox focus proxy")).unwrap();
    assert_eq!(
        (&combo_focus["o"], combo_focus.get("ml"), combo_focus.get("ph"), combo_focus.get("iph")),
        (&json!("combobox"), None, None, None),
    );

    let search_path = search["p"].as_str().expect("search path");
    assert!(rt.web_a11y_action(&json!({"kind": "a11y_press", "path": search_path})));
    rt.frame(0.0);
    let search_focus: rune_json::Value =
        rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("searchbox focus proxy")).unwrap();
    assert_eq!((&search_focus["o"], search_focus.get("ml"), search_focus.get("ph")), (&json!("textbox"), None, Some(&json!("Find"))));
}
