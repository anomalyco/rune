#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use super::*;
use rune_json::json;

#[test]
fn inline_relative_and_explicit_href_links_emit_real_hrefs_while_opaque_ids_stay_action_only() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let body = crate::rich("Go Chat Query Anchor Rel Up Named Action Bad", vec![])
            .key("links")
            .font(crate::tok::type_::BODY)
            .link(crate::Link::new(3..7, "/chat/123"))
            .link(crate::Link::new(8..13, "?tab=2"))
            .link(crate::Link::new(14..20, "#install"))
            .link(crate::Link::new(21..24, "./local"))
            .link(crate::Link::new(25..27, "../parent"))
            .link(crate::Link::new(28..33, "doc-42").href("notes/42"))
            .link(crate::Link::new(34..40, "mention-alice"))
            .link(crate::Link::new(41..44, "javascript:alert(1)"))
            .on_link(|_: &mut (), _, _| {});
        crate::col().w_full().child(body)
    }

    let mut rt = Runtime::new((), view, (480.0, 200.0), Env::default());
    rt.frame(0.0);
    let items = rt.web_a11y_items();
    let item = items.iter().find(|i| i.path.ends_with("links")).expect("links item");
    let link_runs: Vec<(&str, Option<&str>, Option<usize>)> = item
        .runs
        .iter()
        .filter(|r| !r.is_plain())
        .map(|r| (r.text.as_str(), r.href.as_deref(), r.link))
        .collect();
    assert_eq!(
        link_runs,
        [
            ("Chat", Some("/chat/123"), Some(0)),
            ("Query", Some("?tab=2"), Some(1)),
            ("Anchor", Some("#install"), Some(2)),
            ("Rel", Some("./local"), Some(3)),
            ("Up", Some("../parent"), Some(4)),
            ("Named", Some("notes/42"), Some(5)),
            ("Action", None, Some(6)),
        ]
    );

    // JSON omits "h" for opaque action links while preserving "p" and "i", and unsafe schemes stay plain text.
    let json_items: Vec<Value> = rune_json::parse_owned(&rt.a11y_json()).unwrap().into_array().unwrap();
    let runs = json_items[0]["u"].as_array().expect("runs array");
    let action = runs.iter().find(|r| r["t"] == "Action").expect("opaque link run");
    assert_eq!(action.get("h"), None, "opaque link id must not emit a relative href");
    assert_eq!(action["i"], 6);
    assert!(action["p"].as_str().is_some());
    assert!(!rt.a11y_json().contains("javascript:"));
    assert!(runs.iter().any(|r| r["t"].as_str().is_some_and(|t| t.contains("Bad") && r.get("i").is_none())));
}

#[test]
fn single_opaque_inline_link_is_not_collapsed_to_plain_text() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let solo = crate::rich("Retry", vec![])
            .key("solo")
            .font(crate::tok::type_::BODY)
            .link(crate::Link::new(0..5, "retry-action"))
            .on_link(|_: &mut (), _, _| {});
        crate::col().w_full().child(solo)
    }

    let mut rt = Runtime::new((), view, (320.0, 120.0), Env::default());
    rt.frame(0.0);
    let items = rt.web_a11y_items();
    let solo = items.iter().find(|i| i.path.ends_with("solo")).expect("solo item");
    assert!(solo.text.is_empty(), "single opaque link must stay in runs, not plain text");
    assert_eq!(solo.runs.len(), 1);
    assert_eq!(solo.runs[0].text, "Retry");
    assert_eq!(solo.runs[0].href, None);
    assert_eq!(solo.runs[0].link, Some(0));
}

