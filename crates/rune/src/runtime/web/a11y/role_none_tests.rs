//! Regression and parity tests for WAI-ARIA `role("none")` / `role("presentation")` in the web
//! accessibility mirror: presentational wrappers suppress only their own role/node while keeping
//! accessible descendants exposed, matching native AccessKit (`a11y/tree.rs`), whereas
//! `a11y_hidden`, `inert`, `secure`, zero opacity, and `list-marker` continue to prune.

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use rune_json::{Value, json};

use crate::runtime::web_a11y::A11yMirror;
use crate::{Cx, Direction, El, Env, LiveRegion, Runtime, TextEdit, TextStyle, col, el, row, text, text_input};

fn items_json<S: 'static>(rt: &Runtime<S>) -> Vec<Value> {
    rune_json::parse_owned(&rt.a11y_json()).expect("valid a11y_json").into_array().expect("a11y_json array")
}

fn find_key<'a>(items: &'a [Value], key: &str) -> Option<&'a Value> {
    let suffix = format!("/{key}");
    items
        .iter()
        .find(|v| v["p"].as_str().is_some_and(|p| p.ends_with(&suffix)))
}

#[test]
fn a11y_hidden_inert_secure_opacity_scrim_and_list_marker_still_prune() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .w_full()
            .gap(4.0)
            .child(
                col()
                    .key("hid")
                    .a11y_hidden()
                    .child(row().key("hid-btn").role("button").label("Hidden Btn").size(80.0, 24.0).on_press(|_: &mut ()| {}))
                    .child(text("Hidden Txt").key("hid-txt")),
            )
            .child(
                col()
                    .key("inrt")
                    .inert()
                    .child(row().key("inrt-btn").role("button").label("Inert Btn").size(80.0, 24.0).on_press(|_: &mut ()| {}))
                    .child(text("Inert Txt").key("inrt-txt")),
            )
            .child(
                col()
                    .key("sec")
                    .secure()
                    .child(text("Top Secret").key("sec-txt")),
            )
            .child(
                col()
                    .key("zero")
                    .opacity(0.0)
                    .child(row().key("zero-btn").role("button").label("Zero Btn").size(80.0, 24.0).on_press(|_: &mut ()| {})),
            )
            .child(
                col()
                    .key("olist")
                    .role("list")
                    .list_start(1)
                    .child(
                        row()
                            .key("li1")
                            .role("listitem")
                            .child(text("1.").key("marker").role("list-marker"))
                            .child(text("Visible item").key("vis-item")),
                    ),
            )
            // Scrim pattern: non-focusable role("none") with on_press must not mirror as a button.
            .child(
                el().key("scrim")
                    .role("none")
                    .size(400.0, 400.0)
                    .on_press(|_: &mut ()| {}),
            )
            // Non-focusable role("none") with role_description must stay omitted.
            .child(
                el().key("none-rd")
                    .role("none")
                    .role_description("ignored")
                    .size(40.0, 20.0),
            )
    }

    let mut rt = Runtime::new((), view, (480.0, 600.0), Env::default());
    rt.frame(0.0);
    let raw = rt.a11y_json();
    let items: Vec<Value> = rune_json::parse_owned(&raw).expect("valid a11y_json").into_array().expect("a11y_json array");

    for forbidden in ["hid", "hid-btn", "hid-txt", "inrt", "inrt-btn", "inrt-txt", "sec", "sec-txt", "zero", "zero-btn", "marker", "scrim", "none-rd"] {
        assert!(find_key(&items, forbidden).is_none(), "expected {forbidden} to be pruned from mirror: {items:?}");
    }
    for leaked in ["Hidden Btn", "Hidden Txt", "Inert Btn", "Inert Txt", "Top Secret", "Zero Btn", "ignored"] {
        assert!(!raw.contains(leaked), "pruned text {leaked:?} leaked into mirror: {raw}");
    }
    assert!(items.iter().all(|v| v.get("t").and_then(Value::as_str) != Some("1.")), "list-marker text must stay omitted");
    assert_eq!(find_key(&items, "vis-item").expect("visible list item")["t"], "Visible item");
}

