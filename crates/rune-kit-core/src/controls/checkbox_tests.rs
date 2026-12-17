use rune::render::KIND_GLYPH;
use rune::{Cx, El, Env, Runtime, col, icon};

use super::*;

fn glyph_at(rt: &Runtime<()>, key: &str, child_key: Option<&str>) -> ([f32; 2], [u32; 3]) {
    let els = rt.elements();
    let root = els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("no {key}"));
    let target = match child_key {
        Some(child) => els
            .iter()
            .find(|e| e.key.as_deref() == Some(child) && e.path.starts_with(&root.path))
            .unwrap_or_else(|| panic!("no {child} under {key}")),
        None => root,
    };
    let cx = target.rect[0] + target.rect[2] * 0.5;
    let cy = target.rect[1] + target.rect[3] * 0.5;
    let inst = rt
        .instances
        .iter()
        .find(|i| {
            i.params[1] == KIND_GLYPH
                && (i.rect[0] + i.rect[2] * 0.5 - cx).abs() < 1.5
                && (i.rect[1] + i.rect[3] * 0.5 - cy).abs() < 1.5
        })
        .unwrap_or_else(|| panic!("no glyph instance for {key} ({:?})", target.rect));
    let origin = if inst.uv[2] == 0.0 { [inst.uv[0], inst.uv[1]] } else { [inst.uv[0] + 1.0, inst.uv[1] + 1.0] };
    ([target.rect[2], target.rect[3]], [origin[0].to_bits(), origin[1].to_bits(), inst.params[2].to_bits()])
}