#[test]
fn relative_el_href_routes_custom_on_press_and_has_scheme_distinguishes_colons_in_paths() {
    assert!(crate::open_url::has_scheme("https://example.com/a"));
    assert!(crate::open_url::has_scheme("mailto:a@example.com"));
    assert!(!crate::open_url::has_scheme("/chat/123"));
    assert!(!crate::open_url::has_scheme("/wiki/Category:Rust"));
    assert!(!crate::open_url::has_scheme("?time=12:30"));
    assert!(!crate::open_url::has_scheme("#section:1"));
    assert!(!crate::open_url::has_scheme("//evil.example/x"));

    fn view(routed: &usize, _: &mut Cx<usize>) -> El {
        let _ = routed;
        crate::col()
            .w_full()
            .child(
                crate::row()
                    .key("chat")
                    .href("/chat/123")
                    .on_press(|s: &mut usize| *s += 1)
                    .child(crate::text("Chat 123").font(crate::tok::type_::BODY)),
            )
            .child(
                crate::row()
                    .key("rel-default")
                    .href("/wiki/Category:Rust")
                    .child(crate::text("Wiki").font(crate::tok::type_::BODY)),
            )
    }

    let mut rt = Runtime::new(0usize, view, (320.0, 160.0), Env::default());
    rt.frame(0.0);
    let items = rt.web_a11y_items();
    let chat = items.iter().find(|i| i.path.ends_with("chat")).expect("chat link");
    assert_eq!(chat.kind, "link");
    assert_eq!(chat.href.as_deref(), Some("/chat/123"));
    let wiki = items.iter().find(|i| i.path.ends_with("rel-default")).expect("wiki link");
    assert_eq!(wiki.kind, "link");
    assert_eq!(wiki.href.as_deref(), Some("/wiki/Category:Rust"));

    assert!(rt.web_a11y_action(&json!({"kind": "a11y_press", "path": &chat.path})));
    rt.frame(0.0);
    assert_eq!(rt.state, 1);

    // Default relative El::href press does not open an external URL natively.
    assert!(rt.web_a11y_action(&json!({"kind": "a11y_press", "path": &wiki.path})));
    rt.frame(0.0);
    assert!(rt.take_url_requests().is_empty());
}

