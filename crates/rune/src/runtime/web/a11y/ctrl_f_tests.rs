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

#[test]
fn wrapped_hanging_ws_sibling_control_labels_and_textbox_clip_box() {
    struct State {
        query: TextEdit,
        plain: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let ph = Color::srgba_u8(128, 128, 128, 255);
        col().w_full().padding(8.0).gap(6.0)
            .child(
                row().key("save-btn").role("button").padding(6.0).gap(12.0).on_press(|_: &mut State| {})
                    .child(text("Save").font(TextStyle::new(13.0, 500.0)))
                    .child(text("Ctrl+S").font(TextStyle::new(12.0, 400.0))),
            )
            .child(
                row().key("wrap-latin-btn").role("button").w(34.0).on_press(|_: &mut State| {})
                    .child(text("foobar").font(TextStyle::new(14.0, 400.0)).wrap().wrap_anywhere().w(24.0)),
            )
            .child(
                row().key("wrap-cjk-btn").role("button").w(56.0).on_press(|_: &mut State| {})
                    .child(text("日本語テスト").font(TextStyle::new(14.0, 400.0)).wrap().wrap_anywhere().w(44.0)),
            )
            .child(
                text_input(&s.query, TextStyle::new(14.0, 400.0)).key("padded-field").single_line()
                    .label("Query").placeholder("Find", ph).padding(8.0).size(160.0, 32.0)
                    .on_edit(|s: &mut State| &mut s.query),
            )
            .child(
                text_input(&s.plain, TextStyle::new(14.0, 400.0)).key("plain-field").single_line()
                    .label("Plain").placeholder("Find", ph).size(160.0, 32.0)
                    .on_edit(|s: &mut State| &mut s.plain),
            )
            .child(text("alpha").key("alpha-only").font(TextStyle::new(14.0, 400.0)))
            .child(text("alpha beta").key("alpha-wrap").font(TextStyle::new(14.0, 400.0)).wrap().w(48.0))
    }

    let state = State { query: TextEdit::new("hello world"), plain: TextEdit::new("hi") };
    let mut rt = Runtime::new(state, view, (400.0, 320.0), Env::new(false, 1.0));
    rt.frame(0.0);

    let items = rt.web_a11y_items();
    let json_items: Vec<Value> = rune_json::parse_owned(&rt.a11y_json()).unwrap().into_array().unwrap();

    let save = find_item(&items, "save-btn");
    assert_eq!(save.text, "Save Ctrl+S");
    assert!(!save.label_only);
    assert_eq!(save.runs.len(), 2);
    assert_eq!((save.runs[0].text.as_str(), save.runs[0].sep_before), ("Save", false));
    assert_eq!((save.runs[1].text.as_str(), save.runs[1].sep_before), ("Ctrl+S", true));
    let jsave = find_json(&json_items, "save-btn");
    assert_eq!(jsave["u"][0].get("sb"), None);
    assert_eq!(jsave["u"][1]["sb"], json!(1));

    let wrap_latin = find_item(&items, "wrap-latin-btn");
    assert_eq!(wrap_latin.text, "foobar");
    assert!(!wrap_latin.label_only);
    assert!(wrap_latin.runs.len() >= 2, "expected 'foobar' to wrap at 24pt: {:?}", wrap_latin.runs);
    assert!(wrap_latin.runs.iter().all(|r| !r.sep_before), "wrapped lines of one leaf must not set sep_before");
    assert_eq!(wrap_latin.runs.iter().map(|r| r.text.as_str()).collect::<String>(), "foobar");

    let wrap_cjk = find_item(&items, "wrap-cjk-btn");
    assert_eq!(wrap_cjk.text, "日本語テスト");
    assert!(!wrap_cjk.label_only);
    assert!(wrap_cjk.runs.iter().all(|r| !r.sep_before), "wrapped CJK lines must not set sep_before");
    assert_eq!(wrap_cjk.runs.iter().map(|r| r.text.as_str()).collect::<String>(), "日本語テスト");

    let padded = find_item(&items, "padded-field");
    assert_eq!(padded.clip_box, Some([8.0, 0.0, 144.0, 32.0]));
    assert_eq!(find_json(&json_items, "padded-field")["cb"], json!([8.0, 0.0, 144.0, 32.0]));

    let plain = find_item(&items, "plain-field");
    assert_eq!(plain.clip_box, None);
    assert_eq!(find_json(&json_items, "plain-field").get("cb"), None);

    let alpha_only = find_item(&items, "alpha-only").shaped_width.expect("single alpha width");
    let alpha_wrap = find_item(&items, "alpha-wrap");
    assert!(alpha_wrap.runs.len() >= 2, "expected 'alpha beta' to wrap at 48pt: {:?}", alpha_wrap.runs);
    assert_eq!(alpha_wrap.runs[0].text, "alpha ");
    let line0_tw = alpha_wrap.runs[0].shaped_width.expect("line 0 shaped_width");
    assert!(
        (line0_tw - alpha_only).abs() <= 0.2,
        "wrapped line tw must exclude hanging space: line0={line0_tw} vs alpha_only={alpha_only}",
    );
}