#[test]
fn indeterminate_draws_dash_and_custom_icon_overrides() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(icon(k.glyph.check, 10.0).color(k.c.std_icon).key("ref-check"))
            .child(icon(k.glyph.dash, 10.0).color(k.c.std_icon).key("ref-dash"))
            .child(icon(k.glyph.close, 14.0).color(k.c.std_icon).key("ref-custom"))
            .child(Checkbox::new(true).label("Checked").build(&k).key("checked"))
            .child(Checkbox::new(false).indeterminate(true).label("Indeterminate").build(&k).key("indeterminate"))
            .child(Checkbox::new(true).indeterminate(true).label("Both").build(&k).key("both"))
            .child(Checkbox::new(true).icon(k.glyph.close).label("Custom checked").build(&k).key("custom-checked"))
            .child(Checkbox::new(false).indeterminate(true).icon(k.glyph.close).label("Custom indeterminate").build(&k).key("custom-indeterminate"))
            .child(Checkbox::new(false).label("Unchecked").build(&k).key("unchecked"))
    }

    let mut rt = Runtime::new((), view, (200.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let ref_check = glyph_at(&rt, "ref-check", None);
    let ref_dash = glyph_at(&rt, "ref-dash", None);
    let ref_custom = glyph_at(&rt, "ref-custom", None);
    assert_ne!(ref_check.1, ref_dash.1, "check and dash must occupy distinct atlas slots");

    assert_eq!(glyph_at(&rt, "checked", Some("mark")), ref_check, "checked draws k.glyph.check at 10pt");
    assert_eq!(glyph_at(&rt, "indeterminate", Some("mark")), ref_dash, "indeterminate draws k.glyph.dash at 10pt");
    assert_eq!(glyph_at(&rt, "both", Some("mark")), ref_dash, "indeterminate takes precedence over checked");
    assert_eq!(glyph_at(&rt, "custom-checked", Some("mark")), ref_custom, "custom .icon() overrides checked");
    assert_eq!(
        glyph_at(&rt, "custom-indeterminate", Some("mark")),
        ref_custom,
        "custom .icon() overrides indeterminate"
    );

    let els = rt.elements();
    let unchecked = els.iter().find(|e| e.key.as_deref() == Some("unchecked")).unwrap();
    let mark = els.iter().find(|e| e.key.as_deref() == Some("mark") && e.path.starts_with(&unchecked.path)).unwrap();
    assert_eq!(mark.opacity, 0.0, "unchecked hides its mark");
}

#[test]
fn kit_checked_colours_hold_at_rest_and_under_the_pointer() {
    const FILL: Color = Color { r: 0.1, g: 0.2, b: 0.9, a: 1.0 };
    const BORDER: Color = Color { r: 0.1, g: 0.2, b: 0.7, a: 1.0 };
    const MARK: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
    fn kit() -> Kit {
        let mut k = Kit::neutral(true);
        k.metrics.checkbox = Some(crate::CheckboxColors { fill: FILL, border: BORDER, mark: MARK, ..crate::CheckboxColors::kit(&k) });
        k
    }
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let (base, k) = (Kit::neutral(true), kit());
        col()
            .child(Checkbox::new(true).label("On").build(&k).key("on"))
            .child(Checkbox::new(true).state(State::Hover).label("Hover").build(&k).key("hover"))
            .child(Checkbox::new(false).label("Off").build(&k).key("off"))
            .child(Checkbox::new(false).label("Off default").build(&base).key("off-default"))
            .child(Checkbox::new(true).label("On default").build(&base).key("on-default"))
    }

    let mut rt = Runtime::new((), view, (200.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    let els = rt.elements();
    let part = |root: &str, key: &str| {
        let path = &els.iter().find(|e| e.key.as_deref() == Some(root)).unwrap_or_else(|| panic!("no {root}")).path;
        els.iter().find(|e| e.key.as_deref() == Some(key) && e.path.starts_with(path)).unwrap_or_else(|| panic!("no {key} in {root}")).clone()
    };
    let (k, base) = (kit(), Kit::neutral(true));

    let (control, mark) = (part("on", "control"), part("on", "mark"));
    assert_eq!((control.fill, control.border_color, mark.text_color), (FILL, Some(BORDER), Some(MARK)));

    let (control, mark) = (part("hover", "control"), part("hover", "mark"));
    assert_eq!(control.fill, crate::over(k.c.hover, FILL), "hover keeps the kit's fill under the overlay");
    assert_ne!(control.fill, k.c.surface_hover);
    assert_eq!((control.border_color, mark.text_color), (Some(BORDER), Some(MARK)));

    // Unchecked boxes and kits without checked colours look as they did.
    let (off, off_default) = (part("off", "control"), part("off-default", "control"));
    assert_eq!((off.fill, off.border_color), (off_default.fill, off_default.border_color));
    assert_eq!((off.fill, off.border_color), (Color::TRANSPARENT, Some(base.c.border_weak)));
    let (control, mark) = (part("on-default", "control"), part("on-default", "mark"));
    assert_eq!((control.fill, control.border_color), (base.c.surface_weak, Some(base.c.std_border)));
    assert_eq!(mark.text_color, Some(base.c.std_icon));
}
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

#[test]
fn styled_and_headless_checkbox_match_a11y_and_keyboard_activation() {
    use rune::{Key, KeyEvent, Mods};

    #[derive(Default)]
    struct App {
        styled_checked: bool,
        headless_checked: bool,
        styled_mixed: bool,
        headless_mixed: bool,
        disabled_toggles: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut h_acts = Acts::new();
        h_acts.press(|s: &mut App| {
            s.headless_mixed = false;
            s.headless_checked = !s.headless_checked;
        });
        col()
            .padding(8.0)
            .gap(6.0)
            .child(
                Checkbox::new(s.styled_checked)
                    .indeterminate(s.styled_mixed)
                    .label("Sync files")
                    .description("Keep local folder updated")
                    .on_toggle(|s: &mut App| {
                        s.styled_mixed = false;
                        s.styled_checked = !s.styled_checked;
                    })
                    .build(&k)
                    .key("styled-cb"),
            )
            .child(
                headless::Checkbox::new(s.headless_checked, el().size(80.0, 20.0))
                    .indeterminate(s.headless_mixed)
                    .label("Sync files")
                    .description("Keep local folder updated")
                    .with_acts(h_acts)
                    .build()
                    .key("headless-cb"),
            )
            .child(
                Checkbox::new(true)
                    .label("Locked")
                    .disabled(true)
                    .on_toggle(|s: &mut App| s.disabled_toggles += 1)
                    .build(&k)
                    .key("styled-dis"),
            )
            .child(
                headless::Checkbox::new(true, el().size(80.0, 20.0))
                    .label("Locked")
                    .disabled(true)
                    .on_toggle(|s: &mut App| s.disabled_toggles += 1)
                    .build()
                    .key("headless-dis"),
            )
            .child(
                Checkbox::new(false)
                    .description("No visible label")
                    .build(&k)
                    .key("styled-desc-only"),
            )
            .child(
                headless::Checkbox::new(false, el().size(80.0, 20.0))
                    .description("No visible label")
                    .build()
                    .key("headless-desc-only"),
            )
    }

    let mut rt = Runtime::new(
        App { styled_mixed: true, headless_mixed: true, ..Default::default() },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let send = |rt: &mut Runtime<App>, key: Key| {
        rt.key(KeyEvent { key, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    };

    let tree = rt.accessibility_json();
    let assert_same = |tree: &rune::rune_json::Value, a: &str, b: &str| {
        let na = find_a11y(tree, a).unwrap_or_else(|| panic!("missing {a}"));
        let nb = find_a11y(tree, b).unwrap_or_else(|| panic!("missing {b}"));
        assert_eq!(na["role"], nb["role"], "{a} vs {b} role");
        assert_eq!(na["name"], nb["name"], "{a} vs {b} name");
        assert_eq!(na["description"], nb["description"], "{a} vs {b} description");
        assert_eq!(states_of(na), states_of(nb), "{a} vs {b} states");
        assert_eq!(actions_of(na), actions_of(nb), "{a} vs {b} actions");
    };

    assert_same(&tree, "styled-cb", "headless-cb");
    assert_eq!(find_a11y(&tree, "styled-cb").unwrap()["role"], "check-box");
    assert_eq!(states_of(find_a11y(&tree, "styled-cb").unwrap()), vec!["mixed"]);
    assert_same(&tree, "styled-dis", "headless-dis");
    assert_eq!(states_of(find_a11y(&tree, "styled-dis").unwrap()), vec!["checked", "disabled"]);
    assert!(actions_of(find_a11y(&tree, "styled-dis").unwrap()).is_empty());
    assert_same(&tree, "styled-desc-only", "headless-desc-only");

    // WAI-ARIA APG Checkbox: Enter does NOT toggle; Space toggles both styled and headless.
    for (k_name, expect_checked) in [("styled-cb", (true, false)), ("headless-cb", (true, true))] {
        rt.update(move |_, tx| tx.focus(k_name, true));
        rt.frame(0.0);
        let before = (rt.state.styled_checked, rt.state.headless_checked);
        send(&mut rt, Key::Enter);
        assert_eq!((rt.state.styled_checked, rt.state.headless_checked), before, "{k_name} ignores Enter");
        send(&mut rt, Key::Text(" ".into()));
        assert_eq!((rt.state.styled_checked, rt.state.headless_checked), expect_checked, "{k_name} toggles on Space");
    }

    let tree = rt.accessibility_json();
    assert_same(&tree, "styled-cb", "headless-cb");
    assert_eq!(states_of(find_a11y(&tree, "styled-cb").unwrap()), vec!["checked"]);

    // Disabled checkboxes reject focus and pointer clicks.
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
fn hide_label_omits_empty_content_column_and_keeps_a11y_name() {
    #[derive(Default)]
    struct App {
        toggles: usize,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut custom_k = Kit::neutral(true);
        custom_k.metrics.checkbox = Some(crate::CheckboxColors { size: 20.0, ..crate::CheckboxColors::kit(&custom_k) });

        col()
            .items_start()
            .gap(8.0)
            .child(
                row()
                    .key("hidden-row")
                    .gap(8.0)
                    .center_y()
                    .child(
                        Checkbox::new(false)
                            .label("Complete task")
                            .hide_label()
                            .on_toggle(|s: &mut App| s.toggles += 1)
                            .build(&k)
                            .key("cb-hidden"),
                    )
                    .child(el().key("after-hidden").size(20.0, 16.0)),
            )
            .child(
                row()
                    .key("bare-row")
                    .gap(8.0)
                    .center_y()
                    .child(Checkbox::new(false).build(&k).key("cb-bare"))
                    .child(el().key("after-bare").size(20.0, 16.0)),
            )
            .child(row().child(Checkbox::new(false).label("").build(&k).key("cb-empty-label")))
            .child(
                row().child(
                    Checkbox::new(false)
                        .label("Complete task")
                        .hide_label()
                        .description("")
                        .build(&k)
                        .key("cb-empty-desc"),
                ),
            )
            .child(
                row().child(
                    Checkbox::new(true)
                        .label("Custom size")
                        .hide_label()
                        .build(&custom_k)
                        .key("cb-custom"),
                ),
            )
            .child(
                row()
                    .gap(8.0)
                    .child(Checkbox::new(true).label("Checked").hide_label().build(&k).key("cb-checked"))
                    .child(Checkbox::new(false).indeterminate(true).label("Mixed").hide_label().build(&k).key("cb-mixed"))
                    .child(Checkbox::new(false).label("Disabled").hide_label().disabled(true).build(&k).key("cb-disabled"))
                    .child(Checkbox::new(false).label("Hover").hide_label().state(State::Hover).build(&k).key("cb-hover"))
                    .child(Checkbox::new(false).label("Focus").hide_label().state(State::Focus).build(&k).key("cb-focus")),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (320.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let els = rt.elements();
    let by_key = |key: &str| {
        els.iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
    };
    let child_under = |root_key: &str, child_key: &str| {
        let root_path = &by_key(root_key).path;
        els.iter().find(|e| {
            e.key.as_deref() == Some(child_key)
                && e.path.starts_with(root_path)
                && e.path.as_bytes().get(root_path.len()) == Some(&b'/')
        })
    };

    let cb_hidden = by_key("cb-hidden");
    let ctrl_hidden = child_under("cb-hidden", "control").expect("cb-hidden control");
    let after_hidden = by_key("after-hidden");
    let cb_bare = by_key("cb-bare");
    let after_bare = by_key("after-bare");

    // Exact 16×16 box width/height with no phantom 12pt gap or empty content column.
    assert!((cb_hidden.rect[2] - 16.0).abs() < 0.01, "cb-hidden width: {:?}", cb_hidden.rect);
    assert!((cb_hidden.rect[3] - 16.0).abs() < 0.01, "cb-hidden height: {:?}", cb_hidden.rect);
    assert_eq!(cb_hidden.rect[2], ctrl_hidden.rect[2], "root width matches control box");
    assert_eq!(cb_hidden.rect[3], ctrl_hidden.rect[3], "root height matches control box");
    assert_eq!(cb_hidden.rect[2], cb_bare.rect[2], "hide_label matches bare checkbox width");
    assert!(
        (after_hidden.rect[0] - (cb_hidden.rect[0] + 16.0 + 8.0)).abs() < 0.01,
        "adjacent sibling sits right after 8pt row gap: {:?} vs {:?}",
        cb_hidden.rect,
        after_hidden.rect,
    );
    assert!((after_hidden.rect[0] - after_bare.rect[0]).abs() < 0.01, "hidden-label row aligns with bare row");
    assert!(child_under("cb-hidden", "content").is_none(), "no empty content column");
    assert!(child_under("cb-hidden", "label").is_none(), "no visible label element");

    // Empty label and hidden label + empty description also omit the empty content column.
    for key in ["cb-empty-label", "cb-empty-desc"] {
        let e = by_key(key);
        assert!((e.rect[2] - 16.0).abs() < 0.01, "{key} width: {:?}", e.rect);
        assert!((e.rect[3] - 16.0).abs() < 0.01, "{key} height: {:?}", e.rect);
        assert!(child_under(key, "content").is_none(), "{key} omits content column");
    }

    // Custom box size is respected with no extra width.
    let cb_custom = by_key("cb-custom");
    assert!((cb_custom.rect[2] - 20.0).abs() < 0.01, "cb-custom width: {:?}", cb_custom.rect);
    assert!((cb_custom.rect[3] - 20.0).abs() < 0.01, "cb-custom height: {:?}", cb_custom.rect);
    assert!(child_under("cb-custom", "content").is_none());

    // All visual states stay exact box size with control aligned to root.
    for key in ["cb-checked", "cb-mixed", "cb-disabled", "cb-hover", "cb-focus"] {
        let root = by_key(key);
        let ctrl = child_under(key, "control").unwrap_or_else(|| panic!("missing control in {key}"));
        assert!((root.rect[2] - 16.0).abs() < 0.01, "{key} width: {:?}", root.rect);
        assert!((root.rect[3] - 16.0).abs() < 0.01, "{key} height: {:?}", root.rect);
        assert_eq!(ctrl.rect, root.rect, "{key} control fills root without shift");
    }

    // Accessible name and role are preserved when label is hidden.
    let tree = rt.accessibility_json();
    let hidden_a11y = find_a11y(&tree, "cb-hidden").expect("cb-hidden a11y");
    assert_eq!(hidden_a11y["role"], "check-box");
    assert_eq!(hidden_a11y["name"], "Complete task");
    let empty_desc_a11y = find_a11y(&tree, "cb-empty-desc").expect("cb-empty-desc a11y");
    assert_eq!(empty_desc_a11y["role"], "check-box");
    assert_eq!(empty_desc_a11y["name"], "Complete task");

    // Hit area covers the 16×16 box and does not extend into the old 12pt phantom gap.
    let r = cb_hidden.rect;
    rt.pointer_down(r[0] + 20.0, r[1] + 8.0);
    rt.pointer_up(r[0] + 20.0, r[1] + 8.0);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.toggles, 0, "click past 16pt box must not toggle checkbox");

    rt.pointer_down(r[0] + 8.0, r[1] + 8.0);
    rt.pointer_up(r[0] + 8.0, r[1] + 8.0);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.toggles, 1, "click on 16pt box toggles checkbox");
}

#[test]
fn hide_label_with_description_and_visible_label_layouts() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .items_start()
            .gap(8.0)
            .child(
                row().child(
                    Checkbox::new(false)
                        .label("Complete task")
                        .hide_label()
                        .description("Extra")
                        .build(&k)
                        .key("cb-hidden-with-desc"),
                ),
            )
            .child(
                row().child(
                    Checkbox::new(false)
                        .description("Only desc")
                        .build(&k)
                        .key("cb-desc-only"),
                ),
            )
            .child(
                row().child(
                    Checkbox::new(false)
                        .label("Complete task")
                        .build(&k)
                        .key("cb-visible"),
                ),
            )
            .child(
                row().child(
                    Checkbox::new(true)
                        .label("Complete task")
                        .description("Extra")
                        .build(&k)
                        .key("cb-visible-with-desc"),
                ),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let els = rt.elements();
    let by_key = |key: &str| {
        els.iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
    };
    let child_under = |root_key: &str, child_key: &str| {
        let root_path = &by_key(root_key).path;
        els.iter().find(|e| {
            e.key.as_deref() == Some(child_key)
                && e.path.starts_with(root_path)
                && e.path.as_bytes().get(root_path.len()) == Some(&b'/')
        })
    };

    // Hidden label + description: renders description in content column without label text,
    // keeps 12pt gap, and preserves both accessible name and description.
    let hidden_desc = by_key("cb-hidden-with-desc");
    let hidden_desc_ctrl = child_under("cb-hidden-with-desc", "control").expect("control");
    let hidden_desc_content = child_under("cb-hidden-with-desc", "content").expect("content");
    let hidden_desc_text = child_under("cb-hidden-with-desc", "description").expect("description");
    assert!(child_under("cb-hidden-with-desc", "label").is_none(), "hidden label text is not rendered");
    assert!(hidden_desc_text.rect[2] > 0.0, "description has non-zero width: {:?}", hidden_desc_text.rect);
    assert!(
        (hidden_desc_content.rect[0] - (hidden_desc_ctrl.rect[0] + hidden_desc_ctrl.rect[2] + 12.0)).abs() < 0.5,
        "12pt gap between control {:?} and content {:?}",
        hidden_desc_ctrl.rect,
        hidden_desc_content.rect,
    );
    assert!(
        (hidden_desc.rect[2] - (16.0 + 12.0 + hidden_desc_content.rect[2])).abs() < 0.5,
        "root width equals box + gap + description: {:?} vs {:?}",
        hidden_desc.rect,
        hidden_desc_content.rect,
    );

    // Description without label: renders description in content column.
    assert!(child_under("cb-desc-only", "label").is_none());
    let desc_only_text = child_under("cb-desc-only", "description").expect("desc-only description");
    assert!(desc_only_text.rect[2] > 0.0);

    // Visible-label checkbox layout is unchanged: box + 12pt gap + label column.
    let vis = by_key("cb-visible");
    let vis_ctrl = child_under("cb-visible", "control").expect("visible control");
    let vis_content = child_under("cb-visible", "content").expect("visible content");
    let vis_label = child_under("cb-visible", "label").expect("visible label");
    assert!(child_under("cb-visible", "description").is_none());
    assert!(vis_label.rect[2] > 0.0);
    assert!(
        (vis_content.rect[0] - (vis_ctrl.rect[0] + vis_ctrl.rect[2] + 12.0)).abs() < 0.5,
        "visible label keeps 12pt gap: {:?} vs {:?}",
        vis_ctrl.rect,
        vis_content.rect,
    );
    assert!(
        (vis.rect[2] - (16.0 + 12.0 + vis_content.rect[2])).abs() < 0.5,
        "visible root width equals box + gap + content: {:?} vs {:?}",
        vis.rect,
        vis_content.rect,
    );

    // Visible label + description renders both stacked in content column.
    let both_label = child_under("cb-visible-with-desc", "label").expect("both label");
    let both_desc = child_under("cb-visible-with-desc", "description").expect("both description");
    assert!(both_label.rect[1] + both_label.rect[3] <= both_desc.rect[1] + 0.5);

    // Accessibility check for all variants.
    let tree = rt.accessibility_json();
    let hidden_desc_a11y = find_a11y(&tree, "cb-hidden-with-desc").expect("cb-hidden-with-desc a11y");
    assert_eq!(hidden_desc_a11y["role"], "check-box");
    assert_eq!(hidden_desc_a11y["name"], "Complete task");
    assert_eq!(hidden_desc_a11y["description"], "Extra");

    let desc_only_a11y = find_a11y(&tree, "cb-desc-only").expect("cb-desc-only a11y");
    assert_eq!(desc_only_a11y["role"], "check-box");
    assert_eq!(desc_only_a11y["description"], "Only desc");

    let vis_a11y = find_a11y(&tree, "cb-visible").expect("cb-visible a11y");
    assert_eq!(vis_a11y["role"], "check-box");
    assert_eq!(vis_a11y["name"], "Complete task");

    let both_a11y = find_a11y(&tree, "cb-visible-with-desc").expect("cb-visible-with-desc a11y");
    assert_eq!(both_a11y["role"], "check-box");
    assert_eq!(both_a11y["name"], "Complete task");
    assert_eq!(both_a11y["description"], "Extra");
}

#[test]
fn checkbox_metrics_hide_description_wrap_aria_disabled_and_slots() {
    use rune::{Key, KeyEvent, Mods};
    use crate::CheckboxMetrics;

    #[derive(Default)]
    struct App {
        aria_hits: usize,
        hard_hits: usize,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let mut custom_k = Kit::neutral(true);
        custom_k.metrics.checkbox_metrics = Some(CheckboxMetrics {
            gap: 6.0,
            text_gap: 4.0,
            label_line_height: 18.0,
            description_line_height: 14.0,
        });
        let k = Kit::neutral(true);
        col()
            .items_start()
            .gap(8.0)
            .child(
                Checkbox::new(true)
                    .label("Metrics")
                    .description("Sub")
                    .build(&custom_k)
                    .key("cb-metrics"),
            )
            .child(
                Checkbox::new(false)
                    .label("Override")
                    .description("Sub")
                    .gap(20.0)
                    .text_gap(8.0)
                    .line_height(28.0)
                    .build(&custom_k)
                    .key("cb-override"),
            )
            .child(
                Checkbox::new(false)
                    .label("Hidden desc")
                    .description("Screen reader only")
                    .hide_description()
                    .build(&k)
                    .key("cb-hide-desc"),
            )
            .child(
                Checkbox::new(false)
                    .label("Both hidden")
                    .description("Also hidden")
                    .hide_label()
                    .hide_description()
                    .build(&k)
                    .key("cb-hide-both"),
            )
            .child(
                col().w(90.0).child(
                    Checkbox::new(false)
                        .label("A long wrapping checkbox label for narrow width")
                        .wrap()
                        .build(&k)
                        .key("cb-wrap"),
                ),
            )
            .child(
                col().w(80.0).child(
                    Checkbox::new(false)
                        .label("superlongunbrokentokenwithoutspaces")
                        .wrap_anywhere()
                        .build(&k)
                        .key("cb-wrap-any"),
                ),
            )
            .child(
                Checkbox::new(false)
                    .label("A")
                    .wrap()
                    .build(&k.with_touch_controls(true))
                    .key("cb-touch-wrap"),
            )
            .child(
                Checkbox::new(false)
                    .label("Aria off")
                    .aria_disabled(true)
                    .on_toggle(|s: &mut App| s.aria_hits += 1)
                    .build(&k)
                    .key("cb-aria-dis"),
            )
            .child(
                Checkbox::new(false)
                    .label("Hard wins")
                    .disabled(true)
                    .aria_disabled(true)
                    .on_toggle(|s: &mut App| s.hard_hits += 1)
                    .build(&k)
                    .key("cb-hard-dis"),
            )
            .child(
                Checkbox::new(true)
                    .label("Rich content")
                    .content(row().key("custom-slot").child(text("Badge")))
                    .build(&k)
                    .key("cb-content"),
            )
            .child(
                Checkbox::new(true)
                    .label("Custom label")
                    .label_with(|style, ink| text("Styled").key("styled-lbl").font(style).color(ink))
                    .build(&k)
                    .key("cb-label-with"),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (400.0, 560.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let els = rt.elements();
    let by_key = |key: &str| {
        els.iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
    };
    let child_under = |root_key: &str, child_key: &str| {
        let root_path = &by_key(root_key).path;
        els.iter().find(|e| {
            e.key.as_deref() == Some(child_key)
                && e.path.starts_with(root_path)
                && e.path.as_bytes().get(root_path.len()) == Some(&b'/')
        })
    };

    // CheckboxMetrics gap + text_gap + line heights vs per-control overrides.
    let m_ctrl = child_under("cb-metrics", "control").unwrap();
    let m_content = child_under("cb-metrics", "content").unwrap();
    let m_lbl = child_under("cb-metrics", "label").unwrap();
    let m_desc = child_under("cb-metrics", "description").unwrap();
    assert!((m_content.rect[0] - (m_ctrl.rect[0] + m_ctrl.rect[2] + 6.0)).abs() < 0.5);
    assert!((m_desc.rect[1] - (m_lbl.rect[1] + m_lbl.rect[3] + 4.0)).abs() < 0.5);

    let o_ctrl = child_under("cb-override", "control").unwrap();
    let o_content = child_under("cb-override", "content").unwrap();
    let o_lbl = child_under("cb-override", "label").unwrap();
    let o_desc = child_under("cb-override", "description").unwrap();
    assert!((o_content.rect[0] - (o_ctrl.rect[0] + o_ctrl.rect[2] + 20.0)).abs() < 0.5);
    assert!((o_desc.rect[1] - (o_lbl.rect[1] + o_lbl.rect[3] + 8.0)).abs() < 0.5);
    assert!(o_lbl.rect[3] > m_lbl.rect[3]);

    // hide_description keeps aria-description while omitting visual description; hide both omits content.
    assert!(child_under("cb-hide-desc", "label").is_some());
    assert!(child_under("cb-hide-desc", "description").is_none());
    assert!(child_under("cb-hide-both", "content").is_none());
    assert!((by_key("cb-hide-both").rect[2] - 16.0).abs() < 0.5);

    // wrap & wrap_anywhere grow taller than one line inside narrow containers, and keep 44pt touch min_w.
    assert!(child_under("cb-wrap", "label").unwrap().rect[3] > 30.0);
    assert!(child_under("cb-wrap-any", "label").unwrap().rect[3] > 30.0);
    let touch_wrap = by_key("cb-touch-wrap");
    assert!(touch_wrap.rect[2] >= 44.0 && touch_wrap.rect[3] >= 44.0, "touch wrap keeps 44pt floor: {:?}", touch_wrap.rect);

    // Custom slots render while preserving a11y names.
    assert!(child_under("cb-content", "custom-slot").is_some());
    assert!(child_under("cb-label-with", "styled-lbl").is_some());

    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "cb-hide-desc").unwrap()["description"], "Screen reader only");
    assert_eq!(find_a11y(&tree, "cb-hide-both").unwrap()["name"], "Both hidden");
    assert_eq!(find_a11y(&tree, "cb-hide-both").unwrap()["description"], "Also hidden");
    assert_eq!(find_a11y(&tree, "cb-content").unwrap()["name"], "Rich content");
    assert_eq!(find_a11y(&tree, "cb-label-with").unwrap()["name"], "Custom label");
    assert!(states_of(find_a11y(&tree, "cb-aria-dis").unwrap()).contains(&"disabled"));

    // aria_disabled stays focusable and drops toggle handlers; hard disabled refuses focus.
    rt.update(|_, tx| tx.focus("cb-aria-dis", true));
    rt.frame(0.0);
    assert_eq!(rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key).as_deref(), Some("cb-aria-dis"));
    rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    let r = by_key("cb-aria-dis").rect;
    rt.pointer_down(r[0] + 4.0, r[1] + 4.0);
    rt.pointer_up(r[0] + 4.0, r[1] + 4.0);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.aria_hits, 0);

    rt.update(|_, tx| tx.focus("cb-hard-dis", true));
    rt.frame(0.0);
    assert_ne!(rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key).as_deref(), Some("cb-hard-dis"));
    assert_eq!(rt.state.hard_hits, 0);
}