#[test]
fn anchor_id_accepts_html5_numeric_leading_keys_in_live_mirror_and_aria_relations() {
    for good in ["3d-device-view", "0", "404", "1_2-3", "--html", "-flag", "_intro", "views"] {
        assert_eq!(anchor_id(Some(good)).as_deref(), Some(good), "expected valid anchor_id for {good:?}");
    }
    for bad in ["", "3d view", "3d#dup1", "a\"b", "a<b", "a/b", "a.b", "a:b"] {
        assert_eq!(anchor_id(Some(bad)), None, "expected None for invalid key {bad:?}");
    }
    assert_eq!(anchor_id(None), None);

    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::col().w_full().role("main")
            .child(
                crate::col().key("100-section").role("region").label("3D Section").w_full()
                    .child(
                        crate::text("3D Device View")
                            .key("3d-device-view")
                            .role("heading")
                            .level(2)
                            .font(crate::tok::type_::TITLE),
                    )
                    .child(
                        crate::col()
                            .key("2d-label-heading")
                            .role("heading")
                            .level(3)
                            .label("2D Heading")
                            .size(120.0, 24.0),
                    )
                    .child(
                        crate::row()
                            .key("42-link")
                            .href("#3d-device-view")
                            .child(crate::text("Jump").font(crate::tok::type_::BODY)),
                    )
                    .child(
                        crate::row()
                            .key("toggle")
                            .role("button")
                            .label("Toggle")
                            .controls("0-panel")
                            .owns("0-panel")
                            .size(80.0, 24.0)
                            .on_press(|_: &mut ()| {}),
                    )
                    .child(
                        crate::col()
                            .key("0-panel")
                            .role("region")
                            .label("Zero Panel")
                            .size(200.0, 40.0),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (480.0, 400.0), Env::default());
    rt.page_mode();
    rt.frame(0.0);
    let items = rt.web_a11y_items();
    let by_key = |k: &str| {
        let suffix = format!("/{k}");
        items
            .iter()
            .find(|i| i.path.ends_with(&suffix))
            .unwrap_or_else(|| panic!("missing mirrored item ending with {suffix}: {items:?}"))
    };
    assert_eq!(by_key("100-section").id.as_deref(), Some("100-section"));
    assert_eq!(by_key("3d-device-view").id.as_deref(), Some("3d-device-view"));
    assert_eq!(by_key("2d-label-heading").id.as_deref(), Some("2d-label-heading"));
    assert_eq!(by_key("42-link").id.as_deref(), Some("42-link"));
    assert_eq!(by_key("0-panel").id.as_deref(), Some("0-panel"));
    let toggle = by_key("toggle");
    assert_eq!(toggle.aria.controls.as_deref(), Some("0-panel"));
    assert_eq!(toggle.aria.owns.as_deref(), Some("0-panel"));
}

#[test]
fn non_portal_duplicate_keys_disambiguate_dom_ids_and_scoped_aria_relations() {
    assert!(is_anchor_id("panel") && is_anchor_id("0-panel") && !is_anchor_id("") && !is_anchor_id("a/b"));

    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::col()
            .key("root")
            .size(400.0, 260.0)
            .child(
                crate::col()
                    .key("comp-a")
                    .child(
                        crate::row()
                            .key("tab-a")
                            .role("tab")
                            .label("Tab A")
                            .focusable(true)
                            .controls("panel")
                            .owns("status")
                            .size(80.0, 24.0),
                    )
                    .child(crate::col().key("panel").role("region").label("Panel A").size(120.0, 24.0))
                    .child(crate::text("Ready A").key("status").role("status").size(120.0, 20.0)),
            )
            .child(
                crate::col()
                    .key("comp-b")
                    .child(
                        crate::row()
                            .key("tab-b")
                            .role("tab")
                            .label("Tab B")
                            .focusable(true)
                            .controls("panel")
                            .owns("status")
                            .size(80.0, 24.0),
                    )
                    .child(crate::col().key("panel").role("region").label("Panel B").size(120.0, 24.0))
                    .child(crate::text("Ready B").key("status").role("status").size(120.0, 20.0)),
            )
            .child(
                crate::col()
                    .key("solo-hidden-wrap")
                    .child(crate::col().key("solo").role("region").label("Hidden Solo").hidden(true).size(100.0, 20.0)),
            )
            .child(
                crate::col()
                    .key("solo-live-wrap")
                    .child(crate::col().key("solo").role("region").label("Visible Solo").size(100.0, 20.0))
                    .child(crate::text("Unique").key("solo-status").role("status").size(100.0, 20.0)),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.core().tree.has_portal);

    let node_id = |suffix: &str| {
        rt.core()
            .tree
            .iter_nodes()
            .find(|n| n.path.ends_with(suffix))
            .unwrap_or_else(|| panic!("missing node ending with {suffix}"))
            .id
            .0
    };
    let panel_a_id = format!("panel--p{}", node_id("comp-a/panel"));
    let panel_b_id = format!("panel--p{}", node_id("comp-b/panel"));
    let status_a_id = format!("status--p{}", node_id("comp-a/status"));
    let status_b_id = format!("status--p{}", node_id("comp-b/status"));
    assert_ne!(panel_a_id, panel_b_id);
    assert_ne!(status_a_id, status_b_id);

    let items = rt.web_a11y_items();
    let by_suffix = |suffix: &str| {
        items
            .iter()
            .find(|it| it.path.ends_with(suffix))
            .unwrap_or_else(|| panic!("missing item ending with {suffix}: {items:?}"))
    };
    assert_eq!(by_suffix("comp-a/panel").id.as_deref(), Some(panel_a_id.as_str()));
    assert_eq!(by_suffix("comp-b/panel").id.as_deref(), Some(panel_b_id.as_str()));
    let st_a = by_suffix("comp-a/status");
    let st_b = by_suffix("comp-b/status");
    assert_eq!((st_a.kind, st_a.role, st_a.id.as_deref()), ("text", Some("status"), Some(status_a_id.as_str())));
    assert_eq!((st_b.kind, st_b.role, st_b.id.as_deref()), ("text", Some("status"), Some(status_b_id.as_str())));
    assert_eq!(by_suffix("comp-a/tab-a").aria.controls.as_deref(), Some(panel_a_id.as_str()));
    assert_eq!(by_suffix("comp-a/tab-a").aria.owns.as_deref(), Some(status_a_id.as_str()));
    assert_eq!(by_suffix("comp-b/tab-b").aria.controls.as_deref(), Some(panel_b_id.as_str()));
    assert_eq!(by_suffix("comp-b/tab-b").aria.owns.as_deref(), Some(status_b_id.as_str()));
    // Hidden duplicate keys do not collide with the sole live node, and unique role-text keeps its bare id.
    assert_eq!(by_suffix("solo-live-wrap/solo").id.as_deref(), Some("solo"));
    assert_eq!(by_suffix("solo-live-wrap/solo-status").id.as_deref(), Some("solo-status"));

    // Focus proxy matches both via the fallback scan (cold mirror) and cached IdKeyCounts (warm mirror).
    rt.update(|_, tx| tx.focus("tab-a", true));
    rt.frame(0.0);
    let mut cold = A11yMirror::default();
    let cold_focus: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut cold).expect("cold focus")).unwrap();
    assert_eq!((&cold_focus["ct"], &cold_focus["ow"]), (&json!(&panel_a_id), &json!(&status_a_id)));

    let mut warm = A11yMirror::default();
    assert!(rt.core().web_a11y_patch(&mut warm).is_some());
    let warm_focus: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut warm).expect("warm focus")).unwrap();
    assert_eq!((&warm_focus["ct"], &warm_focus["ow"]), (&json!(&panel_a_id), &json!(&status_a_id)));
}