#[test]
fn control_wrapped_runs_distinguish_mid_word_word_boundary_sibling_and_newline() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().padding(8.0).gap(6.0)
            .child(
                row().key("hyphen-btn").role("button").w(90.0).on_press(|_: &mut ()| {})
                    .child(text("blue-kite-20270101").font(TextStyle::new(14.0, 400.0)).wrap().w(80.0)),
            )
            .child(
                row().key("word-btn").role("button").w(60.0).on_press(|_: &mut ()| {})
                    .child(text("alpha beta").font(TextStyle::new(14.0, 400.0)).wrap().w(48.0)),
            )
            .child(
                row().key("multi-btn").role("button").gap(8.0).on_press(|_: &mut ()| {})
                    .child(text("Open").font(TextStyle::new(14.0, 400.0)))
                    .child(text("file").font(TextStyle::new(14.0, 400.0))),
            )
            .child(
                row().key("newline-btn").role("button").w(160.0).on_press(|_: &mut ()| {})
                    .child(text("First\nSecond").font(TextStyle::new(14.0, 400.0)).wrap().w(140.0)),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 320.0), Env::new(false, 1.0));
    rt.frame(0.0);

    let items = rt.web_a11y_items();
    let json_items: Vec<Value> = rune_json::parse_owned(&rt.a11y_json()).unwrap().into_array().unwrap();

    // Hyphen/mid-word wrap keeps exact text, emits positioned runs, and sets no sep_before.
    let hyphen = find_item(&items, "hyphen-btn");
    assert_eq!(hyphen.text, "blue-kite-20270101");
    assert!(hyphen.runs.len() >= 2, "expected 'blue-kite-20270101' to wrap at 80pt: {:?}", hyphen.runs);
    assert!(hyphen.runs.iter().all(|r| r.rect.is_some() && !r.sep_before));
    assert_eq!(hyphen.runs.iter().map(|r| r.text.as_str()).collect::<String>(), "blue-kite-20270101");
    let jhyphen = find_json(&json_items, "hyphen-btn");
    assert_eq!(jhyphen["t"], json!("blue-kite-20270101"));
    assert!(jhyphen["u"].as_array().unwrap().iter().all(|r| r.get("sb").is_none()));

    // Word-boundary wrap retains trailing whitespace on the first line and sets no sep_before.
    let word = find_item(&items, "word-btn");
    assert_eq!(word.text, "alpha beta");
    assert_eq!(word.runs.len(), 2, "expected 'alpha beta' to wrap at 48pt: {:?}", word.runs);
    assert_eq!((word.runs[0].text.as_str(), word.runs[0].sep_before), ("alpha ", false));
    assert_eq!((word.runs[1].text.as_str(), word.runs[1].sep_before), ("beta", false));

    // Separate child text nodes stay separated by sep_before.
    let multi = find_item(&items, "multi-btn");
    assert_eq!(multi.text, "Open file");
    assert_eq!(multi.runs.len(), 2);
    assert_eq!((multi.runs[0].text.as_str(), multi.runs[0].sep_before), ("Open", false));
    assert_eq!((multi.runs[1].text.as_str(), multi.runs[1].sep_before), ("file", true));

    // Explicit newline keeps a separator between the two positioned line runs.
    let newline = find_item(&items, "newline-btn");
    assert_eq!(newline.text, "First\nSecond");
    assert_eq!(newline.runs.len(), 2, "expected explicit newline to emit two runs: {:?}", newline.runs);
    assert_eq!((newline.runs[0].text.as_str(), newline.runs[0].sep_before), ("First", false));
    assert_eq!((newline.runs[1].text.as_str(), newline.runs[1].sep_before), ("Second", true));
    assert_eq!(find_json(&json_items, "newline-btn")["u"][1]["sb"], json!(1));
}
