//! Tests for `El::test_id` and `App::test_id_attribute` across `ElementInfo`, `--tree` JSON,
//! `--html` static export, the web accessibility mirror (snapshot + incremental patches), and
//! focused text-input proxies.

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use rune_json::Value;

use crate::app::{DEFAULT_TEST_ID_ATTRIBUTE, normalize_test_id_attribute};
use crate::runtime::web_a11y::A11yMirror;
use crate::runtime::web_export::page;
use crate::runtime::web_runtime::Mirror;
use crate::tooling::tree_json;
use crate::{
    App, AppSpec, Cx, El, Env, InputMode, Key, KeyEvent, Mods, Runtime, TextEdit, TextStyle,
    col, el, row, text, text_input,
};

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
fn el_test_id_stays_cold_when_empty_and_clears_when_reset() {
    let plain = el();
    assert!(plain.cold.is_empty(), "plain el should not allocate ElCold");

    let empty = el().test_id("");
    assert!(empty.cold.is_empty(), "empty test_id should not allocate ElCold");

    let set = el().test_id("row-item");
    assert_eq!(
        set.cold.a11y.more.as_deref().and_then(|m| m.test_id.as_deref()),
        Some("row-item"),
    );

    let cleared = set.test_id("");
    assert_eq!(
        cleared.cold.a11y.more.as_deref().and_then(|m| m.test_id.as_deref()),
        None,
    );
}

#[test]
fn app_test_id_attribute_validates_normalizes_and_rejects_unsafe_names() {
    assert_eq!(DEFAULT_TEST_ID_ATTRIBUTE, "data-testid");
    for (input, want) in [
        ("data-testid", Some("data-testid")),
        ("data-qa", Some("data-qa")),
        ("data-test-id", Some("data-test-id")),
        ("data_e2e_1", Some("data_e2e_1")),
        ("data-TestId", Some("data-testid")),
        ("QA-ID", Some("qa-id")),
        ("test-id", Some("test-id")),
        ("one-testid", Some("one-testid")),
    ] {
        assert_eq!(
            normalize_test_id_attribute(input).as_deref(),
            want,
            "expected valid attribute for {input:?}",
        );
    }

    for invalid in [
        "",
        " ",
        " data-qa",
        "data-qa ",
        "data qa",
        "123-id",
        "-data-qa",
        "_data_qa",
        "data.qa",
        "data:qa",
        "data-qa=1",
        r#"data-qa"x"#,
        "data<qa>",
        "onclick",
        "ONLOAD",
        "onmouseover",
        "aria-label",
        "ARIA-HIDDEN",
        "data-rune-a11y",
        "data-rune-static",
        "id",
        "ID",
        "class",
        "style",
        "role",
        "href",
        "src",
        "tabindex",
        "type",
        "name",
        "value",
        "dir",
        "lang",
    ] {
        assert_eq!(
            normalize_test_id_attribute(invalid),
            None,
            "expected invalid/reserved attribute {invalid:?} to be rejected",
        );
    }

    let make = |attr: Option<&str>| {
        let spec = AppSpec::new("Test", (320.0, 200.0), || (), |_, _| el().test_id("root"));
        let mut app = App::new(spec);
        if let Some(a) = attr {
            app = app.test_id_attribute(a);
        }
        app.headless_runtime((320.0, 200.0), Env::default())
    };
    assert_eq!(make(None).core().test_id_attribute(), "data-testid");
    assert_eq!(make(Some("data-QA")).core().test_id_attribute(), "data-qa");
    assert_eq!(make(Some("onclick")).core().test_id_attribute(), "data-testid");
    assert_eq!(make(Some("bad attr!")).core().test_id_attribute(), "data-testid");

    let wake: crate::Waker = std::sync::Arc::new(|| {});
    let app = App::new(AppSpec::new("Web", (320.0, 200.0), || (), |_, _| el().test_id("root")))
        .test_id_attribute("data-e2e");
    let (rt, _, _, _, _) = crate::platform::web_math::start_web_runtime(
        app,
        (320.0, 200.0),
        Env::default(),
        wake.clone(),
        wake,
    );
    assert_eq!(rt.core().test_id_attribute(), "data-e2e");
}