#[test]
fn caret_browsing_host_preserves_individual_flow_words_without_merging() {
    fn view(caret: &bool, _: &mut Cx<bool>) -> El {
        let mut line = crate::row().key("flow-wrap").size(300.0, 28.0);
        if *caret {
            line = line.selection_group(true).caret_browsing(true);
        }
        crate::col().key("root").size(320.0, 80.0).child(
            line.child(crate::text("one ").key("flow-0").font(crate::tok::type_::BODY).selectable(true))
                .child(crate::text("two ").key("flow-1").font(crate::tok::type_::BODY).selectable(true))
                .child(crate::text("three").key("flow-2").font(crate::tok::type_::BODY).selectable(true)),
        )
    }

    let mut rt = Runtime::new(false, view, (320.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    assert_eq!(rt.web_a11y_items().iter().filter(|it| it.kind == "text").count(), 1);
    assert!(rt.core().web_a11y_patch(&mut mirror).is_some());

    // Enabling caret browsing on the flow host keeps each word as a distinct DOM item.
    rt.update(|c, _| *c = true);
    rt.frame(0.0);
    let items = rt.web_a11y_items();
    let texts: Vec<&str> = items.iter().filter(|it| it.kind == "text").map(|it| it.text.as_str()).collect();
    assert_eq!(texts, vec!["one ", "two ", "three"]);
    assert!(rt.core().web_a11y_patch(&mut mirror).is_some());
    assert_eq!(rt.core().web_a11y(&mut mirror).unwrap(), rt.a11y_json());

    // Disabling caret browsing merges consecutive flow words again.
    rt.update(|c, _| *c = false);
    rt.frame(0.0);
    assert_eq!(rt.web_a11y_items().iter().filter(|it| it.kind == "text").count(), 1);
    assert!(rt.core().web_a11y_patch(&mut mirror).is_some());
    assert_eq!(rt.core().web_a11y(&mut mirror).unwrap(), rt.a11y_json());
}

#[test]
fn disambiguated_id_avoids_literal_suffix_collision_across_add_and_remove() {
    struct State {
        literal_keys: Vec<String>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = crate::col()
            .key("root")
            .size(400.0, 260.0)
            .child(crate::memo("comp-a", 0u64, || {
                crate::col()
                    .size(200.0, 60.0)
                    .child(
                        crate::row()
                            .key("tab-a")
                            .role("tab")
                            .label("Tab A")
                            .focusable(true)
                            .controls("panel")
                            .size(80.0, 24.0),
                    )
                    .child(crate::col().key("panel").role("region").label("Panel A").size(120.0, 24.0))
            }))
            .child(
                crate::col()
                    .key("comp-b")
                    .size(200.0, 40.0)
                    .child(crate::col().key("panel").role("region").label("Panel B").size(120.0, 24.0)),
            );
        for lit in &s.literal_keys {
            root = root.child(
                crate::col()
                    .key(lit.clone())
                    .role("region")
                    .label(format!("Literal {lit}"))
                    .size(120.0, 20.0),
            );
        }
        root
    }

    let mut rt = Runtime::new(State { literal_keys: Vec::new() }, view, (400.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("tab-a", true));
    rt.frame(0.0);

    let node_id = |rt: &Runtime<State>, suffix: &str| {
        rt.core()
            .tree
            .iter_nodes()
            .find(|n| n.path.ends_with(suffix))
            .unwrap_or_else(|| panic!("missing node ending with {suffix}"))
            .id
            .0
    };
    let panel_a_nid = node_id(&rt, "comp-a/panel");
    let panel_b_id = format!("panel--p{}", node_id(&rt, "comp-b/panel"));
    let lit1 = format!("panel--p{panel_a_nid}");
    let lit2 = format!("panel--p{panel_a_nid}-2");
    let lit3 = format!("panel--p{panel_a_nid}-3");

    let mut mirror = A11yMirror::default();
    assert!(rt.core().web_a11y_patch(&mut mirror).is_some());
    assert_eq!(rt.core().web_a11y(&mut mirror).unwrap(), rt.a11y_json());
    let warm0: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("warm focus 0")).unwrap();
    assert_eq!(warm0["ct"], json!(&lit1));

    let item_id = |rt: &Runtime<State>, suffix: &str| {
        rt.web_a11y_items()
            .into_iter()
            .find(|it| it.path.ends_with(suffix))
            .unwrap_or_else(|| panic!("missing item ending with {suffix}"))
            .id
    };

    // Inserting literal `panel--p<id>` steps clean memo container `comp-a/panel` to `-2`.
    rt.update(|s, _| s.literal_keys.push(lit1.clone()));
    rt.frame(1.0 / 60.0);
    assert!(rt.core().web_a11y_patch(&mut mirror).is_some());
    assert_eq!(rt.core().web_a11y(&mut mirror).unwrap(), rt.a11y_json());
    assert_eq!(item_id(&rt, "comp-a/panel").as_deref(), Some(lit2.as_str()));
    assert_eq!(item_id(&rt, "comp-b/panel").as_deref(), Some(panel_b_id.as_str()));
    assert_eq!(item_id(&rt, &format!("/{lit1}")).as_deref(), Some(lit1.as_str()));
    let tab_a = rt.web_a11y_items().into_iter().find(|it| it.path.ends_with("comp-a/tab-a")).unwrap();
    assert_eq!(tab_a.aria.controls.as_deref(), Some(lit2.as_str()));

    let mut cold = A11yMirror::default();
    let cold_focus: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut cold).expect("cold focus 1")).unwrap();
    let warm_focus: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("warm focus 1")).unwrap();
    assert_eq!((&cold_focus["ct"], &warm_focus["ct"]), (&json!(&lit2), &json!(&lit2)));

    // Inserting literal `panel--p<id>-2` as well steps `comp-a/panel` to `-3`.
    rt.update(|s, _| s.literal_keys.push(lit2.clone()));
    rt.frame(1.0 / 60.0);
    assert!(rt.core().web_a11y_patch(&mut mirror).is_some());
    assert_eq!(rt.core().web_a11y(&mut mirror).unwrap(), rt.a11y_json());
    assert_eq!(item_id(&rt, "comp-a/panel").as_deref(), Some(lit3.as_str()));

    // Removing literal `panel--p<id>` flips `comp-a/panel` back to `panel--p<id>`.
    rt.update(|s, _| s.literal_keys.retain(|k| k != lit1.as_str()));
    rt.frame(1.0 / 60.0);
    assert!(rt.core().web_a11y_patch(&mut mirror).is_some());
    assert_eq!(rt.core().web_a11y(&mut mirror).unwrap(), rt.a11y_json());
    assert_eq!(item_id(&rt, "comp-a/panel").as_deref(), Some(lit1.as_str()));
}