#[test]
fn role_none_and_presentation_expose_descendants_without_wrapper_matching_accesskit() {
    struct State {
        edit: TextEdit,
        clicks: Vec<&'static str>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w_full()
            .gap(4.0)
            .child(
                col()
                    .key("wrap-none")
                    .role("none")
                    .label("Ignored wrapper")
                    .role_description("ignored")
                    .gap(4.0)
                    .child(text("Section title").key("h").role("heading").level(2))
                    .child(text("Body copy").key("body"))
                    .child(
                        row()
                            .key("btn")
                            .role("button")
                            .label("Save")
                            .size(80.0, 28.0)
                            .on_press(|s: &mut State| s.clicks.push("btn")),
                    )
                    .child(
                        row()
                            .key("lnk")
                            .href("https://example.com/docs")
                            .size(80.0, 24.0)
                            .child(text("Docs")),
                    )
                    .child(
                        text_input(&s.edit, TextStyle::new(14.0, 400.0))
                            .single_line()
                            .key("inp")
                            .label("Email")
                            .size(180.0, 28.0)
                            .on_edit(|s: &mut State| &mut s.edit),
                    ),
            )
            .child(
                row()
                    .key("wrap-pres")
                    .role("presentation")
                    .child(
                        col()
                            .key("wrap-nested")
                            .role("none")
                            .child(
                                row()
                                    .key("nested-btn")
                                    .role("button")
                                    .label("Nested")
                                    .size(80.0, 28.0)
                                    .on_press(|s: &mut State| s.clicks.push("nested")),
                            )
                            .child(text("Deep text").key("deep")),
                    ),
            )
            // Pressable non-focusable role("none") container suppresses itself while exposing children.
            .child(
                col()
                    .key("scrim-wrap")
                    .role("none")
                    .label("Backdrop")
                    .size(200.0, 40.0)
                    .on_press(|s: &mut State| s.clicks.push("scrim"))
                    .child(
                        row()
                            .key("card-btn")
                            .role("button")
                            .label("Inside backdrop")
                            .size(120.0, 28.0)
                            .on_press(|s: &mut State| s.clicks.push("card")),
                    ),
            )
    }

    let mut rt = Runtime::new(
        State { edit: TextEdit::new("a@b.c"), clicks: Vec::new() },
        view,
        (480.0, 600.0),
        Env::default(),
    );
    rt.frame(0.0);

    let raw = rt.a11y_json();
    let items: Vec<Value> = rune_json::parse_owned(&raw).expect("valid a11y_json").into_array().expect("a11y_json array");
    let tree = rt.accessibility_tree();

    // None of the presentational wrappers appear in either web mirror or native AccessKit.
    for omitted in ["wrap-none", "wrap-pres", "wrap-nested", "scrim-wrap"] {
        assert!(find_key(&items, omitted).is_none(), "presentational wrapper {omitted} must not emit mirror node: {items:?}");
        assert!(
            tree.nodes.iter().all(|(_, n)| n.author_id() != Some(omitted)),
            "native AccessKit also omits presentational wrapper {omitted}",
        );
    }
    for leaked in ["Ignored wrapper", "Backdrop", "ignored"] {
        assert!(!raw.contains(leaked), "presentational wrapper text {leaked:?} must not leak: {raw}");
    }

    // All accessible descendants appear in both web mirror and native AccessKit.
    let h = find_key(&items, "h").expect("heading inside role(none)");
    assert_eq!((h["k"].as_str(), h["l"].as_u64(), h["t"].as_str(), h.get("a")), (Some("heading"), Some(2), Some("Section title"), None));

    let body = find_key(&items, "body").expect("text inside role(none)");
    assert_eq!((body["k"].as_str(), body["t"].as_str(), body.get("a")), (Some("text"), Some("Body copy"), None));

    let btn = find_key(&items, "btn").expect("button inside role(none)");
    assert_eq!((btn["k"].as_str(), btn["t"].as_str(), btn.get("a")), (Some("button"), Some("Save"), None));

    let lnk = find_key(&items, "lnk").expect("link inside role(none)");
    assert_eq!((lnk["k"].as_str(), lnk["t"].as_str(), lnk["h"].as_str(), lnk.get("a")), (Some("link"), Some("Docs"), Some("https://example.com/docs"), None));

    let inp = find_key(&items, "inp").expect("input inside role(none)");
    assert_eq!((inp["k"].as_str(), inp["o"].as_str(), inp["t"].as_str(), inp["v"].as_str()), (Some("textbox"), Some("textbox"), Some("Email"), Some("a@b.c")));

    let nested_btn = find_key(&items, "nested-btn").expect("button inside nested presentation/none");
    assert_eq!((nested_btn["k"].as_str(), nested_btn["t"].as_str()), (Some("button"), Some("Nested")));

    let deep = find_key(&items, "deep").expect("text inside nested presentation/none");
    assert_eq!((deep["k"].as_str(), deep["t"].as_str()), (Some("text"), Some("Deep text")));

    let card_btn = find_key(&items, "card-btn").expect("button inside pressable role(none)");
    assert_eq!((card_btn["k"].as_str(), card_btn["t"].as_str()), (Some("button"), Some("Inside backdrop")));

    for key in ["h", "body", "btn", "lnk", "inp", "nested-btn", "deep", "card-btn"] {
        assert!(
            tree.nodes.iter().any(|(_, n)| n.author_id() == Some(key)),
            "parity: native AccessKit also exposes {key}",
        );
    }

    // Assistive activation works on buttons discovered inside role("none") / role("presentation").
    for key in ["btn", "nested-btn", "card-btn"] {
        let path = find_key(&items, key).unwrap()["p"].as_str().unwrap().to_owned();
        assert!(rt.web_a11y_action(&json!({ "kind": "a11y_press", "path": path })));
    }
    rt.frame(0.0);
    assert_eq!(rt.state.clicks, vec!["btn", "nested", "card"]);
}