#[test]
fn element_info_and_tree_json_report_test_id_and_allow_duplicates() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(320.0, 240.0)
            .test_id("list-pane")
            .child(row().key("r0").test_id("row").size(200.0, 24.0).child(text("Alpha").test_id("row-label")))
            .child(row().key("r1").test_id("row").size(200.0, 24.0).child(text("Beta").test_id("row-label")))
            .child(row().key("r2").size(200.0, 24.0).child(text("Untagged")))
    }

    let mut rt = Runtime::new((), view, (320.0, 240.0), Env::default());
    rt.frame(0.0);

    let els = rt.elements();
    let rows: Vec<_> = els.iter().filter(|e| e.test_id.as_deref() == Some("row")).collect();
    assert_eq!(rows.len(), 2, "duplicate test_id values must all be reported in ElementInfo");
    assert_eq!(rows[0].key.as_deref(), Some("r0"));
    assert_eq!(rows[1].key.as_deref(), Some("r1"));
    assert_eq!(els.iter().find(|e| e.key.as_deref() == Some("r2")).and_then(|e| e.test_id.as_deref()), None);

    let tree = tree_json(&rt, 0.0);
    let tree_els = tree["elements"].as_array().expect("tree elements array");
    let tree_rows: Vec<_> = tree_els
        .iter()
        .filter(|e| e.get("testId").and_then(|v| v.as_str()) == Some("row"))
        .collect();
    assert_eq!(tree_rows.len(), 2, "duplicate testId entries in --tree JSON");
    assert_eq!(tree_rows[0]["key"], "r0");
    assert_eq!(tree_rows[1]["key"], "r1");

    let untagged = tree_els
        .iter()
        .find(|e| e.get("key").and_then(|v| v.as_str()) == Some("r2"))
        .expect("untagged row in --tree JSON");
    assert!(untagged.get("testId").is_none(), "elements without test_id omit testId in --tree JSON");
}

