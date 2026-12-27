//! Web DOM accessibility mirror tests for [`Cx::labelled_buttons_keep_text`].

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use rune_json::Value;

use crate::runtime::web_a11y::A11yMirror;
use crate::{Cx, El, Env, Runtime, col, memo, row, text};

fn items_json<S: 'static>(rt: &Runtime<S>) -> Vec<Value> {
    rune_json::parse_owned(&rt.a11y_json())
        .expect("valid a11y_json")
        .into_array()
        .expect("a11y_json array")
}

fn find_key<'a>(items: &'a [Value], key: &str) -> &'a Value {
    let suffix = format!("/{key}");
    items
        .iter()
        .find(|v| v["p"].as_str().is_some_and(|p| p.ends_with(&suffix)))
        .unwrap_or_else(|| panic!("missing item ending with {suffix}: {items:?}"))
}

#[test]
fn labelled_buttons_keep_text_appends_extra_text_to_web_description_and_invalidates_cache() {
    struct S {
        keep: bool,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        if s.keep {
            cx.labelled_buttons_keep_text();
        }
        col()
            .size(320.0, 160.0)
            .child(memo("agent-memo", 1u64, || {
                row()
                    .key("agent")
                    .role("button")
                    .label("Fix the uploader")
                    .size(300.0, 40.0)
                    .on_press(|_: &mut S| {})
                    .child(text("Fix the uploader").key("title"))
                    .child(text("5m").key("age"))
                    .child(text("hidden-note").key("hid").a11y_hidden())
            }))
            .child(
                row()
                    .key("pinned")
                    .role("button")
                    .label("Review PR")
                    .description("Pinned")
                    .size(300.0, 40.0)
                    .on_press(|_: &mut S| {})
                    .child(text("Review PR"))
                    .child(text("12m")),
            )
    }

    let mut rt = Runtime::new(S { keep: false }, view, (320.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    let _ = rt.core().web_a11y_patch(&mut mirror).expect("initial patch");

    let off = items_json(&rt);
    let agent_off = find_key(&off, "agent");
    assert_eq!(agent_off["t"].as_str(), Some("Fix the uploader"));
    assert_eq!(agent_off["lo"].as_bool(), Some(true));
    assert_eq!(agent_off["d"].as_str(), None, "{agent_off}");
    assert_eq!(find_key(&off, "pinned")["d"].as_str(), Some("Pinned"));

    rt.update(|s, _| s.keep = true);
    rt.frame(0.0);
    let patch_on = rt.core().web_a11y_patch(&mut mirror).expect("patch when enabled");
    assert!(patch_on.contains("\"d\":\"5m\""), "{patch_on}");

    let on = items_json(&rt);
    let agent_on = find_key(&on, "agent");
    assert_eq!(agent_on["t"].as_str(), Some("Fix the uploader"));
    assert_eq!(agent_on["lo"].as_bool(), Some(true));
    assert_eq!(agent_on["d"].as_str(), Some("5m"), "{agent_on}");
    assert_eq!(find_key(&on, "pinned")["d"].as_str(), Some("Pinned, 12m"));

    rt.update(|s, _| s.keep = false);
    rt.frame(0.0);
    let patch_off = rt.core().web_a11y_patch(&mut mirror).expect("patch when disabled");
    assert!(!patch_off.contains("\"d\":\"5m\""), "{patch_off}");
    assert_eq!(find_key(&items_json(&rt), "agent")["d"].as_str(), None);
}