#[test]
fn role_none_preserves_enclosing_container_parent_and_nested_control_siblings() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .w_full()
            .gap(4.0)
            .child(
                col().key("list").role("list").child(
                    row().key("none-mid").role("none").child(
                        row()
                            .key("li")
                            .role("listitem")
                            .child(text("First").key("item-txt")),
                    ),
                ),
            )
            // Closable tab whose inner layout wrapper has role("none"): the tab's text must not
            // duplicate, while the nested close button still mirrors as a sibling button.
            .child(
                row().key("tabs").role("tablist").child(
                    row()
                        .key("tab-a")
                        .role("tab")
                        .label("Tab A")
                        .size(140.0, 28.0)
                        .on_press(|_: &mut ()| {})
                        .child(
                            row()
                                .key("tab-wrap")
                                .role("none")
                                .child(text("Tab A").key("tab-txt"))
                                .child(
                                    row()
                                        .key("close-a")
                                        .role("button")
                                        .label("Close Tab A")
                                        .size(20.0, 20.0)
                                        .on_press(|_: &mut ()| {}),
                                ),
                        ),
                ),
            )
    }

    let mut rt = Runtime::new((), view, (480.0, 320.0), Env::default());
    rt.frame(0.0);
    let items = items_json(&rt);

    let list_idx = items.iter().position(|v| v["p"].as_str().is_some_and(|p| p.ends_with("/list"))).expect("list");
    let li_idx = items.iter().position(|v| v["p"].as_str().is_some_and(|p| p.ends_with("/li"))).expect("li");
    let tabs_idx = items.iter().position(|v| v["p"].as_str().is_some_and(|p| p.ends_with("/tabs"))).expect("tabs");

    assert!(find_key(&items, "none-mid").is_none());
    assert_eq!(items[li_idx]["a"], json!(list_idx), "listitem attaches directly to enclosing list");
    assert_eq!(find_key(&items, "item-txt").expect("item-txt")["a"], json!(li_idx));

    assert!(find_key(&items, "tab-wrap").is_none());
    assert!(find_key(&items, "tab-txt").is_none(), "non-interactive text inside tab must not duplicate");
    let tab_a = find_key(&items, "tab-a").expect("tab-a");
    let close_a = find_key(&items, "close-a").expect("close-a inside role(none) in tab");
    assert_eq!(tab_a["a"], json!(tabs_idx));
    assert_eq!(close_a.get("a"), items[tabs_idx].get("a"), "close button siblings the tablist");
    assert_eq!(close_a["t"], "Close Tab A");
}