#[test]
fn omitted_a11y_hidden_inert_and_secure_duplicates_do_not_disambiguate_live_anchors() {
    fn view(hide_dup: &bool, _: &mut Cx<bool>) -> El {
        let mut ah_dup = crate::col().key("anchor-ah").role("region").label("Dup AH").size(100.0, 20.0);
        if *hide_dup {
            ah_dup = ah_dup.a11y_hidden();
        }
        crate::col()
            .key("root")
            .size(400.0, 260.0)
            .child(crate::col().key("ah-dup").child(ah_dup))
            .child(crate::col().key("ah-live").child(crate::memo("ah-memo", 0u64, || {
                crate::col()
                    .size(120.0, 24.0)
                    .child(crate::col().key("anchor-ah").role("region").label("Live AH").size(100.0, 20.0))
            })))
            .child(crate::col().key("in-dup").child(
                crate::col().key("anchor-in").role("region").label("Inert").inert().size(100.0, 20.0),
            ))
            .child(crate::col().key("in-live").child(
                crate::col().key("anchor-in").role("region").label("Live IN").size(100.0, 20.0),
            ))
            .child(crate::col().key("sec-dup").child(
                crate::col().key("anchor-sec").role("region").label("Secret").secure().size(100.0, 20.0),
            ))
            .child(crate::col().key("sec-live").child(
                crate::col().key("anchor-sec").role("region").label("Live SEC").size(100.0, 20.0),
            ))
    }

    let mut rt = Runtime::new(true, view, (400.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    assert!(rt.core().web_a11y_patch(&mut mirror).is_some());
    assert_eq!(rt.core().web_a11y(&mut mirror).unwrap(), rt.a11y_json());

    let item_id = |rt: &Runtime<bool>, suffix: &str| {
        rt.web_a11y_items()
            .into_iter()
            .find(|it| it.path.ends_with(suffix))
            .unwrap_or_else(|| panic!("missing item ending with {suffix}"))
            .id
    };
    assert_eq!(item_id(&rt, "ah-memo/anchor-ah").as_deref(), Some("anchor-ah"));
    assert_eq!(item_id(&rt, "in-live/anchor-in").as_deref(), Some("anchor-in"));
    assert_eq!(item_id(&rt, "sec-live/anchor-sec").as_deref(), Some("anchor-sec"));

    // Exposing the `a11y_hidden` duplicate collides; hiding it again restores the bare id.
    let ah_nid = rt
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.path.ends_with("ah-memo/anchor-ah"))
        .unwrap()
        .id
        .0;
    let ah_disambig = format!("anchor-ah--p{ah_nid}");
    rt.update(|h, _| *h = false);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().web_a11y_patch(&mut mirror).is_some());
    assert_eq!(rt.core().web_a11y(&mut mirror).unwrap(), rt.a11y_json());
    assert_eq!(item_id(&rt, "ah-memo/anchor-ah").as_deref(), Some(ah_disambig.as_str()));

    rt.update(|h, _| *h = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().web_a11y_patch(&mut mirror).is_some());
    assert_eq!(rt.core().web_a11y(&mut mirror).unwrap(), rt.a11y_json());
    assert_eq!(item_id(&rt, "ah-memo/anchor-ah").as_deref(), Some("anchor-ah"));
}

