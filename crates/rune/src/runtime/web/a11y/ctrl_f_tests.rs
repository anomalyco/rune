#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use rune_json::{Value, json};

use super::*;
use crate::{Color, Cx, El, Env, Runtime, TextCase, TextEdit, TextStyle, col, el, row, text, text_input};

fn find_item<'a>(items: &'a [A11yItem], suffix: &str) -> &'a A11yItem {
    items.iter().find(|it| it.path.ends_with(suffix)).unwrap_or_else(|| panic!("missing {suffix}"))
}

fn find_json<'a>(items: &'a [Value], suffix: &str) -> &'a Value {
    items
        .iter()
        .find(|v| v["p"].as_str().is_some_and(|p| p.ends_with(suffix)))
        .unwrap_or_else(|| panic!("missing json {suffix}"))
}

#[test]
fn control_text_runs_align_icons_a11y_hidden_values_and_exclude_secure_text() {
    struct Form {
        query: TextEdit,
        pw: TextEdit,
    }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let ph = Color::srgba_u8(128, 128, 128, 255);
        col().w_full().padding(8.0).gap(6.0)
            // Icon + visible text: positioned run shifted past icon, label_only stays false.
            .child(
                row().key("tab-projects").role("tab").padding(6.0).gap(8.0).on_press(|_: &mut Form| {})
                    .child(el().size(16.0, 16.0))
                    .child(text("Projects").font(TextStyle::new(13.0, 500.0))),
            )
            // Combobox with .a11y_hidden() visual trigger value differing from accessible label.
            .child(
                row().key("select-proj").role("combobox").label("New sessions start in")
                    .a11y_value("Current project").padding(8.0).focusable(true).size(200.0, 28.0)
                    .child(text("Current project").font(TextStyle::new(13.0, 400.0)).a11y_hidden()),
            )
            // Icon-only button: zero visible text => label_only = true, empty runs.
            .child(
                row().key("icon-close").role("button").label("Close").size(24.0, 24.0)
                    .on_press(|_: &mut Form| {})
                    .child(el().size(12.0, 12.0)),
            )
            // Button containing secure descendant text: secret never emitted into runs.
            .child(
                row().key("secret-btn").role("button").label("Reveal").size(140.0, 24.0)
                    .on_press(|_: &mut Form| {})
                    .child(text("top-secret-token").secure()),
            )
            // Unfocused single-line textbox gets font + positioned inner text run.
            .child(
                text_input(&s.query, TextStyle::new(14.0, 400.0)).key("search").single_line()
                    .label("Search").placeholder("Find", ph).padding(8.0).size(220.0, 32.0)
                    .on_edit(|s: &mut Form| &mut s.query),
            )
            // Secure textbox never emits value or runs.
            .child(
                text_input(&s.pw, TextStyle::new(14.0, 400.0)).key("pw").single_line()
                    .label("Password").placeholder("Secret", ph).size(220.0, 32.0)
                    .on_edit(|s: &mut Form| &mut s.pw),
            )
    }

    let state = Form { query: TextEdit::new("hello"), pw: TextEdit::new("hunter2").secure() };
    let mut rt = Runtime::new(state, view, (420.0, 400.0), Env::new(false, 1.0));
    rt.frame(0.0);

    let raw_json = rt.a11y_json();
    assert!(!raw_json.contains("top-secret-token"), "secure child leaked into mirror: {raw_json}");
    assert!(!raw_json.contains("hunter2"), "password leaked into mirror: {raw_json}");

    let items = rt.web_a11y_items();
    let json_items: Vec<Value> = rune_json::parse_owned(&raw_json).unwrap().into_array().unwrap();

    let tab = find_item(&items, "tab-projects");
    assert_eq!(tab.text, "Projects");
    assert!(!tab.label_only);
    assert_eq!(tab.font_size, 13.0);
    assert!(tab.font.is_some());
    assert_eq!(tab.runs.len(), 1);
    assert_eq!(tab.runs[0].text, "Projects");
    let tr = tab.runs[0].rect.expect("positioned tab run");
    assert!(tr[0] >= 29.0, "expected run shifted past 6px padding + 16px icon + 8px gap, got {tr:?}");
    assert_eq!(find_json(&json_items, "tab-projects").get("lo"), None);

    let sel = find_item(&items, "select-proj");
    assert_eq!(sel.text, "New sessions start in");
    assert!(sel.label_only);
    assert_eq!(sel.runs.len(), 1);
    assert_eq!(sel.runs[0].text, "Current project");
    let sr = sel.runs[0].rect.expect("positioned combobox run");
    assert!(sr[0] >= 7.5, "expected run inset by 8px padding, got {sr:?}");
    assert_eq!(find_json(&json_items, "select-proj")["lo"], json!(true));

    let close = find_item(&items, "icon-close");
    assert_eq!(close.text, "Close");
    assert!(close.label_only);
    assert!(close.runs.is_empty());

    let secret_btn = find_item(&items, "secret-btn");
    assert!(secret_btn.runs.is_empty());
    assert!(secret_btn.label_only);

    let search = find_item(&items, "search");
    assert_eq!(search.font_size, 14.0);
    assert_eq!(search.runs.len(), 1);
    assert_eq!(search.runs[0].text, "hello");
    assert!(search.runs[0].rect.expect("textbox run rect")[0] >= 7.5);

    let pw = find_item(&items, "pw");
    assert!(pw.runs.is_empty());
}

#[test]
fn shaped_text_metrics_emits_single_line_width_and_preserves_font_array_shape() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().padding(8.0).gap(8.0)
            .child(text("Single line heading").key("single").font(TextStyle::new(14.0, 400.0)))
            .child(
                text("Upper label").key("upper").font(TextStyle::new(12.0, 500.0))
                    .text_case(TextCase::Uppercase),
            )
            .child(
                text("One two three four five six seven eight nine ten eleven twelve")
                    .key("wrapped")
                    .font(TextStyle::new(14.0, 400.0))
                    .wrap()
                    .w(110.0),
            )
    }

    let mut rt = Runtime::new((), view, (420.0, 320.0), Env::new(false, 1.0));
    rt.frame(0.0);

    let items = rt.web_a11y_items();
    let json_items: Vec<Value> = rune_json::parse_owned(&rt.a11y_json()).unwrap().into_array().unwrap();

    let single = find_item(&items, "single");
    assert_eq!(single.text, "Single line heading");
    assert!(single.runs.is_empty(), "single-line plain text stays in item.text");
    assert!(single.shaped_width.is_some_and(|w| w > 20.0), "expected positive shaped_width, got {:?}", single.shaped_width);
    let jsingle = find_json(&json_items, "single");
    assert_eq!(jsingle["f"].as_array().unwrap().len(), 6);
    assert!(jsingle["tw"].as_f64().is_some_and(|w| w > 20.0));

    let jupper = find_json(&json_items, "upper");
    assert_eq!(jupper["f"].as_array().unwrap().len(), 7);
    assert_eq!(jupper["f"][6], json!("uppercase"));

    let wrapped = find_item(&items, "wrapped");
    assert!(!wrapped.runs.is_empty(), "expected multi-line wrapped text to emit inline line runs");
    let joined: String = wrapped.runs.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(joined, "One two three four five six seven eight nine ten eleven twelve");
    assert!(wrapped.runs.iter().all(|r| r.rect.is_none()), "wrapped line runs stay inline");
    assert!(wrapped.runs.iter().any(|r| r.shaped_width.is_some()));
    assert!(wrapped.runs.iter().any(|r| r.soft_wrap_slack.is_some()));
}