#[test]
fn role_none_conflict_resolution_keeps_inputs_focusable_custom_actions_and_live_regions() {
    struct State {
        edit: TextEdit,
        pinned: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w_full()
            .gap(4.0)
            // 1. Editable input overrides role("none"), matching native AccessKit Role::TextInput.
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("none-inp")
                    .role("none")
                    .label("Search")
                    .size(180.0, 28.0)
                    .on_edit(|s: &mut State| &mut s.edit),
            )
            // 2. Focusable role("none") stays exposed as a group and still walks its descendants.
            .child(
                col()
                    .key("focus-none")
                    .role("none")
                    .focusable(true)
                    .label("Focusable card")
                    .size(200.0, 44.0)
                    .child(
                        row()
                            .key("focus-child")
                            .role("button")
                            .label("Open")
                            .size(60.0, 24.0)
                            .on_press(|_: &mut State| {}),
                    ),
            )
            // 3. Custom a11y action overrides role("presentation") and still walks descendants.
            .child(
                col()
                    .key("custom-pres")
                    .role("presentation")
                    .label("Action row")
                    .size(200.0, 44.0)
                    .a11y_action("pin", "Pin item", |s: &mut State, _| s.pinned = true)
                    .child(text("Row title").key("row-txt")),
            )
            // 4. Active live region on role("none") container and leaf text stays exposed.
            .child(
                col()
                    .key("live-box")
                    .role("none")
                    .live_region(LiveRegion::Polite)
                    .size(200.0, 28.0)
                    .child(text("Saved").key("live-child")),
            )
            .child(
                text("Urgent notice")
                    .key("live-leaf")
                    .role("none")
                    .live_region(LiveRegion::Assertive),
            )
            // 5. Non-focusable, non-live leaf text with explicit role("none") is omitted (matches AccessKit).
            .child(text("Decorative").key("leaf-none").role("none"))
    }

    let mut rt = Runtime::new(
        State { edit: TextEdit::new("query"), pinned: false },
        view,
        (480.0, 600.0),
        Env::default(),
    );
    rt.frame(0.0);

    let items = items_json(&rt);
    let tree = rt.accessibility_tree();

    // 1. Input overrides role("none").
    let inp = find_key(&items, "none-inp").expect("input with role(none)");
    assert_eq!((inp["k"].as_str(), inp["o"].as_str(), inp["t"].as_str(), inp["v"].as_str()), (Some("textbox"), Some("textbox"), Some("Search"), Some("query")));
    assert_eq!(
        tree.nodes.iter().find(|(_, n)| n.author_id() == Some("none-inp")).map(|(_, n)| n.role()),
        Some(rune_a11y::Role::TextInput),
    );

    // 2. Focusable role("none") kept as group + child button exposed under it + focus proxy reports group.
    let focus_idx = items.iter().position(|v| v["p"].as_str().is_some_and(|p| p.ends_with("/focus-none"))).expect("focus-none");
    assert_eq!((items[focus_idx]["k"].as_str(), items[focus_idx]["o"].as_str(), items[focus_idx]["t"].as_str()), (Some("group"), Some("group"), Some("Focusable card")));
    let focus_child = find_key(&items, "focus-child").expect("button inside focusable role(none)");
    assert_eq!(focus_child["a"], json!(focus_idx));
    assert_eq!(
        tree.nodes.iter().find(|(_, n)| n.author_id() == Some("focus-none")).map(|(_, n)| n.role()),
        Some(rune_a11y::Role::Group),
    );

    let mut mirror = A11yMirror::default();
    rt.update(|_, tx| tx.focus("focus-none", true));
    rt.frame(0.0);
    let focus_proxy: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("focus proxy")).unwrap();
    assert_eq!(focus_proxy["o"], "group");
    assert_eq!(focus_proxy["t"], "Focusable card");

    // 3. Custom action overrides role("presentation") + dispatches + walks child text.
    let custom_idx = items.iter().position(|v| v["p"].as_str().is_some_and(|p| p.ends_with("/custom-pres")) && v.get("ca").is_none()).expect("custom-pres");
    assert_eq!((items[custom_idx]["k"].as_str(), items[custom_idx]["o"].as_str()), (Some("group"), Some("group")));
    let pin_btn = items.iter().find(|v| v.get("ca").and_then(Value::as_str) == Some("pin")).expect("custom action button");
    assert_eq!(pin_btn["a"], json!(custom_idx));
    assert_eq!(find_key(&items, "row-txt").expect("row-txt")["a"], json!(custom_idx));
    assert!(rt.web_a11y_action(&json!({ "kind": "a11y_custom", "path": &pin_btn["p"], "id": "pin" })));
    rt.frame(0.0);
    assert!(rt.state.pinned);

    // 4. Active live regions stay exposed without a bogus group role.
    let live_idx = items.iter().position(|v| v["p"].as_str().is_some_and(|p| p.ends_with("/live-box"))).expect("live-box");
    assert_eq!((items[live_idx]["lv"].as_str(), items[live_idx].get("o")), (Some("polite"), None));
    assert_eq!(find_key(&items, "live-child").expect("live-child")["a"], json!(live_idx));
    let live_leaf = find_key(&items, "live-leaf").expect("live-leaf");
    assert_eq!((live_leaf["k"].as_str(), live_leaf["lv"].as_str(), live_leaf["t"].as_str(), live_leaf.get("o")), (Some("text"), Some("assertive"), Some("Urgent notice"), None));

    // 5. Plain leaf text with role("none") is omitted in both web mirror and AccessKit.
    assert!(find_key(&items, "leaf-none").is_none());
    assert!(tree.nodes.iter().all(|(_, n)| n.author_id() != Some("leaf-none")));
}