#[test]
fn keyed_descendants_of_pruned_containers_do_not_disambiguate_visible_anchors() {
    fn view(hide_wrap: &bool, _: &mut Cx<bool>) -> El {
        let mut ah_wrap = crate::col().key("ah-wrap").size(120.0, 24.0);
        if *hide_wrap {
            ah_wrap = ah_wrap.a11y_hidden();
        }
        ah_wrap = ah_wrap.child(crate::memo("ah-inner", 0u64, || {
            crate::col().size(120.0, 24.0).child(
                crate::col().key("solo").role("region").label("Hidden Solo").size(100.0, 20.0),
            )
        }));
        crate::col()
            .key("root")
            .size(400.0, 260.0)
            .child(crate::memo("live-wrap", 0u64, || {
                crate::col()
                    .size(200.0, 48.0)
                    .child(
                        crate::row()
                            .key("solo-tab")
                            .role("tab")
                            .label("Solo Tab")
                            .focusable(true)
                            .controls("solo")
                            .size(80.0, 24.0),
                    )
                    .child(crate::col().key("solo").role("region").label("Visible Solo").size(100.0, 20.0))
            }))
            .child(ah_wrap)
            .child(crate::col().key("sec-wrap").secure().size(120.0, 24.0).child(
                crate::col().key("solo-sec").role("region").label("Secret Solo").size(100.0, 20.0),
            ))
            .child(crate::col().key("sec-live").size(120.0, 24.0).child(
                crate::col().key("solo-sec").role("region").label("Visible Sec").size(100.0, 20.0),
            ))
            .child(crate::col().key("inert-wrap").inert().size(120.0, 24.0).child(
                crate::col().key("solo-in").role("region").label("Inert Solo").size(100.0, 20.0),
            ))
            .child(crate::col().key("inert-live").size(120.0, 24.0).child(
                crate::col().key("solo-in").role("region").label("Visible Inert").size(100.0, 20.0),
            ))
    }

    let mut rt = Runtime::new(true, view, (400.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("solo-tab", true));
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    assert!(rt.core().web_a11y_patch(&mut mirror).is_some());
    assert_eq!(rt.core().web_a11y(&mut mirror).unwrap(), rt.a11y_json());

    let item_id = |rt: &Runtime<bool>, suffix: &str| {
        rt.web_a11y_items()
            .into_iter()
            .find(|it| it.path.ends_with(suffix))
            .unwrap_or_else(|| panic!("missing item ending with {suffix}"))
            .id
    };
    let focus_ct = |rt: &Runtime<bool>, m: &mut A11yMirror| -> String {
        let v: Value = rune_json::parse_owned(rt.core().web_a11y_focus(m).expect("focus")).unwrap();
        v["ct"].as_str().expect("aria-controls").to_owned()
    };
    assert_eq!(item_id(&rt, "live-wrap/solo").as_deref(), Some("solo"));
    assert_eq!(item_id(&rt, "sec-live/solo-sec").as_deref(), Some("solo-sec"));
    assert_eq!(item_id(&rt, "inert-live/solo-in").as_deref(), Some("solo-in"));
    assert_eq!(focus_ct(&rt, &mut mirror), "solo");
    assert_eq!(focus_ct(&rt, &mut A11yMirror::default()), "solo");

    // Unhiding the ancestor exposes the memoized descendant and disambiguates the live anchor.
    let solo_nid = rt
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.path.ends_with("live-wrap/solo"))
        .unwrap()
        .id
        .0;
    let solo_disambig = format!("solo--p{solo_nid}");
    rt.update(|h, _| *h = false);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().web_a11y_patch(&mut mirror).is_some());
    assert_eq!(rt.core().web_a11y(&mut mirror).unwrap(), rt.a11y_json());
    assert_eq!(item_id(&rt, "live-wrap/solo").as_deref(), Some(solo_disambig.as_str()));
    assert_eq!(focus_ct(&rt, &mut mirror), solo_disambig);
    assert_eq!(focus_ct(&rt, &mut A11yMirror::default()), solo_disambig);

    // Re-hiding the ancestor while keeping its memoized child `box_clean` restores verbatim `solo`.
    rt.update(|h, _| *h = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().web_a11y_patch(&mut mirror).is_some());
    assert_eq!(rt.core().web_a11y(&mut mirror).unwrap(), rt.a11y_json());
    assert_eq!(item_id(&rt, "live-wrap/solo").as_deref(), Some("solo"));
    assert_eq!(focus_ct(&rt, &mut mirror), "solo");
    assert_eq!(focus_ct(&rt, &mut A11yMirror::default()), "solo");
}

