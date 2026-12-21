//! Headless web DOM accessibility mirror and static HTML export tests for semantic container roles.

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use rune_json::{Value, json};

use crate::{Cx, El, Env, Orientation, Runtime, col, el, row, text};

#[test]
fn semantic_container_roles_emit_web_mirror_wrappers_and_preserve_leaf_text() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(320.0, 500.0).child(
            col()
                .key("doc")
                .role("document")
                .size(300.0, 480.0)
                .child(
                    col()
                        .key("code-block")
                        .role("code")
                        .size(280.0, 40.0)
                        .child(text("let x = 1;").key("code-line")),
                )
                .child(
                    text("inline_fn()")
                        .key("code-leaf")
                        .role("code")
                        .size(120.0, 20.0),
                )
                .child(
                    col()
                        .key("quote")
                        .role("blockquote")
                        .size(280.0, 50.0)
                        .child(text("Quoted line").key("quote-text"))
                        .child(text("Second line").key("quote-text-2")),
                )
                .child(
                    text("Quoted leaf")
                        .key("quote-leaf")
                        .role("blockquote")
                        .size(140.0, 20.0),
                )
                .child(
                    text("Doc leaf")
                        .key("doc-leaf")
                        .role("document")
                        .size(120.0, 20.0),
                )
                .child(
                    el().key("sep")
                        .role("separator")
                        .label("Section")
                        .orientation(Orientation::Horizontal)
                        .size(280.0, 1.0),
                )
                .child(el().role("separator").size(280.0, 1.0))
                .child(
                    el().key("sep-hidden")
                        .role("separator")
                        .a11y_hidden()
                        .size(280.0, 1.0),
                )
                .child(
                    row()
                        .key("callout")
                        .role("note")
                        .label("Heads up")
                        .size(280.0, 24.0)
                        .child(text("Read this").key("callout-text")),
                )
                .child(
                    text("Short note")
                        .key("note-leaf")
                        .role("note")
                        .size(120.0, 20.0),
                )
                .child(
                    col()
                        .key("nav-list")
                        .role("sidebar-list")
                        .label("Sections")
                        .size(200.0, 40.0)
                        .child(
                            row()
                                .key("nav-item")
                                .role("listitem")
                                .size(200.0, 20.0)
                                .child(text("Overview")),
                        ),
                ),
        )
    }

    let mut rt = Runtime::new((), view, (320.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let items: Vec<Value> = rune_json::parse_owned(&rt.a11y_json())
        .expect("valid a11y_json")
        .into_array()
        .expect("a11y_json array");
    let idx_of = |key: &str| -> usize {
        let suffix = format!("/{key}");
        items
            .iter()
            .position(|v| v["p"].as_str().is_some_and(|p| p.ends_with(&suffix)))
            .unwrap_or_else(|| panic!("missing {key} in {items:?}"))
    };
    let check_group = |key: &str, tag: &str, role: Option<&str>| -> usize {
        let i = idx_of(key);
        let v = &items[i];
        assert_eq!(
            (v["k"].as_str(), v["g"].as_str()),
            (Some("group"), Some(tag)),
            "{key}"
        );
        assert_eq!(v.get("o").and_then(Value::as_str), role, "{key}");
        i
    };

    let doc_i = check_group("doc", "div", Some("document"));
    let code_i = check_group("code-block", "div", Some("code"));
    assert_eq!(items[code_i]["a"], json!(doc_i));
    assert_eq!(items[idx_of("code-line")]["a"], json!(code_i));
    let code_leaf = &items[idx_of("code-leaf")];
    assert_eq!(
        (
            code_leaf["k"].as_str(),
            code_leaf.get("g"),
            code_leaf["o"].as_str(),
            code_leaf["t"].as_str(),
        ),
        (Some("text"), None, Some("code"), Some("inline_fn()")),
    );

    let quote_i = check_group("quote", "blockquote", None);
    assert_eq!(items[idx_of("quote-text")]["a"], json!(quote_i));
    assert_eq!(items[idx_of("quote-text-2")]["a"], json!(quote_i));
    let quote_leaf = &items[idx_of("quote-leaf")];
    assert_eq!(
        (
            quote_leaf["k"].as_str(),
            quote_leaf.get("g"),
            quote_leaf["o"].as_str(),
            quote_leaf["t"].as_str(),
        ),
        (Some("text"), None, Some("blockquote"), Some("Quoted leaf")),
    );
    let doc_leaf = &items[idx_of("doc-leaf")];
    assert_eq!(
        (
            doc_leaf["k"].as_str(),
            doc_leaf.get("g"),
            doc_leaf["o"].as_str(),
            doc_leaf["t"].as_str(),
        ),
        (Some("text"), None, Some("document"), Some("Doc leaf")),
    );

    let sep = &items[check_group("sep", "div", Some("separator"))];
    assert_eq!(
        (sep["t"].as_str(), sep["or"].as_str()),
        (Some("Section"), Some("horizontal")),
    );
    assert_eq!(
        items
            .iter()
            .filter(|v| {
                v["k"] == "group" && v.get("o").and_then(Value::as_str) == Some("separator")
            })
            .count(),
        2,
    );
    assert!(
        items
            .iter()
            .all(|v| v["p"].as_str().is_none_or(|p| !p.ends_with("/sep-hidden")))
    );

    let note_i = check_group("callout", "div", Some("note"));
    assert_eq!(items[note_i]["t"], json!("Heads up"));
    assert_eq!(items[idx_of("callout-text")]["a"], json!(note_i));
    let note_leaf = &items[idx_of("note-leaf")];
    assert_eq!(
        (
            note_leaf["o"].as_str(),
            note_leaf["t"].as_str(),
            note_leaf.get("g"),
        ),
        (Some("note"), Some("Short note"), None),
    );

    let list_i = check_group("nav-list", "ul", None);
    assert_eq!(items[list_i]["t"], json!("Sections"));
    assert_eq!(items[idx_of("nav-item")]["a"], json!(list_i));

    // Static HTML export reuses the same non-void container tags and ARIA roles.
    let exported = rt.core().export_nodes();
    let exp = |key: &str| {
        let suffix = format!("/{key}");
        exported
            .iter()
            .find(|n| n.path.ends_with(&suffix))
            .unwrap_or_else(|| panic!("missing exported {key}"))
    };
    assert_eq!(exp("quote").tag, "blockquote");
    let exp_quote_leaf = exp("quote-leaf");
    assert_eq!(exp_quote_leaf.tag, "blockquote");
    assert!(
        exp_quote_leaf.inner.contains("Quoted leaf"),
        "{}",
        exp_quote_leaf.inner
    );
    assert_eq!(exp("nav-list").tag, "ul");
    for (key, role) in [
        ("doc", "document"),
        ("code-block", "code"),
        ("sep", "separator"),
        ("callout", "note"),
    ] {
        let node = exp(key);
        assert_eq!(node.tag, "div");
        assert!(
            node.attrs.contains(&format!("role=\"{role}\"")),
            "missing role={role} in {}",
            node.attrs
        );
    }
}

#[test]
fn tablist_lifts_non_tab_children_to_its_parent() {
    struct State {
        presses: usize,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        row().key("bar").role("toolbar").label("Bar").size(320.0, 48.0)
            .child(
                row().key("tabs").role("tablist").label("Tabs").size(220.0, 32.0)
                    .child(
                        row().key("tab-a").role("tab").label("Alpha").size(100.0, 28.0)
                            .on_press(|s: &mut State| s.presses += 1),
                    )
                    .child(
                        row().key("stray").role("button").label("Stray").size(24.0, 24.0)
                            .on_press(|s: &mut State| s.presses += 10),
                    ),
            )
    }
    let mut rt = Runtime::new(State { presses: 0 }, view, (320.0, 48.0), Env::default());
    rt.frame(0.0);
    let items = rune_json::parse_owned(&rt.a11y_json()).unwrap().into_array().unwrap();
    let idx = |key: &str| {
        let suffix = format!("/{key}");
        items
            .iter()
            .position(|v| v["p"].as_str().is_some_and(|p| p == key || p.ends_with(&suffix)))
            .unwrap_or_else(|| panic!("missing {key}: {items:?}"))
    };
    let bar = idx("bar");
    let tabs = idx("tabs");
    let tab = idx("tab-a");
    let stray = idx("stray");
    assert_eq!((&items[bar]["k"], &items[bar]["o"]), (&json!("group"), &json!("toolbar")));
    assert_eq!(items[tabs]["a"], json!(bar));
    assert_eq!(items[tab]["a"], json!(tabs));
    assert_eq!(
        items[stray].get("a"),
        items[tabs].get("a"),
        "non-tab child attaches to the tablist's parent: {items:?}",
    );
}

#[test]
fn tablist_lift_tracks_incremental_cache_parent_remap() {
    struct State {
        lead: bool,
        stray: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().key("root").role("main").label("Root").size(360.0, 120.0);
        if s.lead {
            root = root.child(row().key("lead").role("button").label("Lead").size(80.0, 24.0));
        }
        let mut tabs = row().key("tabs").role("tablist").label("Tabs").size(220.0, 32.0)
            .child(row().key("tab-a").role("tab").label("Alpha").size(100.0, 28.0).on_press(|_: &mut State| {}));
        if s.stray {
            tabs = tabs.child(row().key("stray").role("button").label("Stray").size(24.0, 24.0));
        }
        root.child(row().key("bar").role("toolbar").label("Bar").size(320.0, 48.0).child(tabs))
    }
    let mut rt = Runtime::new(State { lead: false, stray: false }, view, (360.0, 120.0), Env::default());
    let mut mirror = crate::runtime::web_a11y::A11yMirror::default();
    let cached = |mirror: &crate::runtime::web_a11y::A11yMirror| {
        mirror.tree_cache.items().iter().map(|ci| (ci.item.path.clone(), ci.parent)).collect::<Vec<_>>()
    };
    let index = |items: &[(String, Option<usize>)], key: &str| {
        let suffix = format!("/{key}");
        items
            .iter()
            .position(|(p, _)| p == key || p.ends_with(&suffix))
            .unwrap_or_else(|| panic!("missing {key}: {items:?}"))
    };
    rt.frame(0.0);
    assert!(rt.core().web_a11y_patch(&mut mirror).is_some());
    let initial = cached(&mirror);
    let bar = index(&initial, "bar");
    let tabs = index(&initial, "tabs");
    assert_eq!(initial[tabs].1, Some(bar), "initial: {initial:?}");

    rt.update(|s, _| { s.lead = true; s.stray = true; });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().web_a11y_patch(&mut mirror).is_some());
    let expanded = cached(&mirror);
    let bar = index(&expanded, "bar");
    let tabs = index(&expanded, "tabs");
    let tab = index(&expanded, "tab-a");
    let stray = index(&expanded, "stray");
    assert_eq!(expanded[tabs].1, Some(bar), "tabs after shift: {expanded:?}");
    assert_eq!(expanded[tab].1, Some(tabs), "tab stays in tablist: {expanded:?}");
    assert_eq!(expanded[stray].1, Some(bar), "fresh stray child lifts to shifted parent: {expanded:?}");

    rt.update(|s, _| s.lead = false);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().web_a11y_patch(&mut mirror).is_some());
    let shifted_back = cached(&mirror);
    let bar = index(&shifted_back, "bar");
    let tabs = index(&shifted_back, "tabs");
    let stray = index(&shifted_back, "stray");
    assert_eq!(shifted_back[tabs].1, Some(bar), "tabs after reverse shift: {shifted_back:?}");
    assert_eq!(shifted_back[stray].1, Some(bar), "stray tracks reversed parent index: {shifted_back:?}");
}