#[test]
fn role_none_preserves_rtl_flow_modal_descendants_and_incremental_patches() {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode { Region, NoneRole, Hidden }
    struct State { mode: Mode, modal_open: bool }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut wrap = col()
            .key("wrap")
            .size(200.0, 40.0)
            .child(
                row()
                    .key("inner-btn")
                    .role("button")
                    .label("Apply")
                    .size(80.0, 28.0)
                    .on_press(|_: &mut State| {}),
            );
        wrap = match s.mode {
            Mode::Region => wrap.role("region").label("Panel"),
            Mode::NoneRole => wrap.role("none").label("Panel"),
            Mode::Hidden => wrap.a11y_hidden(),
        };

        let mut root = col()
            .w_full()
            .gap(4.0)
            .child(wrap)
            .child(
                col()
                    .key("rtl-none")
                    .role("none")
                    .dir(Direction::Rtl)
                    .child(text("مرحبا").key("ar")),
            );
        if s.modal_open {
            root = root.child(
                col()
                    .key("dlg")
                    .role("dialog")
                    .label("Confirm")
                    .modal(true, |s: &mut State| s.modal_open = false)
                    .child(
                        col()
                            .key("dlg-none")
                            .role("none")
                            .child(
                                row()
                                    .key("dlg-close")
                                    .role("button")
                                    .label("Close")
                                    .size(80.0, 28.0)
                                    .on_press(|s: &mut State| s.modal_open = false),
                            ),
                    ),
            );
        }
        root
    }

    let mut rt = Runtime::new(State { mode: Mode::Region, modal_open: false }, view, (480.0, 400.0), Env::default());
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();

    // 1. RTL flow through omitted role("none") sets dir="rtl" on the descendant text.
    let initial = items_json(&rt);
    assert!(find_key(&initial, "rtl-none").is_none());
    assert_eq!(find_key(&initial, "ar").expect("ar")["dir"], "rtl");
    let _ = rt.core().web_a11y_patch(&mut mirror).expect("initial patch");

    // 2. Switching role("region") -> role("none") deletes the wrapper and reparents inner-btn to root.
    rt.update(|s, _| s.mode = Mode::NoneRole);
    rt.frame(0.0);
    let patch_none = rt.core().web_a11y_patch(&mut mirror).expect("region -> none patch");
    assert!(patch_none.contains("/wrap"), "patch deletes removed region wrapper: {patch_none}");
    let after_none = items_json(&rt);
    assert!(find_key(&after_none, "wrap").is_none());
    let inner = find_key(&after_none, "inner-btn").expect("inner-btn survives role(none)");
    assert!(inner.get("a").is_none(), "inner-btn reparented to root: {inner}");

    // 3. Switching role("none") -> a11y_hidden prunes inner-btn.
    rt.update(|s, _| s.mode = Mode::Hidden);
    rt.frame(0.0);
    let _ = rt.core().web_a11y_patch(&mut mirror).expect("none -> hidden patch");
    assert!(find_key(&items_json(&rt), "inner-btn").is_none());

    // 4. Open modal wrapping its close button in role("none"): close button stays exposed while background hides.
    rt.update(|s, _| { s.mode = Mode::NoneRole; s.modal_open = true; });
    rt.frame(0.0);
    let modal_items = items_json(&rt);
    assert!(find_key(&modal_items, "dlg-none").is_none());
    assert!(find_key(&modal_items, "dlg-close").is_some(), "modal button inside role(none) stays exposed");
    assert!(find_key(&modal_items, "inner-btn").is_none(), "background hidden behind modal");
}