#[test]
fn hrefless_link_preserves_link_role_in_web_mirror() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::col()
            .size(320.0, 120.0)
            .child(
                crate::el()
                    .key("action-link")
                    .role("link")
                    .label("Help & feedback")
                    .size(120.0, 24.0)
                    .on_press(|_: &mut ()| {}),
            )
            .child(
                crate::el()
                    .key("url-link")
                    .role("link")
                    .label("Docs")
                    .href("https://example.com")
                    .size(80.0, 24.0),
            )
    }
    let mut rt = Runtime::new((), view, (320.0, 120.0), Env::default());
    rt.frame(0.0);
    let items = rt.web_a11y_items();
    let action = items.iter().find(|i| i.path.ends_with("action-link")).expect("action-link");
    assert_eq!(action.kind, "button");
    assert_eq!(action.role, Some("link"));
    let url = items.iter().find(|i| i.path.ends_with("url-link")).expect("url-link");
    assert_eq!(url.kind, "link");
    assert_eq!(url.href.as_deref(), Some("https://example.com"));
}

#[test]
fn semantic_paragraph_and_delegated_link_mirror_update_and_dispatch() {
    use crate::a11y::Action as Ak;

    struct State {
        para: &'static str,
        link_label: &'static str,
        link_x: f32,
        link_clickable: bool,
        log: Vec<(String, Ak)>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let link_actions: &[Ak] = if s.link_clickable { &[Ak::Click] } else { &[] };
        let overlay = crate::el()
            .key("overlay")
            .role("group")
            .label("Canvas")
            .size(400.0, 240.0)
            .on_a11y_action(|st: &mut State, key, action, _| {
                st.log.push((key.to_owned(), action));
                true
            })
            .child(
                crate::el()
                    .key("para")
                    .role("paragraph")
                    .label(s.para)
                    .description("Body note")
                    .a11y_actions(&[])
                    .absolute(10.0, 12.0)
                    .size(200.0, 32.0)
                    .child(
                        crate::el()
                            .key("del-link")
                            .role("link")
                            .label(s.link_label)
                            .description("Opens section")
                            .a11y_actions(link_actions)
                            .absolute(s.link_x, 4.0)
                            .size(90.0, 20.0),
                    ),
            )
            .child(
                crate::text("Trailing")
                    .key("after-para")
                    .font(crate::tok::type_::BODY)
                    .absolute(212.0, 12.0)
                    .size(80.0, 20.0),
            )
            .child(
                crate::el()
                    .key("dis-link")
                    .role("link")
                    .label("Disabled")
                    .disabled(true)
                    .a11y_actions(&[Ak::Click])
                    .absolute(10.0, 60.0)
                    .size(80.0, 20.0),
            )
            .child(
                crate::el()
                    .key("inert-link")
                    .role("link")
                    .label("No click")
                    .a11y_actions(&[])
                    .absolute(10.0, 90.0)
                    .size(80.0, 20.0),
            )
            .child(crate::el().key("empty-para").role("paragraph").absolute(10.0, 120.0).size(100.0, 16.0))
            .child(crate::el().key("blank-para").role("paragraph").label("   ").absolute(10.0, 140.0).size(100.0, 16.0))
            .child(crate::text("Zero").key("zero-para").role("paragraph").label("Zero").absolute(10.0, 160.0).size(0.0, 0.0))
            .child(crate::el().key("zero-el-para").role("paragraph").label("Zero").absolute(10.0, 168.0).size(0.0, 0.0))
            .child(crate::el().key("empty-link").role("link").a11y_actions(&[Ak::Click]).absolute(10.0, 180.0).size(80.0, 16.0));
        crate::col()
            .size(400.0, 300.0)
            .child(overlay)
            .child(crate::el().key("plain-link").role("link").label("Standalone").size(90.0, 20.0))
    }

    let mut rt = Runtime::new(
        State { para: "First paragraph.", link_label: "Read more", link_x: 8.0, link_clickable: true, log: Vec::new() },
        view,
        (400.0, 300.0),
        Env::default(),
    );
    rt.frame(0.0);

    let items = rt.web_a11y_items();
    let find = |key: &str| {
        let suffix = format!("/{key}");
        items.iter().find(|it| it.path == key || it.path.ends_with(&suffix))
    };

    let para = find("para").expect("labelled paragraph mirrored");
    assert_eq!(para.kind, "text");
    assert_eq!(patch::item_tag(para).as_ref(), "p");
    assert_eq!(para.role, None);
    assert_eq!(para.text, "First paragraph.");
    assert_eq!(para.description, "Body note");
    assert_eq!(para.rect, [10.0, 12.0, 200.0, 32.0]);
    assert_eq!(para.font_size, 14.0);
    assert_eq!(para.id.as_deref(), Some("para"));

    let after = find("after-para").expect("sibling text stays separate from semantic paragraph");
    assert_eq!(after.text, "Trailing");

    let del = find("del-link").expect("delegated link mirrored");
    assert_eq!(del.kind, "button");
    assert_eq!(del.role, Some("link"));
    assert_eq!(del.href, None);
    assert_eq!(del.text, "Read more");
    assert_eq!(del.description, "Opens section");
    assert_eq!(del.rect, [18.0, 16.0, 90.0, 20.0]);
    assert!(!del.disabled);

    let dis = find("dis-link").expect("disabled link mirrored");
    assert_eq!((dis.kind, dis.role, dis.disabled), ("button", Some("link"), true));

    let inert = find("inert-link").expect("labelled link with empty actions mirrored");
    assert_eq!((inert.kind, inert.role), ("button", Some("link")));

    let plain = find("plain-link").expect("standalone labelled link mirrored");
    assert_eq!((plain.kind, plain.role, plain.text.as_str()), ("button", Some("link"), "Standalone"));

    for omitted in ["empty-para", "blank-para", "zero-para", "zero-el-para", "empty-link"] {
        assert!(find(omitted).is_none(), "{omitted} must not be mirrored");
    }

    let (del_path, dis_path, inert_path, plain_path, para_path) = (
        del.path.clone(),
        dis.path.clone(),
        inert.path.clone(),
        plain.path.clone(),
        para.path.clone(),
    );
    assert!(rt.web_a11y_action(&json!({ "kind": "a11y_press", "path": &del_path })));
    assert!(!rt.web_a11y_action(&json!({ "kind": "a11y_press", "path": &dis_path })));
    assert!(!rt.web_a11y_action(&json!({ "kind": "a11y_press", "path": &inert_path })));
    assert!(!rt.web_a11y_action(&json!({ "kind": "a11y_press", "path": &plain_path })));
    assert!(!rt.web_a11y_action(&json!({ "kind": "a11y_press", "path": &para_path })));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, vec![("del-link".to_owned(), Ak::Click)]);

    // Incremental mirror cache matches a fresh full walk across label, bounds, and action updates.
    let mut mirror = A11yMirror::default();
    assert!(rt.core().web_a11y_patch(&mut mirror).is_some());
    rt.update(|s, tx| {
        s.para = "Updated paragraph.";
        s.link_label = "Open section";
        s.link_x = 24.0;
        s.link_clickable = false;
        tx.instant();
    });
    rt.frame(2.0 / 60.0);
    assert!(rt.core().web_a11y_patch(&mut mirror).is_some());
    assert_eq!(rt.core().web_a11y(&mut mirror).unwrap(), rt.a11y_json());
    let cached: Vec<A11yItem> = mirror.tree_cache.items().iter().map(|ci| {
        let mut it = (*ci.item).clone();
        it.parent = ci.parent;
        it
    }).collect();
    assert_eq!(cached, rt.web_a11y_items());
    let updated_para = cached.iter().find(|it| it.path.ends_with("/para")).expect("updated para");
    assert_eq!(updated_para.text, "Updated paragraph.");
    let updated_link = cached.iter().find(|it| it.path.ends_with("/del-link")).expect("updated del-link");
    assert_eq!((updated_link.text.as_str(), updated_link.rect), ("Open section", [34.0, 16.0, 90.0, 20.0]));
    assert!(!rt.web_a11y_action(&json!({ "kind": "a11y_press", "path": &del_path })));
}