#[test]
fn html_export_writes_default_and_custom_test_id_attribute_and_escapes_values() {
    fn make_html(attr: Option<&str>) -> String {
        let spec = AppSpec::new("Export", (400.0, 300.0), || (), |_, _| {
            col()
                .size(400.0, 300.0)
                .test_id("page-wrap")
                .child(text("Title").role("heading").level(1).test_id("hero-title"))
                .child(el().href("/docs").test_id("docs-link").size(100.0, 24.0).child(text("Docs")))
                .child(row().test_id("menu-row").size(120.0, 24.0).child(text("One")))
                .child(row().test_id("menu-row").size(120.0, 24.0).child(text("Two")))
                .child(el().test_id(r#"a"b&<c>"#).size(20.0, 20.0))
                .child(el().a11y_hidden().test_id("hidden-id").size(20.0, 20.0))
        });
        let mut app = App::new(spec);
        if let Some(a) = attr {
            app = app.test_id_attribute(a);
        }
        let mut rt = app.headless_runtime((400.0, 300.0), Env::default());
        rt.frame(0.0);
        let nodes = rt.core().export_nodes();
        page(&[(400.0, nodes)]).0
    }

    let default_html = make_html(None);
    assert!(default_html.contains(r#"data-testid="page-wrap""#), "html: {default_html}");
    assert!(default_html.contains(r#"data-testid="hero-title""#), "html: {default_html}");
    assert!(default_html.contains(r#"data-testid="docs-link""#), "html: {default_html}");
    assert_eq!(default_html.matches(r#"data-testid="menu-row""#).count(), 2, "duplicate test_id in --html");
    assert!(default_html.contains(r#"data-testid="a&quot;b&amp;&lt;c&gt;""#), "escaped value in --html: {default_html}");
    assert!(!default_html.contains("hidden-id"), "a11y_hidden omits test_id in --html: {default_html}");

    let custom_html = make_html(Some("data-qa"));
    assert!(custom_html.contains(r#"data-qa="page-wrap""#), "custom attr in --html: {custom_html}");
    assert!(!custom_html.contains("data-testid="), "custom attr replaces default in --html: {custom_html}");

    let fallback_html = make_html(Some("onclick"));
    assert!(fallback_html.contains(r#"data-testid="page-wrap""#), "invalid attr falls back to data-testid: {fallback_html}");
    assert!(!fallback_html.contains("onclick="), "unsafe attr must never be written: {fallback_html}");
}

#[test]
fn web_mirror_emits_test_id_on_mirrored_nodes_plain_div_containers_and_unmerged_text() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(480.0, 480.0)
            .gap(4.0)
            // Unmirrored container holding mirrored children (pane wrapper + repeated rows)
            .child(
                col()
                    .key("pane")
                    .test_id("pane-wrap")
                    .child(
                        row()
                            .key("row-a")
                            .test_id("list-row")
                            .size(200.0, 28.0)
                            .child(el().key("btn-a").role("button").label("Open A").test_id("open-btn").size(80.0, 24.0).on_press(|_: &mut ()| {})),
                    )
                    .child(
                        row()
                            .key("row-b")
                            .test_id("list-row")
                            .size(200.0, 28.0)
                            .child(el().key("btn-b").role("button").label("Open B").test_id("open-btn").size(80.0, 24.0).on_press(|_: &mut ()| {})),
                    ),
            )
            // Empty unmirrored leaf container (e.g., spinner)
            .child(el().key("spin").test_id("loading-spinner").size(24.0, 24.0))
            // Presentational wrapper carrying test_id stays a plain role-less div
            .child(
                row()
                    .key("pres")
                    .role("none")
                    .test_id("popover-body")
                    .child(el().key("pop-act").role("button").label("Confirm").size(80.0, 24.0).on_press(|_: &mut ()| {})),
            )
            // Semantics: nav, link, heading, icon-only button with test_id, progressbar
            .child(
                row()
                    .key("nav")
                    .role("navigation")
                    .test_id("top-nav")
                    .child(el().key("lnk").href("/about").test_id("about-link").size(60.0, 24.0).child(text("About"))),
            )
            .child(text("Heading").key("h2").role("heading").level(2).test_id("section-heading"))
            .child(el().key("icon-btn").role("button").test_id("close-icon").size(24.0, 24.0).on_press(|_: &mut ()| {}))
            .child(el().key("prog").role("progressbar").range_value(0.5, 0.0, 1.0).test_id("upload-progress").size(100.0, 8.0))
            // Sibling inline text: text with test_id must NOT merge with neighbors before or after
            .child(
                row()
                    .key("inline-row")
                    .size(300.0, 24.0)
                    .child(text("Hello").key("t-before"))
                    .child(text("World").key("t-tagged").test_id("world-word"))
                    .child(text("!").key("t-after")),
            )
            // Flowed word-by-word text: tagged flow word must NOT merge into neighboring flow words
            .child(
                row()
                    .key("flow-row")
                    .size(300.0, 24.0)
                    .child(text("one ").key("flow-0"))
                    .child(text("two ").key("flow-1").test_id("flow-tagged"))
                    .child(text("three").key("flow-2")),
            )
            // a11y_hidden stays pruned
            .child(el().key("hid").a11y_hidden().test_id("must-not-appear").size(40.0, 20.0))
    }

    let mut rt = Runtime::new((), view, (480.0, 480.0), Env::default());
    rt.frame(0.0);
    let items = items_json(&rt);

    // Unmirrored pane wrapper -> plain <div> with no ARIA role and no anchor id
    let pane_idx = items.iter().position(|v| v["p"].as_str().is_some_and(|p| p.ends_with("/pane"))).expect("pane mirror node");
    let pane = &items[pane_idx];
    assert_eq!(pane["k"], "group");
    assert_eq!(pane["g"], "div");
    assert!(pane.get("o").is_none(), "plain container test_id must emit no ARIA role: {pane:?}");
    assert!(pane.get("i").is_none(), "plain container test_id must not invent DOM id: {pane:?}");
    assert_eq!(pane["ti"], "pane-wrap");

    // Repeated rows share test_id="list-row" and are parented under pane
    let row_indices: Vec<usize> = items
        .iter()
        .enumerate()
        .filter_map(|(idx, v)| (v.get("ti").and_then(Value::as_str) == Some("list-row")).then_some(idx))
        .collect();
    assert_eq!(row_indices.len(), 2);
    for &idx in &row_indices {
        assert_eq!(items[idx]["k"], "group");
        assert_eq!(items[idx]["g"], "div");
        assert!(items[idx].get("o").is_none());
        assert_eq!(items[idx]["a"], pane_idx);
    }
    let btn_a = find_key(&items, "btn-a").expect("btn-a");
    assert_eq!(btn_a["k"], "button");
    assert_eq!(btn_a["ti"], "open-btn");
    assert_eq!(btn_a["a"], row_indices[0]);

    // Empty spinner leaf -> plain <div>
    let spin = find_key(&items, "spin").expect("spinner");
    assert_eq!(spin["k"], "group");
    assert_eq!(spin["g"], "div");
    assert!(spin.get("o").is_none());
    assert_eq!(spin["ti"], "loading-spinner");

    // Presentational wrapper -> plain role-less <div> holding its child button
    let pres_idx = items.iter().position(|v| v["p"].as_str().is_some_and(|p| p.ends_with("/pres"))).expect("pres");
    assert_eq!(items[pres_idx]["k"], "group");
    assert_eq!(items[pres_idx]["g"], "div");
    assert!(items[pres_idx].get("o").is_none());
    assert_eq!(items[pres_idx]["ti"], "popover-body");
    assert_eq!(find_key(&items, "pop-act").expect("pop-act")["a"], pres_idx);

    // Semantic elements carry ti on their real tags/roles
    let nav = find_key(&items, "nav").expect("nav");
    assert_eq!(nav["g"], "nav");
    assert_eq!(nav["ti"], "top-nav");
    let lnk = find_key(&items, "lnk").expect("lnk");
    assert_eq!(lnk["k"], "link");
    assert_eq!(lnk["ti"], "about-link");
    let h2 = find_key(&items, "h2").expect("h2");
    assert_eq!(h2["k"], "heading");
    assert_eq!(h2["ti"], "section-heading");
    let icon_btn = find_key(&items, "icon-btn").expect("icon-btn");
    assert_eq!(icon_btn["k"], "button");
    assert_eq!(icon_btn["ti"], "close-icon");
    let prog = find_key(&items, "prog").expect("prog");
    assert_eq!(prog["k"], "progressbar");
    assert_eq!(prog["ti"], "upload-progress");

    // Inline text around test_id stays separate (no merge before or after)
    assert_eq!(find_key(&items, "t-before").expect("t-before")["t"], "Hello");
    let t_tagged = find_key(&items, "t-tagged").expect("t-tagged");
    assert_eq!(t_tagged["t"], "World");
    assert_eq!(t_tagged["ti"], "world-word");
    assert_eq!(find_key(&items, "t-after").expect("t-after")["t"], "!");

    // Flow text around test_id stays separate
    let f0 = find_key(&items, "flow-0").expect("flow-0");
    let f1 = find_key(&items, "flow-1").expect("flow-1");
    let f2 = find_key(&items, "flow-2").expect("flow-2");
    assert_eq!(f1["ti"], "flow-tagged");
    assert_ne!(f0["p"], f1["p"]);
    assert_ne!(f1["p"], f2["p"]);

    // a11y_hidden pruned
    assert!(find_key(&items, "hid").is_none());
    assert!(!rt.a11y_json().contains("must-not-appear"));
}

#[test]
fn web_mirror_patch_updates_and_removes_test_id() {
    #[derive(Default)]
    struct State {
        tag: Option<&'static str>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut box_el = col().key("box").size(120.0, 40.0).child(text("Inside").key("in"));
        if let Some(t) = s.tag {
            box_el = box_el.test_id(t);
        }
        col().size(200.0, 100.0).child(box_el)
    }

    let mut rt = Runtime::new(State { tag: Some("first") }, view, (200.0, 100.0), Env::default());
    let mut mirror = A11yMirror::default();
    rt.frame(0.0);
    let p1: Value = rune_json::parse_owned(rt.core().web_a11y_patch(&mut mirror).expect("initial patch")).unwrap();
    let upserts = p1["u"].as_array().expect("upserts");
    assert!(upserts.iter().any(|u| u["p"].as_str().is_some_and(|p| p.ends_with("/box")) && u["ti"] == "first"));

    // Change test_id -> patch upserts the div with new ti
    rt.update(|s, _| s.tag = Some("second"));
    rt.frame(0.0);
    let p2: Value = rune_json::parse_owned(rt.core().web_a11y_patch(&mut mirror).expect("change patch")).unwrap();
    let upserts2 = p2["u"].as_array().expect("upserts2");
    assert!(upserts2.iter().any(|u| u["p"].as_str().is_some_and(|p| p.ends_with("/box")) && u["ti"] == "second"));

    // Clear test_id -> unmirrored wrapper div is removed cleanly
    rt.update(|s, _| s.tag = None);
    rt.frame(0.0);
    let p3: Value = rune_json::parse_owned(rt.core().web_a11y_patch(&mut mirror).expect("remove patch")).unwrap();
    let deleted = p3["d"].as_array().expect("deleted");
    assert!(deleted.iter().any(|k| k.as_str().is_some_and(|k| k.ends_with("/box"))));
}

#[test]
fn focused_textbox_moves_test_id_to_input_proxy_and_never_duplicates_on_canvas_focus_proxy() {
    struct State {
        email: TextEdit,
        password: TextEdit,
        palette: TextEdit,
        combo: TextEdit,
    }
    impl Default for State {
        fn default() -> Self {
            Self {
                email: TextEdit::new("a@b.c"),
                password: TextEdit::new("secret").secure(),
                palette: TextEdit::new(""),
                combo: TextEdit::new("Apple"),
            }
        }
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(400.0, 320.0)
            .gap(4.0)
            .child(
                text_input(&s.email, TextStyle::new(14.0, 400.0))
                    .single_line()
                    .input_mode(InputMode::Email)
                    .key("email")
                    .label("Email")
                    .test_id("email-input")
                    .size(200.0, 28.0)
                    .on_edit(|s: &mut State| &mut s.email),
            )
            .child(
                text_input(&s.password, TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("pw")
                    .label("Password")
                    .test_id("password-input")
                    .size(200.0, 28.0)
                    .on_edit(|s: &mut State| &mut s.password),
            )
            .child(
                text_input(&s.palette, TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("pal")
                    .label("Command")
                    .active_descendant("opt-1")
                    .test_id("palette-input")
                    .size(200.0, 28.0)
                    .on_edit(|s: &mut State| &mut s.palette),
            )
            .child(
                col()
                    .role("listbox")
                    .child(el().key("opt-1").role("option").label("Run").test_id("palette-opt").size(160.0, 24.0)),
            )
            .child(
                text_input(&s.combo, TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("combo")
                    .role("combobox")
                    .label("Fruit")
                    .test_id("fruit-combo")
                    .size(200.0, 28.0)
                    .on_edit(|s: &mut State| &mut s.combo),
            )
            .child(
                el().key("save")
                    .role("button")
                    .label("Save")
                    .focusable(true)
                    .test_id("save-btn")
                    .size(80.0, 28.0)
                    .on_press(|_: &mut State| {}),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (400.0, 320.0), Env::default());
    rt.set_full_keyboard_access(true);
    let mut a11y_mirror = A11yMirror::default();
    let mut edit_mirror = Mirror::default();
    rt.frame(0.0);

    // 1. Unfocused: all inputs appear in a11y_json with ti; web_context has no test_id.
    let items = items_json(&rt);
    assert_eq!(find_key(&items, "email").expect("unfocused email")["ti"], "email-input");
    assert_eq!(find_key(&items, "pw").expect("unfocused pw")["ti"], "password-input");
    assert_eq!(find_key(&items, "combo").expect("combo")["ti"], "fruit-combo");
    assert_eq!(find_key(&items, "save").expect("save")["ti"], "save-btn");
    rt.core().web_context(&mut edit_mirror);
    assert_eq!(edit_mirror.test_id, "");

    // 2. Focus email input: omitted from mirror, present on focusA11y JSON ("ti") and Mirror.
    rt.update(|_, tx| tx.focus("email", false));
    rt.frame(0.0);
    let items = items_json(&rt);
    assert!(find_key(&items, "email").is_none(), "focused email must be omitted from mirror");
    let focus: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut a11y_mirror).expect("email focus")).unwrap();
    assert_eq!(focus["o"], "textbox");
    assert_eq!(focus["ti"], "email-input");
    rt.core().web_context(&mut edit_mirror);
    assert_eq!(edit_mirror.test_id, "email-input");

    // 3. Focus password input: omitted from mirror, present on focusA11y JSON with sec:true + ti.
    rt.update(|_, tx| tx.focus("pw", false));
    rt.frame(0.0);
    let items = items_json(&rt);
    assert!(find_key(&items, "pw").is_none(), "focused password must be omitted from mirror");
    assert_eq!(find_key(&items, "email").expect("unfocused email back")["ti"], "email-input");
    let focus: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut a11y_mirror).expect("pw focus")).unwrap();
    assert_eq!(focus["o"], "textbox");
    assert_eq!(focus["sec"], true);
    assert_eq!(focus["ti"], "password-input");
    rt.core().web_context(&mut edit_mirror);
    assert_eq!(edit_mirror.test_id, "password-input");

    // 4. Focus palette input with active_descendant: omitted from mirror, host test_id sent as
    //    "fti" for activeText while the canvas focus proxy option gets NO "ti" (option stays mirrored).
    rt.update(|_, tx| tx.focus("pal", false));
    rt.frame(0.0);
    let items = items_json(&rt);
    assert!(find_key(&items, "pal").is_none(), "focused palette input omitted from mirror");
    assert_eq!(find_key(&items, "opt-1").expect("opt-1 stays mirrored")["ti"], "palette-opt");
    let focus: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut a11y_mirror).expect("pal focus")).unwrap();
    assert_eq!(focus["o"], "option");
    assert_eq!(focus["fti"], "palette-input");
    assert!(focus.get("ti").is_none(), "active-descendant canvas focus proxy must not duplicate option ti");

    // 5. Focus editable combobox: stays mirrored in a11y_json, so focusA11y and Mirror omit ti/fti.
    rt.update(|_, tx| tx.focus("combo", false));
    rt.frame(0.0);
    let items = items_json(&rt);
    assert_eq!(find_key(&items, "combo").expect("combo stays mirrored")["ti"], "fruit-combo");
    let focus: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut a11y_mirror).expect("combo focus")).unwrap();
    assert_eq!(focus["o"], "combobox");
    assert!(focus.get("ti").is_none(), "mirrored combobox must not duplicate ti on focus proxy");
    assert!(focus.get("fti").is_none());
    rt.core().web_context(&mut edit_mirror);
    assert_eq!(edit_mirror.test_id, "", "mirrored combobox must not duplicate test_id on hidden input");

    // 6. Focus button: stays mirrored in a11y_json, canvas focus proxy omits ti.
    rt.update(|_, tx| tx.focus("save", false));
    rt.frame(0.0);
    let focus: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut a11y_mirror).expect("save focus")).unwrap();
    assert_eq!(focus["o"], "button");
    assert!(focus.get("ti").is_none(), "focused button must not duplicate ti on canvas focus proxy");

    // 7. Blur clears focusA11y and Mirror.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.update(|_, tx| tx.blur());
    rt.frame(0.0);
    assert_eq!(rt.core().web_a11y_focus(&mut a11y_mirror), Some(""));
    rt.core().web_context(&mut edit_mirror);
    assert_eq!(edit_mirror.test_id, "");
}
